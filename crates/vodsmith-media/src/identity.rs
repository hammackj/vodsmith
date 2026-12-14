//! Durable asset identity.
//!
//! New assets get their keys and recording start in [`crate::ingest::prepare`].
//! Projects from before schema 6 have neither; [`fill_identity`] is the
//! one-time step that adds them when such a project is opened for writing.
//! After that, nothing recomputes the keys from a file.

use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, RecordedSource, RecordedStart};
use vodsmith_core::session::{ProjectSession, SessionError};

use crate::cache::file_keys;
use crate::logevents::estimate_anchor_for_file;

/// What [`fill_identity`] did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FillReport {
    /// Assets that gained at least one field.
    pub filled: usize,
    /// Assets that still lack a field because their file is missing or no
    /// longer the file that was added.
    pub skipped: usize,
}

/// Fills `content_key`, `size` and `recorded_start` for assets that lack them, as one
/// `Batch` of `SetAssetIdentity` commands by `user` (one undo step).
///
/// A file is only trusted when its cache key (size + mtime + content) still
/// equals the stored one, i.e. it is the file that was added. Otherwise the
/// content key is not taken (it could belong to another file), and a start
/// derived from the mtime is not taken either (a copy resets it); the OBS file
/// name and container creation time do not depend on the mtime and are kept.
/// Assets with a missing file stay `None` and behave as before.
///
/// Call it on a writable session only (a read-only one fails with
/// `ReadOnly` when there is something to fill). Nothing is executed, saved or
/// journaled when there is nothing to fill.
pub fn fill_identity(session: &mut ProjectSession) -> Result<FillReport, SessionError> {
    let mut report = FillReport::default();
    let mut commands = Vec::new();
    for a in &session.project().assets {
        if a.content_key.is_some() && a.recorded_start.is_some() && a.size.is_some() {
            continue;
        }
        let mut content_key = a.content_key.clone();
        let mut recorded_start = a.recorded_start;
        let mut size = a.size;
        if a.path.is_file() {
            match file_keys(&a.path) {
                Ok((cache_key, content)) => {
                    let unchanged = cache_key == a.cache_key;
                    if unchanged && content_key.is_none() {
                        content_key = Some(content);
                    }
                    if unchanged && size.is_none() {
                        size = std::fs::metadata(&a.path).ok().map(|m| m.len());
                    }
                    if recorded_start.is_none() {
                        recorded_start =
                            estimate_anchor_for_file(&a.path, a.recorded_at.as_deref(), a.duration)
                                .map(Into::into)
                                .filter(|s: &RecordedStart| {
                                    unchanged || s.source != RecordedSource::MtimeMinusDuration
                                });
                    }
                }
                Err(e) => tracing::warn!("identity of {}: {e}", a.path.display()),
            }
        }
        if content_key.is_none() || recorded_start.is_none() || size.is_none() {
            report.skipped += 1;
        }
        if content_key != a.content_key || recorded_start != a.recorded_start || size != a.size {
            report.filled += 1;
            commands.push(EditCommand::SetAssetIdentity {
                id: a.id,
                content_key,
                recorded_start,
                size,
            });
        }
    }
    if commands.is_empty() {
        return Ok(report);
    }
    session.execute(EditCommand::Batch { commands }, Author::User, None, None)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    fn test_asset(id: u64) -> vodsmith_core::model::Asset {
        vodsmith_core::model::Asset {
            id: vodsmith_core::model::AssetId(id),
            path: "/x.mkv".into(),
            cache_key: "k".into(),
            duration: vodsmith_core::time::Ns(60_000_000_000),
            video: None,
            audio: vec![],
            recorded_at: None,
            content_key: None,
            size: None,
            recorded_start: None,
        }
    }

    use super::*;
    use crate::cache::file_keys;
    use std::fs::File;
    use std::time::{Duration, SystemTime};
    use vodsmith_core::model::AssetId;
    use vodsmith_core::model::{Asset, ProjectSettings};
    use vodsmith_core::time::FrameRate;

    const GAME: AssetId = AssetId(5);

    fn session_with(dir: &std::path::Path, assets: Vec<Asset>) -> ProjectSession {
        let mut s = ProjectSession::create(
            dir.join("proj"),
            ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080),
        )
        .unwrap();
        for a in assets {
            s.execute(EditCommand::AddAsset { asset: a }, Author::User, None, None)
                .unwrap();
        }
        s
    }

    fn old_asset(path: &std::path::Path) -> Asset {
        let mut a = test_asset(5);
        a.path = path.to_path_buf();
        a.cache_key = file_keys(path).unwrap().0;
        a.recorded_at = None;
        a
    }

    #[test]
    fn fills_present_files_as_one_undoable_step() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("2026-10-22 21-14-03.mkv");
        std::fs::write(&file, vec![5u8; 4096]).unwrap();
        let mut s = session_with(d.path(), vec![old_asset(&file)]);
        let depth = s.stack().undo_steps();
        let rev = s.revision();

        let r = fill_identity(&mut s).unwrap();
        assert_eq!(
            r,
            FillReport {
                filled: 1,
                skipped: 0
            }
        );
        let a = s.project().asset(GAME).unwrap().clone();
        assert_eq!(a.content_key, Some(file_keys(&file).unwrap().1));
        assert_eq!(a.size, Some(4096));
        assert_eq!(
            a.recorded_start.unwrap().source,
            RecordedSource::ObsFilename
        );
        assert_eq!(s.stack().undo_steps(), depth + 1);
        assert_eq!(s.revision(), rev + 1);

        // Done once: a second call changes nothing.
        assert_eq!(fill_identity(&mut s).unwrap(), FillReport::default());
        assert_eq!(s.revision(), rev + 1);

        // Undo puts the empty fields back.
        s.undo().unwrap();
        assert_eq!(s.project().asset(GAME).unwrap().content_key, None);
        assert_eq!(s.project().asset(GAME).unwrap().size, None);
    }

    #[test]
    fn missing_or_changed_files_stay_empty() {
        let d = tempfile::tempdir().unwrap();
        let gone = d.path().join("gone.mkv");
        std::fs::write(&gone, vec![1u8; 100]).unwrap();
        let a = old_asset(&gone);
        std::fs::remove_file(&gone).unwrap();
        let mut s = session_with(d.path(), vec![a]);
        let rev = s.revision();
        let r = fill_identity(&mut s).unwrap();
        assert_eq!(
            r,
            FillReport {
                filled: 0,
                skipped: 1
            }
        );
        assert_eq!(s.revision(), rev); // nothing executed, nothing saved

        // A file touched since it was added: no content key, no mtime start.
        let moved = d.path().join("moved.mkv");
        std::fs::write(&moved, vec![1u8; 100]).unwrap();
        let mut s = session_with(&d.path().join("other"), vec![old_asset(&moved)]);
        File::options()
            .write(true)
            .open(&moved)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(600))
            .unwrap();
        let r = fill_identity(&mut s).unwrap();
        assert_eq!(r.filled, 0);
        let a = s.project().asset(GAME).unwrap();
        assert!(a.content_key.is_none() && a.recorded_start.is_none() && a.size.is_none());
    }
}
