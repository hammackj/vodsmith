//! The channel's published videos and the projects they came from.
//!
//! - [`Uploader::uploads`] lists every video on the signed-in channel
//!   (Studio uploads too), a few quota units for the lot.
//! - [`propose`] matches them to the library's projects by title, length
//!   and series + episode number; [`link`] saves the video id in the
//!   project's `.vodsmith/youtube.json`, as an upload from VODsmith does.
//! - [`Uploader::refresh`] re-reads linked videos (views, title, ...).
//! - [`changes`] says what differs between a project and its video;
//!   [`Uploader::push`] sends the title, description and tags and the
//!   publish time (50 units together) and/or the thumbnail (50 units).

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};
use vodsmith_core::model::Project;
use vodsmith_media::ytlink::{LocalText, RemoteVideo, TextDiff, text_diff};

use super::quota::{LIST_COST, THUMBNAIL_COST};
use super::upload::{
    Uploader, checked_text, file_hash, load_state, publish_time, rendered_video, save_state,
    thumbnail_for,
};
use super::{YtError, http_err, now};

mod matching;

use matching::keep_stats;
pub use matching::{
    Candidate, MIN_SCORE, Proposal, candidates, link, propose, unlink, video_id_of,
};

/// `videos.update`.
pub const UPDATE_COST: u32 = 50;
const PAGE: usize = 50;

/// One of the channel's playlists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Playlist {
    pub id: String,
    pub title: String,
    pub videos: u64,
}

/// What [`Uploader::ensure_playlist`] did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "result", content = "playlist", rename_all = "snake_case")]
pub enum PlaylistAdd {
    /// The series has no playlist set.
    NoPlaylist,
    Already(String),
    Added(String),
}

/// A playlist id from an id or a link with `list=`.
pub fn playlist_id_of(s: &str) -> Option<String> {
    let s = s.trim();
    let id = match s.split_once("list=") {
        Some((_, rest)) => rest.split(['&', '#']).next().unwrap_or_default(),
        None => s,
    };
    (!id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then(|| id.to_string())
}

/// `PT1H2M3S` (ISO 8601, as YouTube gives a length) in seconds.
pub fn parse_duration(s: &str) -> u64 {
    let Some(rest) = s.strip_prefix('P') else {
        return 0;
    };
    let mut secs = 0;
    let mut n = 0u64;
    let mut in_time = false;
    for c in rest.chars() {
        match c {
            '0'..='9' => n = n * 10 + u64::from(c as u8 - b'0'),
            'T' => in_time = true,
            'D' => {
                secs += n * 86_400;
                n = 0;
            }
            'H' => {
                secs += n * 3_600;
                n = 0;
            }
            'M' if in_time => {
                secs += n * 60;
                n = 0;
            }
            'S' => {
                secs += n;
                n = 0;
            }
            _ => n = 0,
        }
    }
    secs
}

fn count(v: &Value) -> u64 {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| v.as_u64())
        .unwrap_or(0)
}

