//! Zoom controls: the wheel mapping, the keyboard zoom operations
//! and the "Kdenlive-style wheel" preference. The maths is in `geometry`.

use vodsmith_core::model::Project;
use vodsmith_core::time::Range;

use super::TimelineState;
use crate::ui::keymap::ZoomOp;

/// One keyboard / button zoom step.
pub const STEP: f64 = 1.5;

/// What a wheel turn over the timeline does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wheel {
    /// Scroll the track lanes vertically.
    ScrollTracks,
    /// Scroll the timeline horizontally.
    ScrollTime,
    /// Zoom around the pointer (the vertical wheel; a horizontal wheel scrolls).
    ZoomAround,
}

/// The wheel mapping without Ctrl (Ctrl+wheel and pinch always zoom).
///
/// - over the track headers, or Alt: scroll the tracks;
/// - Shift: scroll the timeline;
/// - otherwise the default zooms; the Kdenlive-style mapping scrolls.
pub fn wheel_action(kdenlive: bool, over_headers: bool, alt: bool, shift: bool) -> Wheel {
    if over_headers || alt {
        Wheel::ScrollTracks
    } else if shift || kdenlive {
        Wheel::ScrollTime
    } else {
        Wheel::ZoomAround
    }
}

fn pref_id() -> egui::Id {
    // Saved in egui memory under its pre-rename (Cutline) id: keep it.
    egui::Id::NULL.with("cutline_timeline_kdenlive_wheel")
}

/// The "Kdenlive-style wheel" preference: a per-user setting that egui
/// persists with the rest of its memory. Off by default (the wheel
/// zooms the timeline).
pub fn kdenlive_wheel(ctx: &egui::Context) -> bool {
    ctx.data_mut(|d| d.get_persisted::<bool>(pref_id()))
        .unwrap_or(false)
}

pub fn set_kdenlive_wheel(ctx: &egui::Context, on: bool) {
    ctx.data_mut(|d| d.insert_persisted(pref_id(), on));
}

impl TimelineState {
    /// Runs a keyboard / menu zoom. Zooming keeps the playhead where it is
    /// on screen when it is in view.
    pub fn zoom_op(&mut self, op: ZoomOp, project: &Project) {
        let duration = project.timeline_duration();
        let x = self.view.zoom_anchor_x(self.playhead);
        match op {
            ZoomOp::In => self.view.zoom_at(x, STEP, duration),
            ZoomOp::Out => self.view.zoom_at(x, 1.0 / STEP, duration),
            ZoomOp::Fit => self.view.zoom_to_fit(duration),
            ZoomOp::Selection => {
                if let Some(r) = self.selection_span(project) {
                    self.view.zoom_to_range(r, duration);
                }
            }
        }
        self.touch_view();
    }

    /// What "zoom to selection" fills the view with: the selected range or
    /// clips, else the In/Out range.
    pub fn selection_span(&self, project: &Project) -> Option<Range> {
        if let Some(r) = self.selection.range.filter(|r| r.end > r.start) {
            return Some(r);
        }
        let clips = self
            .selection
            .clips
            .iter()
            .filter_map(|id| project.clip(*id));
        let (start, end) = clips.fold((None, None), |(s, e), c| {
            (
                Some(s.map_or(c.timeline_start, |s: vodsmith_core::time::Ns| {
                    s.min(c.timeline_start)
                })),
                Some(e.map_or(c.timeline_end(), |e: vodsmith_core::time::Ns| {
                    e.max(c.timeline_end())
                })),
            )
        });
        match (start, end) {
            (Some(s), Some(e)) if e > s => Some(Range::new(s, e)),
            _ => self.marks.range(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_wheel_zooms_and_kdenlive_wheel_scrolls() {
        use Wheel::*;
        // (kdenlive, over_headers, alt, shift)
        assert_eq!(wheel_action(false, false, false, false), ZoomAround);
        assert_eq!(wheel_action(true, false, false, false), ScrollTime);
        assert_eq!(wheel_action(false, false, false, true), ScrollTime);
        assert_eq!(wheel_action(true, false, false, true), ScrollTime);
        for k in [false, true] {
            assert_eq!(wheel_action(k, true, false, false), ScrollTracks);
            assert_eq!(wheel_action(k, false, true, false), ScrollTracks);
            assert_eq!(wheel_action(k, true, true, true), ScrollTracks);
        }
    }
}
