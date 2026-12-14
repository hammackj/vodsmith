//! `Trim`: move one edge of a clip (and of its linked clips).
//!
//! Decisions the ticket left open:
//! - Clamping never errors; it is reported in the command's notes.
//! - Ripple trims shift everything that starts at or after the trimmed
//!   clip's *original end* (clips on every track, and markers) by the change
//!   in length. This is true for both edges: a ripple In trim keeps the clip
//!   where it starts and pulls the following material along, as editors do,
//!   rather than moving the clip's start to the dragged position.
//! - A ripple that would push a clip on another track into one that
//!   straddles the edit point fails with `Overlap`; nothing is changed.

use crate::model::{Clip, ClipId, Project};
use crate::time::Ns;

use super::plan::{Span, Work};
use super::{Edge, EditCommand, EditError};

/// " by neighbouring clip c18 (use ripple to push it)" or " (the end of the
/// recording)", for the note on a clamped trim; empty when the other bound won.
fn clamp_reason(applies: bool, blocker: Option<ClipId>, source_limit: &str) -> String {
    match (applies, blocker) {
        (false, _) => String::new(),
        (true, Some(id)) => format!(" by neighbouring clip {id} (use ripple to push it)"),
        (true, None) => format!(" (the {source_limit})"),
    }
}