/// One item of `videos.list` (parts snippet, status, statistics,
/// contentDetails).
pub fn parse_video(item: &Value) -> RemoteVideo {
    let sn = &item["snippet"];
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    RemoteVideo {
        id: text(&item["id"]),
        title: text(&sn["title"]),
        description: text(&sn["description"]),
        tags: sn["tags"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|t| t.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default(),
        privacy: text(&item["status"]["privacyStatus"]),
        publish_at: item["status"]["publishAt"].as_str().map(String::from),
        published_at: text(&sn["publishedAt"]),
        duration_secs: parse_duration(item["contentDetails"]["duration"].as_str().unwrap_or("")),
        views: count(&item["statistics"]["viewCount"]),
        likes: count(&item["statistics"]["likeCount"]),
        comments: count(&item["statistics"]["commentCount"]),
        category_id: text(&sn["categoryId"]),
        fetched_at: now(),
    }
}

impl Uploader {
    fn get_json(&self, url: &str, what: &str) -> Result<Value, YtError> {
        let r = self.send(|t| self.http.get(url).bearer_auth(t))?;
        self.charge(LIST_COST, what);
        if !r.status().is_success() {
            return Err(self.failed(r));
        }
        r.json().map_err(http_err)
    }

    /// The videos with these ids (1 unit per 50), in no particular order.
    /// Ids YouTube does not know (deleted videos) are left out.
    pub fn videos(&self, ids: &[String]) -> Result<Vec<RemoteVideo>, YtError> {
        let mut out = Vec::new();
        for chunk in ids.chunks(PAGE) {
            let url = format!(
                "{}/videos?part=snippet,status,statistics,contentDetails&id={}&maxResults={PAGE}",
                self.ep().api,
                chunk.join(",")
            );
            let v = self.get_json(&url, "videos")?;
            out.extend(v["items"].as_array().into_iter().flatten().map(parse_video));
        }
        Ok(out)
    }

    /// Every video on the channel, newest first: the uploads playlist (it
    /// has private and scheduled ones too, for the channel's owner), then the videos
    /// themselves. About 2 units per 50 videos.
    pub fn uploads(&self) -> Result<Vec<RemoteVideo>, YtError> {
        let url = format!("{}/channels?part=contentDetails&mine=true", self.ep().api);
        let v = self.get_json(&url, "channel")?;
        let playlist = v["items"][0]["contentDetails"]["relatedPlaylists"]["uploads"]
            .as_str()
            .ok_or_else(|| YtError::Invalid("this Google account has no YouTube channel".into()))?
            .to_string();
        let mut ids = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut url = format!(
                "{}/playlistItems?part=contentDetails&playlistId={playlist}&maxResults={PAGE}",
                self.ep().api
            );
            if let Some(p) = &page {
                url.push_str(&format!("&pageToken={p}"));
            }
            let v = self.get_json(&url, "uploads")?;
            ids.extend(
                v["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i["contentDetails"]["videoId"].as_str().map(String::from)),
            );
            page = v["nextPageToken"].as_str().map(String::from);
            if page.is_none() {
                break;
            }
        }
        let mut videos = self.videos(&ids)?;
        videos.sort_by(|a, b| b.published_at.cmp(&a.published_at));
        Ok(videos)
    }

    /// The channel's own playlists, in YouTube's order (1 unit per 50).
    pub fn playlists(&self) -> Result<Vec<Playlist>, YtError> {
        let mut out = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let mut url = format!(
                "{}/playlists?part=snippet,contentDetails&mine=true&maxResults={PAGE}",
                self.ep().api
            );
            if let Some(p) = &page {
                url.push_str(&format!("&pageToken={p}"));
            }
            let v = self.get_json(&url, "playlists")?;
            out.extend(v["items"].as_array().into_iter().flatten().filter_map(|i| {
                Some(Playlist {
                    id: i["id"].as_str()?.to_string(),
                    title: i["snippet"]["title"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    videos: i["contentDetails"]["itemCount"].as_u64().unwrap_or(0),
                })
            }));
            page = v["nextPageToken"].as_str().map(String::from);
            if page.is_none() {
                break;
            }
        }
        Ok(out)
    }

    /// Whether the video is in the playlist already (1 unit).
    pub fn in_playlist(&self, video_id: &str, playlist: &str) -> Result<bool, YtError> {
        let url = format!(
            "{}/playlistItems?part=id&playlistId={playlist}&videoId={video_id}&maxResults=1",
            self.ep().api
        );
        let v = self.get_json(&url, "playlist items")?;
        Ok(v["items"].as_array().is_some_and(|a| !a.is_empty()))
    }

    /// Puts the project's linked video in its series' playlist, unless it
    /// is there already (asked of YouTube, so a video added in Studio is
    /// not added twice). Saves the playlist in the project's state.
    pub fn ensure_playlist(&self, dir: &Path, project: &Project) -> Result<PlaylistAdd, YtError> {
        let mut state = load_state(dir);
        let Some(video) = state.video_id.clone() else {
            return Err(YtError::Invalid(
                "the project has no video on YouTube".into(),
            ));
        };
        let Some(list) = vodsmith_media::library::playlist_for(dir, &project.metadata) else {
            return Ok(PlaylistAdd::NoPlaylist);
        };
        let already = self.in_playlist(&video, &list)?;
        if !already {
            self.add_to_playlist(&video, &list)?;
        }
        if !state.playlists.contains(&list) {
            state.playlists.push(list.clone());
            save_state(dir, &state)?;
        }
        Ok(if already {
            PlaylistAdd::Already(list)
        } else {
            PlaylistAdd::Added(list)
        })
    }

    /// Re-reads the linked videos of `dirs` and saves each snapshot.
    /// Returns how many were read; ids YouTube no longer has are reported.
    pub fn refresh(&self, dirs: &[PathBuf]) -> Result<Refreshed, YtError> {
        let linked: Vec<(PathBuf, String)> = dirs
            .iter()
            .filter_map(|d| load_state(d).video_id.map(|id| (d.clone(), id)))
            .collect();
        let ids: Vec<String> = linked.iter().map(|(_, id)| id.clone()).collect();
        let videos = self.videos(&ids)?;
        let mut out = Refreshed::default();
        for (dir, id) in linked {
            match videos.iter().find(|v| v.id == id) {
                Some(v) => {
                    let mut s = load_state(&dir);
                    s.remote = Some(v.clone());
                    save_state(&dir, &s)?;
                    keep_stats(&dir, v);
                    out.read += 1;
                }
                None => out.missing.push((dir, id)),
            }
        }
        Ok(out)
    }

    /// Sends the project's title, description and tags (`text`), its
    /// publish time from the release date (`schedule`, see
    /// [`wanted_schedule`]) and/or its thumbnail to its linked video, after
    /// reading the video afresh. A part that already matches is not sent.
    /// The snapshot is saved.
    pub fn push(
        &self,
        dir: &Path,
        project: &Project,
        text: bool,
        schedule: bool,
        thumbnail: bool,
    ) -> Result<Pushed, YtError> {
        let mut state = load_state(dir);
        let id = state.video_id.clone().ok_or_else(|| {
            YtError::Invalid("the project is not linked to a YouTube video".into())
        })?;
        let fresh = self.videos(std::slice::from_ref(&id))?;
        let remote = fresh.into_iter().next().ok_or_else(|| {
            YtError::Invalid(format!(
                "https://youtu.be/{id} is not on the channel any more (deleted?)"
            ))
        })?;
        let checked = checked_text(dir, project)?;
        let local = LocalText {
            title: checked.title.clone(),
            description: checked.description.clone(),
            tags: checked.tags.clone(),
        };
        let diff = text_diff(&local, &remote);
        let send_text = text && diff.any();
        let publish = if schedule {
            wanted_schedule(project, &remote)?
        } else {
            None
        };
        let thumb = thumbnail
            .then(|| project_thumbnail(dir))
            .flatten()
            .filter(|t| state.thumbnail_sent.is_none() || file_hash(t) != state.thumbnail_sent);
        let cost = if send_text || publish.is_some() {
            UPDATE_COST + LIST_COST
        } else {
            0
        } + if thumb.is_some() { THUMBNAIL_COST } else { 0 };
        self.ensure(cost)?;
        let mut remote = remote;
        if send_text || publish.is_some() {
            self.update_video(
                &id,
                send_text.then_some(&local),
                publish.as_ref().map(|p| p.publish_at.as_str()),
            )?;
            if let Some(v) = self.videos(std::slice::from_ref(&id))?.into_iter().next() {
                remote = v;
            }
        }
        let mut thumbnail_set = false;
        if let Some(t) = &thumb {
            self.set_thumbnail(&id, t)?;
            state.thumbnail = Some(t.clone());
            state.thumbnail_sent = file_hash(t);
            thumbnail_set = true;
        }
        state.title = remote.title.clone();
        keep_stats(dir, &remote);
        state.remote = Some(remote);
        save_state(dir, &state)?;
        let mut sent = if send_text { diff.names() } else { Vec::new() };
        if publish.is_some() {
            sent.push("schedule");
        }
        Ok(Pushed {
            url: format!("https://youtu.be/{id}"),
            sent,
            scheduled: publish.map(|p| p.local),
            thumbnail_set,
            warnings: checked.warnings,
        })
    }

    /// One `videos.update`: the text fields (`text`), keeping the video's
    /// category and languages (the update replaces the snippet), and/or a
    /// publish time (`publish_at`, RFC 3339; the video stays private until
    /// then), keeping the rest of its status (embedding, licence, made for
    /// kids: the update replaces the status too).
    fn update_video(
        &self,
        id: &str,
        text: Option<&LocalText>,
        publish_at: Option<&str>,
    ) -> Result<(), YtError> {
        let mut parts = Vec::new();
        if text.is_some() {
            parts.push("snippet");
        }
        if publish_at.is_some() {
            parts.push("status");
        }
        let parts = parts.join(",");
        let url = format!("{}/videos?part={parts}&id={id}", self.ep().api);
        let v = self.get_json(&url, "video")?;
        let item = &v["items"][0];
        let mut body = json!({ "id": id });
        if let Some(local) = text {
            let current = &item["snippet"];
            let mut snippet = json!({
                "title": local.title,
                "description": local.description,
                "tags": local.tags,
                "categoryId": current["categoryId"].as_str().unwrap_or("20"),
            });
            for key in ["defaultLanguage", "defaultAudioLanguage"] {
                if let Some(l) = current[key].as_str() {
                    snippet[key] = json!(l);
                }
            }
            body["snippet"] = snippet;
        }
        if let Some(at) = publish_at {
            let current = &item["status"];
            let mut status = json!({ "privacyStatus": "private", "publishAt": at });
            for key in [
                "embeddable",
                "license",
                "publicStatsViewable",
                "selfDeclaredMadeForKids",
                "containsSyntheticMedia",
            ] {
                if !current[key].is_null() {
                    status[key] = current[key].clone();
                }
            }
            body["status"] = status;
        }
        let url = format!("{}/videos?part={parts}", self.ep().api);
        let r = self.send(|t| self.http.put(&url).bearer_auth(t).json(&body))?;
        self.charge(UPDATE_COST, "update");
        if r.status().is_success() {
            Ok(())
        } else {
            Err(self.failed(r))
        }
    }
}

/// What [`Uploader::refresh`] read.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Refreshed {
    pub read: usize,
    /// Linked videos YouTube does not have (deleted): project and id.
    pub missing: Vec<(PathBuf, String)>,
}

