//! Fade handles and envelope on clips (video and overlay clips
//! too): a small square at each top corner whose distance from the clip
//! edge is the fade length. Dragging one is a gesture in `mod.rs`; the single
//! `SetClipAudio` (audio clips) or `SetClipFades` (video and overlay clips,
//! with the linked audio in the same step) command is issued on release. The envelope lines show the (linear) fade over the waveform.

use egui::{Color32, CornerRadius, Painter, Pos2, Rect, Stroke, pos2, vec2};
use vodsmith_core::model::{Clip, ClipId, Project};
use vodsmith_core::time::{FrameRate, Ns, Range};

use super::geometry::{LaneKind, TimelineView, clips_touching};
use crate::ui::theme;

/// Handle square size.
const HANDLE: f32 = 7.0;
/// Handle center, from the clip's top corner.
const INSET: f32 = HANDLE / 2.0 + 2.0;
/// Grab radius around a handle center.
const HIT_R: f32 = 7.0;
/// Clips narrower than this get no handles.
pub const MIN_CLIP_W: f32 = 36.0;
/// Space between the clip rectangle and its lane.
const LANE_PAD: f32 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    In,
    Out,
}

fn fade_px(view: &TimelineView, fade: Ns) -> f32 {
    (fade.0 as f64 / view.ns_per_px) as f32
}

/// Handle center, canvas-relative.
pub fn handle_center(
    view: &TimelineView,
    clip: &Clip,
    lane_top: f32,
    fade: Ns,
    side: Side,
) -> Pos2 {
    let y = lane_top + LANE_PAD + INSET;
    match side {
        Side::In => pos2(
            view.x_for(clip.timeline_start) + fade_px(view, fade) + INSET,
            y,
        ),
        Side::Out => pos2(
            view.x_for(clip.timeline_end()) - fade_px(view, fade) - INSET,
            y,
        ),
    }
}

/// The handle under `p` (canvas-relative), nearest first, with its center.
pub fn handle_at(project: &Project, view: &TimelineView, p: Pos2) -> Option<(ClipId, Side, Pos2)> {
    let lane = view.lane_at(p.y)?;
    let LaneKind::Track(track) = lane.kind else {
        return None;
    };
    project.track(track)?;
    let slack = Ns((f64::from(HIT_R + 1.0) * view.ns_per_px).ceil() as i64);
    let at = view.t_for_raw(p.x);
    let mut best: Option<(f32, ClipId, Side, Pos2)> = None;
    for c in clips_touching(
        project.clips_on_track(track),
        Range::new(at - slack, at + slack),
    ) {
        let w = view.x_for(c.timeline_end()) - view.x_for(c.timeline_start);
        if w < MIN_CLIP_W {
            continue;
        }
        for (side, fade) in [(Side::In, c.fade_in), (Side::Out, c.fade_out)] {
            let h = handle_center(view, c, lane.top, fade, side);
            let (dx, dy) = ((p.x - h.x).abs(), (p.y - h.y).abs());
            if dx <= HIT_R && dy <= HIT_R && best.is_none_or(|(d, ..)| dx + dy < d) {
                best = Some((dx + dy, c.id, side, h));
            }
        }
    }
    best.map(|(_, id, side, h)| (id, side, h))
}

/// The fade length for a handle dragged to canvas x `x`, grabbed `grab_dx`
/// px off its center. Snapped to a frame and limited so both fades fit.
pub fn fade_for_drag(
    view: &TimelineView,
    clip: &Clip,
    side: Side,
    x: f32,
    grab_dx: f32,
    other: Ns,
    fps: FrameRate,
) -> Ns {
    let px = match side {
        Side::In => x - grab_dx - INSET - view.x_for(clip.timeline_start),
        Side::Out => view.x_for(clip.timeline_end()) - INSET - (x - grab_dx),
    };
    let ns = Ns((f64::from(px) * view.ns_per_px).round() as i64);
    let max = Ns((clip.duration.0 - other.0).max(0));
    fps.snap(ns).clamp(Ns::ZERO, max)
}

