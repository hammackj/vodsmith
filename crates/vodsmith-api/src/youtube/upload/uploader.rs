//! [`Uploader`]: the calls to YouTube for one signed-in channel, and the
//! resumable upload itself.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reqwest::blocking::{Client as Http, RequestBuilder, Response};
use serde::Serialize;
use serde_json::json;

use super::{
    CATEGORY, CHUNK, Plan, Privacy, UploadOptions, UploadState, mtime, read_state, save_state,
    set_aside_state,
};
use crate::youtube::oauth::Auth;
use crate::youtube::quota::{self, PLAYLIST_COST, Pool, THUMBNAIL_COST};
use crate::youtube::{Endpoints, Files, YtError, api_error, http_err, now};

/// What [`Uploader::upload`] did.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Uploaded {
    pub video_id: String,
    pub url: String,
    pub privacy: Privacy,
    pub publish_local: Option<String>,
    pub thumbnail_set: bool,
    /// The playlist it was added to.
    pub playlist: Option<String>,
    pub warnings: Vec<String>,
}

impl Uploaded {
    /// The comment for the video's Nox card.
    pub fn comment(&self) -> String {
        let when = match &self.publish_local {
            Some(t) => format!("private, publishes {t}"),
            None => self.privacy.as_str().to_string(),
        };
        let thumb = if self.thumbnail_set {
            "thumbnail set"
        } else {
            "no thumbnail"
        };
        let list = if self.playlist.is_some() {
            "; added to the series playlist"
        } else {
            ""
        };
        format!("**Uploaded** {} ({when}; {thumb}{list})", self.url)
    }
}

/// Talks to YouTube for one signed-in channel.
pub struct Uploader {
    pub(in crate::youtube) http: Http,
    auth: Auth,
    quota: PathBuf,
    /// Bytes per request (a multiple of 256 KiB).
    pub chunk: usize,
    /// The first wait after a failed chunk, or one YouTube confirmed nothing
    /// new of (doubles each time).
    pub retry_delay: Duration,
    /// Tries after that, in a row, before the upload stops.
    pub retries: u32,
}

impl Uploader {
    pub fn new(files: &Files, ep: Endpoints) -> Result<Uploader, YtError> {
        // No redirects: a request carrying the token goes only where it
        // was addressed.
        let http = Http::builder()
            .timeout(Duration::from_secs(30 * 60))
            .connect_timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(http_err)?;
        Ok(Uploader {
            http,
            auth: Auth::from_files(files, ep)?,
            quota: files.quota.clone(),
            chunk: CHUNK,
            retry_delay: Duration::from_secs(2),
            retries: 6,
        })
    }

    /// For the channel the project in `dir` uploads to (its own choice, its
    /// series', else the default channel), from the user's config.
    pub fn for_project(dir: &Path) -> Result<Uploader, YtError> {
        let files =
            Files::default_files().ok_or_else(|| YtError::Invalid("no config folder".into()))?;
        Uploader::new(&files.for_project(dir)?, Endpoints::default())
    }

    pub(in crate::youtube) fn ep(&self) -> &Endpoints {
        &self.auth.ep
    }

    /// Sends with the access token; once more with a refreshed one on 401.
    pub(in crate::youtube) fn send(
        &self,
        build: impl Fn(&str) -> RequestBuilder,
    ) -> Result<Response, YtError> {
        let token = self.auth.access_token(&self.http, false)?;
        let r = build(&token).send().map_err(http_err)?;
        if r.status().as_u16() != 401 {
            return Ok(r);
        }
        let token = self.auth.access_token(&self.http, true)?;
        build(&token).send().map_err(http_err)
    }

    pub(in crate::youtube) fn charge(&self, units: u32, what: &str) {
        self.charge_to(Pool::Units, units, what);
    }

    fn charge_to(&self, pool: Pool, n: u32, what: &str) {
        // The call was made either way, so a ledger that cannot be saved
        // does not fail it; it is logged so the count can be put right.
        let r = quota::update(&self.quota, |l| match pool {
            Pool::Units => l.charge(now(), n, what),
            Pool::Inserts => l.charge_insert(now(), what),
        });
        if let Err(e) = r {
            tracing::warn!("could not count {n} quota {pool:?} for {what}: {e}");
        }
    }

