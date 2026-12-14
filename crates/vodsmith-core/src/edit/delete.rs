//! `RippleDelete`, `RippleDeleteClips` and `Lift`.
//!
//! Ripple operations are sync-locked across all tracks (decision Q11):
//! `RippleDelete` cuts the span out of every track and everything after it
//! moves left by the span's length. Markers inside the span are removed and
//! later markers move left.

use std::collections::HashSet;

use crate::model::{Clip, ClipId, Project};
use crate::time::Range;

use super::plan::{Work, expand_linked};
use super::{EditCommand, EditError};

pub(super) fn ripple_delete(
    p: &mut Project,
    range: Range,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    if range.start.0 < 0 || range.end.0 < 0 {
        return Err(EditError::Invalid(format!(
            "range {} - {} is before the start of the timeline; times must not be negative",
            range.start.to_clock_exact(),
            range.end.to_clock_exact()
        )));
    }
    let timeline_end = p.timeline_duration();
    let mut w = Work::new(p);
    let start = w.frame(range.start);
    let end = w.frame(range.end);
    if end > start && range.end > timeline_end && range.start < timeline_end {
        notes.push(format!(
            "range end {} is past the end of the timeline; cut up to {}",
            range.end.to_clock(),
            timeline_end.to_clock()
        ));
    }
    if end <= start && range.end > range.start {
        return Err(EditError::Nothing(format!(
            "range {} - {} is shorter than one frame (both ends snap to {})",
            range.start.to_clock_exact(),
            range.end.to_clock_exact(),
            w.ns(start).to_clock()
        )));
    }
    if end <= start {
        return Err(EditError::Nothing(format!(
            "range end {} is not after start {}",
            range.end.to_clock(),
            range.start.to_clock()
        )));
    }
    let len = end - start;

    let new_ids = w.clear_span(None, start, end, &HashSet::new());
    w.shift_clips(-len, |_, s| s.start >= end);
    w.regroup_new(&new_ids);

    let (from, to) = (w.ns(start), w.ns(end));
    w.markers.retain(|m| !(from <= m.at && m.at < to));
    w.shift_markers_from(to, -len);
    w.commit(p).map_err(|e| match e {
        EditError::NothingToDo => EditError::Nothing(format!(
            "nothing between {} and {} (the timeline ends at {})",
            range.start.to_clock(),
            range.end.to_clock(),
            timeline_end.to_clock()
        )),
        e => e,
    })
}

pub(super) fn ripple_delete_clips(
    p: &mut Project,
    ids: Vec<ClipId>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    if ids.is_empty() {
        return Err(EditError::NothingToDo);
    }
    let fps = p.settings.fps;
    let mut spans: Vec<(i64, i64)> = Vec::with_capacity(ids.len());
    for id in &ids {
        let c = p.clip(*id).ok_or(EditError::UnknownClip(*id))?;
        // The group's range, not an audio clip's J/L extension, which
        // belongs to the cut and may lie under the next clip.
        let (start, end) = if c.jl.is_zero() {
            (c.timeline_start, c.timeline_end_on(fps))
        } else {
            (c.core_start(), c.core_end())
        };
        spans.push((fps.ns_to_frame_round(start), fps.ns_to_frame_round(end)));
    }
    spans.sort();
    // Merge overlapping and touching spans.
    let mut merged: Vec<(i64, i64)> = Vec::new();
    for (s, e) in spans {
        match merged.last_mut() {
            Some(last) if s <= last.1 => last.1 = last.1.max(e),
            _ => merged.push((s, e)),
        }
    }
    // Back to front, so earlier ranges are still where they were measured.
    let commands = merged
        .into_iter()
        .rev()
        .map(|(s, e)| EditCommand::RippleDelete {
            range: Range::new(fps.frame_to_ns(s), fps.frame_to_ns(e)),
        })
        .collect();
    EditCommand::Batch { commands }.apply_noted(p, notes)
}

