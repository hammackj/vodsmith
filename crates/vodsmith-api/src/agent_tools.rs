//! More library tools for the agent: episodes named by
//! folder or by series and number, `episode_status`, `find_new_recordings`
//! and `set_episode_info` on an episode nobody has open. Like the other
//! library tools they read the folders, so they need no episode open.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use axum::http::{Method, StatusCode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{CutStatus, Project};
use vodsmith_media::cache::{ArtifactKind, ArtifactStatus, CacheDb};
use vodsmith_media::series::SeriesList;

use crate::library::{self, library, outros_of};
use crate::remote::Remote;
use crate::server::{ApiError, AppState};
use crate::shared::SharedSession;
use crate::write::{BeginGroupParams, EndGroupParams};

// ----------------------------------------------------------------- episodes

/// An episode (or any project) named by its folder, or by series and number.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EpisodeRef {
    /// The project folder (`path` from list_episodes or list_videos).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<String>,
    /// Series id, with `number`, instead of a folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    /// Episode number in `series`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
}

impl EpisodeRef {
    pub fn is_set(&self) -> bool {
        self.episode.is_some() || self.series.is_some() || self.number.is_some()
    }
}

/// The project folder `r` names; it must hold a project.
pub(crate) fn resolve(r: &EpisodeRef) -> Result<PathBuf, ApiError> {
    let dir = match (&r.episode, &r.series, r.number) {
        (Some(e), None, None) => PathBuf::from(e),
        (None, Some(s), Some(n)) => {
            let list = library()?;
            if list.get(s).is_none() {
                return Err(library::unknown_series(&list, s));
            }
            list.episode_numbers(s)
                .into_iter()
                .find(|(_, x)| *x == n)
                .map(|(d, _)| d)
                .ok_or_else(|| ApiError::NotFound(format!("{s} has no episode {n}")))?
        }
        (Some(_), _, _) => {
            return Err(ApiError::BadRequest(
                "give `episode` (a folder) or `series` and `number`, not both".into(),
            ));
        }
        _ => {
            return Err(ApiError::BadRequest(
                "give `episode` (a folder from list_episodes) or `series` and `number`".into(),
            ));
        }
    };
    if !ProjectPaths::new(&dir).project_file().is_file() {
        return Err(ApiError::NotFound(format!(
            "{} is not a VODsmith project",
            dir.display()
        )));
    }
    Ok(dir)
}

pub(crate) fn load(dir: &Path) -> Result<Project, ApiError> {
    vodsmith_core::io::load(&ProjectPaths::new(dir))
        .map_err(|e| ApiError::BadRequest(format!("cannot read {}: {e}", dir.display())))
}

pub(crate) use vodsmith_core::io::same_dir;

/// The episode the editor has open, from the live file.
pub(crate) fn editor_episode() -> Option<PathBuf> {
    let path = crate::live::default_path()?;
    crate::live::read_live(&path).map(|l| l.episode_dir)
}

// ----------------------------------------------------------- episode_status

/// The render queue's file, read as JSON (the queue lives in the app).
fn queue_entries() -> Vec<serde_json::Value> {
    vodsmith_media::library::config_dir()
        .map(|d| d.join("render-queue").join("queue.json"))
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v.get("entries").and_then(|e| e.as_array()).cloned())
        .unwrap_or_default()
}

/// The queue entry of the project in `dir`, if it is queued.
fn queue_entry(entries: &[serde_json::Value], dir: &Path) -> Option<serde_json::Value> {
    entries
        .iter()
        .find(|e| {
            e.get("project_dir")
                .and_then(|p| p.as_str())
                .is_some_and(|p| same_dir(Path::new(p), dir))
        })
        .map(|e| {
            let mut v = serde_json::json!({
                "id": e.get("id"),
                "state": e.get("state"),
                "preset": e.pointer("/request/preset/name"),
                "out": e.pointer("/request/out"),
            });
            if let Some(r) = e.get("reason") {
                v["reason"] = r.clone();
            }
            v
        })
}

fn rendered_word(dir: &Path, revision: u64) -> &'static str {
    use vodsmith_media::gallery::Rendered;
    match vodsmith_media::gallery::rendered_state(dir, revision) {
        Rendered::Current => "current",
        Rendered::Changed => "changed_since",
        Rendered::No => "never",
    }
}

