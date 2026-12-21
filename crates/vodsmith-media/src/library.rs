//! The user's library setting: where the series folders
//! live. Stored as `library_dir` in `settings.json` in the config directory
//! (`$VODSMITH_CONFIG_DIR`, else `~/.config/vodsmith`).
//!
//! `$VODSMITH_LIBRARY_DIR`, when set, wins over the setting (portable setups,
//! tests that must never look at the real library).
//!
//! The same file holds `exports_dir`: the folder exports go to (one
//! subfolder per video) instead of the project's `.vodsmith/exports`, and
//! `default_preset`: the export preset every new export starts from, and
//! `updates.auto`: whether an AppImage build updates itself.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{MediaError, Result};

const SETTINGS_FILE: &str = "settings.json";

/// `$VODSMITH_CONFIG_DIR`, else the platform config dir (`~/.config/vodsmith`);
/// see [`crate::dirs`].
pub fn config_dir() -> Option<PathBuf> {
    crate::dirs::config_dir()
}

/// `~/Videos/VODsmith` (the XDG videos folder when there is one).
pub fn default_library_dir() -> Option<PathBuf> {
    crate::dirs::default_library_dir()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct UserSettings {
    library_dir: Option<PathBuf>,
    exports_dir: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_preset: Option<String>,
    /// Transcript keywords tagged in every video.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    keywords: Vec<String>,
    /// The font of titles, captions and new text unless a project has its
    /// own: a family name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    font: Option<String>,
    /// Keep finished renders in the queue; unset or false: a
    /// render that finished well leaves the queue by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    queue_keep_finished: Option<bool>,
    /// Standing text under every video's description unless its series has
    /// its own; the title pattern's placeholders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_description: Option<String>,
    /// Tags every video gets on top of its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    default_tags: Vec<String>,
    /// The AppImage updater.
    #[serde(default, skip_serializing_if = "UpdateSettings::is_unset")]
    updates: UpdateSettings,
    /// Settings of optional parts (the `nox` block of the Nox board sync,
    /// say), kept as they are when the others are written.
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

/// The `updates` block.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
struct UpdateSettings {
    /// Check for and install new releases by itself (AppImage builds
    /// only); unset is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    auto: Option<bool>,
}

impl UpdateSettings {
    fn is_unset(&self) -> bool {
        *self == Self::default()
    }
}

fn settings_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join(SETTINGS_FILE))
}

fn load_settings(path: &Path) -> Result<UserSettings> {
    match std::fs::read(path) {
        Ok(b) => Ok(serde_json::from_slice(&b)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(UserSettings::default()),
        Err(e) => Err(MediaError::io(path, e)),
    }
}

/// Where the series library is: `$VODSMITH_LIBRARY_DIR`, else the
/// `library_dir` setting, else `~/Videos/VODsmith`.
pub fn library_root() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("VODSMITH_LIBRARY_DIR").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    if let Some(path) = settings_path()
        && let Some(dir) = load_settings(&path)?.library_dir
    {
        return Ok(dir);
    }
    default_library_dir()
        .ok_or_else(|| MediaError::Invalid("cannot find a home directory for the library".into()))
}

/// Stores `dir` (made absolute) as the library folder, keeping the other
/// settings. The folder is not created or moved. Returns the stored path.
pub fn set_library_root(dir: &Path) -> Result<PathBuf> {
    let abs = std::path::absolute(dir).map_err(|e| MediaError::io(dir, e))?;
    if abs.exists() && !abs.is_dir() {
        return Err(MediaError::Invalid(format!(
            "{} is not a folder",
            abs.display()
        )));
    }
    let path = settings_path()
        .ok_or_else(|| MediaError::Invalid("cannot find the config directory".into()))?;
    let mut s = load_settings(&path)?;
    s.library_dir = Some(abs.clone());
    write_atomic(&path, &serde_json::to_vec_pretty(&s)?)?;
    Ok(abs)
}

