//! The per-user folders VODsmith reads and writes: config, data, cache and
//! runtime, and whether it may talk to the desktop (notifications, opening
//! programs and the browser).
//!
//! In order: a test that called [`isolate_for_tests`] gets folders under one
//! temporary folder per process; else `$VODSMITH_CONFIG_DIR` (config only);
//! else the XDG folders (`~/.config/vodsmith`, `~/.local/share/vodsmith`,
//! `~/.cache/vodsmith`, `$XDG_RUNTIME_DIR/vodsmith`).
//!
//! The app was called Cutline before. The first time a process needs the
//! XDG config or data folder and only the old one (`~/.config/cutline`,
//! `~/.local/share/cutline`) exists as a real folder, it is renamed to the
//! new name and a `cutline -> vodsmith` link is left behind, so an older
//! build still running finds it ([`adopt_legacy`]). If the rename fails the
//! old folder is used as it is. `$VODSMITH_CONFIG_DIR` and isolated tests
//! skip this; the cache starts empty and is never moved.
//!
//! `$VODSMITH_NO_DESKTOP` (any value) turns the desktop off: no
//! `notify-send`, `xdg-open` or programs started. The test harnesses set
//! it for the binary they run; isolated tests never reach the desktop
//! either.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static TEST_ROOT: OnceLock<PathBuf> = OnceLock::new();

const TEST_PREFIX: &str = "vodsmith-test-";

/// Points this process's config, cache and runtime folders (and the default
/// library) at a fresh temporary folder, and turns the desktop off; for
/// in-process tests, which cannot change the environment safely. Idempotent:
/// every caller in the process shares the folder, which is removed by the
/// next test run once this process has gone. Returns it.
pub fn isolate_for_tests() -> &'static Path {
    TEST_ROOT.get_or_init(|| {
        let tmp = std::env::temp_dir();
        remove_stale_test_roots(&tmp);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let root = tmp.join(format!("{TEST_PREFIX}{}-{nanos}", std::process::id()));
        for sub in ["config", "data", "cache", "runtime", "library"] {
            let d = root.join(sub);
            std::fs::create_dir_all(&d)
                .unwrap_or_else(|e| panic!("cannot create {}: {e}", d.display()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700));
        }
        root
    })
}

/// Removes the folders of earlier test processes that are gone.
fn remove_stale_test_roots(tmp: &Path) {
    let Ok(rd) = std::fs::read_dir(tmp) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix(TEST_PREFIX))
            .and_then(|rest| rest.split('-').next())
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        let mine = e.metadata().is_ok_and(|m| m.is_dir() && is_owned_by_me(&m));
        if mine && !Path::new("/proc").join(pid.to_string()).exists() {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

#[cfg(unix)]
fn is_owned_by_me(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|me| me.uid() == m.uid())
}

#[cfg(not(unix))]
fn is_owned_by_me(_: &std::fs::Metadata) -> bool {
    false
}

/// The folder [`isolate_for_tests`] made, when this process called it
/// (always, in this crate's own unit tests).
pub fn test_root() -> Option<&'static Path> {
    if cfg!(test) {
        return Some(isolate_for_tests());
    }
    TEST_ROOT.get().map(PathBuf::as_path)
}

/// The folder name under each XDG folder.
const NAME: &str = "vodsmith";
/// The folder name before the rename to VODsmith.
const LEGACY_NAME: &str = "cutline";

fn project_dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", NAME)
}

fn config_override() -> Option<PathBuf> {
    std::env::var_os("VODSMITH_CONFIG_DIR")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// The XDG config folder, after the one-time move from the legacy name
/// (not when `$VODSMITH_CONFIG_DIR` is set: then an old folder is only
/// read, never moved).
fn xdg_config_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let new = project_dirs()?.config_dir().to_owned();
        Some(adopt_legacy(&new, config_override().is_none()))
    })
    .clone()
}

/// The XDG data folder, after the one-time move from the legacy name.
fn xdg_data_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let new = project_dirs()?.data_dir().to_owned();
        Some(adopt_legacy(&new, true))
    })
    .clone()
}

