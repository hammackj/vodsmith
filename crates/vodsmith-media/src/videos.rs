//! Standalone videos: one-off projects that belong to no series,
//! listed on the library page beside the series and outros, and opened in
//! the editor like a plain Kdenlive or Premiere project.
//!
//! Each video is a folder `<library>/videos/<id>/` holding a normal project
//! and its record, `video.vodsmith.json` (id, name, when it was made). It has
//! no series, episode number, intro, outro or title pattern; its title starts
//! as its name and its exports are named after its id. Removing one moves the
//! folder to `<library>/.trash/videos/`.
//!
//! A short made into its own video is one of these too, with a
//! [`ShortSource`] in its record: the episode and short it came from. The
//! series page lists them under Shorts; the library's Videos leave out the
//! ones that belong to a series.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vodsmith_core::model::ShortId;
use vodsmith_core::series::check_series_id;

use crate::error::{MediaError, Result};
use crate::library::write_atomic;
use vodsmith_core::time::unix_secs as now;

/// The folder of the standalone videos, under the library.
pub const VIDEOS_DIR: &str = "videos";
/// The record file inside a video's folder.
/// (`video.vodsmith.json`, or a legacy `video.cutline.json` that is kept; see
/// [`vodsmith_core::io::record_file`].)
pub fn record_file(dir: &Path) -> PathBuf {
    vodsmith_core::io::record_file(dir, "video")
}
const TRASH_DIR: &str = ".trash";

fn invalid(m: impl Into<String>) -> MediaError {
    MediaError::Invalid(m.into())
}

/// One standalone video's record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Video {
    pub id: String,
    pub name: String,
    /// Unix seconds.
    pub created: u64,
    /// Set when the video is a short cut from an episode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short: Option<ShortSource>,
}

/// The episode and short a short's video was made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortSource {
    /// The episode's series id, when it has one.
    #[serde(default)]
    pub series: Option<String>,
    #[serde(default)]
    pub episode: Option<u32>,
    /// The episode's project folder.
    pub project: PathBuf,
    pub short: ShortId,
    /// Its number among the episode's short videos (1, 2, ...), for the
    /// file name; given when it is made. Older records have none (see
    /// [`VideoList::short_number`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
}

/// The standalone videos of a library.
#[derive(Clone, Debug)]
pub struct VideoList {
    root: PathBuf,
    pub videos: Vec<Video>,
}

/// An id from a name: lower case, letters and digits, `-` between words
/// (`"Raid Night!"` → `raid-night`); `video` when nothing is left.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "video".into() } else { out }
}

