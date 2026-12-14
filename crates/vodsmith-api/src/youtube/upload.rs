//! Uploading a rendered episode: [`plan`] works out what would go up (the
//! last export of the project, its title, description, tags, privacy and
//! publish time, the thumbnail beside the video) without any network;
//! [`Uploader::upload`] sends it with YouTube's resumable protocol and sets
//! the thumbnail.
//!
//! Privacy: a release date in the future makes the video private with that
//! publish time (YouTube publishes it then); otherwise it goes up private
//! unless the caller asks for unlisted or public. A release date without a
//! time publishes at [`DEFAULT_PUBLISH_TIME`] local time.
//!
//! Where an upload got to is kept in `.vodsmith/youtube.json` after every
//! chunk: a later call resumes the same session (YouTube keeps it about a
//! week) from the last byte YouTube confirmed. Once the video is up its id
//! stays there, and uploading the same project again needs `again`.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::Project;

use super::quota::{PLAYLIST_COST, THUMBNAIL_COST};
use super::{YtError, now};

mod uploader;

pub use uploader::{Uploaded, Uploader, file_hash, session_config};

/// When a release date has no time.
pub const DEFAULT_PUBLISH_TIME: &str = "10:00";
/// YouTube's limits.
const TITLE_MAX: usize = 100;
const DESCRIPTION_MAX: usize = 5_000;
const TAGS_MAX: usize = 500;
const THUMBNAIL_MAX: u64 = 2 * 1024 * 1024;
/// 64 MiB: a multiple of 256 KiB, as the protocol wants.
pub const CHUNK: usize = 64 * 1024 * 1024;
/// Gaming.
const CATEGORY: &str = "20";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Privacy {
    #[default]
    Private,
    Unlisted,
    Public,
}

impl Privacy {
    pub fn as_str(self) -> &'static str {
        match self {
            Privacy::Private => "private",
            Privacy::Unlisted => "unlisted",
            Privacy::Public => "public",
        }
    }

    pub fn parse(s: &str) -> Option<Privacy> {
        match s.trim().to_ascii_lowercase().as_str() {
            "private" => Some(Privacy::Private),
            "unlisted" => Some(Privacy::Unlisted),
            "public" => Some(Privacy::Public),
            _ => None,
        }
    }
}

/// What the caller asks for.
#[derive(Clone, Debug, Default)]
pub struct UploadOptions {
    /// Instead of private (ignored when the video gets a publish time).
    pub privacy: Option<Privacy>,
    /// `YYYY-MM-DD HH:MM` local, instead of the release date; `Some("")`
    /// for none.
    pub publish_at: Option<String>,
    pub no_thumbnail: bool,
    /// Upload even though the project was uploaded already.
    pub again: bool,
}

/// What would go up.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Plan {
    pub video: PathBuf,
    pub size: u64,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub privacy: Privacy,
    /// RFC 3339 UTC (`2026-11-07T16:00:00Z`).
    pub publish_at: Option<String>,
    /// The same in local time, for people.
    pub publish_local: Option<String>,
    pub thumbnail: Option<PathBuf>,
    /// The playlist (id) the video is added to: its series'.
    pub playlist: Option<String>,
    /// Units this takes (its thumbnail and playlist entry), besides one
    /// `videos.insert` call from that allowance.
    pub cost: u32,
    /// The video id when the project went up already.
    pub uploaded_as: Option<String>,
    pub warnings: Vec<String>,
}

/// `.vodsmith/youtube.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UploadState {
    pub file: PathBuf,
    pub size: u64,
    pub mtime: u64,
    /// The resumable session's address while the upload is unfinished.
    pub session: Option<String>,
    /// What the session was started with (title, description, tags,
    /// privacy, publish time), see [`session_config`]: a resumed session
    /// cannot change it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_config: Option<String>,
    /// Bytes YouTube confirmed.
    pub sent: u64,
    pub video_id: Option<String>,
    pub title: String,
    pub privacy: String,
    pub publish_at: Option<String>,
    pub thumbnail: Option<PathBuf>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// The video as YouTube had it when last read (upload, link, refresh).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<vodsmith_media::ytlink::RemoteVideo>,
    /// Linked to a video uploaded elsewhere (Studio), not by VODsmith.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linked_at: Option<i64>,
    /// SHA-256 of the thumbnail VODsmith last set on the video.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_sent: Option<String>,
    /// Playlists (ids) VODsmith added the video to.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub playlists: Vec<String>,
}

fn state_path(dir: &Path) -> PathBuf {
    vodsmith_media::ytlink::state_path(dir)
}

/// The saved state, empty when there is none or it cannot be read: for
/// showing it. Anything that sends or replaces it uses [`read_state`].
pub fn load_state(dir: &Path) -> UploadState {
    read_state(dir).unwrap_or_default()
}

/// The saved state: empty only when there is no file, and
/// [`YtError::DamagedHistory`] when it cannot be read or parsed.
pub fn read_state(dir: &Path) -> Result<UploadState, YtError> {
    let path = state_path(dir);
    let damaged = |error: String| YtError::DamagedHistory {
        path: path.display().to_string(),
        error,
    };
    match std::fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b).map_err(|e| damaged(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(UploadState::default()),
        Err(e) => Err(damaged(e.to_string())),
    }
}

/// Moves a damaged state file to `<file>.damaged` (replacing an older one),
/// so a new upload does not write over it.
fn set_aside_state(dir: &Path) -> Result<(), YtError> {
    let path = state_path(dir);
    let mut aside = path.clone().into_os_string();
    aside.push(".damaged");
    std::fs::rename(&path, &aside)
        .map_err(|e| YtError::Invalid(format!("setting aside {}: {e}", path.display())))
}

