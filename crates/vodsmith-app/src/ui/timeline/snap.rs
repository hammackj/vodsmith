//! Snapping: `snap` finds the nearest target within a pixel
//! tolerance. It only returns targets; the drag code in `drag.rs` and the
//! ruler scrub call it.

use vodsmith_core::model::{ClipId, MarkerId, Project, TrackId};
use vodsmith_core::time::{Ns, Range};

use super::geometry::{Edge, TimelineView, clips_touching};

/// Default pull distance.
pub const SNAP_TOLERANCE_PX: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapTarget {
    Playhead,
    ClipEdge(ClipId, Edge),
    Marker(MarkerId),
    /// A game event boundary.
    Event,
}

/// What the caller is moving, so it does not snap to itself.
#[derive(Clone, Copy, Debug, Default)]
pub struct SnapContext<'a> {
    /// Playhead time; `None` while the playhead itself is dragged.
    pub playhead: Option<Ns>,
    /// Clips being dragged: their edges are not targets.
    pub exclude: &'a [ClipId],
    /// A marker being dragged: not a target.
    pub exclude_marker: Option<MarkerId>,
}

/// Snap enabled by the toggle (N) unless Shift is held.
pub fn effective(toggle: bool, shift_held: bool) -> bool {
    toggle && !shift_held
}

/// Priority when two targets are equally close: playhead, marker, game
/// event, clip edge.
fn rank(t: &SnapTarget) -> u8 {
    match t {
        SnapTarget::Playhead => 0,
        SnapTarget::Marker(_) => 1,
        SnapTarget::Event => 2,
        SnapTarget::ClipEdge(..) => 3,
    }
}

/// Returns `t` pulled to the nearest target within `px_tolerance` px at the
/// view's zoom, and that target. Without a target in range, `t` is returned
/// unchanged. Allocation-free.
pub fn snap(
    project: &Project,
    view: &TimelineView,
    t: Ns,
    ctx: SnapContext<'_>,
    px_tolerance: f32,
) -> (Ns, Option<SnapTarget>) {
    let tol = Ns((f64::from(px_tolerance) * view.ns_per_px).round() as i64);
    let window = Range::new(t - tol, t + tol);
    let mut best: Option<(i64, u8, Ns, SnapTarget)> = None;
    let mut consider = |at: Ns, target: SnapTarget| {
        let d = (at.0 - t.0).abs();
        if d > tol.0 {
            return;
        }
        let key = (d, rank(&target));
        if best.is_none_or(|(bd, br, ..)| key < (bd, br)) {
            best = Some((d, key.1, at, target));
        }
    };

    if let Some(p) = ctx.playhead {
        consider(p, SnapTarget::Playhead);
    }
    let first = project.markers.partition_point(|m| m.at < window.start);
    for m in project.markers[first..]
        .iter()
        .take_while(|m| m.at <= window.end)
    {
        if ctx.exclude_marker != Some(m.id) {
            consider(m.at, SnapTarget::Marker(m.id));
        }
    }
    let snaps = &view.event_snaps;
    let first = snaps.partition_point(|&e| e < window.start);
    for &e in snaps[first..].iter().take_while(|&&e| e <= window.end) {
        consider(e, SnapTarget::Event);
    }
    for track in project.tracks.iter().map(|tr| tr.id) {
        snap_track_edges(project, track, window, ctx.exclude, &mut consider);
    }
    match best {
        Some((_, _, at, target)) => (at, Some(target)),
        None => (t, None),
    }
}

