//! Where the rest of VODsmith tells the optional Nox board sync (the
//! `nox` cargo feature) what happened to a video. Without the feature
//! every function here does nothing, so the callers need no `cfg` of their
//! own.

use std::path::Path;

/// How far a video got, as the board cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Made, or recordings added.
    ReadyToEdit,
    /// Edited in the editor.
    Editing,
    /// An export started.
    Processing,
}

/// The video in `dir` reached `stage` (its card moves there, in the
/// background).
pub fn stage(dir: &Path, stage: Stage) {
    #[cfg(feature = "nox")]
    crate::nox::worker::notify(dir, crate::nox::sync::Event::Stage(stage));
    #[cfg(not(feature = "nox"))]
    let _ = (dir, stage);
}

/// Something about the video in `dir` changed: its card is brought up to
/// date in the background.
pub fn refresh(dir: &Path) {
    #[cfg(feature = "nox")]
    crate::nox::worker::notify(dir, crate::nox::sync::Event::Refresh);
    #[cfg(not(feature = "nox"))]
    let _ = dir;
}

/// An export of the video in `dir` finished: `comment` (only made when the
/// sync is on) goes on its card in the background.
pub fn exported(dir: &Path, comment: impl FnOnce() -> String) {
    #[cfg(feature = "nox")]
    if crate::nox::worker::global().is_some() {
        crate::nox::worker::notify(dir, crate::nox::sync::Event::Exported(comment()));
    }
    #[cfg(not(feature = "nox"))]
    let _ = (dir, comment);
}

/// Waits (up to 30 s) for the background sync to send what it was given:
/// for commands that exit right after.
pub fn flush() {
    #[cfg(feature = "nox")]
    crate::nox::worker::flush();
}

/// Comments `text` on the card of the video in `dir` now, when it has one
/// and the sync is set up. The error is only worth a warning.
pub fn comment(dir: &Path, text: &str) -> Result<(), String> {
    #[cfg(feature = "nox")]
    {
        let card = crate::nox::sync::load_state(dir).card_id;
        if card.is_empty() {
            return Ok(());
        }
        if let Some(c) = crate::nox::connect_default() {
            c.and_then(|c| c.comment(&card, text))
                .map_err(|e| e.to_string())?;
        }
    }
    #[cfg(not(feature = "nox"))]
    let _ = (dir, text);
    Ok(())
}

/// After the video in `dir` went up to YouTube: `comment` on its card, and
/// the card waits for scheduling (`nox::sync::uploaded`). Now,
/// not in the background. The error is only worth a warning.
pub fn uploaded(dir: &Path, comment: &str) -> Result<(), String> {
    #[cfg(feature = "nox")]
    crate::nox::sync::uploaded(dir, comment).map_err(|e| e.to_string())?;
    #[cfg(not(feature = "nox"))]
    let _ = (dir, comment);
    Ok(())
}

/// Brings the card of the video in `dir` up to date now (not in the
/// background), when the sync is set up. The error is only worth a
/// warning.
pub fn sync_now(dir: &Path) -> Result<(), String> {
    #[cfg(feature = "nox")]
    if let Some(c) = crate::nox::connect_default() {
        let c = c.map_err(|e| e.to_string())?;
        crate::nox::sync::sync_dir(&c, dir).map_err(|e| e.to_string())?;
    }
    #[cfg(not(feature = "nox"))]
    let _ = dir;
    Ok(())
}
