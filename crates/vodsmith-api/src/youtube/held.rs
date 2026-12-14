//! Uploads waiting for the next quota day (`youtube-held.json`).
//!
//! When today's quota cannot take an upload, the editor holds it here
//! instead of failing it, and starts it once the quota has reset. The list
//! is saved so a held upload still goes up after the editor was closed and
//! opened again.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{YtError, quota, write_private};

/// How long after the quota reset a held upload starts: the reset is
/// computed here, so a little slack keeps a clock that is slightly off from
/// starting it just before YouTube's day turns.
pub const MARGIN_SECS: i64 = 120;

/// One upload waiting for the quota.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    /// The project folder.
    pub dir: PathBuf,
    /// `My Series #4`, for the toasts.
    pub label: String,
    /// Upload without a publish time (the render queue's "Upload when
    /// done"); otherwise a release date becomes the publish time.
    #[serde(default)]
    pub unscheduled: bool,
    /// Unix seconds from which it may start.
    pub until: i64,
}

impl Held {
    /// Held until just after the next quota reset after `now`.
    pub fn new(dir: PathBuf, label: String, unscheduled: bool, now: i64) -> Held {
        Held {
            dir,
            label,
            unscheduled,
            until: quota::next_reset(now) + MARGIN_SECS,
        }
    }

    /// Its start time in local time, `Sun 02:02` style.
    pub fn until_local(&self) -> String {
        quota::local_text(self.until)
    }
}

#[derive(Default, Serialize, Deserialize)]
struct HeldFile {
    #[serde(default)]
    uploads: Vec<Held>,
}

/// The held uploads, oldest first; none when the file is missing or
/// unreadable.
pub fn load(path: &Path) -> Vec<Held> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<HeldFile>(&b).ok())
        .map(|f| f.uploads)
        .unwrap_or_default()
}

/// Saves `uploads` (an empty list removes the file).
pub fn save(path: &Path, uploads: &[Held]) -> Result<(), YtError> {
    if uploads.is_empty() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(YtError::Invalid(format!("{}: {e}", path.display()))),
        };
    }
    let file = HeldFile {
        uploads: uploads.to_vec(),
    };
    let bytes = serde_json::to_vec_pretty(&file).map_err(|e| YtError::Invalid(e.to_string()))?;
    write_private(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_uploads_are_saved_and_wait_for_the_reset() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("youtube-held.json");
        assert!(load(&path).is_empty());

        // 2026-11-07 12:00 UTC (04:00 Pacific): the quota resets at midnight
        // Pacific, 2026-11-08 08:00 UTC.
        let now = 1_794_052_800;
        let h = Held::new("/v/demo/ep004".into(), "DEMO #4".into(), true, now);
        assert_eq!(h.until, 1_794_124_800 + MARGIN_SECS);

        let manual = Held::new("/v/soh/ep009".into(), "SOH #9".into(), false, now);
        save(&path, &[h.clone(), manual.clone()]).unwrap();
        assert_eq!(load(&path), [h, manual]);

        save(&path, &[]).unwrap();
        assert!(!path.exists(), "an empty list removes the file");
        save(&path, &[]).unwrap();
    }
}