/// Counts of ready, failed and missing transcripts.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Counts {
    pub ready: usize,
    pub failed: usize,
    pub missing: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct EpisodeStatus {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    pub title: String,
    /// Open in the editor right now.
    pub open_in_editor: bool,
    pub recordings: usize,
    /// Recordings whose original file is missing.
    pub offline: usize,
    /// Every editing copy and waveform is made.
    pub prepared: bool,
    /// Recordings still missing their editing copies.
    pub missing_copies: usize,
    /// Recordings still missing their waveforms.
    pub missing_waveforms: usize,
    /// The pid of a process preparing it now (the agent's, `vodsmith jobs`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preparing_in: Option<u32>,
    pub transcripts: Counts,
    /// Suggested cuts waiting for review.
    pub pending_cuts: usize,
    /// `current`, `outdated` (the series has a newer outro), `none` (no
    /// outro clip although the series has one), `no_outro` (the series has
    /// none) or `not_in_series`.
    pub outro: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outro_detail: Option<String>,
    /// `current`, `changed_since` or `never`.
    pub rendered: &'static str,
    /// The last finished export: preset, output, when (unix seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_export: Option<serde_json::Value>,
    /// Its render queue entry (id, state, preset, out), when queued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<serde_json::Value>,
    /// Its YouTube video (id, privacy, views), when linked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub youtube: Option<serde_json::Value>,
}

fn outro_state(p: &Project, list: Option<&SeriesList>) -> (String, Option<String>) {
    let Some(id) = p.metadata.series.as_deref() else {
        return ("not_in_series".into(), None);
    };
    let Some((list, series)) = list.and_then(|l| Some((l, l.get(id)?))) else {
        return (
            "not_in_series".into(),
            Some(format!("series {id:?} is not in the library")),
        );
    };
    match library::outro_file(list, series) {
        Ok(Ok(file)) => match library::outro_is_current(p, &file) {
            Ok(Some(true)) => ("current".into(), None),
            Ok(Some(false)) => (
                "outdated".into(),
                Some("update_outro puts the current one on".into()),
            ),
            Ok(None) => ("none".into(), Some("the episode has no outro clip".into())),
            Err(e) => ("unknown".into(), Some(e.to_string())),
        },
        Ok(Err(why)) => ("no_outro".into(), Some(why)),
        Err(e) => ("unknown".into(), Some(e.to_string())),
    }
}

pub(crate) fn episode_status_op(r: EpisodeRef) -> Result<EpisodeStatus, ApiError> {
    let dir = resolve(&r)?;
    let p = load(&dir)?;
    let paths = ProjectPaths::new(&dir);
    let list = SeriesList::for_project(&dir).ok();
    let missing = vodsmith_media::ingest::missing_media(&p, &paths);
    let db = CacheDb::open(&paths).ok();
    let gaps = db
        .as_ref()
        .map(|db| vodsmith_media::ingest::waveform_gaps(&p, &paths, db).len())
        .unwrap_or(0);
    let mut transcripts = Counts::default();
    for a in &p.assets {
        match db
            .as_ref()
            .and_then(|db| {
                db.latest_status(&a.cache_key, ArtifactKind::Transcript)
                    .ok()
            })
            .flatten()
        {
            Some(ArtifactStatus::Ready) => transcripts.ready += 1,
            Some(ArtifactStatus::Failed) => transcripts.failed += 1,
            None => transcripts.missing += 1,
        }
    }
    let (outro, outro_detail) = outro_state(&p, list.as_ref());
    let last_export = std::fs::read(paths.state_dir().join("last-export.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .map(|v| {
            serde_json::json!({
                "preset": v.pointer("/request/preset/name"),
                "out": v.pointer("/request/out"),
                "at": v.get("at"),
                "revision": v.get("revision"),
            })
        });
    let youtube = vodsmith_media::ytlink::badge(&dir, &p).map(|b| {
        serde_json::json!({
            "video_id": b.video_id,
            "url": b.url(),
            "privacy": b.privacy,
            "views": b.views,
        })
    });
    Ok(EpisodeStatus {
        path: dir.display().to_string(),
        series: p.metadata.series.clone(),
        episode: p.metadata.episode,
        title: p.metadata.title.clone(),
        open_in_editor: editor_episode().is_some_and(|o| same_dir(&o, &dir)),
        recordings: p.assets.len(),
        offline: p.assets.iter().filter(|a| !a.path.is_file()).count(),
        prepared: missing.is_empty() && gaps == 0,
        missing_copies: missing.len(),
        missing_waveforms: gaps,
        preparing_in: vodsmith_media::prepare::claimed_by_other(&paths),
        transcripts,
        pending_cuts: p
            .suggested_cuts
            .iter()
            .filter(|c| c.status == CutStatus::Pending)
            .count(),
        outro,
        outro_detail,
        rendered: rendered_word(&dir, p.revision),
        last_export,
        queued: queue_entry(&queue_entries(), &dir),
        youtube,
    })
}

