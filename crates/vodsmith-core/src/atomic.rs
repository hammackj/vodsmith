//! The one atomic file write used by this crate (project file, journal
//! compaction, lock file): write a temp file, fsync it, rename it over the
//! target, fsync the directory. A crash at any point leaves either the old
//! or the new file, never a truncated one.
//!
//! Callers name the temp file: each of them writes only while holding the
//! project lock, so a fixed name next to the target cannot collide.

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

/// A failed step and the path it failed on, for the caller's error type.
pub(crate) type Failed = (PathBuf, std::io::Error);

fn at(path: &Path) -> impl FnOnce(std::io::Error) -> Failed + '_ {
    move |e| (path.to_path_buf(), e)
}

/// Writes `bytes` to `target` via `tmp` (same directory), atomically.
pub(crate) fn write_atomic(target: &Path, tmp: &Path, bytes: &[u8]) -> Result<(), Failed> {
    write_synced(tmp, bytes)?;
    commit(tmp, target)
}

/// First half of [`write_atomic`]: `tmp` holds all of `bytes` and is synced;
/// `target` is untouched. A failed write removes the partial temp file.
pub(crate) fn write_synced(tmp: &Path, bytes: &[u8]) -> Result<(), Failed> {
    let mut f = File::create(tmp).map_err(at(tmp))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    if let Err(e) = written {
        drop(f);
        let _ = fs::remove_file(tmp);
        return Err((tmp.to_path_buf(), e));
    }
    Ok(())
}

/// Second half of [`write_atomic`]: renames `tmp` over `target` and syncs
/// the directory so the rename itself survives a crash. A failed rename
/// removes the temp file.
pub(crate) fn commit(tmp: &Path, target: &Path) -> Result<(), Failed> {
    if let Err(e) = fs::rename(tmp, target) {
        let _ = fs::remove_file(tmp);
        return Err((target.to_path_buf(), e));
    }
    sync_dir(target.parent().unwrap_or(Path::new(".")))
}

/// Fsyncs a directory, making renames and new entries in it durable.
pub(crate) fn sync_dir(dir: &Path) -> Result<(), Failed> {
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    File::open(dir).and_then(|d| d.sync_all()).map_err(at(dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_the_target_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let (target, tmp) = (dir.path().join("a.json"), dir.path().join("a.json.tmp"));
        fs::write(&target, b"old").unwrap();
        write_atomic(&target, &tmp, b"new").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert!(!tmp.exists());
    }

    #[test]
    fn a_failed_rename_leaves_the_target_alone() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("a.tmp");
        // A non-empty directory cannot be replaced by a file.
        let target = dir.path().join("taken");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("x"), b"x").unwrap();
        let (path, _) = write_atomic(&target, &tmp, b"new").unwrap_err();
        assert_eq!(path, target);
        assert!(target.is_dir());
        assert!(!tmp.exists());
    }

    #[test]
    fn an_unwritable_temp_path_reports_it() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("missing/a.tmp");
        let (path, _) = write_atomic(&dir.path().join("a"), &tmp, b"x").unwrap_err();
        assert_eq!(path, tmp);
    }
}