/// The export folder setting, if set: exports go to
/// `<it>/<name>/<name>.mp4` instead of the project's `.vodsmith/exports`.
/// An unreadable settings file counts as unset.
pub fn exports_root() -> Option<PathBuf> {
    load_settings(&settings_path()?).ok()?.exports_dir
}

/// Stores `dir` (made absolute) as the export folder, or clears the setting
/// with `None`, keeping the other settings. The folder is created when the
/// first export goes there. Returns what is stored.
pub fn set_exports_root(dir: Option<&Path>) -> Result<Option<PathBuf>> {
    let abs = match dir {
        Some(d) => {
            let abs = std::path::absolute(d).map_err(|e| MediaError::io(d, e))?;
            if abs.exists() && !abs.is_dir() {
                return Err(MediaError::Invalid(format!(
                    "{} is not a folder",
                    abs.display()
                )));
            }
            Some(abs)
        }
        None => None,
    };
    let path = settings_path()
        .ok_or_else(|| MediaError::Invalid("cannot find the config directory".into()))?;
    let mut s = load_settings(&path)?;
    s.exports_dir = abs.clone();
    write_atomic(&path, &serde_json::to_vec_pretty(&s)?)?;
    Ok(abs)
}

/// The default export preset's name, if one was chosen. An unreadable
/// settings file counts as unset.
pub fn default_preset() -> Option<String> {
    load_settings(&settings_path()?).ok()?.default_preset
}

/// Stores `name` as the default export preset, or clears it with `None`,
/// keeping the other settings. The name is not checked here (the presets
/// live in the app). Returns what is stored.
pub fn set_default_preset(name: Option<&str>) -> Result<Option<String>> {
    let name = name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(String::from);
    let path = settings_path()
        .ok_or_else(|| MediaError::Invalid("cannot find the config directory".into()))?;
    let mut s = load_settings(&path)?;
    s.default_preset = name.clone();
    write_atomic(&path, &serde_json::to_vec_pretty(&s)?)?;
    Ok(name)
}

/// The default font, if one was chosen. An unreadable settings
/// file counts as none.
pub fn default_font() -> Option<String> {
    load_settings(&settings_path()?).ok()?.font
}

/// Stores the default font (`None` clears it), keeping the other settings.
pub fn set_default_font(font: Option<&str>) -> Result<Option<String>> {
    let font = font
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(String::from);
    let path = settings_path()
        .ok_or_else(|| MediaError::Invalid("cannot find the config directory".into()))?;
    let mut s = load_settings(&path)?;
    s.font = font.clone();
    write_atomic(&path, &serde_json::to_vec_pretty(&s)?)?;
    Ok(font)
}

/// Whether a render that finished well leaves the queue by itself
/// (the default).
pub fn queue_auto_clear() -> bool {
    settings_path()
        .and_then(|p| load_settings(&p).ok())
        .is_none_or(|s| s.queue_keep_finished != Some(true))
}

/// Sets [`queue_auto_clear`], keeping the other settings.
pub fn set_queue_auto_clear(on: bool) -> Result<()> {
    let path = settings_path()
        .ok_or_else(|| MediaError::Invalid("cannot find the config directory".into()))?;
    let mut s = load_settings(&path)?;
    s.queue_keep_finished = (!on).then_some(true);
    write_atomic(&path, &serde_json::to_vec_pretty(&s)?)
}

/// Whether an AppImage build checks for and installs updates by itself
/// (`updates.auto`, on unless turned off). An unreadable settings file
/// counts as on.
pub fn auto_update() -> bool {
    settings_path()
        .and_then(|p| load_settings(&p).ok())
        .is_none_or(|s| s.updates.auto != Some(false))
}