impl VideoList {
    /// The videos under `root`, newest first (none when the folder is
    /// missing). An unreadable record is skipped with a warning.
    pub fn load_from(root: &Path) -> Result<VideoList> {
        let dir = root.join(VIDEOS_DIR);
        let mut videos = Vec::new();
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(VideoList {
                    root: root.to_path_buf(),
                    videos,
                });
            }
            Err(e) => return Err(MediaError::io(&dir, e)),
        };
        for d in rd.filter_map(|e| e.ok()).map(|e| e.path()) {
            let path = record_file(&d);
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            match serde_json::from_slice::<Video>(&bytes) {
                Ok(v) => videos.push(v),
                Err(e) => tracing::warn!("skipping {}: {e}", path.display()),
            }
        }
        videos.sort_by(|a, b| b.created.cmp(&a.created).then(a.id.cmp(&b.id)));
        Ok(VideoList {
            root: root.to_path_buf(),
            videos,
        })
    }

    /// The videos of the user's library.
    pub fn load_default() -> Result<VideoList> {
        VideoList::load_from(&crate::library::library_root()?)
    }

    pub fn get(&self, id: &str) -> Option<&Video> {
        self.videos.iter().find(|v| v.id == id)
    }

    /// `<library>/videos/<id>`: the video's project folder.
    pub fn dir_of(&self, id: &str) -> PathBuf {
        self.root.join(VIDEOS_DIR).join(id)
    }

    /// An unused id for `name` (`raid-night`, `raid-night-2`, ...).
    pub fn unique_id(&self, name: &str) -> String {
        let base = slug(name);
        let mut id = base.clone();
        let mut n = 1;
        while self.get(&id).is_some() || self.dir_of(&id).exists() {
            n += 1;
            id = format!("{base}-{n}");
        }
        id
    }

    /// Adds a video: its folder and record (the project is made by the
    /// caller, in [`dir_of`](Self::dir_of)). Returns the folder.
    pub fn add(&mut self, name: &str) -> Result<(Video, PathBuf)> {
        self.add_with(name, None)
    }

    /// [`add`](Self::add) for a short's video; it is numbered after the
    /// episode's other short videos.
    pub fn add_short(&mut self, name: &str, mut source: ShortSource) -> Result<(Video, PathBuf)> {
        let last = self
            .videos
            .iter()
            .filter(|v| {
                v.short
                    .as_ref()
                    .is_some_and(|s| s.project == source.project)
            })
            .filter_map(|v| self.short_number(&v.id))
            .max()
            .unwrap_or(0);
        source.number = Some(last + 1);
        self.add_with(name, Some(source))
    }

    /// The number of short video `id` among its episode's: the one it was
    /// given, else (an older record) its place by creation.
    pub fn short_number(&self, id: &str) -> Option<u32> {
        let src = self.get(id)?.short.as_ref()?;
        if let Some(n) = src.number {
            return Some(n);
        }
        let mut same: Vec<&Video> = self
            .videos
            .iter()
            .filter(|v| v.short.as_ref().is_some_and(|s| s.project == src.project))
            .collect();
        same.sort_by(|a, b| a.created.cmp(&b.created).then(a.id.cmp(&b.id)));
        same.iter().position(|v| v.id == id).map(|i| i as u32 + 1)
    }

    /// The default render name of short video `id`
    /// (`<series>-<NN>-short<MM>`), when its episode has a series and a
    /// number.
    pub fn short_render_name(&self, id: &str) -> Option<String> {
        let src = self.get(id)?.short.as_ref()?;
        Some(vodsmith_core::series::short_render_name(
            src.series.as_deref()?,
            src.episode?,
            self.short_number(id)?,
        ))
    }

    fn add_with(&mut self, name: &str, short: Option<ShortSource>) -> Result<(Video, PathBuf)> {
        let name = name.trim();
        if name.is_empty() {
            return Err(invalid("the video needs a name"));
        }
        let id = self.unique_id(name);
        if let Some(why) = check_series_id(&id) {
            return Err(invalid(why));
        }
        let v = Video {
            id: id.clone(),
            name: name.to_string(),
            created: now(),
            short,
        };
        let dir = self.dir_of(&id);
        std::fs::create_dir_all(&dir).map_err(|e| MediaError::io(&dir, e))?;
        write_atomic(&record_file(&dir), &serde_json::to_vec_pretty(&v)?)?;
        self.videos.insert(0, v.clone());
        Ok((v, dir))
    }

    /// The shorts' videos of `series`, newest first.
    pub fn shorts_of(&self, series: &str) -> Vec<&Video> {
        self.videos
            .iter()
            .filter(|v| {
                v.short
                    .as_ref()
                    .is_some_and(|s| s.series.as_deref() == Some(series))
            })
            .collect()
    }

    /// The videos that are not a series' short: the library's Videos.
    pub fn standalone(&self) -> Vec<&Video> {
        self.videos
            .iter()
            .filter(|v| v.short.as_ref().is_none_or(|s| s.series.is_none()))
            .collect()
    }

    /// The video made from short `short` of the episode in `project`.
    pub fn of_short(&self, project: &Path, short: ShortId) -> Option<&Video> {
        self.videos.iter().find(|v| {
            v.short
                .as_ref()
                .is_some_and(|s| s.short == short && s.project == project)
        })
    }

    /// Renames a video (its record; the folder and id stay).
    pub fn rename(&mut self, id: &str, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(invalid("the video needs a name"));
        }
        let dir = self.dir_of(id);
        let v = self
            .videos
            .iter_mut()
            .find(|v| v.id == id)
            .ok_or_else(|| invalid(format!("no video {id:?}")))?;
        v.name = name.to_string();
        write_atomic(&record_file(&dir), &serde_json::to_vec_pretty(v)?)
    }

    /// Moves a video's folder to the library's trash. Returns where.
    pub fn remove(&mut self, id: &str) -> Result<PathBuf> {
        let i = self
            .videos
            .iter()
            .position(|v| v.id == id)
            .ok_or_else(|| invalid(format!("no video {id:?}")))?;
        let from = self.dir_of(id);
        let trash = self.root.join(TRASH_DIR).join(VIDEOS_DIR);
        std::fs::create_dir_all(&trash).map_err(|e| MediaError::io(&trash, e))?;
        let to = trash.join(format!("{id}-{}", now()));
        std::fs::rename(&from, &to).map_err(|e| MediaError::io(&from, e))?;
        self.videos.remove(i);
        Ok(to)
    }
}

