//! Bottom timeline panel: about 38% of the window by default, resizable by its
//! top edge, never sized from its content (the track area scrolls inside it).
//! egui persists the chosen height with the rest of its memory. The timeline
//! itself lives in `ui::timeline`.

use egui::{Frame, Margin, Panel, Ui};
use vodsmith_core::model::Project;

use crate::ui::theme;
use crate::ui::timeline::{self, TimelineState};

/// Smallest timeline: legend, ruler, game log and about two tracks.
pub const MIN_H: f32 = 170.0;
/// Room the preview and its transport controls keep above the timeline.
const PREVIEW_MIN_H: f32 = 340.0;
/// Share of the window the timeline may take at most.
const MAX_FRAC: f32 = 0.55;
/// Default share of the window.
const DEFAULT_FRAC: f32 = 0.38;

/// `(default, min, max)` timeline heights for a window `window_h` px tall.
pub fn heights(window_h: f32) -> (f32, f32, f32) {
    let max = (window_h * MAX_FRAC)
        .min(window_h - theme::TOP_BAR_H - PREVIEW_MIN_H)
        .max(MIN_H);
    let default = (window_h * DEFAULT_FRAC).clamp(MIN_H, max);
    (default, MIN_H, max)
}

pub fn show(ui: &mut Ui, open: &mut bool, project: Option<&Project>, state: &mut TimelineState) {
    let (default, min, max) = heights(ui.ctx().content_rect().height());
    Panel::bottom("timeline_panel")
        .resizable(true)
        .default_size(default)
        .size_range(min..=max)
        .frame(
            Frame::new()
                .fill(theme::HEADER)
                .inner_margin(Margin::same(theme::SP_8 as i8))
                .stroke(egui::Stroke::new(1.0, theme::BORDER)),
        )
        .show_collapsible(ui, open, |ui| {
            // The timeline lives in a child ui that is not allocated back
            // into the panel: widgets laid out beyond the canvas (headers of
            // scrolled-out tracks) must never grow the panel.
            let rect = ui.available_rect_before_wrap();
            ui.allocate_rect(rect, egui::Sense::hover());
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect));
            child.set_clip_rect(rect.intersect(ui.clip_rect()));
            timeline::show(&mut child, state, project);
        });
}

#[cfg(test)]
mod tests {
    use super::heights;

    #[test]
    fn heights_leave_the_preview_room() {
        for h in [600.0_f32, 720.0, 900.0, 1440.0] {
            let (d, min, max) = heights(h);
            assert!(min <= d && d <= max, "{h}: {min} {d} {max}");
            if h >= 720.0 {
                assert!(h - max >= 48.0 + 300.0, "{h}: preview room");
            }
        }
        let (d, _, _) = heights(900.0);
        assert!((d - 342.0).abs() < 1.0);
    }
}