pub(super) fn lift(p: &mut Project, ids: Vec<ClipId>) -> Result<EditCommand, EditError> {
    let doomed: HashSet<ClipId> = expand_linked(p, &ids)?.into_iter().collect();
    let mut w = Work::new(p);
    w.clips.retain(|c: &Clip| !doomed.contains(&c.id));
    w.commit(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LinkId;
    use crate::model::{Marker, MarkerId, MarkerKind};
    use crate::testutil::*;
    use crate::time::Ns;

    fn rd(a: i64, b: i64) -> EditCommand {
        EditCommand::RippleDelete {
            range: Range::new(secs(a), secs(b)),
        }
    }

    fn marker(id: u64, at: Ns) -> Marker {
        Marker {
            id: MarkerId(id),
            at,
            name: "m".into(),
            kind: MarkerKind::Note,
        }
    }

    /// V1: [0,10) and [10,20) (source 30..); A1: [0,10) linked to the first.
    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                Clip {
                    link_group: Some(LinkId(90)),
                    ..clip(10, V1, secs(0), secs(10))
                },
                Clip {
                    link_group: Some(LinkId(90)),
                    ..clip(11, A1, secs(0), secs(10))
                },
                Clip {
                    source_in: secs(30),
                    ..clip(12, V1, secs(10), secs(10))
                },
                Clip {
                    source_in: secs(30),
                    ..clip(13, A1, secs(12), secs(8))
                },
            ],
        );
        p
    }

    #[test]
    fn range_inside_one_clip_splits_it() {
        let p = base();
        let before = p.timeline_duration();
        let after = assert_round_trip(&p, rd(2, 5));
        assert_eq!(after.timeline_duration(), before - secs(3));
        // c10 [0,2) + new piece [2,7) (source 5..10), both linked on V1 + A1.
        let right = after
            .clips_on_track(V1)
            .iter()
            .find(|c| c.timeline_start == secs(2))
            .unwrap();
        assert_eq!((right.duration, right.source_in), (secs(5), secs(5)));
        assert_eq!(after.linked(right.id).len(), 2);
        assert_eq!(after.linked(ClipId(10)).len(), 2);
        // The next clip moved from 10 to 7.
        assert_eq!(after.clip(ClipId(12)).unwrap().timeline_start, secs(7));
    }

    #[test]
    fn range_across_a_cut_trims_both_sides() {
        let p = base();
        let after = assert_round_trip(&p, rd(8, 13));
        let c10 = after.clip(ClipId(10)).unwrap();
        assert_eq!(c10.duration, secs(8));
        let c12 = after.clip(ClipId(12)).unwrap();
        assert_eq!(
            (c12.timeline_start, c12.duration, c12.source_in),
            (secs(8), secs(7), secs(33))
        );
        // A1's second clip [12,20) lost [12,13) at its head and moved to 8.
        let c13 = after.clip(ClipId(13)).unwrap();
        assert_eq!((c13.timeline_start, c13.duration), (secs(8), secs(7)));
    }

    #[test]
    fn range_over_a_gap_only_closes_the_gap() {
        let p = base();
        // A1 has a gap [10,12).
        let after = assert_round_trip(&p, rd(10, 12));
        assert_eq!(after.clip(ClipId(13)).unwrap().timeline_start, secs(10));
        assert_eq!(after.clip(ClipId(12)).unwrap().timeline_start, secs(10));
        assert_eq!(after.clip(ClipId(12)).unwrap().duration, secs(8));
    }

    #[test]
    fn touching_edges_remove_whole_clips_only() {
        let p = base();
        let after = assert_round_trip(&p, rd(10, 20));
        assert_eq!(after.clips.len(), 2);
        assert_eq!(after.timeline_duration(), secs(10));
        // A range ending where a clip starts shifts it without touching it.
        let after = assert_round_trip(&p, rd(0, 10));
        assert_eq!(after.clip(ClipId(12)).unwrap().timeline_start, secs(0));
        assert_eq!(after.clip(ClipId(12)).unwrap().duration, secs(10));
    }

    #[test]
    fn empty_and_reversed_ranges_do_nothing() {
        let p = base();
        for (a, b) in [(5, 5), (6, 5)] {
            let err = rd(a, b).apply(&mut p.clone()).unwrap_err();
            assert!(matches!(err, EditError::Nothing(_)), "{err}");
        }
        // Beyond the end of the timeline.
        let err = rd(50, 60).apply(&mut p.clone()).unwrap_err();
        assert!(err.to_string().contains("timeline ends at"), "{err}");
    }

    #[test]
    fn negative_ranges_are_rejected() {
        let p = base();
        for (a, b) in [(-2, 1), (-3, -1)] {
            let err = rd(a, b).apply(&mut p.clone()).unwrap_err();
            assert!(matches!(err, EditError::Invalid(_)), "{err}");
            assert!(err.to_string().contains("negative"), "{err}");
        }
    }

    /// Shifting markers in nanoseconds would leave them 1 ns off the frame
    /// grid at 24 fps (`ns(235) - ns(245)` is not `ns(-10)`).
    #[test]
    fn markers_stay_on_frame_boundaries() {
        let mut p = base();
        let fps = crate::time::FrameRate::new(24, 1);
        p.settings.fps = fps;
        let f = |n| fps.frame_to_ns(n);
        let m = marker(70, f(288));
        run(
            &mut p,
            EditCommand::ReplaceMarkers {
                remove: vec![],
                insert: vec![m],
            },
        );
        let after = assert_round_trip(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(f(235), f(245)),
            },
        );
        assert_eq!(after.markers[0].at, f(278));
    }

    #[test]
    fn markers_inside_vanish_and_later_ones_shift() {
        let mut p = base();
        p.markers = vec![
            marker(20, secs(1)),
            marker(21, secs(3)),
            marker(22, secs(5)),
            marker(23, secs(9)),
        ];
        p.next_id = 30;
        let after = assert_round_trip(&p, rd(2, 5));
        let ats: Vec<_> = after.markers.iter().map(|m| (m.id.0, m.at)).collect();
        // 21 inside is gone, 22 sits on the range end and moves to its start.
        assert_eq!(ats, [(20, secs(1)), (22, secs(2)), (23, secs(6))]);
    }

    #[test]
    fn ripple_delete_clips_merges_ranges() {
        let p = base();
        // c10 [0,10) and its partner, plus c12 [10,20) touch: one range.
        let cmd = EditCommand::RippleDeleteClips {
            ids: vec![ClipId(12), ClipId(10), ClipId(11)],
        };
        let after = assert_round_trip(&p, cmd);
        // [0,20) removed; only c13's tail was beyond nothing: it is gone too.
        assert!(after.clips.is_empty());
    }

    #[test]
    fn ripple_delete_clips_with_disjoint_ranges() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(2)),
                clip(11, V1, secs(4), secs(2)),
                clip(12, V1, secs(8), secs(2)),
                clip(13, V1, secs(12), secs(2)),
            ],
        );
        let before = p.timeline_duration();
        let cmd = EditCommand::RippleDeleteClips {
            ids: vec![ClipId(10), ClipId(12)],
        };
        let after = assert_round_trip(&p, cmd);
        assert_eq!(after.timeline_duration(), before - secs(4));
        assert_eq!(after.clip(ClipId(11)).unwrap().timeline_start, secs(2));
        assert_eq!(after.clip(ClipId(13)).unwrap().timeline_start, secs(8));
        assert_eq!(
            EditCommand::RippleDeleteClips { ids: vec![] }.apply(&mut p.clone()),
            Err(EditError::NothingToDo)
        );
        assert_eq!(
            EditCommand::RippleDeleteClips {
                ids: vec![ClipId(99)]
            }
            .apply(&mut p.clone()),
            Err(EditError::UnknownClip(ClipId(99)))
        );
    }

    #[test]
    fn lift_leaves_a_gap_and_takes_linked_clips() {
        let p = base();
        let after = assert_round_trip(
            &p,
            EditCommand::Lift {
                ids: vec![ClipId(10)],
            },
        );
        assert!(after.clip(ClipId(11)).is_none());
        assert_eq!(after.clip(ClipId(12)).unwrap().timeline_start, secs(10));
        assert_eq!(
            EditCommand::Lift { ids: vec![] }.apply(&mut p.clone()),
            Err(EditError::NothingToDo)
        );
    }

    #[test]
    fn lift_takes_the_whole_group() {
        let mut p = project_with_assets();
        let mk = |id, track| Clip {
            link_group: Some(LinkId(90)),
            ..clip(id, track, secs(0), secs(2))
        };
        insert(&mut p, vec![mk(10, V1), mk(11, A1)]);
        // RemoveClips on one member would strand the other; Lift
        // takes both.
        let after = assert_round_trip(
            &p,
            EditCommand::Lift {
                ids: vec![ClipId(11)],
            },
        );
        assert!(after.clips.is_empty());
    }

    #[test]
    fn r07_cut_past_the_end_notes_and_labels_the_clamp() {
        let mut p = base();
        let a = crate::edit::Executor::execute(&mut p, rd(15, 100), crate::model::Author::User)
            .unwrap();
        assert!(
            a.notes.iter().any(|n| n.contains("past the end")),
            "{:?}",
            a.notes
        );
        assert_eq!(a.summary, "Ripple delete 0:00:15.000 - 0:00:20.000");
    }

    #[test]
    fn sub_frame_range_says_so() {
        let mut p = base();
        let e = EditCommand::RippleDelete {
            range: Range::new(Ns(5_999_000_000), Ns(6_001_000_000)),
        }
        .apply(&mut p)
        .unwrap_err();
        assert!(e.to_string().contains("shorter than one frame"), "{e}");
    }
}