/// The data folder as it is now, without moving a legacy one: for test
/// harnesses that hand the user's downloaded models to the binary they run.
pub fn peek_data_dir() -> Option<PathBuf> {
    if let Some(root) = test_root() {
        return Some(root.join("data"));
    }
    Some(adopt_legacy(project_dirs()?.data_dir(), false))
}

/// Moves the pre-rename config and data folders to their new names now,
/// if that is still to do. Done anyway the first time either folder is
/// asked for; the editor calls this before eframe reads its own state from
/// the data folder.
pub fn migrate_legacy() {
    if test_root().is_none() {
        let _ = xdg_config_dir();
        let _ = xdg_data_dir();
    }
}

/// Which of `new` and its legacy sibling (`<parent>/cutline`) to use, moving
/// the legacy one over first when `may_move`:
/// - `new` exists (or is a link): `new`, nothing touched;
/// - the legacy folder is missing or a link (already moved, or the user's
///   own link): `new`;
/// - else, with `may_move`, it is renamed to `new` and a relative link
///   `cutline -> vodsmith` takes its place; if the rename fails (or without
///   `may_move`) the legacy folder is used where it is.
pub fn adopt_legacy(new: &Path, may_move: bool) -> PathBuf {
    let Some(old) = new.parent().map(|p| p.join(LEGACY_NAME)) else {
        return new.to_path_buf();
    };
    if new.symlink_metadata().is_ok() {
        return new.to_path_buf();
    }
    if !old.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return new.to_path_buf();
    }
    if !may_move {
        return old;
    }
    match std::fs::rename(&old, new) {
        Ok(()) => {
            tracing::info!("moved {} to {}", old.display(), new.display());
            #[cfg(unix)]
            if let Err(e) = std::os::unix::fs::symlink(NAME, &old) {
                tracing::warn!("cannot link {} to {}: {e}", old.display(), new.display());
            }
            new.to_path_buf()
        }
        Err(e) => {
            tracing::warn!(
                "cannot move {} to {}: {e}; using {}",
                old.display(),
                new.display(),
                old.display()
            );
            old
        }
    }
}

/// `$VODSMITH_CONFIG_DIR`, else the platform config dir (`~/.config/vodsmith`).
pub fn config_dir() -> Option<PathBuf> {
    if let Some(root) = test_root() {
        return Some(root.join("config"));
    }
    if let Some(dir) = config_override() {
        return Some(dir);
    }
    xdg_config_dir()
}

/// The platform config dir (`$XDG_CONFIG_HOME/vodsmith`) even when
/// `$VODSMITH_CONFIG_DIR` is set: where the export presets have always been
/// read from.
pub fn platform_config_dir() -> Option<PathBuf> {
    if let Some(root) = test_root() {
        return Some(root.join("config"));
    }
    xdg_config_dir()
}

/// `~/.local/share/vodsmith` (`$XDG_DATA_HOME/vodsmith`): the whisper
/// models, and the editor's window state (eframe keeps it here too).
pub fn data_dir() -> Option<PathBuf> {
    if let Some(root) = test_root() {
        return Some(root.join("data"));
    }
    xdg_data_dir()
}

/// `~/.cache/vodsmith` (`$XDG_CACHE_HOME/vodsmith`).
pub fn cache_dir() -> Option<PathBuf> {
    if let Some(root) = test_root() {
        return Some(root.join("cache"));
    }
    project_dirs().map(|d| d.cache_dir().to_owned())
}

/// `$XDG_RUNTIME_DIR/vodsmith`, else the config folder.
pub fn runtime_dir() -> Option<PathBuf> {
    if let Some(root) = test_root() {
        return Some(root.join("runtime"));
    }
    let dirs = project_dirs()?;
    Some(
        dirs.runtime_dir()
            .map_or_else(|| dirs.config_dir().to_path_buf(), Path::to_path_buf),
    )
}

/// The library folder used when none is set: `~/Videos/VODsmith` (nothing
/// is moved from the old `~/Videos/Cutline`), or the
/// isolated test folder's.
pub fn default_library_dir() -> Option<PathBuf> {
    if let Some(root) = test_root() {
        return Some(root.join("library"));
    }
    let dirs = directories::UserDirs::new()?;
    let videos = dirs
        .video_dir()
        .map_or_else(|| dirs.home_dir().join("Videos"), Path::to_path_buf);
    Some(videos.join("VODsmith"))
}