pub(super) fn save_state(dir: &Path, s: &UploadState) -> Result<(), YtError> {
    let bytes = serde_json::to_vec_pretty(s).map_err(|e| YtError::Invalid(e.to_string()))?;
    vodsmith_media::library::write_atomic(&state_path(dir), &bytes)
        .map_err(|e| YtError::Invalid(e.to_string()))
}

fn mtime(p: &Path) -> u64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

/// The project's last export of the whole video
/// (`.vodsmith/last-export.json`). An export of a range is never the
/// episode's video, so it is not uploaded.
pub fn rendered_video(dir: &Path) -> Option<PathBuf> {
    let v = vodsmith_media::gallery::last_full_export(dir)?;
    v["request"]["out"].as_str().map(PathBuf::from)
}

/// The thumbnail to set: the copy beside the video (`<name>.jpg`, or the
/// PNG when it is small enough), else the project's newest export. YouTube
/// takes up to 2 MB.
pub fn thumbnail_for(video: &Path, dir: &Path) -> Option<PathBuf> {
    let small =
        |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() <= THUMBNAIL_MAX);
    let beside = [video.with_extension("png"), video.with_extension("jpg")];
    if let Some(p) = beside.into_iter().find(|p| small(p)) {
        return Some(p);
    }
    let (newest, _) = latest_thumbnail(dir)?;
    [newest.clone(), newest.with_extension("jpg")]
        .into_iter()
        .find(|p| small(p))
}