/// The short form `list_episodes` gives each episode.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ShortStatus {
    /// No editing copy missing (waveforms are not checked here).
    pub prepared: bool,
    pub rendered: &'static str,
    /// Its render queue state, when queued.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued: Option<String>,
}

/// [`ShortStatus`] of each `(dir, project)`.
pub(crate) fn short_status(dir: &Path, p: &Project, queue: &[serde_json::Value]) -> ShortStatus {
    ShortStatus {
        prepared: vodsmith_media::ingest::missing_media(p, &ProjectPaths::new(dir)).is_empty(),
        rendered: rendered_word(dir, p.revision),
        queued: queue_entry(queue, dir).and_then(|e| e["state"].as_str().map(String::from)),
    }
}

pub(crate) fn queue_now() -> Vec<serde_json::Value> {
    queue_entries()
}

// ------------------------------------------------------ find_new_recordings

/// Arguments of `find_new_recordings`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindRecordingsParams {
    /// The folder to look in (not its subfolders); default the folder the
    /// newest episode's recordings came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NewRecording {
    pub path: String,
    pub bytes: u64,
    /// Seconds; null when it could not be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seconds: Option<f64>,
    /// `1:02:03`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<String>,
    /// Last modified, `YYYY-MM-DD HH:MM` (UTC).
    pub modified: String,
    /// Its part number in the group (`EQ SOH 3-2` is part 2).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RecordingGroup {
    /// The name without the part (`EQ SOH 3`).
    pub name: String,
    /// The parts in order.
    pub files: Vec<NewRecording>,
    /// The series the name suggests (from its earlier recordings' names,
    /// else its id, name or initials).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series_name: Option<String>,
    /// The episode number in the name, if one is (`3` in `EQ SOH 3-1`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NewRecordings {
    pub folder: String,
    pub groups: Vec<RecordingGroup>,
    /// Recordings in the folder some project already uses.
    pub already_used: usize,
}

const MEDIA_EXT: [&str; 10] = [
    "mkv", "mp4", "mov", "webm", "m4v", "avi", "ts", "flv", "mpg", "mpeg",
];

fn is_media(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXT.contains(&e.to_ascii_lowercase().as_str()))
}

/// Every project folder of the library: episodes, videos, outros.
fn all_projects(list: &SeriesList) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = list
        .series
        .iter()
        .flat_map(|s| list.episode_numbers(&s.id).into_iter().map(|(d, _)| d))
        .collect();
    if let Some(root) = list.root() {
        if let Ok(v) = vodsmith_media::videos::VideoList::load_from(root) {
            out.extend(v.videos.iter().map(|x| v.dir_of(&x.id)));
        }
        if let Some(o) = outros_of(list) {
            out.extend(
                o.outros
                    .iter()
                    .map(|x| vodsmith_media::outro::project_of(&o.dir_of(&x.id))),
            );
        }
    }
    out
}

