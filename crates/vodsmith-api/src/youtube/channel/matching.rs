//! Matching the channel's videos to the library's projects, and linking
//! (or unlinking) a project and its video.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::Serialize;
use vodsmith_media::series::SeriesList;
use vodsmith_media::ytlink::RemoteVideo;

use crate::youtube::upload::{load_state, rendered_video, save_state};
use crate::youtube::{YtError, now};

/// A project of the library, for matching.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub dir: PathBuf,
    pub title: String,
    pub series_name: Option<String>,
    pub episode: Option<u32>,
    /// The edited timeline's length.
    pub duration_secs: f64,
    /// Already linked to (or uploaded as) this video.
    pub video_id: Option<String>,
    /// The last render's file name without `.mp4` (`soh-08-short02`):
    /// Studio uploads keep it as the title until they are renamed.
    pub file_stem: Option<String>,
}

/// Every episode and standalone video of the library (`root`, else the
/// configured one).
pub fn candidates(root: Option<&Path>) -> Vec<Candidate> {
    let list = match root {
        Some(r) => SeriesList::load_from(r),
        None => SeriesList::load_default(),
    };
    let Ok(list) = list else { return Vec::new() };
    let mut dirs: Vec<(PathBuf, Option<String>)> = Vec::new();
    for s in &list.series {
        let mut eps = list.episode_numbers(&s.id);
        eps.sort_by_key(|(_, n)| *n);
        dirs.extend(eps.into_iter().map(|(d, _)| (d, Some(s.name.clone()))));
    }
    if let Some(root) = list.root()
        && let Ok(v) = vodsmith_media::videos::VideoList::load_from(root)
    {
        for x in &v.videos {
            let dir = v.dir_of(&x.id);
            // A short's video goes with its episode's series.
            let series = vodsmith_media::videos::short_source(&dir)
                .and_then(|s| s.series)
                .and_then(|id| list.get(&id).map(|s| s.name.clone()));
            dirs.push((dir, series));
        }
    }
    dirs.into_iter()
        .filter_map(|(dir, series_name)| {
            let p = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&dir)).ok()?;
            Some(Candidate {
                file_stem: rendered_video(&dir)
                    .and_then(|v| v.file_stem().map(|s| s.to_string_lossy().into_owned())),
                title: p.metadata.title.clone(),
                episode: p.metadata.episode,
                duration_secs: p
                    .clips
                    .iter()
                    .map(|c| c.timeline_end().0)
                    .max()
                    .unwrap_or(0) as f64
                    / 1e9,
                video_id: load_state(&dir).video_id,
                series_name,
                dir,
            })
        })
        .collect()
}

/// A suggested link of a project to a video.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Proposal {
    pub dir: PathBuf,
    pub project_title: String,
    pub video: RemoteVideo,
    pub score: u32,
    /// `same title, same length`.
    pub reason: String,
    /// Only the length matches, and the video is short (shorts are often
    /// the same length): worth a look before linking. Not ticked in the
    /// editor; `link --apply` leaves these out unless `--all`.
    pub unsure: bool,
}