/// Sets [`auto_update`], keeping the other settings.
pub fn set_auto_update(on: bool) -> Result<()> {
    let path = settings_path()
        .ok_or_else(|| MediaError::Invalid("cannot find the config directory".into()))?;
    let mut s = load_settings(&path)?;
    s.updates.auto = Some(on);
    write_atomic(&path, &serde_json::to_vec_pretty(&s)?)
}

/// The raw value of the setting `key` (a block an optional part reads
/// itself, such as `nox`), if set. An unreadable settings file counts as
/// unset.
pub fn setting(key: &str) -> Option<serde_json::Value> {
    let s = load_settings(&settings_path()?).ok()?;
    let v = serde_json::to_value(s).ok()?;
    v.get(key).cloned()
}

/// The global transcript keywords. An unreadable settings file
/// counts as none.
pub fn global_keywords() -> Vec<String> {
    settings_path()
        .and_then(|p| load_settings(&p).ok())
        .map(|s| s.keywords)
        .unwrap_or_default()
}

/// Stores the global transcript keywords, keeping the other settings.
pub fn set_global_keywords(keywords: &[String]) -> Result<Vec<String>> {
    let list = crate::keywords::merged([keywords]);
    let path = settings_path()
        .ok_or_else(|| MediaError::Invalid("cannot find the config directory".into()))?;
    let mut s = load_settings(&path)?;
    s.keywords = list.clone();
    write_atomic(&path, &serde_json::to_vec_pretty(&s)?)?;
    Ok(list)
}

/// The keywords of the project in `project_dir`: the global ones and its
/// series' (`series` id), merged.
pub fn keywords_for(project_dir: &Path, series: Option<&str>) -> Vec<String> {
    let global = global_keywords();
    let own = series
        .and_then(|id| {
            let list = crate::series::SeriesList::for_project(project_dir).ok()?;
            list.get(id).map(|s| s.keywords.clone())
        })
        .unwrap_or_default();
    crate::keywords::merged([&global[..], &own[..]])
}

/// The global default description and tags (`None` and empty when unset or
/// the settings file is unreadable).
pub fn default_description() -> (Option<String>, Vec<String>) {
    settings_path()
        .and_then(|p| load_settings(&p).ok())
        .map(|s| (s.default_description, s.default_tags))
        .unwrap_or_default()
}

/// Stores the global default description (`None` or blank clears it) and
/// tags, keeping the other settings.
pub fn set_default_description(text: Option<&str>, tags: &[String]) -> Result<()> {
    let path = settings_path()
        .ok_or_else(|| MediaError::Invalid("cannot find the config directory".into()))?;
    let mut s = load_settings(&path)?;
    s.default_description = text
        .map(|t| t.trim_end().to_string())
        .filter(|t| !t.trim().is_empty());
    s.default_tags = vodsmith_core::outputs::description::merge_tags([tags]);
    write_atomic(&path, &serde_json::to_vec_pretty(&s)?)
}

/// The description defaults of the project in `project_dir`: its series'
/// (when `meta` has one in this library; a short's video, which has none,
/// takes the series and episode of the episode it was made from) and the
/// global ones.
pub fn description_defaults(
    project_dir: &Path,
    meta: &vodsmith_core::model::VideoMetadata,
) -> vodsmith_core::outputs::description::Defaults {
    let (text, tags) = default_description();
    let mut meta = meta.clone();
    if meta.series.is_none()
        && let Some(src) = crate::videos::short_source(project_dir)
    {
        meta.series = src.series;
        meta.episode = meta.episode.or(src.episode);
    }
    let list = meta
        .series
        .as_ref()
        .and_then(|_| crate::series::SeriesList::for_project(project_dir).ok());
    let series = meta.series.as_deref().and_then(|id| list.as_ref()?.get(id));
    vodsmith_core::outputs::description::Defaults::for_video(series, text.as_deref(), &tags, &meta)
}