fn snap_track_edges(
    project: &Project,
    track: TrackId,
    window: Range,
    exclude: &[ClipId],
    consider: &mut impl FnMut(Ns, SnapTarget),
) {
    for c in clips_touching(project.clips_on_track(track), window) {
        if exclude.contains(&c.id) {
            continue;
        }
        consider(c.timeline_start, SnapTarget::ClipEdge(c.id, Edge::In));
        consider(
            c.timeline_end_on(project.settings.fps),
            SnapTarget::ClipEdge(c.id, Edge::Out),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::timeline::testing::project_with_clips;
    use vodsmith_core::model::{Marker, MarkerKind};
    use vodsmith_core::testutil::{FPS, frames, secs};

    fn view() -> TimelineView {
        let mut v = TimelineView::new(FPS);
        v.width = 1120.0;
        v.ns_per_px = 10_000_000.0; // 8 px = 80 ms
        v
    }

    fn ctx<'a>(playhead: Option<Ns>, exclude: &'a [ClipId]) -> SnapContext<'a> {
        SnapContext {
            playhead,
            exclude,
            ..Default::default()
        }
    }

    #[test]
    fn snaps_to_clip_edge_within_tolerance() {
        let p = project_with_clips(3);
        let id = p.clips[1].id; // 1 s .. 2 s
        let (t, target) = snap(&p, &view(), secs(1) + frames(2), ctx(None, &[]), 8.0);
        assert_eq!(t, secs(1));
        // Ends of clip 0 and start of clip 1 coincide; either is valid.
        assert!(matches!(target, Some(SnapTarget::ClipEdge(..))));
        let (t, target) = snap(&p, &view(), secs(2) - frames(1), ctx(None, &[]), 8.0);
        assert_eq!(t, secs(2));
        assert!(
            matches!(target, Some(SnapTarget::ClipEdge(c, _)) if c == id || c == p.clips[2].id)
        );
    }

    #[test]
    fn no_target_out_of_range() {
        let p = project_with_clips(3);
        let want = secs(1) + frames(10); // 333 ms away
        let (t, target) = snap(&p, &view(), want, ctx(None, &[]), 8.0);
        assert_eq!((t, target), (want, None));
    }

    #[test]
    fn tolerance_scales_with_zoom() {
        let p = project_with_clips(3);
        let mut v = view();
        let t = secs(1) + frames(6); // 200 ms
        assert!(snap(&p, &v, t, ctx(None, &[]), 8.0).1.is_none());
        v.ns_per_px = 40_000_000.0; // zoomed out: 8 px = 320 ms
        assert!(snap(&p, &v, t, ctx(None, &[]), 8.0).1.is_some());
    }

    #[test]
    fn excluded_clips_are_not_targets() {
        let p = project_with_clips(3);
        let all: Vec<_> = p.clips.iter().map(|c| c.id).collect();
        let (t, target) = snap(&p, &view(), secs(1) + frames(1), ctx(None, &all), 8.0);
        assert_eq!((t, target), (secs(1) + frames(1), None));
        // Excluding only clip 1 leaves clip 0's end at 1 s as a target.
        let (t, target) = snap(&p, &view(), secs(1) + frames(1), ctx(None, &all[1..2]), 8.0);
        assert_eq!(t, secs(1));
        assert_eq!(target, Some(SnapTarget::ClipEdge(all[0], Edge::Out)));
    }

    #[test]
    fn playhead_wins_a_tie_over_marker_and_edge() {
        let mut p = project_with_clips(3);
        p.markers.push(Marker {
            id: MarkerId(900),
            at: secs(1),
            name: "m".into(),
            kind: MarkerKind::Note,
        });
        let (t, target) = snap(&p, &view(), secs(1), ctx(Some(secs(1)), &[]), 8.0);
        assert_eq!((t, target), (secs(1), Some(SnapTarget::Playhead)));
        let (_, target) = snap(&p, &view(), secs(1), ctx(None, &[]), 8.0);
        assert_eq!(target, Some(SnapTarget::Marker(MarkerId(900))));
    }

    #[test]
    fn nearest_wins() {
        let mut p = project_with_clips(1);
        p.markers.push(Marker {
            id: MarkerId(901),
            at: secs(5),
            name: "m".into(),
            kind: MarkerKind::Chapter,
        });
        let near = secs(5) + frames(1);
        let (t, target) = snap(&p, &view(), near, ctx(Some(secs(5) + frames(2)), &[]), 8.0);
        assert_eq!(t, secs(5));
        assert_eq!(target, Some(SnapTarget::Marker(MarkerId(901))));
    }

    #[test]
    fn dragged_playhead_is_not_its_own_target() {
        let p = project_with_clips(1);
        let (t, target) = snap(&p, &view(), secs(7), ctx(None, &[]), 8.0);
        assert_eq!((t, target), (secs(7), None));
    }

    #[test]
    fn snaps_to_game_event_boundaries() {
        let p = project_with_clips(1);
        let mut v = view();
        v.event_snaps = std::sync::Arc::from([secs(5), secs(9)]);
        let (t, target) = snap(&p, &v, secs(9) - frames(1), ctx(None, &[]), 8.0);
        assert_eq!((t, target), (secs(9), Some(SnapTarget::Event)));
        let (_, target) = snap(&p, &v, secs(7), ctx(None, &[]), 8.0);
        assert_eq!(target, None);
    }

    #[test]
    fn effective_respects_toggle_and_shift() {
        assert!(effective(true, false));
        assert!(!effective(true, true));
        assert!(!effective(false, false));
        assert!(!effective(false, true));
    }
}