    /// A failed call's error, marking the day's units used up on
    /// `quotaExceeded`.
    pub(in crate::youtube) fn failed(&self, r: Response) -> YtError {
        self.failed_in(r, Pool::Units)
    }

    /// A failed call's error, marking `pool` used up today on
    /// `quotaExceeded`.
    fn failed_in(&self, r: Response, pool: Pool) -> YtError {
        let status = r.status().as_u16();
        let body = r.text().unwrap_or_default();
        let e = api_error(status, &body);
        if e.reason() == Some("quotaExceeded") || e.reason() == Some("dailyLimitExceeded") {
            if let Err(e) = quota::update(&self.quota, |l| l.exhaust(pool)) {
                tracing::warn!("could not mark today's quota used up: {e}");
            }
            let s = quota::Ledger::load(&self.quota).status(now());
            return match pool {
                Pool::Units => YtError::Quota {
                    remaining: 0,
                    limit: s.limit,
                    needed: 1,
                    resets: s.resets_local,
                },
                Pool::Inserts => YtError::UploadQuota {
                    limit: s.insert_limit,
                    resets: s.resets_local,
                },
            };
        }
        e
    }

    /// The channel signed in to (`channels.list`, 1 unit): (id, title).
    pub fn channel(&self) -> Result<(String, String), YtError> {
        let url = format!("{}/channels?part=snippet&mine=true", self.ep().api);
        let r = self.send(|t| self.http.get(&url).bearer_auth(t))?;
        self.charge(quota::LIST_COST, "channel");
        if !r.status().is_success() {
            return Err(self.failed(r));
        }
        let v: serde_json::Value = r.json().map_err(http_err)?;
        let item = &v["items"][0];
        let id = item["id"].as_str().unwrap_or_default().to_string();
        if id.is_empty() {
            return Err(YtError::Invalid(
                "this Google account has no YouTube channel".into(),
            ));
        }
        Ok((
            id,
            item["snippet"]["title"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        ))
    }

    fn start_session(&self, plan: &Plan, what: &str) -> Result<String, YtError> {
        let url = format!(
            "{}/videos?uploadType=resumable&part=snippet,status",
            self.ep().upload
        );
        let mut status = json!({
            "privacyStatus": plan.privacy.as_str(),
            "selfDeclaredMadeForKids": false,
        });
        if let Some(at) = &plan.publish_at {
            status["publishAt"] = json!(at);
        }
        let body = json!({
            "snippet": {
                "title": plan.title,
                "description": plan.description,
                "tags": plan.tags,
                "categoryId": CATEGORY,
            },
            "status": status,
        });
        let r = self.send(|t| {
            self.http
                .post(&url)
                .bearer_auth(t)
                .header("X-Upload-Content-Length", plan.size)
                .header("X-Upload-Content-Type", "video/mp4")
                .json(&body)
        })?;
        if !r.status().is_success() {
            return Err(self.failed_in(r, Pool::Inserts));
        }
        self.charge_to(Pool::Inserts, 1, what);
        let at = r
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| YtError::Invalid("YouTube gave no upload address".into()))?;
        self.trusted_session(at)
    }

    /// `session` when it is an upload address of the configured upload
    /// endpoint (by default `https://www.googleapis.com/upload/youtube/v3/…`):
    /// same scheme, host and port, a path under it, no user name or
    /// password. Anything else is refused before the token goes near it
    /// (a saved `youtube.json` could name any address).
    fn trusted_session(&self, session: &str) -> Result<String, YtError> {
        let bad = || {
            YtError::Invalid(format!(
                "refusing the upload address {session}: it is not YouTube's upload endpoint"
            ))
        };
        let base = url::Url::parse(&self.ep().upload).map_err(|_| bad())?;
        let u = url::Url::parse(session).map_err(|_| bad())?;
        let base_path = base.path().trim_end_matches('/');
        let ok = u.scheme() == base.scheme()
            && u.host_str() == base.host_str()
            && u.port_or_known_default() == base.port_or_known_default()
            && u.username().is_empty()
            && u.password().is_none()
            && (u.path() == base_path || u.path().starts_with(&format!("{base_path}/")));
        if ok {
            Ok(session.to_string())
        } else {
            Err(bad())
        }
    }