/// What [`Uploader::push`] sent.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Pushed {
    pub url: String,
    /// `title`, `description`, `tags`: the text fields that changed.
    pub sent: Vec<&'static str>,
    /// The publish time set, in local time.
    pub scheduled: Option<String>,
    pub thumbnail_set: bool,
    pub warnings: Vec<String>,
}

impl Pushed {
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = self
            .sent
            .iter()
            .map(|s| match (*s, &self.scheduled) {
                ("schedule", Some(at)) => format!("publish time ({at})"),
                _ => s.to_string(),
            })
            .collect();
        if self.thumbnail_set {
            parts.push("thumbnail".into());
        }
        if parts.is_empty() {
            format!("{}: already up to date", self.url)
        } else {
            format!("{}: updated {}", self.url, parts.join(", "))
        }
    }
}

/// The thumbnail a project would send: beside its render when the render
/// is still there, else its newest exported thumbnail.
pub fn project_thumbnail(dir: &Path) -> Option<PathBuf> {
    let video = rendered_video(dir).unwrap_or_else(|| dir.join("missing.mp4"));
    thumbnail_for(&video, dir)
}

/// A publish time to set: RFC 3339 UTC and the same in local time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Schedule {
    pub publish_at: String,
    pub local: String,
}

/// The publish time the project's release date asks of its video, when the
/// video does not have it: only for a release still to come, and only for
/// a private video (a public or unlisted one is out already; VODsmith does
/// not take it back).
pub fn wanted_schedule(
    project: &Project,
    remote: &RemoteVideo,
) -> Result<Option<Schedule>, YtError> {
    let Some(release) = project.metadata.release_date.as_deref() else {
        return Ok(None);
    };
    let Some((at, local)) = publish_time(release, now())? else {
        return Ok(None);
    };
    if remote.privacy != "private" {
        return Ok(None);
    }
    let instant = |s: &str| s.parse::<jiff::Timestamp>().ok();
    if remote.publish_at.as_deref().and_then(instant) == instant(&at) {
        return Ok(None);
    }
    Ok(Some(Schedule {
        publish_at: at,
        local,
    }))
}