/// Splits a file stem into its name and part: `EQ SOH 3-2` is (`EQ SOH 3`,
/// 2), `DEMO 38 part 2` (`DEMO 38`, 2). A stem that is only a date and time
/// (OBS's `2026-11-17 19-00-03`) has no part.
pub(crate) fn split_part(stem: &str) -> (String, Option<u32>) {
    let t = stem.trim();
    if t.chars().all(|c| c.is_ascii_digit() || " -_.".contains(c)) {
        return (t.to_string(), None);
    }
    let lower = t.to_ascii_lowercase();
    for word in [" part ", " part", " pt ", " pt"] {
        if let Some(i) = lower.rfind(word) {
            let n = t[i + word.len()..].trim();
            if !n.is_empty() && n.len() <= 2 && n.chars().all(|c| c.is_ascii_digit()) {
                return (t[..i].trim().to_string(), n.parse().ok());
            }
        }
    }
    if let Some(i) = t.rfind(['-', '_']) {
        let n = &t[i + 1..];
        let base = t[..i].trim_end();
        if !n.is_empty()
            && n.len() <= 2
            && n.chars().all(|c| c.is_ascii_digit())
            && base
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_alphanumeric())
        {
            return (base.to_string(), n.parse().ok());
        }
    }
    (t.to_string(), None)
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// The words of a name before its first number: `EQ SOH 3-1` gives
/// `["eq", "soh"]`.
fn prefix(name: &str) -> Vec<String> {
    words(name)
        .into_iter()
        .take_while(|w| !w.chars().all(|c| c.is_ascii_digit()))
        .collect()
}

/// The first number in a name after its prefix.
fn number_in(name: &str) -> Option<u32> {
    words(name)
        .into_iter()
        .find(|w| w.chars().all(|c| c.is_ascii_digit()))
        .and_then(|w| w.parse().ok())
        .filter(|n| *n < 10_000)
}

fn initials(name: &str, skip_small: bool) -> String {
    const SMALL: [&str; 8] = ["a", "an", "the", "of", "in", "on", "and", "to"];
    words(name)
        .iter()
        .filter(|w| !(skip_small && SMALL.contains(&w.as_str())))
        .filter_map(|w| w.chars().next())
        .collect()
}

/// Which series `name` suggests: one whose earlier recordings start with
/// the same words, else one whose id or initials is a word of it or whose
/// name it contains.
fn suggest_series(
    name: &str,
    list: &SeriesList,
    prefixes: &BTreeMap<String, HashSet<Vec<String>>>,
) -> Option<String> {
    let pre = prefix(name);
    if !pre.is_empty()
        && let Some((id, _)) = prefixes.iter().find(|(_, set)| set.contains(&pre))
    {
        return Some(id.clone());
    }
    let ws = words(name);
    let joined: String = ws.concat();
    list.series
        .iter()
        .find(|s| {
            let id = s.id.to_lowercase().replace(['_', '-'], "");
            let full = words(&s.name).concat();
            ws.contains(&s.id.to_lowercase())
                || (full.len() >= 4 && joined.contains(&full))
                || [initials(&s.name, false), initials(&s.name, true)]
                    .iter()
                    .any(|i| i.len() >= 2 && ws.contains(i))
                || (id.len() >= 4 && joined.contains(&id))
        })
        .map(|s| s.id.clone())
}

fn utc(t: std::time::SystemTime) -> String {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil from days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60
    )
}