    /// Where a session is, from the answer to a chunk or a status query:
    /// `Ok(Err(bytes))` still going, `Ok(Ok(id))` done. More bytes than the
    /// video's `size` is an error.
    fn progress_of(&self, r: Response, size: u64) -> Result<Result<String, u64>, YtError> {
        match r.status().as_u16() {
            200 | 201 => {
                let v: serde_json::Value = r.json().map_err(http_err)?;
                v["id"]
                    .as_str()
                    .map(|s| Ok(s.to_string()))
                    .ok_or_else(|| YtError::Invalid("YouTube's answer had no video id".into()))
            }
            308 => {
                let sent = r
                    .headers()
                    .get("range")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.rsplit('-').next())
                    .and_then(|n| n.trim().parse::<u64>().ok())
                    .map_or(0, |last| last + 1);
                if sent > size {
                    return Err(YtError::Invalid(format!(
                        "YouTube confirmed {sent} bytes of a {size}-byte video"
                    )));
                }
                Ok(Err(sent))
            }
            404 | 410 => Err(YtError::SessionExpired),
            _ => Err(self.failed(r)),
        }
    }

    fn query(&self, session: &str, size: u64) -> Result<Result<String, u64>, YtError> {
        let r = self.send(|t| {
            self.http
                .put(session)
                .bearer_auth(t)
                .header("Content-Range", format!("bytes */{size}"))
                .header("Content-Length", 0)
        })?;
        self.progress_of(r, size)
    }

    fn put_chunk(
        &self,
        session: &str,
        file: &mut std::fs::File,
        from: u64,
        size: u64,
    ) -> Result<Result<String, u64>, YtError> {
        let len = (size - from).min(self.chunk as u64);
        let mut buf = vec![0u8; len as usize];
        file.seek(SeekFrom::Start(from))
            .and_then(|_| file.read_exact(&mut buf))
            .map_err(|e| YtError::Invalid(format!("reading the video: {e}")))?;
        let range = format!("bytes {from}-{}/{size}", from + len - 1);
        let r = self.send(|t| {
            self.http
                .put(session)
                .bearer_auth(t)
                .header("Content-Range", &range)
                .body(buf.clone())
        })?;
        self.progress_of(r, size)
    }

    /// Uploads the plan's video (resuming a session that is under way) and
    /// sets its thumbnail. `progress(sent, total)` runs after every chunk;
    /// `cancel` stops between chunks (the session stays for next time).
    pub fn upload(
        &self,
        dir: &Path,
        plan: &Plan,
        opts: &UploadOptions,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Uploaded, YtError> {
        // A damaged history may hold the video id: only an explicit upload
        // again sets it aside and goes on.
        let mut state = match read_state(dir) {
            Ok(s) => s,
            Err(YtError::DamagedHistory { .. }) if opts.again => {
                set_aside_state(dir)?;
                UploadState::default()
            }
            Err(e) => return Err(e),
        };
        if let Some(id) = &state.video_id
            && !opts.again
        {
            return Err(YtError::Invalid(format!(
                "already uploaded as https://youtu.be/{id}; upload again to send it a second time"
            )));
        }
        let file_mtime = mtime(&plan.video);
        let same_file =
            state.file == plan.video && state.size == plan.size && state.mtime == file_mtime;
        let what = format!(
            "upload {}",
            dir.file_name().unwrap_or_default().to_string_lossy()
        );
        let mut done: Option<String> = None;
        let mut sent = 0;
        let config = session_config(plan);
        // `--again` starts a new session (an expired or unwanted one is
        // left behind; YouTube drops it).
        let saved = state
            .session
            .clone()
            .filter(|_| same_file && state.video_id.is_none() && !opts.again);
        let session = match saved {
            Some(s) => {
                let s = self.trusted_session(&s)?;
                if let Some(what) = session_changed(&state, plan, &config) {
                    return Err(YtError::SessionChanged { what });
                }
                match self.query(&s, plan.size) {
                    Ok(Ok(id)) => {
                        done = Some(id);
                        s
                    }
                    Ok(Err(n)) => {
                        sent = n;
                        s
                    }
                    Err(e) => return Err(self.forget_expired(dir, &mut state, e)),
                }
            }
            None => {
                let ledger = quota::Ledger::load(&self.quota);
                ledger.ensure_upload(now(), plan.cost)?;
                let s = self.start_session(plan, &what)?;
                state = UploadState {
                    file: plan.video.clone(),
                    size: plan.size,
                    mtime: file_mtime,
                    session: Some(s.clone()),
                    session_config: Some(config.clone()),
                    sent: 0,
                    video_id: None,
                    title: plan.title.clone(),
                    privacy: plan.privacy.as_str().into(),
                    publish_at: plan.publish_at.clone(),
                    thumbnail: None,
                    started_at: now(),
                    finished_at: None,
                    ..UploadState::default()
                };
                save_state(dir, &state)?;
                s
            }
        };
        progress(sent, plan.size);
        if done.is_none() {
            let mut file = std::fs::File::open(&plan.video)
                .map_err(|e| YtError::Invalid(format!("{}: {e}", plan.video.display())))?;
            // Failed requests and answers that confirmed nothing new, in a
            // row; each is bounded by `retries` and waits longer each time.
            let mut failures = 0;
            let mut stalled = 0;
            // The answer to the status query after a failure, handled like
            // any other answer.
            let mut recovered = None;
            while done.is_none() {
                if cancel.load(Ordering::Relaxed) {
                    return Err(YtError::Cancelled);
                }
                let recovery = recovered.is_some();
                let step = match recovered.take() {
                    Some(r) => r,
                    None if sent >= plan.size => self.query(&session, plan.size),
                    None => self.put_chunk(&session, &mut file, sent, plan.size),
                };
                match step {
                    Ok(Ok(id)) => done = Some(id),
                    Ok(Err(n)) => {
                        if n > sent {
                            failures = 0;
                            stalled = 0;
                        } else if !recovery {
                            // A status query after a failure may well find
                            // nothing new; a chunk's answer should not.
                            if stalled >= self.retries {
                                return Err(YtError::Invalid(format!(
                                    "YouTube confirmed nothing new {} times in a row (at byte {n} \
                                     of {}); the upload carries on from there next time",
                                    stalled + 1,
                                    plan.size
                                )));
                            }
                            stalled += 1;
                            tracing::warn!("upload confirmed nothing new; retry {stalled}");
                            std::thread::sleep(self.retry_delay * 2u32.pow(stalled - 1));
                        }
                        sent = n;
                        state.sent = n;
                        save_state(dir, &state)?;
                        progress(sent, plan.size);
                    }
                    Err(YtError::SessionExpired) => {
                        return Err(self.forget_expired(dir, &mut state, YtError::SessionExpired));
                    }
                    Err(e) if retryable(&e) && failures < self.retries => {
                        failures += 1;
                        tracing::warn!("upload chunk failed ({e}); retry {failures}");
                        std::thread::sleep(self.retry_delay * 2u32.pow(failures - 1));
                        // Where YouTube got to, before sending more: maybe
                        // all of it.
                        recovered = Some(self.query(&session, plan.size));
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        let video_id = done.unwrap_or_default();
        progress(plan.size, plan.size);
        state.video_id = Some(video_id.clone());
        state.session = None;
        state.sent = plan.size;
        state.finished_at = Some(now());
        save_state(dir, &state)?;

        let mut warnings = plan.warnings.clone();
        let mut thumbnail_set = false;
        if let Some(t) = &plan.thumbnail {
            match self.set_thumbnail(&video_id, t) {
                Ok(()) => {
                    thumbnail_set = true;
                    state.thumbnail = Some(t.clone());
                    state.thumbnail_sent = file_hash(t);
                    save_state(dir, &state)?;
                }
                Err(e) => warnings.push(format!("thumbnail not set: {e}")),
            }
        }
        let mut playlist = None;
        if let Some(list) = &plan.playlist {
            match self.add_to_playlist(&video_id, list) {
                Ok(()) => {
                    playlist = Some(list.clone());
                    if !state.playlists.contains(list) {
                        state.playlists.push(list.clone());
                    }
                    save_state(dir, &state)?;
                }
                Err(e) => warnings.push(format!("not added to the playlist {list}: {e}")),
            }
        }
        // What the session was started with (the same as the plan, checked
        // above), not what this call asked for.
        Ok(Uploaded {
            url: format!("https://youtu.be/{video_id}"),
            video_id,
            privacy: Privacy::parse(&state.privacy).unwrap_or(plan.privacy),
            publish_local: plan.publish_local.clone(),
            thumbnail_set,
            playlist,
            warnings,
        })
    }

    /// After `e` on the saved session: an expired one is dropped from the
    /// state (so the next upload starts a new one), then `e` goes on.
    fn forget_expired(&self, dir: &Path, state: &mut UploadState, e: YtError) -> YtError {
        if matches!(e, YtError::SessionExpired) {
            state.session = None;
            state.session_config = None;
            state.sent = 0;
            if let Err(save) = save_state(dir, state) {
                return save;
            }
        }
        e
    }

    /// Units left today, as counted.
    pub(in crate::youtube) fn ensure(&self, units: u32) -> Result<(), YtError> {
        quota::Ledger::load(&self.quota).ensure(now(), units)
    }

    /// Adds the video to the end of a playlist (`playlistItems.insert`,
    /// 50 units).
    pub fn add_to_playlist(&self, video_id: &str, playlist: &str) -> Result<(), YtError> {
        quota::Ledger::load(&self.quota).ensure(now(), PLAYLIST_COST)?;
        let url = format!("{}/playlistItems?part=snippet", self.ep().api);
        let body = serde_json::json!({
            "snippet": {
                "playlistId": playlist,
                "resourceId": {"kind": "youtube#video", "videoId": video_id},
            }
        });
        let r = self.send(|t| self.http.post(&url).bearer_auth(t).json(&body))?;
        self.charge(PLAYLIST_COST, "playlist");
        if r.status().is_success() {
            Ok(())
        } else {
            Err(self.failed(r))
        }
    }

    pub fn set_thumbnail(&self, video_id: &str, image: &Path) -> Result<(), YtError> {
        quota::Ledger::load(&self.quota).ensure(now(), THUMBNAIL_COST)?;
        let bytes = std::fs::read(image)
            .map_err(|e| YtError::Invalid(format!("{}: {e}", image.display())))?;
        let kind = if image
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("png"))
        {
            "image/png"
        } else {
            "image/jpeg"
        };
        let url = format!(
            "{}/thumbnails/set?videoId={video_id}&uploadType=media",
            self.ep().upload
        );
        let r = self.send(|t| {
            self.http
                .post(&url)
                .bearer_auth(t)
                .header("Content-Type", kind)
                .body(bytes.clone())
        })?;
        self.charge(THUMBNAIL_COST, "thumbnail");
        if r.status().is_success() {
            Ok(())
        } else {
            Err(self.failed(r))
        }
    }
}

/// SHA-256 of a file, hex.
pub fn file_hash(p: &Path) -> Option<String> {
    use sha2::Digest;
    let bytes = std::fs::read(p).ok()?;
    Some(
        sha2::Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect(),
    )
}

/// A digest of what a resumable session is created with and cannot change
/// afterwards: title, description, tags, privacy and publish time.
pub fn session_config(plan: &Plan) -> String {
    use sha2::Digest;
    let v = json!([
        plan.title,
        plan.description,
        plan.tags,
        plan.privacy.as_str(),
        plan.publish_at
    ]);
    sha2::Sha256::digest(v.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What differs between the saved session and `plan` (`privacy`, `publish
/// time`, `title`, `description or tags`), `None` when it can resume. A
/// session saved before the digest was kept is compared by the fields the
/// state has.
fn session_changed(state: &UploadState, plan: &Plan, config: &str) -> Option<String> {
    let mut what = Vec::new();
    if state.privacy != plan.privacy.as_str() {
        what.push("privacy");
    }
    if state.publish_at != plan.publish_at {
        what.push("publish time");
    }
    if state.title != plan.title {
        what.push("title");
    }
    if what.is_empty() && state.session_config.as_deref().is_some_and(|c| c != config) {
        what.push("description or tags");
    }
    (!what.is_empty()).then(|| what.join(" and "))
}

/// A dropped connection or a server hiccup: worth another try.
fn retryable(e: &YtError) -> bool {
    match e {
        YtError::Http(_) => true,
        YtError::Status { status, .. } => *status >= 500,
        _ => false,
    }
}