/// What differs between a project and its video, from the last snapshot
/// (no network).
#[derive(Clone, Debug, Serialize)]
pub struct Changes {
    pub video_id: String,
    pub url: String,
    pub local: LocalText,
    /// `None` until the video was read (link or refresh first).
    pub remote: Option<RemoteVideo>,
    pub text: TextDiff,
    /// The publish time the release date asks for, when the video has
    /// another (or none).
    pub schedule: Option<Schedule>,
    /// The thumbnail VODsmith would send.
    pub thumbnail: Option<PathBuf>,
    /// Whether it differs from the one VODsmith last set; `None` when
    /// VODsmith never set one (uploaded in Studio): unknown.
    pub thumbnail_changed: Option<bool>,
    pub warnings: Vec<String>,
}

impl Changes {
    /// Units sending the text (and the thumbnail) takes.
    pub fn cost(&self, thumbnail: bool) -> u32 {
        let text = if self.text.any() || self.schedule.is_some() {
            UPDATE_COST + 3 * LIST_COST
        } else {
            LIST_COST
        };
        text + if thumbnail && self.thumbnail.is_some() {
            THUMBNAIL_COST
        } else {
            0
        }
    }
}

pub fn changes(dir: &Path, project: &Project) -> Result<Changes, YtError> {
    let state = load_state(dir);
    let video_id = state
        .video_id
        .clone()
        .ok_or_else(|| YtError::Invalid("the project is not linked to a YouTube video".into()))?;
    let checked = checked_text(dir, project)?;
    let local = LocalText {
        title: checked.title,
        description: checked.description,
        tags: checked.tags,
    };
    let text = state
        .remote
        .as_ref()
        .map(|r| text_diff(&local, r))
        .unwrap_or_default();
    let schedule = match &state.remote {
        Some(r) => wanted_schedule(project, r)?,
        None => None,
    };
    let thumbnail = project_thumbnail(dir);
    let thumbnail_changed = state
        .thumbnail_sent
        .as_ref()
        .map(|sent| thumbnail.as_deref().and_then(file_hash).as_ref() != Some(sent));
    Ok(Changes {
        url: format!("https://youtu.be/{video_id}"),
        video_id,
        local,
        remote: state.remote,
        text,
        schedule,
        thumbnail,
        thumbnail_changed,
        warnings: checked.warnings,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_playlist_id_comes_from_an_id_or_a_link() {
        assert_eq!(playlist_id_of("PLabc_-1").as_deref(), Some("PLabc_-1"));
        assert_eq!(
            playlist_id_of("https://www.youtube.com/playlist?list=PLxyz&si=q").as_deref(),
            Some("PLxyz")
        );
        assert_eq!(
            playlist_id_of("https://youtu.be/abc?list=PLq#t").as_deref(),
            Some("PLq")
        );
        assert_eq!(playlist_id_of("not a list"), None);
        assert_eq!(playlist_id_of(""), None);
    }

    use super::*;

    fn video(id: &str, title: &str, secs: u64) -> RemoteVideo {
        RemoteVideo {
            id: id.into(),
            title: title.into(),
            duration_secs: secs,
            ..RemoteVideo::default()
        }
    }

    fn cand(dir: &str, title: &str, series: Option<&str>, ep: Option<u32>, secs: f64) -> Candidate {
        Candidate {
            dir: PathBuf::from(dir),
            title: title.into(),
            series_name: series.map(String::from),
            episode: ep,
            duration_secs: secs,
            video_id: None,
            file_stem: None,
        }
    }

    #[test]
    fn lengths_parse() {
        assert_eq!(parse_duration("PT1H2M3S"), 3723);
        assert_eq!(parse_duration("PT59S"), 59);
        assert_eq!(parse_duration("PT4M"), 240);
        assert_eq!(parse_duration("P1DT1S"), 86_401);
        assert_eq!(parse_duration(""), 0);
    }

    #[test]
    fn video_links_give_their_id() {
        for s in [
            "dQw4w9WgXcQ",
            "https://youtu.be/dQw4w9WgXcQ",
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10s",
            "https://youtube.com/shorts/dQw4w9WgXcQ?feature=share",
            "https://studio.youtube.com/video/dQw4w9WgXcQ/edit",
        ] {
            assert_eq!(video_id_of(s).as_deref(), Some("dQw4w9WgXcQ"), "{s}");
        }
        assert_eq!(video_id_of("not a video"), None);
    }

    #[test]
    fn projects_match_videos_by_title_length_and_episode() {
        let cands = vec![
            // Same title.
            cand(
                "ep3",
                "Ogre - Spirit of Brightvale - 3",
                Some("Spirit of Brightvale"),
                Some(3),
                1800.0,
            ),
            // Retitled on YouTube, but the episode number and length match.
            cand(
                "ep4",
                "Merc - Spirit of Brightvale - 4",
                Some("Spirit of Brightvale"),
                Some(4),
                2400.4,
            ),
            // A short still called "Highlight": only its length matches.
            cand(
                "short",
                "Highlight 0:04:25",
                Some("Spirit of Brightvale"),
                None,
                31.0,
            ),
            // Nothing on the channel.
            cand(
                "ep9",
                "Ogre - Spirit of Brightvale - 9",
                Some("Spirit of Brightvale"),
                Some(9),
                1000.0,
            ),
            // Already linked.
            Candidate {
                video_id: Some("linked00001".into()),
                ..cand("ep2", "Two", None, None, 10.0)
            },
        ];
        let videos = vec![
            video("vid00000003", "Ogre - Spirit of Brightvale - 3", 1801),
            video(
                "vid00000004",
                "Merc Runs Away - Spirit of Brightvale - 4",
                2400,
            ),
            video("vid0000short", "My Merc Ran Away #Shorts", 31),
            video("linked00001", "Two", 10),
            // Same series, wrong number and length.
            video("vid00000005", "Canni - Spirit of Brightvale - 5", 2000),
        ];
        let p = propose(&cands, &videos);
        let got: Vec<(&str, &str)> = p
            .iter()
            .map(|p| (p.dir.to_str().unwrap(), p.video.id.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("ep3", "vid00000003"),
                ("ep4", "vid00000004"),
                ("short", "vid0000short"),
            ]
        );
        assert_eq!(
            p[0].reason,
            "same title, series and episode number, same length"
        );
        assert_eq!(p[2].reason, "same length");
        assert!(p[2].unsure, "a short matched on its length alone");
        assert!(!p[0].unsure);
    }

    #[test]
    fn a_studio_upload_named_after_the_render_file_matches_it() {
        let short = |dir: &str, stem: &str| Candidate {
            file_stem: Some(stem.into()),
            ..cand(
                dir,
                "Highlight 0:19:32",
                Some("Spirit of Brightvale"),
                None,
                30.0,
            )
        };
        let cands = vec![short("a", "soh-04-short01"), short("b", "soh-08-short02")];
        // Both 30 s long: only the names tell them apart.
        let videos = vec![
            video("vid000short8", "soh 08 short02", 30),
            video("vid000short4", "soh 04 short01", 30),
        ];
        let p = propose(&cands, &videos);
        let got: Vec<(&str, &str, bool)> = p
            .iter()
            .map(|p| (p.dir.to_str().unwrap(), p.video.id.as_str(), p.unsure))
            .collect();
        assert_eq!(
            got,
            vec![("a", "vid000short4", false), ("b", "vid000short8", false)]
        );
    }

    #[test]
    fn a_video_goes_to_one_project_only() {
        let cands = vec![
            cand("a", "Raid Night", None, None, 600.0),
            cand("b", "Raid Night", None, None, 900.0),
        ];
        let videos = vec![video("vid000raid1", "Raid Night", 900)];
        let p = propose(&cands, &videos);
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].dir, PathBuf::from("b"), "the one of the same length");
    }

    #[test]
    fn linking_saves_the_video_and_refuses_another_unless_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let v = video("vid00000003", "Ogre", 10);
        link(dir, &v, false).unwrap();
        let s = load_state(dir);
        assert_eq!(s.video_id.as_deref(), Some("vid00000003"));
        assert!(s.linked_at.is_some());
        assert_eq!(s.remote.as_ref().unwrap().title, "Ogre");
        let other = video("vid00000009", "Other", 10);
        assert!(link(dir, &other, false).is_err());
        link(dir, &other, true).unwrap();
        assert_eq!(load_state(dir).video_id.as_deref(), Some("vid00000009"));
        unlink(dir).unwrap();
        assert_eq!(load_state(dir).video_id, None);
    }

    #[test]
    fn the_channel_is_listed_and_an_update_sends_only_what_changed() {
        use crate::youtube::Files;
        use crate::youtube::fake::{Fake, Reply};
        use crate::youtube::oauth::{Token, save_token};
        use std::sync::{Arc, Mutex};

        let tmp = tempfile::tempdir().unwrap();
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
        // What YouTube holds: one title per video, changed by updates.
        let titles = Arc::new(Mutex::new(vec![
            ("vid0000000a".to_string(), "Old title".to_string()),
            ("vid0000000b".to_string(), "Second".to_string()),
        ]));
        let sent: Arc<Mutex<Vec<Value>>> = Arc::default();
        let (t, sn) = (titles.clone(), sent.clone());
        let fake = Fake::start(move |req| {
            let item = |id: &str, title: &str| {
                json!({
                    "id": id,
                    "snippet": {"title": title, "description": "Links.", "tags": ["eq"],
                                "categoryId": "20", "defaultLanguage": "en",
                                "publishedAt": format!("2026-11-0{}T10:00:00Z", if id.ends_with('a') { 1 } else { 2 })},
                    "status": {"privacyStatus": "public"},
                    "contentDetails": {"duration": "PT30M"},
                    "statistics": {"viewCount": "1234", "likeCount": "56", "commentCount": "7"},
                })
            };
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/youtube/v3/channels") => Reply::json(
                    200,
                    r#"{"items":[{"contentDetails":{"relatedPlaylists":{"uploads":"UUx"}}}]}"#,
                ),
                ("GET", "/youtube/v3/playlistItems") => {
                    assert_eq!(req.query("playlistId"), Some("UUx"));
                    if req.query("pageToken") == Some("p2") {
                        Reply::json(
                            200,
                            r#"{"items":[{"contentDetails":{"videoId":"vid0000000b"}}]}"#,
                        )
                    } else {
                        Reply::json(
                            200,
                            r#"{"items":[{"contentDetails":{"videoId":"vid0000000a"}}],"nextPageToken":"p2"}"#,
                        )
                    }
                }
                ("GET", "/youtube/v3/videos") => {
                    let ids: Vec<String> = req
                        .query("id")
                        .unwrap()
                        .split(',')
                        .map(String::from)
                        .collect();
                    let t = t.lock().unwrap();
                    let items: Vec<Value> = t
                        .iter()
                        .filter(|(id, _)| ids.contains(id))
                        .map(|(id, title)| item(id, title))
                        .collect();
                    Reply::json(200, &json!({ "items": items }).to_string())
                }
                ("PUT", "/youtube/v3/videos") => {
                    let body: Value = serde_json::from_slice(&req.body).unwrap();
                    let id = body["id"].as_str().unwrap().to_string();
                    let title = body["snippet"]["title"].as_str().unwrap().to_string();
                    for (i, tt) in t.lock().unwrap().iter_mut() {
                        if *i == id {
                            *tt = title.clone();
                        }
                    }
                    sn.lock().unwrap().push(body);
                    Reply::json(200, "{}")
                }
                other => panic!("unexpected {other:?}"),
            }
        });
        let up = Uploader::new(&files, fake.endpoints()).unwrap();
        let videos = up.uploads().unwrap();
        let ids: Vec<&str> = videos.iter().map(|v| v.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["vid0000000b", "vid0000000a"],
            "newest first, both pages"
        );
        assert_eq!((videos[1].views, videos[1].duration_secs), (1234, 1800));

        // A project linked to video a, retitled locally.
        let dir = tmp.path().join("ep3");
        std::fs::create_dir_all(dir.join(".vodsmith")).unwrap();
        let mut p = Project::new(vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(60, 1),
            1920,
            1080,
        ));
        p.metadata.title = "New title".into();
        p.metadata.description = "Links.".into();
        p.metadata.tags = vec!["eq".into()];
        link(&dir, &videos[1], false).unwrap();
        let c = changes(&dir, &p).unwrap();
        assert_eq!(c.text.names(), vec!["title"]);
        let done = up.push(&dir, &p, true, false, false).unwrap();
        assert_eq!(done.sent, vec!["title"]);
        let body = sent.lock().unwrap()[0].clone();
        assert_eq!(body["snippet"]["title"], "New title");
        assert_eq!(body["snippet"]["categoryId"], "20", "the category is kept");
        assert_eq!(body["snippet"]["defaultLanguage"], "en");
        assert!(
            !changes(&dir, &p).unwrap().text.any(),
            "the snapshot is the new video"
        );
        // Nothing left to send: no second update.
        let again = up.push(&dir, &p, true, false, false).unwrap();
        assert!(again.sent.is_empty());
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_private_video_gets_the_release_date_as_its_publish_time_keeping_its_status() {
        use crate::youtube::Files;
        use crate::youtube::fake::{Fake, Reply};
        use crate::youtube::oauth::{Token, save_token};
        use std::sync::{Arc, Mutex};

        let tmp = tempfile::tempdir().unwrap();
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
        // The video's status, changed by updates.
        let status = Arc::new(Mutex::new(json!({
            "privacyStatus": "private", "embeddable": false,
            "selfDeclaredMadeForKids": false, "uploadStatus": "processed",
        })));
        let sent: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let (st, sn) = (status.clone(), sent.clone());
        let fake = Fake::start(move |req| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/youtube/v3/videos") => {
                let item = json!({
                    "id": "vid0000000a",
                    "snippet": {"title": "Ogre - Made Up Series - 2", "description": "Links.",
                                "categoryId": "20", "publishedAt": "2026-11-01T10:00:00Z"},
                    "status": st.lock().unwrap().clone(),
                    "contentDetails": {"duration": "PT30M"},
                    "statistics": {"viewCount": "0"},
                });
                Reply::json(200, &json!({ "items": [item] }).to_string())
            }
            ("PUT", "/youtube/v3/videos") => {
                let body: Value = serde_json::from_slice(&req.body).unwrap();
                *st.lock().unwrap() = body["status"].clone();
                sn.lock()
                    .unwrap()
                    .push((req.query("part").unwrap_or_default().to_string(), body));
                Reply::json(200, "{}")
            }
            other => panic!("unexpected {other:?}"),
        });
        let up = Uploader::new(&files, fake.endpoints()).unwrap();
        let dir = tmp.path().join("ep2");
        std::fs::create_dir_all(dir.join(".vodsmith")).unwrap();
        let mut p = Project::new(vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(60, 1),
            1920,
            1080,
        ));
        p.metadata.title = "Ogre - Made Up Series - 2".into();
        p.metadata.description = "Links.".into();
        p.metadata.release_date = Some("2099-01-02 10:00".into());
        let v = up.videos(&["vid0000000a".to_string()]).unwrap();
        link(&dir, &v[0], false).unwrap();

        let c = changes(&dir, &p).unwrap();
        assert!(!c.text.any());
        let want = c.schedule.clone().expect("a publish time to set");
        assert!(want.local.contains("2099-01-02 10:00"));

        // Text only: the schedule is left alone.
        let done = up.push(&dir, &p, true, false, false).unwrap();
        assert!(done.sent.is_empty() && sent.lock().unwrap().is_empty());

        let done = up.push(&dir, &p, true, true, false).unwrap();
        assert_eq!(done.sent, vec!["schedule"]);
        let (part, body) = sent.lock().unwrap()[0].clone();
        assert_eq!(part, "status", "the snippet is not sent");
        assert!(body.get("snippet").is_none());
        assert_eq!(body["status"]["publishAt"], want.publish_at.as_str());
        assert_eq!(body["status"]["privacyStatus"], "private");
        assert_eq!(body["status"]["embeddable"], false, "the rest is kept");
        assert!(
            body["status"].get("uploadStatus").is_none(),
            "read-only left out"
        );
        assert!(changes(&dir, &p).unwrap().schedule.is_none());
        let again = up.push(&dir, &p, true, true, false).unwrap();
        assert!(again.sent.is_empty());

        // A video already out is never taken back to private.
        *status.lock().unwrap() = json!({"privacyStatus": "public"});
        p.metadata.release_date = Some("2099-02-03".into());
        let done = up.push(&dir, &p, true, true, false).unwrap();
        assert!(done.sent.is_empty());
        assert_eq!(sent.lock().unwrap().len(), 1);
    }
}