pub(crate) fn find_new_recordings_op(q: FindRecordingsParams) -> Result<NewRecordings, ApiError> {
    let list = library()?;
    let projects = all_projects(&list);
    let mut used: HashSet<PathBuf> = HashSet::new();
    let mut prefixes: BTreeMap<String, HashSet<Vec<String>>> = BTreeMap::new();
    // The newest project's first recording's folder: the default.
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    for dir in &projects {
        let Ok(p) = vodsmith_core::io::load(&ProjectPaths::new(dir)) else {
            continue;
        };
        for a in &p.assets {
            used.insert(std::fs::canonicalize(&a.path).unwrap_or_else(|_| a.path.clone()));
            if let (Some(s), Some(stem)) = (
                p.metadata.series.as_ref(),
                a.path.file_stem().and_then(|x| x.to_str()),
            ) {
                let pre = prefix(stem);
                if !pre.is_empty() {
                    prefixes.entry(s.clone()).or_default().insert(pre);
                }
            }
        }
        let first = p
            .assets
            .iter()
            .find(|a| a.video.is_some())
            .and_then(|a| a.path.parent().map(Path::to_path_buf));
        let made = std::fs::metadata(ProjectPaths::new(dir).project_file())
            .and_then(|m| m.created().or_else(|_| m.modified()))
            .ok();
        if let (Some(t), Some(f)) = (made, first)
            && newest.as_ref().is_none_or(|(n, _)| t > *n)
        {
            newest = Some((t, f));
        }
    }
    let folder = match q.folder {
        Some(f) => PathBuf::from(f),
        None => newest.map(|(_, f)| f).ok_or_else(|| {
            ApiError::BadRequest("no recordings in the library yet: give `folder`".into())
        })?,
    };
    let rd = std::fs::read_dir(&folder)
        .map_err(|e| ApiError::BadRequest(format!("cannot read {}: {e}", folder.display())))?;
    let mut groups: BTreeMap<String, Vec<NewRecording>> = BTreeMap::new();
    let mut already_used = 0;
    for e in rd.flatten() {
        let path = e.path();
        if !path.is_file() || !is_media(&path) {
            continue;
        }
        let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if used.contains(&canon) {
            already_used += 1;
            continue;
        }
        let meta = e.metadata().ok();
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        let (name, part) = split_part(&stem);
        let seconds = vodsmith_media::probe::probe(&path)
            .ok()
            .map(|p| p.duration.as_secs_f64());
        groups.entry(name).or_default().push(NewRecording {
            path: path.display().to_string(),
            bytes: meta.as_ref().map_or(0, |m| m.len()),
            length: seconds.map(|s| vodsmith_core::time::Ns::from_secs_f64(s).to_clock()),
            seconds,
            modified: meta
                .and_then(|m| m.modified().ok())
                .map(utc)
                .unwrap_or_default(),
            part,
        });
    }
    let groups = groups
        .into_iter()
        .map(|(name, mut files)| {
            files.sort_by(|a, b| a.part.cmp(&b.part).then(a.path.cmp(&b.path)));
            let series = suggest_series(&name, &list, &prefixes);
            RecordingGroup {
                series_name: series
                    .as_deref()
                    .and_then(|id| list.get(id))
                    .map(|s| s.name.clone()),
                series,
                number: number_in(&name),
                name,
                files,
            }
        })
        .collect();
    Ok(NewRecordings {
        folder: folder.display().to_string(),
        groups,
        already_used,
    })
}

// --------------------------------------------------------- set_episode_info

/// Arguments of `set_episode_info`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetEpisodeInfoParams {
    /// The episode's folder (`path` from list_episodes).
    pub episode: String,
    /// The YouTube title; it then no longer follows the series' pattern.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Episode subtitle (the title follows it when the series has a
    /// pattern). Empty clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Episode number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Replaces the tag list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// A few sentences on what happens in it; also put at the top of the
    /// description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

impl SetEpisodeInfoParams {
    pub(crate) fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.subtitle.is_none()
            && self.number.is_none()
            && self.description.is_none()
            && self.tags.is_none()
            && self.summary.is_none()
    }

    /// The steps, as the episode tools take them: set_episode, set_metadata
    /// and set_summary, each only when it has something.
    pub(crate) fn steps(&self) -> Vec<(&'static str, serde_json::Value)> {
        let mut out = Vec::new();
        if self.subtitle.is_some() || self.number.is_some() {
            let mut v = serde_json::json!({});
            if let Some(s) = &self.subtitle {
                v["subtitle"] = s.clone().into();
            }
            if let Some(n) = self.number {
                v["episode"] = n.into();
            }
            out.push(("/v1/episode", v));
        }
        if self.title.is_some() || self.description.is_some() || self.tags.is_some() {
            let mut v = serde_json::json!({});
            if let Some(s) = &self.title {
                v["title"] = s.clone().into();
            }
            if let Some(s) = &self.description {
                v["description"] = s.clone().into();
            }
            if let Some(t) = &self.tags {
                v["tags"] = serde_json::json!(t);
            }
            out.push(("/v1/set_metadata", v));
        }
        // A description given as well is the description: the summary is
        // not put on top of it again.
        if let Some(s) = &self.summary {
            out.push((
                "/v1/summary",
                serde_json::json!({ "text": s, "to_description": self.description.is_none() }),
            ));
        }
        out
    }
}