fn words(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Whether `title` names `series` and episode `ep` (`Spirit of Brightvale - 8`,
/// `#08`).
fn names_episode(title: &str, series: &str, ep: u32) -> bool {
    let t = title.to_lowercase();
    if series.trim().is_empty() || !t.contains(&series.trim().to_lowercase()) {
        return false;
    }
    t.split(|c: char| !c.is_ascii_alphanumeric())
        .filter_map(|w| w.parse::<u32>().ok())
        .any(|n| n == ep)
}

/// How well `c` matches `v`, and why; 0 when not at all.
fn score(c: &Candidate, v: &RemoteVideo) -> (u32, Vec<&'static str>) {
    let mut s: i64 = 0;
    let mut why = Vec::new();
    if !c.title.trim().is_empty() && words(&c.title) == words(&v.title) {
        s += 100;
        why.push("same title");
    }
    let spaced = |t: &str| words(&t.replace(['-', '_', '.'], " "));
    if let Some(stem) = &c.file_stem
        && spaced(stem) == spaced(&v.title)
    {
        s += 100;
        why.push("the render's file name");
    }
    if let (Some(series), Some(ep)) = (&c.series_name, c.episode)
        && names_episode(&v.title, series, ep)
    {
        s += 40;
        why.push("series and episode number");
    }
    if v.duration_secs > 0 && c.duration_secs > 0.0 {
        let off = (c.duration_secs - v.duration_secs as f64).abs();
        if off <= 2.0 {
            s += 60;
            why.push("same length");
        } else if off > 60.0 {
            s -= 50;
        }
    }
    (s.max(0) as u32, why)
}

/// The score a proposal needs: a matching title, or a matching length.
pub const MIN_SCORE: u32 = 60;
/// Videos shorter than this matched on length alone are unsure.
const SHORT_SECS: u64 = 180;

/// Links to suggest: each unlinked project to at most one video not linked
/// yet, best matches first.
pub fn propose(candidates: &[Candidate], videos: &[RemoteVideo]) -> Vec<Proposal> {
    let taken: HashSet<&str> = candidates
        .iter()
        .filter_map(|c| c.video_id.as_deref())
        .collect();
    let mut all: Vec<(u32, usize, usize, String)> = Vec::new();
    for (ci, c) in candidates.iter().enumerate() {
        if c.video_id.is_some() {
            continue;
        }
        for (vi, v) in videos.iter().enumerate() {
            if taken.contains(v.id.as_str()) {
                continue;
            }
            let (s, why) = score(c, v);
            if s >= MIN_SCORE {
                all.push((s, ci, vi, why.join(", ")));
            }
        }
    }
    all.sort_by_key(|a| std::cmp::Reverse(a.0));
    let (mut used_c, mut used_v) = (HashSet::new(), HashSet::new());
    let mut out = Vec::new();
    for (s, ci, vi, why) in all {
        if used_c.contains(&ci) || used_v.contains(&vi) {
            continue;
        }
        used_c.insert(ci);
        used_v.insert(vi);
        out.push(Proposal {
            dir: candidates[ci].dir.clone(),
            project_title: candidates[ci].title.clone(),
            unsure: why == "same length" && videos[vi].duration_secs < SHORT_SECS,
            video: videos[vi].clone(),
            score: s,
            reason: why,
        });
    }
    out.sort_by(|a, b| a.dir.cmp(&b.dir));
    out
}

/// Links the project in `dir` to `video` (uploaded elsewhere). Refused when
/// it is linked to another video already, unless `replace`.
pub fn link(dir: &Path, video: &RemoteVideo, replace: bool) -> Result<(), YtError> {
    let mut s = load_state(dir);
    if let Some(old) = &s.video_id
        && *old != video.id
        && !replace
    {
        return Err(YtError::Invalid(format!(
            "{} is linked to https://youtu.be/{old} already",
            dir.display()
        )));
    }
    if s.video_id.as_deref() != Some(&video.id) {
        s.linked_at = Some(now());
        // A thumbnail set on the old video says nothing about this one,
        // nor do its numbers.
        s.thumbnail_sent = None;
        let _ = std::fs::remove_file(vodsmith_media::ytstats::stats_path(dir));
    }
    s.video_id = Some(video.id.clone());
    s.title = video.title.clone();
    s.privacy = video.privacy.clone();
    s.remote = Some(video.clone());
    s.session = None;
    save_state(dir, &s)?;
    keep_stats(dir, video);
    Ok(())
}

/// Adds the video's numbers to the project's stats history (the series
/// page's charts); a failure there only warns.
pub(super) fn keep_stats(dir: &Path, video: &RemoteVideo) {
    if let Err(e) = vodsmith_media::ytstats::record(dir, video) {
        tracing::warn!("{}: stats history: {e}", dir.display());
    }
}

/// Forgets the project's video (the video stays on YouTube).
pub fn unlink(dir: &Path) -> Result<(), YtError> {
    let mut s = load_state(dir);
    s.video_id = None;
    s.remote = None;
    s.linked_at = None;
    s.thumbnail_sent = None;
    save_state(dir, &s)
}

/// `abc123`, `https://youtu.be/abc123`, `https://www.youtube.com/watch?v=abc123`
/// or a `/shorts/` or `/live/` link: the video id.
pub fn video_id_of(s: &str) -> Option<String> {
    let s = s.trim();
    let id = if let Some(rest) = s.split_once("youtu.be/").map(|x| x.1) {
        rest
    } else if let Some(rest) = s.split_once("v=").map(|x| x.1) {
        rest
    } else if let Some(rest) = ["/shorts/", "/live/", "/video/"]
        .iter()
        .find_map(|p| s.split_once(p).map(|x| x.1))
    {
        rest
    } else {
        s
    };
    let id: String = id
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    (id.len() == 11).then_some(id)
}
