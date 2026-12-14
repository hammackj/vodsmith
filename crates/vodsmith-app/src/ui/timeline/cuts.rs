//! Suggested cuts on the timeline.
//!
//! Pending cuts are drawn over every track lane they cover as hatched orange
//! diagonal stripes with a dashed orange border; the selected one (the cut
//! under review) is shaded solid with a thick solid border instead, so it
//! stands out from the others. Stale cuts (none of their
//! source is on the timeline) and decided cuts (accepted ones are already
//! deleted, rejected ones are only remembered) are not drawn. Cuts are
//! anchored in source time: `Project::cut_timeline_ranges` maps them.

use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Shape, Stroke, pos2};
use vodsmith_core::model::{CutId, CutStatus, Project, SuggestedCut};
use vodsmith_core::time::{FrameRate, Range};

use super::geometry::{LaneKind, TimelineView};
use super::selection::Selection;
use crate::ui::theme;

/// The playhead orange doubles as the suggested cut color.
const ORANGE: Color32 = theme::PLAYHEAD;
const STRIPE_STEP: f32 = 9.0;
const DASH: f32 = 6.0;
const GAP: f32 = 4.0;
/// The selected cut is shaded solid: opaque enough to stand out from the
/// hatched ones, the clips still visible under it.
const SELECTED_FILL: f32 = 0.5;

/// Top and bottom (canvas-relative) of the track lanes, ruler and game log
/// lane excluded.
fn lane_span(view: &TimelineView) -> Option<(f32, f32)> {
    let mut tracks = view
        .lanes
        .iter()
        .filter(|l| matches!(l.kind, LaneKind::Track(_)));
    let first = tracks.next()?;
    let last = tracks.next_back().unwrap_or(first);
    Some((first.top, last.bottom()))
}

/// Calls `f` for every drawn cut range that touches the visible time range.
pub fn for_each_visible(
    project: &Project,
    view: &TimelineView,
    mut f: impl FnMut(&SuggestedCut, Range),
) {
    let visible = view.visible_range();
    for cut in project
        .suggested_cuts
        .iter()
        .filter(|c| c.status == CutStatus::Pending)
    {
        for r in project.cut_timeline_ranges(cut) {
            if r.overlaps(visible) {
                f(cut, r);
            }
        }
    }
}

/// The cut under `p` (canvas-relative), if any.
pub fn hit(project: &Project, view: &TimelineView, p: Pos2) -> Option<CutId> {
    let (top, bottom) = lane_span(view)?;
    if p.x < view.header_w || p.y < top || p.y >= bottom {
        return None;
    }
    let t = view.t_for_raw(p.x);
    let mut found = None;
    for_each_visible(project, view, |cut, r| {
        if found.is_none() && r.start <= t && t < r.end {
            found = Some(cut.id);
        }
    });
    found
}

/// Hover text: why the cut was suggested, how sure we are, how long it is.
pub fn tooltip(cut: &SuggestedCut, fps: FrameRate) -> String {
    let len = cut.source.range.len();
    format!(
        "{}\nConfidence {:.0}% \u{b7} {} ({:.1} s)",
        cut.reason,
        cut.confidence * 100.0,
        len.to_timecode(fps),
        len.as_secs_f64()
    )
}

pub fn tooltip_at(project: &Project, view: &TimelineView, p: Pos2) -> Option<String> {
    let id = hit(project, view, p)?;
    let cut = project.suggested_cuts.iter().find(|c| c.id == id)?;
    Some(tooltip(cut, project.settings.fps))
}