/// `set_episode_info`: on the episode open at `open` through its session
/// (the user sees it), on one open in the editor this server does not
/// follow through the editor's API, on a closed one here. Refused while it
/// is open in another VODsmith process. Its info afterwards, with where it
/// was changed (`via`).
pub(crate) async fn set_episode_info_op(
    open: library::OpenAt<'_>,
    q: Result<SetEpisodeInfoParams, String>,
) -> Result<serde_json::Value, ApiError> {
    let q = match q {
        Ok(q) if q.is_empty() => {
            return Err(ApiError::BadRequest(
                "nothing to set: give subtitle, number, title, description, tags or summary".into(),
            ));
        }
        Ok(q) => q,
        Err(m) => return Err(ApiError::BadRequest(m)),
    };
    let target = EpisodeRef {
        episode: Some(q.episode.clone()),
        ..Default::default()
    };
    let dir = library::run_library(Ok(()), move |()| resolve(&target)).await?;
    let same = |o: &Path| same_dir(o, &dir);
    // Open here, or in the editor this server follows.
    if open.episode().await.as_deref().is_some_and(same) {
        let r = match &open {
            library::OpenAt::Here(st) => episode_info_local((*st).clone(), &q).await,
            library::OpenAt::Editor(r) => episode_info_remote(r, &q).await,
        };
        return r.map(|info| json!({ "path": dir, "via": "editor", "episode": info }));
    }
    // Open in the editor, though this server is on another project.
    if let Some(live) = crate::live::default_path()
        && crate::live::read_live(&live).is_some_and(|l| same(&l.episode_dir))
    {
        let r = Remote::follow(live);
        let r = episode_info_remote(&r, &q).await;
        return r.map(|info| json!({ "path": dir, "via": "editor", "episode": info }));
    }
    // Closed: edit it here.
    let d = dir.clone();
    let st = tokio::task::spawn_blocking(move || {
        vodsmith_core::session::ProjectSession::open(&d)
            .map(|s| AppState::new(SharedSession::new(s), String::new(), None))
    })
    .await;
    let st = match st {
        Ok(Ok(st)) => st,
        Ok(Err(e)) => {
            return Err(ApiError::Refused(format!(
                "cannot open {}: {e}",
                dir.display()
            )));
        }
        Err(e) => return Err(ApiError::Internal(e.to_string())),
    };
    let r = episode_info_local(st.clone(), &q).await;
    st.shared.end_agent_group(None);
    drop(st);
    r.map(|info| json!({ "path": dir, "via": "closed", "episode": info }))
}

/// `set_episode_info`'s steps on a session in this process, in one undo
/// step; the episode's info afterwards.
async fn episode_info_local(
    st: AppState,
    q: &SetEpisodeInfoParams,
) -> Result<serde_json::Value, ApiError> {
    let group = crate::write::begin_group_op(
        st.clone(),
        BeginGroupParams {
            label: "Episode info".into(),
        },
    )
    .await?;
    let result = async {
        for (path, body) in q.steps() {
            let bad = |e: serde_json::Error| ApiError::Internal(e.to_string());
            match path {
                "/v1/episode" => {
                    crate::episode::set_episode_op(
                        st.clone(),
                        serde_json::from_value(body).map_err(bad)?,
                    )
                    .await?;
                }
                "/v1/set_metadata" => {
                    crate::write::set_metadata_op(
                        st.clone(),
                        serde_json::from_value(body).map_err(bad)?,
                    )
                    .await?;
                }
                _ => {
                    crate::episode::set_summary_op(
                        st.clone(),
                        serde_json::from_value(body).map_err(bad)?,
                    )
                    .await?;
                }
            }
        }
        Ok::<(), ApiError>(())
    }
    .await;
    let _ = crate::write::end_group_op(
        st.clone(),
        EndGroupParams {
            group_id: Some(group.data.group_id),
        },
    )
    .await;
    result?;
    let info = crate::episode::get_episode_op(st).await?;
    serde_json::to_value(info.data).map_err(|e| ApiError::Internal(e.to_string()))
}

