//! The Nox board sync (`nox` feature): what the open project tells its
//! card and the edits the card hands back.

use super::*;

/// What the Nox sync last saw of the open project.
pub(super) struct NoxSeen {
    dir: PathBuf,
    /// The revision when it was opened: the first change after is an edit.
    revision: u64,
    editing_sent: bool,
    metadata: vodsmith_core::model::VideoMetadata,
    thumb: Option<(PathBuf, u64)>,
    thumb_checked: Instant,
}

impl VodsmithApp {
    /// Tells the Nox sync what happened to the open project:
    /// opened (bring the card up to date), first edited (Editing), its
    /// title, description, summary or release date changed, a new
    /// thumbnail; and applies what its card gave it (release date,
    /// subtitle). Nothing when the sync is off; not built without the `nox`
    /// feature.
    pub(super) fn nox_events(&mut self) {
        use vodsmith_api::nox::rules::Stage;
        use vodsmith_api::nox::sync::Event;
        use vodsmith_api::nox::worker::{global, notify};
        use vodsmith_api::youtube::upload::latest_thumbnail;
        let Some(open) = self.open.as_ref() else {
            self.nox_seen = None;
            return;
        };
        let Some(worker) = global() else {
            return;
        };
        let dir = open.doc.dir().to_path_buf();
        let p = open.doc.snapshot().clone();
        let fresh = self.nox_seen.as_ref().is_none_or(|s| s.dir != dir);
        if fresh {
            notify(&dir, Event::Refresh);
            self.nox_seen = Some(NoxSeen {
                dir: dir.clone(),
                revision: p.revision,
                editing_sent: false,
                metadata: p.metadata.clone(),
                thumb: latest_thumbnail(&dir),
                thumb_checked: Instant::now(),
            });
        }
        let seen = self.nox_seen.as_mut().expect("set above");
        if !seen.editing_sent && p.revision != seen.revision {
            seen.editing_sent = true;
            notify(&dir, Event::Stage(Stage::Editing));
        }
        if p.metadata != seen.metadata {
            seen.metadata = p.metadata.clone();
            notify(&dir, Event::Refresh);
        }
        if seen.thumb_checked.elapsed() >= Duration::from_secs(10) {
            seen.thumb_checked = Instant::now();
            let now = latest_thumbnail(&dir);
            if now != seen.thumb {
                seen.thumb = now;
                notify(&dir, Event::Refresh);
            }
        }
        for cmd in worker.take_edits_for(&dir) {
            self.edit(cmd);
        }
    }
}