/// The short the video in `dir` was made from, if it is a short's video.
pub fn short_source(dir: &Path) -> Option<ShortSource> {
    let bytes = std::fs::read(record_file(dir)).ok()?;
    serde_json::from_slice::<Video>(&bytes).ok()?.short
}

/// Whether `dir` is a standalone video's project folder.
pub fn is_video_project(dir: &Path) -> bool {
    record_file(dir).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_are_added_named_renamed_and_trashed() {
        let t = tempfile::tempdir().unwrap();
        let mut list = VideoList::load_from(t.path()).unwrap();
        assert!(list.videos.is_empty());
        let (v, dir) = list.add("Raid Night!").unwrap();
        assert_eq!(v.id, "raid-night");
        assert_eq!(dir, t.path().join("videos/raid-night"));
        assert!(is_video_project(&dir));
        let (v2, _) = list.add("raid night").unwrap();
        assert_eq!(v2.id, "raid-night-2");
        assert!(list.add("  ").is_err());
        list.rename("raid-night", "Raid Night 2026").unwrap();
        let again = VideoList::load_from(t.path()).unwrap();
        assert_eq!(again.get("raid-night").unwrap().name, "Raid Night 2026");
        assert_eq!(again.videos.len(), 2);
        let mut again = again;
        let to = again.remove("raid-night").unwrap();
        assert!(to.starts_with(t.path().join(".trash/videos")));
        assert!(!dir.exists());
        assert_eq!(VideoList::load_from(t.path()).unwrap().videos.len(), 1);
        assert_eq!(slug("¡!"), "video");
    }

    #[test]
    fn shorts_videos_are_listed_by_series_and_found_by_short() {
        let t = tempfile::tempdir().unwrap();
        let mut list = VideoList::load_from(t.path()).unwrap();
        list.add("Raid Night").unwrap();
        let ep = t.path().join("hollow/episodes/ep002");
        let src = |id| ShortSource {
            series: Some("hollow".into()),
            episode: Some(2),
            project: ep.clone(),
            short: ShortId(id),
            number: None,
        };
        list.add_short("Big Pull", src(7)).unwrap();
        list.add_short("Wipe", src(9)).unwrap();
        let list = VideoList::load_from(t.path()).unwrap();
        assert_eq!(list.shorts_of("hollow").len(), 2);
        assert!(list.shorts_of("other").is_empty());
        let solo: Vec<_> = list.standalone().iter().map(|v| v.name.clone()).collect();
        assert_eq!(solo, ["Raid Night"]);
        assert_eq!(list.of_short(&ep, ShortId(9)).unwrap().name, "Wipe");
        let id = |n: &str| list.videos.iter().find(|v| v.name == n).unwrap().id.clone();
        assert_eq!(
            list.short_render_name(&id("Big Pull")).as_deref(),
            Some("hollow-02-short01")
        );
        assert_eq!(
            list.short_render_name(&id("Wipe")).as_deref(),
            Some("hollow-02-short02")
        );
        assert_eq!(list.short_render_name(&id("Raid Night")), None);
        assert!(list.of_short(&ep, ShortId(8)).is_none());
    }
}