/// [`episode_info_local`] through the running editor's API.
async fn episode_info_remote(
    r: &Remote,
    q: &SetEpisodeInfoParams,
) -> Result<serde_json::Value, ApiError> {
    let fail = |status: StatusCode, body: serde_json::Value| {
        let m = body["error"]["message"]
            .as_str()
            .unwrap_or("the editor refused it")
            .to_string();
        if status == StatusCode::CONFLICT {
            ApiError::Refused(m)
        } else {
            ApiError::BadRequest(m)
        }
    };
    let call = |path: &'static str, body: serde_json::Value| async move {
        match r.call(Method::POST, path, &body).await {
            Ok((status, b)) if status.is_success() => Ok(b),
            Ok((status, b)) => Err(fail(status, b)),
            Err(e) => Err(ApiError::BadRequest(e)),
        }
    };
    let begun = call("/v1/groups/begin", json!({ "label": "Episode info" })).await?;
    let mut result = Ok(());
    for (path, body) in q.steps() {
        if let Err(e) = call(path, body).await {
            result = Err(e);
            break;
        }
    }
    let _ = call(
        "/v1/groups/end",
        json!({ "group_id": begun["data"]["group_id"] }),
    )
    .await;
    result?;
    match r.call(Method::GET, "/v1/episode", &()).await {
        Ok((_, b)) => Ok(b["data"].clone()),
        Err(e) => Err(ApiError::BadRequest(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_split_off_the_name() {
        assert_eq!(split_part("EQ SOH 3-2"), ("EQ SOH 3".into(), Some(2)));
        assert_eq!(split_part("EQ SOH 3_1"), ("EQ SOH 3".into(), Some(1)));
        assert_eq!(split_part("DEMO 38 part 2"), ("DEMO 38".into(), Some(2)));
        assert_eq!(split_part("DEMO 38 Pt3"), ("DEMO 38".into(), Some(3)));
        assert_eq!(split_part("DEMO 38"), ("DEMO 38".into(), None));
        assert_eq!(
            split_part("2026-11-17 19-00-03"),
            ("2026-11-17 19-00-03".into(), None),
            "an OBS time stamp has no part"
        );
        assert_eq!(
            split_part("EQL Patch Notes Nov 17 2026 RAW"),
            ("EQL Patch Notes Nov 17 2026 RAW".into(), None)
        );
        assert_eq!(split_part("clip-final"), ("clip-final".into(), None));
    }

    #[test]
    fn names_suggest_series() {
        let mut list = SeriesList::default();
        list.series = vec![
            vodsmith_core::series::Series {
                id: "soh".into(),
                name: "Spirit of Brightvale".into(),
                ..Default::default()
            },
            vodsmith_core::series::Series {
                id: "demo".into(),
                name: "Adventures of Testchar".into(),
                ..Default::default()
            },
            vodsmith_core::series::Series {
                id: "eql_patch_notes".into(),
                name: "EQL Patch Notes".into(),
                ..Default::default()
            },
            vodsmith_core::series::Series {
                id: "cataxe".into(),
                name: "Cat With a Greataxe".into(),
                ..Default::default()
            },
        ];
        let mut prefixes: BTreeMap<String, HashSet<Vec<String>>> = BTreeMap::new();
        prefixes
            .entry("cataxe".into())
            .or_default()
            .insert(vec!["cwga".into()]);
        let s = |n: &str| suggest_series(n, &list, &prefixes);
        assert_eq!(s("EQ SOH 3").as_deref(), Some("soh"));
        assert_eq!(
            s("DEMO 39").as_deref(),
            Some("demo"),
            "initials, small words kept"
        );
        assert_eq!(
            s("EQL Patch Notes Nov 17 2026 RAW").as_deref(),
            Some("eql_patch_notes")
        );
        assert_eq!(
            s("CWGA 7").as_deref(),
            Some("cataxe"),
            "from earlier recordings"
        );
        assert_eq!(s("Random clip"), None);
        assert_eq!(number_in("EQ SOH 3"), Some(3));
    }

    #[test]
    fn dates_are_utc() {
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_763_400_000);
        assert_eq!(utc(t), "2025-11-17 17:20");
    }

    #[test]
    fn episode_info_becomes_the_episode_tools_steps() {
        let q = SetEpisodeInfoParams {
            episode: "/x".into(),
            subtitle: Some("Ogre Camp".into()),
            tags: Some(vec!["eq".into()]),
            summary: Some("We fight.".into()),
            ..Default::default()
        };
        let steps = q.steps();
        assert_eq!(
            steps.iter().map(|s| s.0).collect::<Vec<_>>(),
            ["/v1/episode", "/v1/set_metadata", "/v1/summary"]
        );
        assert_eq!(steps[0].1, serde_json::json!({ "subtitle": "Ogre Camp" }));
        assert_eq!(steps[2].1["to_description"], true, "no description given");
        let with_description = SetEpisodeInfoParams {
            description: Some("We fight.\n\nLinks".into()),
            ..q.clone()
        };
        assert_eq!(
            with_description.steps()[2].1["to_description"],
            false,
            "the description given is the description"
        );
        assert!(SetEpisodeInfoParams::default().is_empty());
    }
}
