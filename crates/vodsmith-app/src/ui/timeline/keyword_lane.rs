//! The keywords lane: a tag where each transcript keyword is said.
//! A tag is a pill with the keyword; where tags would overlap only the first
//! keeps its text and the rest are ticks. Clicking one moves the playhead
//! there.

use egui::{Align2, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, pos2, vec2};
use vodsmith_core::time::Ns;
use vodsmith_media::keywords::KeywordHit;

use super::geometry::{LaneLayout, TimelineView};
use crate::ui::theme;

const PAD: f32 = 4.0;
const TAG_H: f32 = 16.0;
const FONT: f32 = 10.5;

/// The hits inside the visible part of the timeline.
pub fn visible<'a>(
    hits: &'a [KeywordHit],
    view: &TimelineView,
) -> impl Iterator<Item = &'a KeywordHit> {
    let r = view.visible_range();
    hits.iter()
        .filter(move |h| h.range.end >= r.start && h.range.start <= r.end)
}

/// The tag's rectangle for `hit` (canvas `origin`), `width` wide.
fn tag_rect(
    view: &TimelineView,
    hit: &KeywordHit,
    origin: Pos2,
    lane: &LaneLayout,
    width: f32,
) -> Rect {
    let x = origin.x + view.x_for(hit.range.start);
    let top = origin.y + lane.top + (lane.height - TAG_H).max(0.0) / 2.0;
    Rect::from_min_size(pos2(x, top), vec2(width, TAG_H.min(lane.height)))
}

/// The clickable area of each visible tag (at least a tick's width).
pub fn hit_rects(
    view: &TimelineView,
    hits: &[KeywordHit],
    origin: Pos2,
    lane: &LaneLayout,
) -> Vec<(Rect, Ns, String)> {
    visible(hits, view)
        .map(|h| {
            (
                tag_rect(view, h, origin, lane, 10.0),
                h.range.start,
                format!("\u{201c}{}\u{201d}: {}", h.keyword, h.said),
            )
        })
        .collect()
}

pub fn draw(
    p: &Painter,
    view: &TimelineView,
    hits: &[KeywordHit],
    origin: Pos2,
    lane: &LaneLayout,
) {
    let font = FontId::proportional(FONT);
    let mut free_from = f32::NEG_INFINITY;
    for h in visible(hits, view) {
        let galley = p.layout_no_wrap(h.keyword.clone(), font.clone(), theme::TEXT);
        let w = galley.size().x + 2.0 * PAD;
        let r = tag_rect(view, h, origin, lane, w);
        if r.min.x >= free_from {
            p.rect_filled(r, CornerRadius::same(4), theme::ACCENT_TINT);
            p.rect_stroke(
                r,
                CornerRadius::same(4),
                Stroke::new(1.0, theme::ACCENT),
                egui::StrokeKind::Inside,
            );
            p.galley(
                Align2::LEFT_CENTER
                    .align_size_within_rect(galley.size(), r.shrink2(vec2(PAD, 0.0)))
                    .min,
                galley,
                theme::TEXT,
            );
            free_from = r.max.x + 2.0;
        } else {
            // Overlapping: a tick only.
            p.line_segment(
                [pos2(r.min.x, r.min.y), pos2(r.min.x, r.max.y)],
                Stroke::new(2.0, theme::ACCENT),
            );
        }
    }
}