/// The YouTube playlist an upload of the project in `project_dir` goes in:
/// its series' `playlist`, or for a short (whose video has no series but
/// was made from an episode) the series' `shorts_playlist`.
pub fn playlist_for(
    project_dir: &Path,
    meta: &vodsmith_core::model::VideoMetadata,
) -> Option<String> {
    let (id, short) = match &meta.series {
        Some(id) => (id.clone(), false),
        None => (crate::videos::short_source(project_dir)?.series?, true),
    };
    let list = crate::series::SeriesList::for_project(project_dir).ok()?;
    let s = list.get(&id)?;
    if short {
        s.shorts_playlist.clone()
    } else {
        s.playlist.clone()
    }
}

/// The YouTube channel (its id in the channel list) the project in
/// `project_dir` uploads to: its own choice, else its series' (for a short
/// made from an episode, that episode's series), else `None` (the default
/// channel).
pub fn youtube_channel_for(
    project_dir: &Path,
    meta: &vodsmith_core::model::VideoMetadata,
) -> Option<String> {
    let own = |c: &Option<String>| {
        c.as_ref()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
    };
    if let Some(c) = own(&meta.youtube_channel) {
        return Some(c);
    }
    let id = match &meta.series {
        Some(id) => id.clone(),
        None => crate::videos::short_source(project_dir)?.series?,
    };
    let list = crate::series::SeriesList::for_project(project_dir).ok()?;
    own(&list.get(&id)?.youtube_channel)
}

/// Writes `bytes` to `path` atomically: temp file next to it, fsync, rename,
/// fsync the directory. Creates the parent directory. The temp file's name
/// is this process's and this call's own, so writers of the same file never
/// share one (the last rename wins whole). The one atomic file write of
/// this crate and the ones above it.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    write_atomic_with(path, |f| std::io::Write::write_all(f, bytes))
}

/// Copies `src` to `dest` the way [`write_atomic`] writes, streaming: a
/// whole video is never held in memory.
pub fn copy_atomic(src: &Path, dest: &Path) -> Result<()> {
    let mut from = std::fs::File::open(src).map_err(|e| MediaError::io(src, e))?;
    write_atomic_with(dest, |to| std::io::copy(&mut from, to).map(drop))
}