pub(super) fn trim(
    p: &mut Project,
    clip: ClipId,
    edge: Edge,
    to: Ns,
    ripple: bool,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let primary = p.clip(clip).ok_or(EditError::UnknownClip(clip))?;
    let group: Vec<ClipId> = p.linked(clip);
    let mut w = Work::new(p);
    // The group's range: a linked audio clip with a J/L cut is
    // longer than that, and `to` names the edge of the clip that was given.
    let (lead_p, tail_p) = (w.frame(primary.jl.lead), w.frame(primary.jl.tail));
    let sp = {
        let s = w.span(primary);
        Span {
            start: s.start + lead_p,
            dur: s.dur - lead_p - tail_p,
            src: s.src + primary.speed.frames_to_source(lead_p),
        }
    };
    let target = w.frame(to)
        + match edge {
            Edge::In => lead_p,
            Edge::Out => -tail_p,
        };
    // A member's J/L offsets in frames: its real edges lie that far outside.
    let offs = |c: &Clip| (w.frame(c.jl.lead), w.frame(c.jl.tail));

    // Longest duration (frames) each member can have from its source_in.
    let max_dur = |c: &Clip| -> i64 {
        if c.is_title() {
            return i64::MAX / 4;
        }
        let asset = p.asset(c.asset).map_or(Ns::ZERO, |a| a.duration);
        super::plan::max_duration_frames(p.settings.fps, c, asset)
    };
    // Start frame of the next clip after `c` on its track, if any.
    let next_start = |c: &Clip| -> Option<(i64, ClipId)> {
        p.clips_on_track(c.track)
            .iter()
            .find(|o| o.id != c.id && o.timeline_start >= c.timeline_start)
            .map(|o| (w.frame(o.timeline_start), o.id))
    };
    // End frame of the previous clip before `c` on its track, if any.
    let prev_end = |c: &Clip| -> Option<(i64, ClipId)> {
        p.clips_on_track(c.track)
            .iter()
            .rev()
            .find(|o| o.id != c.id && o.timeline_start < c.timeline_start)
            .map(|o| (w.frame(o.timeline_end()), o.id))
    };
    let members: Vec<&Clip> = group.iter().filter_map(|id| p.clip(*id)).collect();

    // New (start, dur) of the group and the new source_in offset in frames.
    let (new_start, new_dur, src_delta) = match edge {
        Edge::Out => {
            let mut hi = members
                .iter()
                .map(|c| max_dur(c) + sp.start - offs(c).0 - offs(c).1)
                .min()
                .unwrap_or(i64::MAX);
            let mut blocker = None;
            if !ripple {
                for c in &members {
                    if let Some((n, id)) = next_start(c)
                        && n - offs(c).1 < hi
                    {
                        hi = n - offs(c).1;
                        blocker = Some(id);
                    }
                }
            }
            let end = target.clamp(sp.start + 1, hi.max(sp.start + 1));
            if end != target {
                notes.push(format!(
                    "trim of {clip} clamped to {}{}",
                    w.ns(end).to_clock(),
                    if target < sp.start + 1 {
                        " (a clip must be at least one frame long)".to_string()
                    } else {
                        clamp_reason(target > end, blocker, "end of the recording")
                    }
                ));
            }
            (sp.start, end - sp.start, 0)
        }
        Edge::In => {
            let min_src = members
                .iter()
                // A title can only grow back to the start of the timeline.
                .map(|c| {
                    if c.is_title() {
                        w.frame(c.timeline_start)
                    } else {
                        // Timeline frames of source before the clip: a sped-up
                        // clip can grow back only that much.
                        c.speed.frames_to_timeline_floor(w.frame(c.source_in))
                    }
                })
                .min()
                .unwrap_or(0);
            // Lowest start the edge may move to.
            let mut lo = sp.start - min_src;
            let mut blocker = None;
            if !ripple {
                lo = lo.max(0);
                for c in &members {
                    lo = lo.max(offs(c).0);
                    if let Some((e, id)) = prev_end(c)
                        && e + offs(c).0 > lo
                    {
                        lo = e + offs(c).0;
                        blocker = Some(id);
                    }
                }
            }
            let hi = sp.end() - 1;
            let edge_at = target.clamp(lo.min(hi), hi);
            if edge_at != target {
                notes.push(format!(
                    "trim of {clip} clamped to {}{}",
                    w.ns(edge_at).to_clock(),
                    if target > hi {
                        " (a clip must be at least one frame long)".to_string()
                    } else {
                        clamp_reason(target < edge_at, blocker, "start of the recording")
                    }
                ));
            }
            let d = edge_at - sp.start;
            // Ripple keeps the start where it is; the rest closes up.
            let start = if ripple { sp.start } else { edge_at };
            (start, sp.dur - d, d)
        }
    };
    if (new_start, new_dur) == (sp.start, sp.dur) {
        return Err(EditError::Nothing(match notes.last() {
            Some(n) => format!(
                "{n}, which is where the {} edge already is",
                match edge {
                    Edge::In => "start",
                    Edge::Out => "end",
                }
            ),
            None => format!(
                "the {} edge of {clip} is already at {}",
                match edge {
                    Edge::In => "start",
                    Edge::Out => "end",
                },
                w.ns(target).to_clock()
            ),
        }));
    }

    for id in &group {
        let mut c = w.get(*id).clone();
        let (lead, tail) = (w.frame(c.jl.lead), w.frame(c.jl.tail));
        let csp = Span {
            start: new_start - lead,
            dur: new_dur + lead + tail,
            src: w.frame(c.source_in) + c.speed.frames_to_source(src_delta),
        };
        w.put(&mut c, csp);
        let len = c.duration;
        *w.get(*id) = c;
        // Trimming the start moves the clip's content under its effects:
        // their keys shift with it (an end trim is cleaned up afterwards).
        if src_delta != 0 {
            w.window_effects(*id, w.ns(src_delta), len);
        }
    }
    if ripple {
        let change = new_dur - sp.dur;
        let old_end = sp.end();
        let in_group = |c: &Clip| group.contains(&c.id);
        let marker_from = w.ns(old_end);
        w.shift_clips(change, |c, s| !in_group(c) && s.start >= old_end);
        w.shift_markers_from(marker_from, change);
    }
    w.commit(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Executor;
    use crate::model::{Author, LinkId, Marker, MarkerId, MarkerKind};
    use crate::testutil::*;

    fn marker(id: u64, at: Ns) -> Marker {
        Marker {
            id: MarkerId(id),
            at,
            name: "m".into(),
            kind: MarkerKind::Note,
        }
    }

    /// c10 V1 + c11 A1 linked [2,8) from source 10 s; c12 V1 + c13 A1 linked
    /// [10,14) from source 30 s; markers at 5 s and 9 s.
    fn base() -> Project {
        let mut p = project_with_assets();
        let mk = |id, track, start, src, group| Clip {
            source_in: secs(src),
            link_group: Some(LinkId(group)),
            ..clip(id, track, secs(start), secs(if start == 2 { 6 } else { 4 }))
        };
        insert(
            &mut p,
            vec![
                mk(10, V1, 2, 10, 90),
                mk(11, A1, 2, 10, 90),
                mk(12, V1, 10, 30, 91),
                mk(13, A1, 10, 30, 91),
            ],
        );
        p.markers = vec![marker(20, secs(5)), marker(21, secs(9))];
        p.next_id = 30;
        p
    }

    fn trim(clip: u64, edge: Edge, to: Ns, ripple: bool) -> EditCommand {
        EditCommand::Trim {
            clip: ClipId(clip),
            edge,
            to,
            ripple,
        }
    }

    fn span(p: &Project, id: u64) -> (i64, i64, i64) {
        let c = p.clip(ClipId(id)).unwrap();
        (
            c.timeline_start.0 / 1_000_000_000,
            c.duration.0 / 1_000_000_000,
            c.source_in.0 / 1_000_000_000,
        )
    }

    fn notes(p: &Project, cmd: EditCommand) -> Vec<String> {
        Executor::execute(&mut p.clone(), cmd, Author::User)
            .unwrap()
            .notes
    }

    #[test]
    fn out_without_ripple() {
        let p = base();
        let after = assert_round_trip(&p, trim(10, Edge::Out, secs(6), false));
        // Linked clip follows; nothing else moves.
        assert_eq!(span(&after, 10), (2, 4, 10));
        assert_eq!(span(&after, 11), (2, 4, 10));
        assert_eq!(span(&after, 12), (10, 4, 30));
        assert_eq!(after.markers, p.markers);
        // Extending into the gap is fine.
        let after = assert_round_trip(&p, trim(10, Edge::Out, secs(9), false));
        assert_eq!(span(&after, 11), (2, 7, 10));
    }

    #[test]
    fn out_stops_at_the_neighbour() {
        let p = base();
        let cmd = trim(10, Edge::Out, secs(12), false);
        assert_eq!(notes(&p, cmd.clone()).len(), 1);
        let after = assert_round_trip(&p, cmd);
        assert_eq!(span(&after, 10), (2, 8, 10));
    }

    #[test]
    fn out_with_ripple_shifts_everything_after() {
        let mut p = base();
        insert(&mut p, vec![clip(14, O1, secs(9), secs(2))]);
        let after = assert_round_trip(&p, trim(10, Edge::Out, secs(6), true));
        assert_eq!(span(&after, 10), (2, 4, 10));
        // Everything starting at or after the old end (8 s) moved 2 s left.
        assert_eq!(span(&after, 12), (8, 4, 30));
        assert_eq!(span(&after, 13), (8, 4, 30));
        assert_eq!(span(&after, 14), (7, 2, 0));
        let ats: Vec<_> = after.markers.iter().map(|m| m.at).collect();
        assert_eq!(ats, [secs(5), secs(7)]);
        // Extending pushes them right.
        let after = assert_round_trip(&p, trim(10, Edge::Out, secs(9), true));
        assert_eq!(span(&after, 12), (11, 4, 30));
        assert_eq!(after.markers[1].at, secs(10));
    }

    #[test]
    fn in_without_ripple() {
        let p = base();
        let after = assert_round_trip(&p, trim(10, Edge::In, secs(4), false));
        assert_eq!(span(&after, 10), (4, 4, 12));
        assert_eq!(span(&after, 11), (4, 4, 12));
        // Extending to the left, into the gap.
        let after = assert_round_trip(&p, trim(10, Edge::In, secs(0), false));
        assert_eq!(span(&after, 10), (0, 8, 8));
        // Clamps at the previous clip's end.
        let cmd = trim(12, Edge::In, secs(5), false);
        assert_eq!(notes(&p, cmd.clone()).len(), 1);
        let after = assert_round_trip(&p, cmd);
        assert_eq!(span(&after, 12), (8, 6, 28));
        assert_eq!(span(&after, 13), (8, 6, 28));
    }

    #[test]
    fn in_with_ripple_keeps_the_start_and_closes_up() {
        let p = base();
        let after = assert_round_trip(&p, trim(10, Edge::In, secs(4), true));
        assert_eq!(span(&after, 10), (2, 4, 12));
        assert_eq!(span(&after, 12), (8, 4, 30));
        assert_eq!(after.markers[1].at, secs(7));
        let after = assert_round_trip(&p, trim(10, Edge::In, secs(1), true));
        assert_eq!(span(&after, 10), (2, 7, 9));
        assert_eq!(span(&after, 12), (11, 4, 30));
    }

    #[test]
    fn clamps_at_the_source_bounds() {
        let mut p = project_with_assets();
        // 55..58 s of a 60 s asset, placed at 5 s.
        insert(
            &mut p,
            vec![Clip {
                source_in: secs(55),
                ..clip(10, V1, secs(5), secs(3))
            }],
        );
        let cmd = trim(10, Edge::Out, secs(100), false);
        assert_eq!(notes(&p, cmd.clone()).len(), 1);
        assert_eq!(span(&assert_round_trip(&p, cmd), 10), (5, 5, 55));

        let mut q = project_with_assets();
        insert(
            &mut q,
            vec![Clip {
                source_in: secs(1),
                ..clip(10, V1, secs(5), secs(3))
            }],
        );
        for ripple in [false, true] {
            let after = assert_round_trip(&q, trim(10, Edge::In, secs(0), ripple));
            // Only one second of source before the clip.
            let want = if ripple { (5, 4, 0) } else { (4, 4, 0) };
            assert_eq!(span(&after, 10), want, "ripple {ripple}");
        }
    }

    #[test]
    fn keeps_at_least_one_frame() {
        let p = base();
        let after = assert_round_trip(&p, trim(10, Edge::Out, secs(1), false));
        assert_eq!(after.clip(ClipId(10)).unwrap().duration, frames(1));
        let after = assert_round_trip(&p, trim(10, Edge::In, secs(50), true));
        assert_eq!(after.clip(ClipId(10)).unwrap().duration, frames(1));
        assert_eq!(after.clip(ClipId(10)).unwrap().timeline_start, secs(2));
    }

    #[test]
    fn unaligned_targets_are_snapped() {
        let p = base();
        let after = assert_round_trip(&p, trim(10, Edge::Out, Ns(6_010_000_000), false));
        assert_eq!(after.clip(ClipId(10)).unwrap().timeline_end(), secs(6));
    }

    #[test]
    fn errors() {
        let p = base();
        assert_eq!(
            trim(99, Edge::Out, secs(5), false).apply(&mut p.clone()),
            Err(EditError::UnknownClip(ClipId(99)))
        );
        // Ripple that would slide a clip on another track into a straddler.
        let mut q = base();
        insert(
            &mut q,
            vec![
                clip(14, O1, secs(7), secs(5)),
                clip(15, O1, secs(12), secs(4)),
            ],
        );
        let mut work = q.clone();
        assert!(matches!(
            trim(10, Edge::Out, secs(6), true).apply(&mut work),
            Err(EditError::Overlap { .. })
        ));
        assert_eq!(work, q);
    }

    #[test]
    fn nothing_to_do_carries_a_reason() {
        let p = base();
        let err = trim(10, Edge::Out, secs(8), false)
            .apply(&mut p.clone())
            .unwrap_err();
        assert!(
            matches!(&err, EditError::Nothing(m) if m.contains("already at")),
            "{err}"
        );
    }

    #[test]
    fn u29_a_trim_clamped_by_a_neighbour_names_it() {
        let mut w = base();
        let a = crate::edit::Executor::execute(
            &mut w,
            trim(10, Edge::Out, secs(12), false),
            crate::model::Author::User,
        )
        .unwrap();
        assert!(
            a.notes[0].contains("by neighbouring clip c12"),
            "{:?}",
            a.notes
        );
    }

    #[test]
    fn clamped_trim_summary_shows_the_result() {
        let mut w = base();
        let a = crate::edit::Executor::execute(
            &mut w,
            trim(10, Edge::Out, Ns::ZERO, false),
            crate::model::Author::User,
        )
        .unwrap();
        assert_eq!(a.notes.len(), 1);
        let end = w.clip(ClipId(10)).unwrap().timeline_end();
        assert_ne!(end, Ns::ZERO);
        assert_eq!(a.summary, format!("Trim c10 end to {}", end.to_clock()));
    }

    #[test]
    fn r10_negative_trim_time_is_rejected() {
        for edge in [Edge::In, Edge::Out] {
            let e = trim(10, edge, secs(-1), false)
                .apply(&mut base())
                .unwrap_err();
            assert!(e.to_string().contains("must not be negative"), "{e}");
        }
    }

    #[test]
    fn one_frame_minimum_clamp_gives_a_reason() {
        for (edge, to) in [(Edge::Out, secs(0)), (Edge::In, secs(13))] {
            let mut p = base();
            let a = Executor::execute(
                &mut p,
                EditCommand::Trim {
                    clip: ClipId(10),
                    edge,
                    to,
                    ripple: false,
                },
                Author::User,
            )
            .unwrap();
            assert!(
                a.notes.iter().any(|n| n.contains("at least one frame")),
                "{:?}",
                a.notes
            );
        }
    }
}