/// Draws the pending cuts into `body` (clipped to the lane area).
pub fn draw(
    body: &Painter,
    view: &TimelineView,
    project: &Project,
    selection: &Selection,
    origin: Pos2,
) {
    let Some((top, bottom)) = lane_span(view) else {
        return;
    };
    let (y0, y1) = (origin.y + top + 1.0, origin.y + bottom - 1.0);
    for_each_visible(project, view, |cut, r| {
        let selected = selection.cuts.contains(&cut.id);
        let true_x0 = origin.x + view.x_for(r.start);
        let left_edge = origin.x + view.header_w;
        let right_edge = origin.x + view.width;
        let x0 = true_x0.max(left_edge);
        let x1 = (origin.x + view.x_for(r.end)).min(right_edge);
        if x1 <= x0 {
            return;
        }
        let rect = Rect::from_min_max(pos2(x0, y0), pos2(x1, y1));
        let (fill, border_w) = if selected {
            (SELECTED_FILL, 3.0)
        } else {
            (0.14, 1.0)
        };
        body.rect_filled(rect, CornerRadius::ZERO, ORANGE.gamma_multiply(fill));

        // Diagonal stripes on the others, phase-locked to the true start so
        // they do not crawl while the view scrolls.
        if !selected {
            let clip = body.with_clip_rect(rect.intersect(body.clip_rect()));
            let h = rect.height();
            let stroke = Stroke::new(1.0, ORANGE.gamma_multiply(0.45));
            let first = ((x0 - h - true_x0) / STRIPE_STEP).floor();
            let mut x = true_x0 + first * STRIPE_STEP;
            while x < x1 {
                clip.line_segment([pos2(x, y1), pos2(x + h, y0)], stroke);
                x += STRIPE_STEP;
            }
        }

        // Dashed border (solid and thick when selected).
        let edge = Stroke::new(border_w, ORANGE);
        let tl = rect.left_top();
        let tr = rect.right_top();
        let bl = rect.left_bottom();
        let br = rect.right_bottom();
        let mut lines: Vec<[Pos2; 2]> = vec![[tl, tr], [bl, br]];
        if true_x0 >= left_edge {
            lines.push([tl, bl]);
        }
        if x1 < right_edge {
            lines.push([tr, br]);
        }
        for l in lines {
            if selected {
                body.line_segment(l, edge);
            } else {
                body.extend(Shape::dashed_line(&l, edge, DASH, GAP));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::timeline::testing::project_with_clips;
    use vodsmith_core::model::{Author, SourceRange};
    use vodsmith_core::time::Ns;

    fn view_for(p: &Project) -> TimelineView {
        let mut v = TimelineView::new(p.settings.fps);
        v.width = 1000.0;
        v.zoom_to_fit(p.timeline_duration());
        v.layout_lanes(p);
        v
    }

    fn cut(asset: vodsmith_core::model::AssetId, a: Ns, b: Ns) -> SuggestedCut {
        SuggestedCut {
            id: CutId(900),
            source: SourceRange {
                asset,
                range: Range::new(a, b),
            },
            reason: "silence on both tracks".into(),
            confidence: 0.824,
            author: Author::Agent,
            status: CutStatus::Pending,
        }
    }

    #[test]
    fn tooltip_shows_reason_and_confidence() {
        let c = cut(vodsmith_core::model::AssetId(1), Ns(0), Ns(2_500_000_000));
        let t = tooltip(&c, FrameRate::new(30, 1));
        assert!(t.starts_with("silence on both tracks\n"));
        assert!(t.contains("82%"), "{t}");
        assert!(t.contains("2.5 s"), "{t}");
    }

    #[test]
    fn hit_finds_pending_cuts_only_inside_the_track_lanes() {
        let mut p = project_with_clips(4);
        let first = p
            .clips
            .iter()
            .find(|c| c.track == vodsmith_core::testutil::V1)
            .unwrap();
        let (asset, at) = (first.asset, first.source_in);
        p.suggested_cuts
            .push(cut(asset, at, Ns(at.0 + 1_000_000_000)));
        let v = view_for(&p);
        let (top, bottom) = lane_span(&v).unwrap();
        let ranges = p.cut_timeline_ranges(&p.suggested_cuts[0]);
        assert!(!ranges.is_empty());
        let x = v.x_for(ranges[0].start) + 1.0;
        assert_eq!(hit(&p, &v, pos2(x, top + 5.0)), Some(CutId(900)));
        assert_eq!(hit(&p, &v, pos2(x, top - 5.0)), None, "ruler is not a cut");
        assert_eq!(hit(&p, &v, pos2(x, bottom + 1.0)), None);
        assert_eq!(hit(&p, &v, pos2(v.header_w - 1.0, top + 5.0)), None);
        p.suggested_cuts[0].status = CutStatus::Rejected;
        assert_eq!(hit(&p, &v, pos2(x, top + 5.0)), None);
    }
}