/// Draws the envelope lines and handles of one clip. `rect` is the
/// clip rectangle in screen coordinates, `origin` the canvas origin.
pub fn draw(
    body: &Painter,
    origin: Pos2,
    view: &TimelineView,
    clip: &Clip,
    rect: Rect,
    (fade_in, fade_out): (Ns, Ns),
    active: Option<Side>,
) {
    let lane_top = rect.min.y - origin.y - LANE_PAD;
    let w = rect.width();
    if w < MIN_CLIP_W {
        return;
    }
    let line = Stroke::new(1.0, Color32::from_white_alpha(150));
    let (top, bottom) = (rect.min.y + 2.0, rect.max.y - 2.0);
    // Real (unclamped) clip edges in screen x.
    let (xs, xe) = (
        origin.x + view.x_for(clip.timeline_start),
        origin.x + view.x_for(clip.timeline_end()),
    );
    if fade_in.0 > 0 {
        body.line_segment(
            [pos2(xs, bottom), pos2(xs + fade_px(view, fade_in), top)],
            line,
        );
    }
    if fade_out.0 > 0 {
        body.line_segment(
            [pos2(xe - fade_px(view, fade_out), top), pos2(xe, bottom)],
            line,
        );
    }
    let content_left = origin.x + view.header_w;
    for (side, fade) in [(Side::In, fade_in), (Side::Out, fade_out)] {
        let c = handle_center(view, clip, lane_top, fade, side) + origin.to_vec2();
        if c.x < content_left || c.x > origin.x + view.width {
            continue;
        }
        let on = active == Some(side);
        let r = Rect::from_center_size(c, vec2(HANDLE, HANDLE));
        let (fill, edge) = if on {
            (theme::ACCENT, theme::ON_ACCENT)
        } else {
            (
                Color32::from_white_alpha(200),
                Color32::from_black_alpha(140),
            )
        };
        body.rect(
            r,
            CornerRadius::same(2),
            fill,
            Stroke::new(1.0, edge),
            egui::StrokeKind::Inside,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::{A1, FPS, clip, project_with_assets, secs};

    fn project_with_clips(_n: i64) -> Project {
        let mut p = project_with_assets();
        p.clips.push(clip(200, A1, secs(0), secs(10)));
        p
    }

    fn view_for(p: &Project) -> TimelineView {
        let mut v = TimelineView::new(FPS);
        v.width = 1120.0;
        v.ns_per_px = 10_000_000.0; // 100 px per second
        v.layout_lanes(p);
        v
    }

    fn audio_clip(p: &Project) -> &Clip {
        p.clips.iter().find(|c| c.track == A1).expect("audio clip")
    }

    #[test]
    fn handle_sits_one_inset_from_the_fade_end() {
        let p = project_with_clips(2);
        let v = view_for(&p);
        let c = audio_clip(&p);
        let top = v.lane_for_track(A1).unwrap().top;
        let h = handle_center(&v, c, top, secs(1), Side::In);
        assert!((h.x - (v.x_for(c.timeline_start) + 100.0 + INSET)).abs() < 1e-3);
        let o = handle_center(&v, c, top, secs(0), Side::Out);
        assert!((o.x - (v.x_for(c.timeline_end()) - INSET)).abs() < 1e-3);
    }

    #[test]
    fn hit_finds_the_handle_on_clips_only() {
        let p = project_with_clips(2);
        let v = view_for(&p);
        let c = audio_clip(&p);
        let lane = *v.lane_for_track(A1).unwrap();
        let h = handle_center(&v, c, lane.top, c.fade_in, Side::In);
        assert_eq!(handle_at(&p, &v, h), Some((c.id, Side::In, h)));
        assert_eq!(handle_at(&p, &v, h + vec2(0.0, 20.0)), None);
        // An empty video lane has none; a video clip has them too.
        let v1 = *v.lane_for_track(vodsmith_core::testutil::V1).unwrap();
        assert_eq!(handle_at(&p, &v, pos2(h.x, v1.top + 6.0)), None);
        let mut p = p;
        vodsmith_core::testutil::insert(
            &mut p,
            vec![clip(201, vodsmith_core::testutil::V1, secs(0), secs(10))],
        );
        let vc = p.clip(vodsmith_core::model::ClipId(201)).unwrap().clone();
        let vh = handle_center(&v, &vc, v1.top, Ns::ZERO, Side::Out);
        assert_eq!(handle_at(&p, &v, vh), Some((vc.id, Side::Out, vh)));
    }

    #[test]
    fn drag_maps_x_to_a_snapped_limited_fade() {
        let p = project_with_clips(2);
        let v = view_for(&p);
        let c = audio_clip(&p);
        let start = v.x_for(c.timeline_start);
        // 100 px past the handle origin is one second.
        let f = fade_for_drag(&v, c, Side::In, start + 100.0 + INSET, 0.0, Ns::ZERO, FPS);
        assert_eq!(f, secs(1));
        // Left of the clip: no fade.
        assert_eq!(
            fade_for_drag(&v, c, Side::In, start - 50.0, 0.0, Ns::ZERO, FPS),
            Ns::ZERO
        );
        // Far right: capped to what is left after the other fade.
        let f = fade_for_drag(&v, c, Side::In, start + 1e5, 0.0, secs(1), FPS);
        assert_eq!(f, c.duration - secs(1));
        // Out handle: dragging left grows the fade.
        let end = v.x_for(c.timeline_end());
        let f = fade_for_drag(&v, c, Side::Out, end - 200.0 - INSET, 0.0, Ns::ZERO, FPS);
        assert_eq!(f, secs(2));
    }
}