/// Whether VODsmith may show notifications and start programs: not under
/// `$VODSMITH_NO_DESKTOP` and not in an isolated test.
pub fn desktop_allowed() -> bool {
    test_root().is_none() && std::env::var_os("VODSMITH_NO_DESKTOP").is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_folders_are_under_one_temp_folder() {
        let root = isolate_for_tests();
        assert!(root.starts_with(std::env::temp_dir()));
        assert_eq!(config_dir().unwrap(), root.join("config"));
        assert_eq!(cache_dir().unwrap(), root.join("cache"));
        assert_eq!(data_dir().unwrap(), root.join("data"));
        assert_eq!(runtime_dir().unwrap(), root.join("runtime"));
        assert_eq!(default_library_dir().unwrap(), root.join("library"));
        assert!(root.join("runtime").is_dir());
        assert!(!desktop_allowed());
        assert_eq!(isolate_for_tests(), root, "one folder per process");
    }

    fn legacy_setup() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let (new, old) = (t.path().join("vodsmith"), t.path().join("cutline"));
        (t, new, old)
    }

    #[test]
    fn a_legacy_folder_is_moved_and_linked() {
        let (_t, new, old) = legacy_setup();
        std::fs::create_dir_all(old.join("render-queue")).unwrap();
        std::fs::write(old.join("settings.json"), "{}").unwrap();
        assert_eq!(adopt_legacy(&new, true), new);
        assert_eq!(std::fs::read(new.join("settings.json")).unwrap(), b"{}");
        assert!(new.join("render-queue").is_dir());
        // The old name is now a link to the new folder, for older builds.
        assert!(old.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_link(&old).unwrap(), Path::new("vodsmith"));
        assert!(old.join("settings.json").is_file());
        // Once is enough: the next process leaves everything alone.
        assert_eq!(adopt_legacy(&new, true), new);
        assert!(new.symlink_metadata().unwrap().is_dir());
    }

    #[test]
    fn an_existing_new_folder_is_left_alone() {
        let (_t, new, old) = legacy_setup();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("settings.json"), "old").unwrap();
        assert_eq!(adopt_legacy(&new, true), new);
        assert!(!new.join("settings.json").exists());
        assert!(old.symlink_metadata().unwrap().is_dir(), "not touched");
    }

    #[test]
    fn a_legacy_link_or_nothing_is_not_moved() {
        let (t, new, old) = legacy_setup();
        assert_eq!(adopt_legacy(&new, true), new, "no folders at all");
        assert!(!new.exists() && !old.exists());
        let elsewhere = t.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &old).unwrap();
        assert_eq!(adopt_legacy(&new, true), new);
        assert!(!new.exists(), "a link is not moved");
        assert_eq!(std::fs::read_link(&old).unwrap(), elsewhere);
    }

    #[test]
    fn without_may_move_the_legacy_folder_is_used_in_place() {
        let (_t, new, old) = legacy_setup();
        std::fs::create_dir_all(&old).unwrap();
        assert_eq!(adopt_legacy(&new, false), old);
        assert!(!new.exists());
        assert!(old.symlink_metadata().unwrap().is_dir());
    }

    #[test]
    fn a_failed_move_falls_back_to_the_legacy_folder() {
        use std::os::unix::fs::PermissionsExt;
        let (t, new, old) = legacy_setup();
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("settings.json"), "{}").unwrap();
        // A read-only parent: the rename cannot happen.
        let ro = std::fs::Permissions::from_mode(0o555);
        std::fs::set_permissions(t.path(), ro).unwrap();
        let got = adopt_legacy(&new, true);
        std::fs::set_permissions(t.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        if std::fs::metadata(&old).is_ok_and(|m| m.is_dir()) && !new.exists() {
            assert_eq!(got, old);
            assert!(old.join("settings.json").is_file());
        } else {
            // Running with privileges that ignore the mode: it moved.
            assert_eq!(got, new);
        }
    }
}
