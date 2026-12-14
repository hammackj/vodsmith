//! What the timeline keeps per episode outside the project:
//! lane heights, zoom and scroll, in `.vodsmith/ui-state.json`
//! ([`vodsmith_media::upgrade::UiState`]). Pure copying between the view and
//! the state; the app does the file I/O (`VodsmithApp::save_timeline_ui`).

use std::time::{Duration, Instant};

use vodsmith_core::model::{Project, TrackId};
use vodsmith_core::time::Ns;
use vodsmith_media::upgrade::UiState;

use super::TimelineState;
use super::geometry::{GAME_LOG_H, clamp_height, default_height};

/// Zoom and scroll are written this long after the last change.
const VIEW_SAVE_DELAY: Duration = Duration::from_millis(400);

impl TimelineState {
    #[cfg(test)]
    pub fn view_for_test(&self) -> &super::TimelineView {
        &self.view
    }

    /// The text on a drag's ghost (a slip's source range).
    #[cfg(test)]
    pub fn ghost_label_for_test(&self) -> Option<&str> {
        self.ghost_label.as_deref()
    }

    /// The saved layout changed since the last call (a lane drag ended, a
    /// reset, or the zoom settled): the app writes the episode's UI state.
    pub fn take_ui_dirty(&mut self) -> bool {
        let now = Instant::now();
        if std::mem::take(&mut self.view_touched) {
            self.view_persist = true;
            self.view_changed_at = Some(now);
        }
        if self
            .view_changed_at
            .is_some_and(|t| now.duration_since(t) >= VIEW_SAVE_DELAY)
        {
            self.view_changed_at = None;
            self.ui_dirty = true;
        }
        std::mem::take(&mut self.ui_dirty)
    }

    /// Whether a zoom or scroll change is waiting to be saved (the timeline
    /// asks egui for a frame when the delay is over).
    pub(super) fn view_save_pending(&self) -> bool {
        self.view_changed_at.is_some() || self.view_touched
    }

    /// Notes a user zoom or scroll, to be saved once it settles.
    pub(super) fn touch_view(&mut self) {
        self.view_touched = true;
    }

    /// Applies the saved lane heights (clamped; unknown track ids are
    /// harmless, they are never looked up) and remembers the saved zoom for
    /// the first sync.
    pub fn restore_ui(&mut self, saved: &UiState) {
        self.view.track_heights = saved
            .track_heights
            .iter()
            .filter(|(_, h)| h.is_finite())
            .map(|(id, h)| (TrackId(*id), clamp_height(*h)))
            .collect();
        self.view.game_log_h = saved
            .game_log_height
            .filter(|h| h.is_finite())
            .map_or(GAME_LOG_H, clamp_height);
        self.pending_view = match (saved.zoom_ns_per_px, saved.scroll_ns) {
            (Some(z), Some(s)) if z.is_finite() && z > 0.0 => Some((z, Ns(s.max(0)))),
            _ => None,
        };
        self.view_persist = self.pending_view.is_some();
    }

    /// Copies the layout into `out`: lane heights of existing tracks that
    /// differ from the default, and the zoom once the user has set one.
    pub fn collect_ui(&self, project: &Project, out: &mut UiState) {
        out.track_heights = project
            .tracks
            .iter()
            .filter_map(|t| {
                let h = clamp_height(self.view.track_heights.get(&t.id).copied()?);
                ((h - default_height(t.kind)).abs() > f32::EPSILON).then_some((t.id.0, h))
            })
            .collect();
        let g = self.view.game_log_h;
        out.game_log_height = ((g - GAME_LOG_H).abs() > f32::EPSILON).then_some(g);
        if self.view_persist {
            out.zoom_ns_per_px = Some(self.view.ns_per_px);
            out.scroll_ns = Some(self.view.scroll_ns.0);
        }
    }
}