/// [`write_atomic`] with the content written by `write` into the (empty,
/// unique) temp file. A failure at any step removes the temp file this call
/// created and leaves `path` as it was.
pub fn write_atomic_with(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<()> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    write_atomic_named(path, write, |name| {
        let mut tmp = std::ffi::OsString::from(".");
        tmp.push(name);
        tmp.push(format!(
            ".{}.{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        tmp
    })
}

/// How many temp names [`write_atomic_with`] tries before it gives up.
const TEMP_TRIES: u32 = 16;

/// [`write_atomic_with`] with the temp file named by `temp_name`, given the
/// file name of `path`.
fn write_atomic_named(
    path: &Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
    mut temp_name: impl FnMut(&std::ffi::OsStr) -> std::ffi::OsString,
) -> Result<()> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    std::fs::create_dir_all(dir).map_err(|e| MediaError::io(dir, e))?;
    // A taken name is someone else's file (a stale one of an earlier process
    // with the same id): another name is tried, and only the file this call
    // created is ever removed.
    let mut tries = 1;
    let (tmp, mut f) = loop {
        let tmp = dir.join(temp_name(path.file_name().unwrap_or_default()));
        match std::fs::File::create_new(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < TEMP_TRIES => {
                tries += 1;
            }
            Err(e) => return Err(MediaError::io(&tmp, e)),
        }
    };
    let written = (|| {
        let io = |e| MediaError::io(&tmp, e);
        write(&mut f).map_err(io)?;
        f.sync_all().map_err(io)?;
        drop(f);
        std::fs::rename(&tmp, path).map_err(|e| MediaError::io(path, e))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Whether `dir` holds no temp file of [`write_atomic`] (tests).
#[cfg(any(test, feature = "testsupport"))]
pub fn no_temp_files(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .unwrap()
        .all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".tmp"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_episode_goes_in_its_series_playlist() {
        let t = tempfile::tempdir().unwrap();
        let series = t.path().join("soh");
        let ep = series.join("episodes/ep001");
        std::fs::create_dir_all(&ep).unwrap();
        std::fs::write(
            crate::series::series_file(&series),
            r#"{"id":"soh","name":"Spirit of Brightvale","playlist":"PLsoh","shorts_playlist":"PLshorts"}"#,
        )
        .unwrap();
        let mut meta = vodsmith_core::model::VideoMetadata {
            series: Some("soh".into()),
            ..Default::default()
        };
        assert_eq!(playlist_for(&ep, &meta).as_deref(), Some("PLsoh"));
        meta.series = Some("other".into());
        assert_eq!(playlist_for(&ep, &meta), None, "a series it cannot find");
        meta.series = None;
        assert_eq!(playlist_for(&ep, &meta), None, "no series and not a short");
    }

    #[test]
    fn an_episode_uploads_to_its_own_or_its_series_channel() {
        let t = tempfile::tempdir().unwrap();
        let series = t.path().join("soh");
        let ep = series.join("episodes/ep001");
        std::fs::create_dir_all(&ep).unwrap();
        std::fs::write(
            crate::series::series_file(&series),
            r#"{"id":"soh","name":"Spirit of Brightvale","youtube_channel":"second"}"#,
        )
        .unwrap();
        let mut meta = vodsmith_core::model::VideoMetadata {
            series: Some("soh".into()),
            ..Default::default()
        };
        assert_eq!(youtube_channel_for(&ep, &meta).as_deref(), Some("second"));
        meta.youtube_channel = Some("main".into());
        assert_eq!(youtube_channel_for(&ep, &meta).as_deref(), Some("main"));
        meta.youtube_channel = Some("  ".into());
        meta.series = Some("other".into());
        assert_eq!(youtube_channel_for(&ep, &meta), None, "blank and no series");
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a/b.json");
        write_atomic(&p, b"1").unwrap();
        write_atomic(&p, b"2").unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"2");
        let names: Vec<_> = std::fs::read_dir(t.path().join("a"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec!["b.json"], "no temp file left");
        // Writers at the same time each finish whole.
        let threads: Vec<_> = (0..8u8)
            .map(|i| {
                let p = p.clone();
                std::thread::spawn(move || write_atomic(&p, &vec![b'0' + i; 4096]).unwrap())
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let got = std::fs::read(&p).unwrap();
        assert!(got.len() == 4096 && got.iter().all(|b| *b == got[0]));
    }

    #[test]
    fn atomic_copy_and_a_failed_write_leave_no_temp() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("src.bin");
        std::fs::write(&src, b"video").unwrap();
        let dest = t.path().join("out/copy.bin");
        copy_atomic(&src, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"video");
        let err = write_atomic_with(&dest, |_| Err(std::io::Error::other("boom")));
        assert!(err.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"video", "target untouched");
        let names: Vec<_> = std::fs::read_dir(t.path().join("out"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec!["copy.bin"], "no temp file left");
        assert!(copy_atomic(&t.path().join("missing"), &dest).is_err());
    }

    /// Temp names for [`write_atomic_named`], in order, then the last one
    /// again.
    fn names(list: &[&str]) -> impl FnMut(&std::ffi::OsStr) -> std::ffi::OsString {
        let list: Vec<String> = list.iter().map(|s| s.to_string()).collect();
        let mut i = 0;
        move |_| {
            let n = list[i.min(list.len() - 1)].clone();
            i += 1;
            n.into()
        }
    }

    #[test]
    fn a_taken_temp_name_is_left_alone_and_another_is_used() {
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().join("b.json");
        let taken = t.path().join("taken.tmp");
        std::fs::write(&taken, b"someone else's").unwrap();
        let write = |f: &mut std::fs::File| std::io::Write::write_all(f, b"new");
        write_atomic_named(&dest, write, names(&["taken.tmp", "free.tmp"])).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert_eq!(std::fs::read(&taken).unwrap(), b"someone else's");
        assert!(!t.path().join("free.tmp").exists());
        // Every name taken: it gives up, and still removes nothing.
        let err = write_atomic_named(&dest, write, names(&["taken.tmp"]));
        assert!(err.is_err());
        assert_eq!(std::fs::read(&taken).unwrap(), b"someone else's");
        assert_eq!(std::fs::read(&dest).unwrap(), b"new", "target untouched");
    }

    #[test]
    fn a_failed_write_removes_only_its_own_temp_file() {
        let t = tempfile::tempdir().unwrap();
        let dest = t.path().join("b.json");
        std::fs::write(&dest, b"old").unwrap();
        let fail = |_: &mut std::fs::File| Err(std::io::Error::other("boom"));
        assert!(write_atomic_with(&dest, fail).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"old", "target untouched");
        assert!(no_temp_files(t.path()), "no temp file left");
        // After a taken name: the file it made instead is the one removed.
        let taken = t.path().join("taken.tmp");
        std::fs::write(&taken, b"someone else's").unwrap();
        let err = write_atomic_named(&dest, fail, names(&["taken.tmp", "mine.tmp"]));
        assert!(err.is_err());
        assert!(!t.path().join("mine.tmp").exists(), "its own temp removed");
        assert_eq!(std::fs::read(&taken).unwrap(), b"someone else's");
        assert_eq!(std::fs::read(&dest).unwrap(), b"old", "target untouched");
    }

    #[test]
    fn settings_round_trip_keeps_unknown_default() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("settings.json");
        assert!(load_settings(&p).unwrap().library_dir.is_none());
        std::fs::write(&p, r#"{"library_dir":"/x/y","other":1}"#).unwrap();
        assert_eq!(
            load_settings(&p).unwrap().library_dir,
            Some(PathBuf::from("/x/y"))
        );
        // A block this build does not know (an optional feature's) survives
        // a write of the others.
        std::fs::write(&p, r#"{"library_dir":"/x/y","nox":{"board":"B"}}"#).unwrap();
        let mut s = load_settings(&p).unwrap();
        s.font = Some("Sans".into());
        let back: serde_json::Value = serde_json::to_value(&s).unwrap();
        assert_eq!(back["nox"]["board"], "B");
        assert_eq!(back["font"], "Sans");
    }

    #[test]
    fn automatic_updates_are_on_unless_turned_off() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("settings.json");
        assert_eq!(load_settings(&p).unwrap().updates.auto, None);
        std::fs::write(&p, r#"{"updates":{"auto":false}}"#).unwrap();
        assert_eq!(load_settings(&p).unwrap().updates.auto, Some(false));
        // Unset is not written.
        let back = serde_json::to_value(UserSettings::default()).unwrap();
        assert!(back.get("updates").is_none(), "{back}");
        // The setting round-trips through the real file.
        assert!(auto_update());
        set_auto_update(false).unwrap();
        assert!(!auto_update());
        let raw = setting("updates").unwrap();
        assert_eq!(raw["auto"], false);
        set_auto_update(true).unwrap();
        assert!(auto_update());
    }

    #[test]
    fn the_export_folder_is_kept_beside_the_library() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("settings.json");
        std::fs::write(&p, r#"{"library_dir":"/x/y","exports_dir":"/r"}"#).unwrap();
        let s = load_settings(&p).unwrap();
        assert_eq!(s.exports_dir, Some(PathBuf::from("/r")));
        assert_eq!(s.library_dir, Some(PathBuf::from("/x/y")));
    }

    #[test]
    fn the_default_library_is_isolated_in_tests() {
        let d = default_library_dir().unwrap();
        assert!(d.starts_with(crate::dirs::test_root().unwrap()), "{d:?}");
    }
}