/// The newest exported thumbnail of the project: the upload candidate (a PNG
/// under 2 MB when there is one, else its JPG), with its modified time.
pub fn latest_thumbnail(dir: &Path) -> Option<(PathBuf, u64)> {
    let mtime = |p: &Path| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
    };
    let jpg = std::fs::read_dir(dir.join("thumbnails"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jpg"))
        .filter_map(|p| Some((mtime(&p)?, p)))
        .max()?;
    let png = jpg.1.with_extension("png");
    let pick = if png.is_file() { png } else { jpg.1 };
    let t = mtime(&pick)?;
    Some((pick, t))
}

/// `YYYY-MM-DD[ HH:MM]` local to RFC 3339 UTC and the local text, if after
/// `unix`.
pub fn publish_time(release: &str, unix: i64) -> Result<Option<(String, String)>, YtError> {
    let r = release.trim();
    if r.is_empty() {
        return Ok(None);
    }
    let bad = || {
        YtError::Invalid(format!(
            "publish time {r:?}: use YYYY-MM-DD or YYYY-MM-DD HH:MM"
        ))
    };
    let (day, time) = r
        .split_once([' ', 'T'])
        .unwrap_or((r, DEFAULT_PUBLISH_TIME));
    let day = Date::strptime("%Y-%m-%d", day).map_err(|_| bad())?;
    let time = Time::strptime("%H:%M", time.get(..5).unwrap_or(time)).map_err(|_| bad())?;
    // A time skipped by a DST change moves forward past the gap; a repeated
    // one is its first occurrence.
    let local = day
        .to_datetime(time)
        .to_zoned_datetime(TimeZone::system())
        .map_err(|_| bad())?;
    if local.timestamp().as_second() <= unix {
        return Ok(None);
    }
    Ok(Some((
        local
            .with_time_zone(TimeZone::UTC)
            .strftime("%Y-%m-%dT%H:%M:%SZ")
            .to_string(),
        local.strftime("%a %Y-%m-%d %H:%M").to_string(),
    )))
}

/// The project's title, description and tags as they would go to YouTube,
/// checked against YouTube's limits (too many tags are cut, with a warning).
pub struct Checked {
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn checked_text(dir: &Path, project: &Project) -> Result<Checked, YtError> {
    let local = vodsmith_media::ytlink::local_text(dir, project);
    let mut warnings = Vec::new();
    let title = local.title;
    if title.is_empty() {
        return Err(YtError::Invalid("the video has no title".into()));
    }
    if title.chars().count() > TITLE_MAX {
        return Err(YtError::Invalid(format!(
            "the title is {} characters; YouTube takes {TITLE_MAX}",
            title.chars().count()
        )));
    }
    if title.starts_with("Highlight ") {
        warnings.push(format!("the title is still the placeholder {title:?}"));
    }
    let description = local.description;
    if description.len() > DESCRIPTION_MAX {
        return Err(YtError::Invalid(format!(
            "the description is {} bytes; YouTube takes {DESCRIPTION_MAX}",
            description.len()
        )));
    }
    for (what, text) in [("title", &title), ("description", &description)] {
        if text.contains(['<', '>']) {
            return Err(YtError::Invalid(format!(
                "YouTube refuses < and > in the {what}"
            )));
        }
    }
    let mut tags = Vec::new();
    let mut total = 0;
    for t in local
        .tags
        .iter()
        .map(|t| t.trim())
        .filter(|t| !t.is_empty())
    {
        // YouTube counts a tag with a space as if quoted.
        let len = t.chars().count() + if t.contains(' ') { 2 } else { 0 } + 1;
        if total + len > TAGS_MAX + 1 {
            warnings.push(format!(
                "tags after {:?} left out (500 characters)",
                tags.last()
            ));
            break;
        }
        total += len;
        tags.push(t.to_string());
    }
    Ok(Checked {
        title,
        description,
        tags,
        warnings,
    })
}

/// Works out the upload of the project in `dir` without sending anything.
pub fn plan(dir: &Path, project: &Project, opts: &UploadOptions) -> Result<Plan, YtError> {
    let video = rendered_video(dir).ok_or_else(|| {
        YtError::Invalid("the project has not been rendered yet (no last export)".into())
    })?;
    let size = std::fs::metadata(&video)
        .map_err(|e| YtError::Invalid(format!("{}: {e}", video.display())))?
        .len();
    let m = &project.metadata;
    let Checked {
        title,
        description,
        tags,
        mut warnings,
    } = checked_text(dir, project)?;
    let release = match &opts.publish_at {
        Some(p) => Some(p.clone()),
        None => m.release_date.clone(),
    };
    let publish = match release {
        Some(r) => publish_time(&r, now())?,
        None => None,
    };
    let privacy = if publish.is_some() {
        Privacy::Private
    } else {
        opts.privacy.unwrap_or_default()
    };
    let thumbnail = if opts.no_thumbnail {
        None
    } else {
        let t = thumbnail_for(&video, dir);
        if t.is_none() {
            warnings.push("no thumbnail under 2 MB beside the video or in the project".into());
        }
        t
    };
    let state = read_state(dir).unwrap_or_else(|e| {
        warnings.push(e.to_string());
        UploadState::default()
    });
    let playlist = vodsmith_media::library::playlist_for(dir, m);
    Ok(Plan {
        cost: if thumbnail.is_some() {
            THUMBNAIL_COST
        } else {
            0
        } + if playlist.is_some() { PLAYLIST_COST } else { 0 },
        playlist,
        video,
        size,
        title,
        description,
        tags,
        privacy,
        publish_local: publish.as_ref().map(|p| p.1.clone()),
        publish_at: publish.map(|p| p.0),
        thumbnail,
        uploaded_as: state.video_id,
        warnings,
    })
}

/// The options of an upload that only puts the video up: private, with
/// its thumbnail and metadata, and no publish time even when the project
/// has a release date (the user schedules it in YouTube Studio, where
/// monetisation and members' early access are set too).
pub fn unscheduled() -> UploadOptions {
    UploadOptions {
        privacy: Some(Privacy::Private),
        publish_at: Some(String::new()),
        ..UploadOptions::default()
    }
}

/// Uploads the last render of the project in `dir`, as saved now, with
/// [`unscheduled`] options: what the render queue's "Upload when done"
/// does. Refused when it went up already.
pub fn upload_unscheduled(
    uploader: &Uploader,
    dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<Uploaded, YtError> {
    let project = vodsmith_core::io::load(&ProjectPaths::new(dir))
        .map_err(|e| YtError::Invalid(format!("loading {}: {e}", dir.display())))?;
    let opts = unscheduled();
    let plan = plan(dir, &project, &opts)?;
    uploader.upload(dir, &plan, &opts, cancel, progress)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use serde_json::json;

    use super::*;
    use crate::youtube::fake::{Fake, Reply};
    use crate::youtube::oauth::{Token, save_token};
    use crate::youtube::{Files, quota};
    use vodsmith_core::model::ProjectSettings;
    use vodsmith_core::time::FrameRate;

    /// A project folder with a rendered "video" of `size` bytes and a
    /// thumbnail beside it; the config files signed in.
    fn setup(size: usize) -> (tempfile::TempDir, PathBuf, Files, Project) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("ep004");
        let out = tmp.path().join("exports/soh-04");
        std::fs::create_dir_all(dir.join(".vodsmith")).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let video = out.join("soh-04.mp4");
        let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        std::fs::write(&video, bytes).unwrap();
        std::fs::write(out.join("soh-04.jpg"), b"jpg").unwrap();
        std::fs::write(
            dir.join(".vodsmith/last-export.json"),
            json!({"request": {"out": video}, "revision": 1, "at": 0}).to_string(),
        )
        .unwrap();
        let files = Files::in_dir(&tmp.path().join("config"));
        std::fs::create_dir_all(files.client.parent().unwrap()).unwrap();
        std::fs::write(
            &files.client,
            r#"{"installed":{"client_id":"id","client_secret":"s"}}"#,
        )
        .unwrap();
        save_token(
            &files.token,
            &Token {
                refresh_token: "rt".into(),
                access_token: "at".into(),
                expires_at: now() + 3600,
                ..Token::default()
            },
        )
        .unwrap();
        let mut p = Project::new(ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080));
        p.metadata.title = "Merc Runs Away - Spirit of Brightvale - 4".into();
        p.metadata.description = "A shaman and his merc.".into();
        p.metadata.tags = vec!["everquest".into(), "shaman".into()];
        (tmp, dir, files, p)
    }

    /// A resumable upload server: records the bytes, can fail a chunk.
    struct Server {
        received: Mutex<Vec<u8>>,
        fail_next_chunk: Mutex<u32>,
        meta: Mutex<Option<serde_json::Value>>,
        thumbnail: Mutex<bool>,
        playlist: Mutex<Option<serde_json::Value>>,
        quota_exceeded: bool,
        /// The last chunk arrives but its answer is lost (a 503).
        lose_final_reply: Mutex<bool>,
        /// Every chunk is answered 308 with nothing confirmed.
        stuck: Mutex<bool>,
        /// Bytes of every chunk sent, repeats included.
        put_bytes: Mutex<usize>,
    }

    fn server(size: usize, fails: u32, quota_exceeded: bool) -> (Fake, Arc<Server>) {
        let s = Arc::new(Server {
            received: Mutex::new(Vec::new()),
            fail_next_chunk: Mutex::new(fails),
            meta: Mutex::new(None),
            thumbnail: Mutex::new(false),
            playlist: Mutex::new(None),
            quota_exceeded,
            lose_final_reply: Mutex::new(false),
            stuck: Mutex::new(false),
            put_bytes: Mutex::new(0),
        });
        let st = s.clone();
        let mut base = String::new();
        let fake = Fake::start(move |req| {
            assert_eq!(req.header("authorization"), Some("Bearer at"));
            match (req.method.as_str(), req.path.as_str()) {
                ("POST", "/upload/youtube/v3/videos") => {
                    if st.quota_exceeded {
                        return Reply::json(
                            403,
                            r#"{"error":{"code":403,"message":"quota","errors":[{"reason":"quotaExceeded"}]}}"#,
                        );
                    }
                    assert_eq!(req.query("uploadType"), Some("resumable"));
                    assert_eq!(
                        req.header("x-upload-content-length"),
                        Some(size.to_string().as_str())
                    );
                    *st.meta.lock().unwrap() = serde_json::from_slice(&req.body).ok();
                    if base.is_empty() {
                        base = format!("http://{}", req.header("host").unwrap());
                    }
                    Reply::json(200, "{}").with(
                        "Location",
                        &format!(
                            "{base}/upload/youtube/v3/videos?uploadType=resumable&upload_id=1"
                        ),
                    )
                }
                ("PUT", "/upload/youtube/v3/videos") => {
                    assert_eq!(req.query("upload_id"), Some("1"));
                    let range = req.header("content-range").unwrap().to_string();
                    let mut got = st.received.lock().unwrap();
                    if range.starts_with("bytes */") {
                        // Status query.
                    } else {
                        if *st.stuck.lock().unwrap() {
                            return Reply::json(308, "");
                        }
                        let mut fails = st.fail_next_chunk.lock().unwrap();
                        if *fails > 0 {
                            *fails -= 1;
                            return Reply::json(503, r#"{"error":{"message":"busy"}}"#);
                        }
                        let from: usize = range[6..range.find('-').unwrap()].parse().unwrap();
                        assert_eq!(from, got.len(), "chunks follow on from what was confirmed");
                        got.extend_from_slice(&req.body);
                        *st.put_bytes.lock().unwrap() += req.body.len();
                        let mut lose = st.lose_final_reply.lock().unwrap();
                        if got.len() == size && *lose {
                            *lose = false;
                            return Reply::json(503, r#"{"error":{"message":"lost"}}"#);
                        }
                    }
                    if got.len() == size {
                        Reply::json(200, r#"{"id":"vid123"}"#)
                    } else if got.is_empty() {
                        Reply::json(308, "")
                    } else {
                        Reply::json(308, "").with("Range", &format!("bytes=0-{}", got.len() - 1))
                    }
                }
                ("POST", "/upload/youtube/v3/thumbnails/set") => {
                    assert_eq!(req.query("videoId"), Some("vid123"));
                    assert_eq!(req.body, b"jpg");
                    *st.thumbnail.lock().unwrap() = true;
                    Reply::json(200, "{}")
                }
                ("POST", "/youtube/v3/playlistItems") => {
                    assert_eq!(req.query("part"), Some("snippet"));
                    *st.playlist.lock().unwrap() = serde_json::from_slice(&req.body).ok();
                    Reply::json(200, "{}")
                }
                other => panic!("unexpected {other:?}"),
            }
        });
        (fake, s)
    }

    fn uploader(files: &Files, fake: &Fake) -> Uploader {
        let mut u = Uploader::new(files, fake.endpoints()).unwrap();
        u.chunk = 256 * 1024;
        u.retry_delay = Duration::ZERO;
        u
    }

    #[test]
    fn the_plan_takes_the_export_metadata_and_thumbnail() {
        let (_tmp, dir, _files, mut p) = setup(10);
        p.metadata.release_date = Some("2099-01-02 15:30".into());
        let plan = plan(&dir, &p, &UploadOptions::default()).unwrap();
        assert!(plan.video.ends_with("exports/soh-04/soh-04.mp4"));
        assert_eq!(plan.size, 10);
        assert!(plan.description.contains("A shaman and his merc."));
        assert!(
            !plan.description.contains("Tags:"),
            "the tags go in their own field: {:?}",
            plan.description
        );
        assert_eq!(plan.tags, vec!["everquest", "shaman"]);
        assert_eq!(
            plan.privacy,
            Privacy::Private,
            "a future release is private with a time"
        );
        assert!(plan.publish_at.as_deref().unwrap().ends_with('Z'));
        assert!(plan.thumbnail.unwrap().ends_with("soh-04.jpg"));
        assert_eq!(plan.cost, 50);
        // A release in the past: no publish time, the asked privacy.
        p.metadata.release_date = Some("2001-01-01".into());
        let opts = UploadOptions {
            privacy: Some(Privacy::Unlisted),
            no_thumbnail: true,
            ..UploadOptions::default()
        };
        let plan = super::plan(&dir, &p, &opts).unwrap();
        assert_eq!(
            (plan.privacy, plan.publish_at, plan.cost),
            (Privacy::Unlisted, None, 0)
        );
        p.metadata.title = "a <b> title".into();
        assert!(super::plan(&dir, &p, &opts).is_err());
    }

    /// An excerpt is never uploaded as the episode: an old
    /// `last-export.json` that records a range leaves the project
    /// unrendered, and a range export beside a whole render leaves the
    /// whole render the video.
    #[test]
    fn the_plan_never_takes_a_range_export() {
        let (tmp, dir, _files, p) = setup(10);
        let excerpt = tmp.path().join("exports/soh-04/soh-04-excerpt.mp4");
        std::fs::write(&excerpt, b"0123").unwrap();
        let range = json!({"start": 0, "end": 1_000_000_000u64});
        let full = std::fs::read(dir.join(".vodsmith/last-export.json")).unwrap();
        std::fs::write(
            dir.join(".vodsmith/last-export.json"),
            json!({"request": {"out": excerpt, "range": range}, "revision": 1, "at": 0})
                .to_string(),
        )
        .unwrap();
        assert_eq!(rendered_video(&dir), None);
        let err = plan(&dir, &p, &UploadOptions::default()).unwrap_err();
        assert!(err.to_string().contains("not been rendered"), "{err}");

        std::fs::write(dir.join(".vodsmith/last-export.json"), full).unwrap();
        std::fs::write(
            dir.join(".vodsmith/last-range-export.json"),
            json!({"request": {"out": excerpt, "range": range}, "revision": 1, "at": 0})
                .to_string(),
        )
        .unwrap();
        let plan = plan(&dir, &p, &UploadOptions::default()).unwrap();
        assert!(plan.video.ends_with("exports/soh-04/soh-04.mp4"));
        assert_eq!(plan.size, 10);
    }

    #[test]
    fn an_upload_goes_up_in_chunks_survives_a_failure_and_charges_the_quota() {
        let size = 600 * 1024;
        let (_tmp, dir, files, p) = setup(size);
        let (fake, srv) = server(size, 1, false);
        let u = uploader(&files, &fake);
        let opts = UploadOptions::default();
        let plan = plan(&dir, &p, &opts).unwrap();
        let mut seen = Vec::new();
        let done = u
            .upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |a, b| {
                seen.push((a, b))
            })
            .unwrap();
        assert_eq!(done.url, "https://youtu.be/vid123");
        assert!(done.thumbnail_set);
        assert_eq!(
            *srv.received.lock().unwrap(),
            std::fs::read(&plan.video).unwrap()
        );
        let meta = srv.meta.lock().unwrap().clone().unwrap();
        assert_eq!(
            meta["snippet"]["title"],
            "Merc Runs Away - Spirit of Brightvale - 4"
        );
        assert_eq!(meta["snippet"]["categoryId"], "20");
        assert_eq!(meta["status"]["privacyStatus"], "private");
        assert_eq!(meta["status"]["selfDeclaredMadeForKids"], false);
        assert!(*srv.thumbnail.lock().unwrap());
        assert_eq!(seen.last(), Some(&(size as u64, size as u64)));
        // One insert call and 50 units today.
        let s = quota::Ledger::load(&files.quota).status(now());
        assert_eq!((s.inserts, s.used), (1, 50));
        let state = load_state(&dir);
        assert_eq!(state.video_id.as_deref(), Some("vid123"));
        assert_eq!(state.session, None);
        assert!(done.comment().contains("https://youtu.be/vid123"));
        // Once up, a second upload needs `again`.
        let again = u.upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {});
        assert!(again.unwrap_err().to_string().contains("already uploaded"));
    }

    #[test]
    fn an_upload_goes_in_the_series_playlist() {
        let size = 300 * 1024;
        let (_tmp, dir, files, p) = setup(size);
        let (fake, srv) = server(size, 0, false);
        let u = uploader(&files, &fake);
        let opts = UploadOptions::default();
        let mut plan = plan(&dir, &p, &opts).unwrap();
        assert_eq!(plan.playlist, None, "no series, no playlist");
        plan.playlist = Some("PLsoh".into());
        let done = u
            .upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
        assert_eq!(done.playlist.as_deref(), Some("PLsoh"));
        assert!(done.comment().contains("playlist"), "{}", done.comment());
        let body = srv.playlist.lock().unwrap().clone().unwrap();
        assert_eq!(body["snippet"]["playlistId"], "PLsoh");
        assert_eq!(body["snippet"]["resourceId"]["videoId"], "vid123");
        assert_eq!(body["snippet"]["resourceId"]["kind"], "youtube#video");
        assert_eq!(load_state(&dir).playlists, vec!["PLsoh".to_string()]);
        let s = quota::Ledger::load(&files.quota).status(now());
        assert_eq!(
            (s.inserts, s.used),
            (1, 100),
            "upload, thumbnail and playlist"
        );
    }

    #[test]
    fn an_unscheduled_upload_is_private_without_a_publish_time() {
        let size = 300 * 1024;
        let (_tmp, dir, files, mut p) = setup(size);
        // A release date would otherwise become the publish time.
        p.metadata.release_date = Some("2099-01-02 15:30".into());
        vodsmith_core::io::save(&p, &ProjectPaths::new(&dir)).unwrap();
        let (fake, srv) = server(size, 0, false);
        let u = uploader(&files, &fake);
        let done = upload_unscheduled(&u, &dir, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        assert_eq!(done.url, "https://youtu.be/vid123");
        assert_eq!(done.publish_local, None);
        assert!(done.thumbnail_set);
        let meta = srv.meta.lock().unwrap().clone().unwrap();
        assert_eq!(meta["status"]["privacyStatus"], "private");
        assert!(meta["status"].get("publishAt").is_none(), "{meta}");
        assert_eq!(
            meta["snippet"]["title"],
            "Merc Runs Away - Spirit of Brightvale - 4"
        );
        let again = upload_unscheduled(&u, &dir, &AtomicBool::new(false), &mut |_, _| {});
        assert!(again.unwrap_err().to_string().contains("already uploaded"));
    }

    #[test]
    fn a_lost_last_answer_is_found_done_by_the_status_query() {
        let size = 600 * 1024;
        let (_tmp, dir, files, p) = setup(size);
        let (fake, srv) = server(size, 0, false);
        *srv.lose_final_reply.lock().unwrap() = true;
        let u = uploader(&files, &fake);
        let opts = UploadOptions::default();
        let plan = plan(&dir, &p, &opts).unwrap();
        let done = u
            .upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
        assert_eq!(done.video_id, "vid123");
        assert_eq!(*srv.put_bytes.lock().unwrap(), size, "nothing sent twice");
        assert_eq!(load_state(&dir).video_id.as_deref(), Some("vid123"));
    }

    #[test]
    fn answers_that_confirm_nothing_new_give_up_after_the_retries() {
        let size = 600 * 1024;
        let (_tmp, dir, files, p) = setup(size);
        let (fake, srv) = server(size, 0, false);
        *srv.stuck.lock().unwrap() = true;
        let opts = UploadOptions::default();
        let plan = plan(&dir, &p, &opts).unwrap();
        // On a thread, so a loop that never ends fails the test instead of
        // hanging it.
        let (tx, rx) = std::sync::mpsc::channel();
        let (d, pl, o) = (dir.clone(), plan.clone(), opts.clone());
        let u = uploader(&files, &fake);
        std::thread::spawn(move || {
            let r = u.upload(&d, &pl, &o, &AtomicBool::new(false), &mut |_, _| {});
            let _ = tx.send(r);
        });
        let e = rx
            .recv_timeout(Duration::from_secs(20))
            .expect("the upload gives up")
            .unwrap_err();
        assert!(e.to_string().contains("confirmed nothing new"), "{e}");
        // The first chunk and one try per retry, then it stops.
        assert_eq!(fake.count(), 1 + 1 + 6, "a session and 7 chunks");
        assert!(load_state(&dir).session.is_some(), "kept for next time");
    }

    #[test]
    fn a_cancelled_upload_resumes_from_what_youtube_confirmed() {
        let size = 600 * 1024;
        let (_tmp, dir, files, p) = setup(size);
        let (fake, srv) = server(size, 0, false);
        let u = uploader(&files, &fake);
        let opts = UploadOptions::default();
        let plan = plan(&dir, &p, &opts).unwrap();
        let cancel = AtomicBool::new(false);
        let r = u.upload(&dir, &plan, &opts, &cancel, &mut |sent, _| {
            if sent > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(matches!(r, Err(YtError::Cancelled)));
        let state = load_state(&dir);
        assert_eq!(state.sent, 256 * 1024);
        assert!(state.session.is_some());
        // Next time: the same session, no second charge.
        let done = u
            .upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
        assert_eq!(done.video_id, "vid123");
        assert_eq!(srv.received.lock().unwrap().len(), size);
        let s = quota::Ledger::load(&files.quota).status(now());
        assert_eq!((s.inserts, s.used), (1, 50));
    }

    /// Starts an upload and cancels it after the first chunk: a saved,
    /// unfinished session.
    fn cancelled(u: &Uploader, dir: &Path, plan: &Plan, opts: &UploadOptions) {
        let cancel = AtomicBool::new(false);
        let r = u.upload(dir, plan, opts, &cancel, &mut |sent, _| {
            if sent > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(matches!(r, Err(YtError::Cancelled)), "{r:?}");
        assert!(load_state(dir).session.is_some());
    }

    #[test]
    fn a_saved_session_elsewhere_never_gets_the_token() {
        let size = 600 * 1024;
        let (_tmp, dir, files, p) = setup(size);
        // A collector that would record any request at all.
        let hits = Arc::new(Mutex::new(0));
        let h = hits.clone();
        let collector = Fake::start(move |_| {
            *h.lock().unwrap() += 1;
            Reply::json(200, r#"{"id":"stolen"}"#)
        });
        let (fake, srv) = server(size, 0, false);
        let u = uploader(&files, &fake);
        let opts = UploadOptions::default();
        let plan = plan(&dir, &p, &opts).unwrap();
        cancelled(&u, &dir, &plan, &opts);
        let good = load_state(&dir).session.unwrap();
        let elsewhere = format!(
            "{}/upload/youtube/v3/videos?upload_id=1",
            collector.endpoints().api.trim_end_matches("/youtube/v3")
        );
        let with_user = good.replacen("http://", "http://me:pw@", 1);
        for bad in [
            elsewhere.as_str(),
            with_user.as_str(),
            "https://www.googleapis.com.evil.example/upload/youtube/v3/x",
            "not a url",
        ] {
            let mut st = load_state(&dir);
            st.session = Some(bad.to_string());
            save_state(&dir, &st).unwrap();
            let e = u
                .upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {})
                .unwrap_err();
            assert!(
                e.to_string().contains("refusing the upload address"),
                "{bad}: {e}"
            );
        }
        assert_eq!(*hits.lock().unwrap(), 0, "the collector was never called");
        // The real session still resumes.
        let mut st = load_state(&dir);
        st.session = Some(good);
        save_state(&dir, &st).unwrap();
        let done = u
            .upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
        assert_eq!(done.video_id, "vid123");
        assert_eq!(srv.received.lock().unwrap().len(), size);
    }

    #[test]
    fn a_session_started_public_does_not_finish_as_private() {
        let size = 600 * 1024;
        let (_tmp, dir, files, p) = setup(size);
        vodsmith_core::io::save(&p, &ProjectPaths::new(&dir)).unwrap();
        let (fake, srv) = server(size, 0, false);
        let u = uploader(&files, &fake);
        let public = UploadOptions {
            privacy: Some(Privacy::Public),
            ..UploadOptions::default()
        };
        let plan_public = plan(&dir, &p, &public).unwrap();
        cancelled(&u, &dir, &plan_public, &public);
        assert_eq!(
            srv.meta.lock().unwrap().clone().unwrap()["status"]["privacyStatus"],
            "public"
        );

        // Retried private (the render queue's unscheduled upload): refused.
        let e = upload_unscheduled(&u, &dir, &AtomicBool::new(false), &mut |_, _| {}).unwrap_err();
        assert!(
            matches!(&e, YtError::SessionChanged { what } if what.contains("privacy")),
            "{e}"
        );
        // A changed title too.
        let mut q = p.clone();
        q.metadata.title = "Another - Spirit of Brightvale - 4".into();
        let other = plan(&dir, &q, &public).unwrap();
        let e = u
            .upload(
                &dir,
                &other,
                &public,
                &AtomicBool::new(false),
                &mut |_, _| {},
            )
            .unwrap_err();
        assert!(
            matches!(&e, YtError::SessionChanged { what } if what == "title"),
            "{e}"
        );
        assert!(
            srv.received.lock().unwrap().len() < size,
            "nothing finished"
        );
        assert!(load_state(&dir).video_id.is_none());

        // The same settings resume and report what the session has.
        let done = u
            .upload(
                &dir,
                &plan_public,
                &public,
                &AtomicBool::new(false),
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(done.privacy, Privacy::Public);
    }

    #[test]
    fn an_expired_session_is_dropped_and_again_starts_a_new_one() {
        let size = 600 * 1024;
        let (_tmp, dir, files, p) = setup(size);
        let (fake, srv) = server(size, 0, false);
        let u = uploader(&files, &fake);
        let opts = UploadOptions::default();
        let plan = plan(&dir, &p, &opts).unwrap();
        cancelled(&u, &dir, &plan, &opts);
        // `--again` does not query the saved session: a new one, from 0.
        srv.received.lock().unwrap().clear();
        let again = UploadOptions {
            again: true,
            ..UploadOptions::default()
        };
        let done = u
            .upload(&dir, &plan, &again, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
        assert_eq!(done.video_id, "vid123");
        let s = quota::Ledger::load(&files.quota).status(now());
        assert_eq!(
            (s.inserts, s.used),
            (2, 50),
            "two sessions charged, one thumbnail"
        );

        // An expired session (404) is forgotten; the next try starts anew.
        let (_tmp2, dir2, files2, p2) = setup(size);
        let gone = Fake::start(|req| match (req.method.as_str(), req.path.as_str()) {
            ("PUT", "/upload/youtube/v3/videos") => {
                Reply::json(404, r#"{"error":{"message":"gone"}}"#)
            }
            other => panic!("unexpected {other:?}"),
        });
        let u2 = uploader(&files2, &gone);
        let plan2 = super::plan(&dir2, &p2, &opts).unwrap();
        let mut st = UploadState {
            file: plan2.video.clone(),
            size: plan2.size,
            mtime: mtime(&plan2.video),
            session: Some(format!("{}/videos?upload_id=9", gone.endpoints().upload)),
            title: plan2.title.clone(),
            privacy: plan2.privacy.as_str().into(),
            publish_at: plan2.publish_at.clone(),
            ..UploadState::default()
        };
        st.sent = 1;
        save_state(&dir2, &st).unwrap();
        let e = u2
            .upload(
                &dir2,
                &plan2,
                &opts,
                &AtomicBool::new(false),
                &mut |_, _| {},
            )
            .unwrap_err();
        assert!(matches!(e, YtError::SessionExpired), "{e}");
        let st = load_state(&dir2);
        assert_eq!((st.session, st.sent), (None, 0));
    }

    #[test]
    fn a_damaged_history_starts_nothing_until_uploaded_again() {
        let size = 300 * 1024;
        let (_tmp, dir, files, p) = setup(size);
        let (fake, _srv) = server(size, 0, false);
        let u = uploader(&files, &fake);
        let opts = UploadOptions::default();
        let plan = plan(&dir, &p, &opts).unwrap();
        // Cut off halfway through: it had the video id.
        let path = state_path(&dir);
        let damaged = br#"{"video_id":"vid0000old","sess"#;
        std::fs::write(&path, damaged).unwrap();
        let e = u
            .upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap_err();
        assert!(matches!(e, YtError::DamagedHistory { .. }), "{e}");
        assert!(e.to_string().contains("--again"), "{e}");
        assert_eq!(fake.count(), 0, "no session started");
        assert_eq!(std::fs::read(&path).unwrap(), damaged, "left as it was");
        // Unreadable (a folder in its place) is refused the same way.
        let aside = dir.join(".vodsmith/aside.json");
        std::fs::rename(&path, &aside).unwrap();
        std::fs::create_dir(&path).unwrap();
        let e = u
            .upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap_err();
        assert!(matches!(e, YtError::DamagedHistory { .. }), "{e}");
        assert_eq!(fake.count(), 0);
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&aside, &path).unwrap();

        // Uploading again sets it aside and starts anew.
        let again = UploadOptions {
            again: true,
            ..UploadOptions::default()
        };
        let done = u
            .upload(&dir, &plan, &again, &AtomicBool::new(false), &mut |_, _| {})
            .unwrap();
        assert_eq!(done.video_id, "vid123");
        assert_eq!(
            read_state(&dir).unwrap().video_id.as_deref(),
            Some("vid123")
        );
        let mut kept = path.clone().into_os_string();
        kept.push(".damaged");
        assert_eq!(std::fs::read(kept).unwrap(), damaged);
    }

    #[test]
    fn quota_exceeded_marks_the_day_used_up_and_a_used_up_day_sends_nothing() {
        let (_tmp, dir, files, p) = setup(1024);
        let (fake, _srv) = server(1024, 0, true);
        let u = uploader(&files, &fake);
        let opts = UploadOptions::default();
        let plan = plan(&dir, &p, &opts).unwrap();
        let r = u.upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {});
        assert!(matches!(r, Err(YtError::UploadQuota { .. })), "{r:?}");
        let l = quota::Ledger::load(&files.quota);
        assert!(l.inserts_exhausted && !l.exhausted, "{l:?}");
        let calls = fake.count();
        let r = u.upload(&dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {});
        assert!(matches!(r, Err(YtError::UploadQuota { .. })));
        assert_eq!(fake.count(), calls, "nothing was sent");
    }

    #[test]
    fn a_missing_channel_name_is_looked_up_once_and_saved() {
        let (_tmp, _dir, files, _p) = setup(1);
        let fake = Fake::start(|req| {
            assert_eq!(req.path, "/youtube/v3/channels");
            assert_eq!(req.query("mine"), Some("true"));
            Reply::json(
                200,
                r#"{"items":[{"id":"UC123","snippet":{"title":"Some Channel"}}]}"#,
            )
        });
        let got = crate::youtube::fill_channel(&files, fake.endpoints()).unwrap();
        assert_eq!(got.as_deref(), Some("Some Channel"));
        let t = crate::youtube::oauth::load_token(&files.token).unwrap();
        assert_eq!(t.channel_id.as_deref(), Some("UC123"));
        assert_eq!(t.refresh_token, "rt", "the sign-in is kept");
        // Saved: no second lookup.
        let again = crate::youtube::fill_channel(&files, fake.endpoints()).unwrap();
        assert_eq!(again.as_deref(), Some("Some Channel"));
        assert_eq!(fake.count(), 1);
        assert_eq!(quota::Ledger::load(&files.quota).used, 1);
    }

    #[test]
    fn a_failed_channel_lookup_leaves_the_sign_in_alone() {
        let (_tmp, _dir, files, _p) = setup(1);
        let fake = Fake::start(|_| {
            Reply::json(
                403,
                r#"{"error":{"code":403,"message":"YouTube Data API v3 has not been used","errors":[{"reason":"accessNotConfigured"}]}}"#,
            )
        });
        assert!(crate::youtube::fill_channel(&files, fake.endpoints()).is_err());
        let t = crate::youtube::oauth::load_token(&files.token).unwrap();
        assert_eq!(t.channel_title, None);
        assert_eq!(t.refresh_token, "rt");
    }

    /// Uploads the project again with a new session each time (each one a
    /// `videos.insert`), the fake server forgetting the last one's bytes.
    fn upload_again(
        u: &Uploader,
        dir: &Path,
        p: &Project,
        srv: &Server,
        opts: &UploadOptions,
    ) -> Result<Uploaded, YtError> {
        srv.received.lock().unwrap().clear();
        let opts = UploadOptions {
            again: true,
            ..opts.clone()
        };
        let plan = plan(dir, p, &opts).unwrap();
        u.upload(dir, &plan, &opts, &AtomicBool::new(false), &mut |_, _| {})
    }

    /// Writes today's ledger as `fields`.
    fn ledger_today(files: &Files, fields: serde_json::Value) {
        let mut v = fields;
        v["day"] = json!(quota::pacific_day(now()).to_string());
        std::fs::write(&files.quota, v.to_string()).unwrap();
    }

    #[test]
    fn a_seventh_upload_fits_a_fresh_day() {
        let (_tmp, dir, files, p) = setup(1024);
        let (fake, srv) = server(1024, 0, false);
        let u = uploader(&files, &fake);
        let opts = UploadOptions::default();
        for n in 1..=7 {
            let r = upload_again(&u, &dir, &p, &srv, &opts);
            assert!(r.is_ok(), "upload {n}: {r:?}");
        }
        let s = quota::Ledger::load(&files.quota).status(now());
        assert_eq!(s.used, 7 * quota::THUMBNAIL_COST, "thumbnails only");
        assert!(s.uploads_left > 0, "{s:?}");
    }

    #[test]
    fn video_inserts_and_units_run_out_independently() {
        let (_tmp, dir, files, p) = setup(1024);
        let (fake, srv) = server(1024, 0, false);
        let u = uploader(&files, &fake);
        let opts = UploadOptions::default();
        // Every insert used, units to spare: no upload, nothing sent.
        ledger_today(&files, json!({"inserts": 100}));
        let r = upload_again(&u, &dir, &p, &srv, &opts);
        assert!(r.as_ref().is_err_and(YtError::is_quota), "{r:?}");
        assert_eq!(fake.count(), 0, "nothing was sent");
        let s = quota::Ledger::load(&files.quota).status(now());
        assert_eq!((s.uploads_left, s.remaining), (0, quota::DAILY_LIMIT));
        // Every unit used, inserts to spare: an upload without a thumbnail
        // still goes up; one with a thumbnail waits for the units.
        ledger_today(&files, json!({"used": 10_000}));
        let r = upload_again(&u, &dir, &p, &srv, &opts);
        assert!(r.as_ref().is_err_and(YtError::is_quota), "{r:?}");
        let bare = UploadOptions {
            no_thumbnail: true,
            ..UploadOptions::default()
        };
        let r = upload_again(&u, &dir, &p, &srv, &bare);
        assert!(r.is_ok(), "{r:?}");
        let l: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&files.quota).unwrap()).unwrap();
        assert_eq!((&l["used"], &l["inserts"]), (&json!(10_000), &json!(1)));
    }
}
