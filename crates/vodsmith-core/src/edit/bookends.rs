//! `SetBookends` and `InsertGap`: the record of which clips are the
//! series intro and outro, and the ripple that makes room for one.
//!
//! The clips themselves are placed with the ordinary commands; these two let
//! the placement be a single undo step that also remembers what it placed.

use crate::model::{BookendTransition, Bookends, ClipId, Project, TrackKind};
use crate::time::Ns;

use super::plan::Work;
use super::{EditCommand, EditError};

pub(super) fn set_bookends(
    p: &mut Project,
    mut intro: Vec<ClipId>,
    mut outro: Vec<ClipId>,
    transition: Option<BookendTransition>,
) -> Result<EditCommand, EditError> {
    for list in [&mut intro, &mut outro] {
        list.sort();
        list.dedup();
    }
    // Ids are not checked against the clips: the record outlives deletions
    // (stale ids are ignored), and an undo restores it before the clips it
    // names are back.
    if let Some(id) = intro.iter().find(|i| outro.contains(i)) {
        return Err(EditError::Invalid(format!(
            "clip {id} cannot be both the intro and the outro"
        )));
    }
    let new = Bookends {
        intro,
        outro,
        transition,
    };
    if p.bookends == new {
        return Err(EditError::Nothing(
            "the intro and outro are unchanged".to_string(),
        ));
    }
    let old = std::mem::replace(&mut p.bookends, new);
    Ok(EditCommand::SetBookends {
        intro: old.intro,
        outro: old.outro,
        transition: old.transition,
    })
}

/// Opens a gap of `len` at `at`: every clip that starts at or after `at` and
/// every marker at or after it moves right. A clip that spans `at` is not
/// split; the command is refused.
pub(super) fn insert_gap(p: &mut Project, at: Ns, len: Ns) -> Result<EditCommand, EditError> {
    if at.0 < 0 {
        return Err(EditError::Invalid(
            "the gap cannot start before the timeline".to_string(),
        ));
    }
    let mut w = Work::new(p);
    let (at_f, len_f) = (w.frame(at), w.frame(len));
    if len_f <= 0 {
        return Err(EditError::Nothing(
            "the gap is shorter than one frame".to_string(),
        ));
    }
    if let Some(c) = p.clips.iter().find(|c| {
        let (s, e) = (
            w.frame(c.timeline_start),
            w.frame(c.timeline_end_on(p.settings.fps)),
        );
        s < at_f && at_f < e
    }) {
        return Err(EditError::Invalid(format!(
            "clip {} spans {}; cut it there first",
            c.id,
            at.to_clock()
        )));
    }
    let from = w.ns(at_f);
    w.shift_clips(len_f, |_, s| s.start >= at_f);
    w.shift_markers_from(from, len_f);
    let inverse = w.commit(p)?;
    Ok(inverse)
}

/// The transitions that join the intro and the outro to the footage next to
/// them, when the project remembers one and the clips have the handles for
/// it. Each command is independent of the others; run them in order.
pub fn join_transitions(p: &Project) -> Vec<EditCommand> {
    let Some(t) = p.bookends.transition else {
        return Vec::new();
    };
    let Some(track) = p
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Video)
        .map(|t| t.id)
    else {
        return Vec::new();
    };
    let fps = p.settings.fps;
    let is_bookend = |id: ClipId| p.bookends.intro.contains(&id) || p.bookends.outro.contains(&id);
    let on_track = |id: &ClipId| p.clip(*id).filter(|c| c.track == track);
    let mut out = Vec::new();
    let mut add = |left: ClipId, right: ClipId| {
        let at = p.clip(right).map(|c| c.timeline_start);
        if at.is_none_or(|at| p.transition_at_cut(track, at).is_some()) {
            return;
        }
        let max = p
            .max_transition_duration(t.kind, left, right)
            .unwrap_or(Ns::ZERO);
        let duration = t.duration.min(max);
        if duration.0 > 0 {
            out.push(EditCommand::AddTransition {
                track,
                left,
                right,
                kind: t.kind,
                duration,
            });
        }
    };
    for intro in p.bookends.intro.iter().filter_map(on_track) {
        let end = intro.timeline_end_on(fps);
        if let Some(next) = p
            .clips
            .iter()
            .find(|c| c.track == track && c.timeline_start == end && !is_bookend(c.id))
        {
            add(intro.id, next.id);
        }
    }
    for outro in p.bookends.outro.iter().filter_map(on_track) {
        if let Some(prev) = p.clips.iter().find(|c| {
            c.track == track && c.timeline_end_on(fps) == outro.timeline_start && !is_bookend(c.id)
        }) {
            add(prev.id, outro.id);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Author, TransitionKind};
    use crate::query::check_invariants;
    use crate::testutil::*;

    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![vc(10, secs(0), secs(5)), vc(11, secs(5), secs(5))],
        );
        p
    }

    /// A V1 clip with source before and after it (handles).
    fn vc(id: u64, start: Ns, dur: Ns) -> crate::model::Clip {
        crate::model::Clip {
            source_in: secs(10),
            ..clip(id, V1, start, dur)
        }
    }

    #[test]
    fn set_bookends_round_trip() {
        let p = base();
        let t = BookendTransition {
            kind: TransitionKind::DipToBlack,
            duration: frames(15),
        };
        let after = assert_round_trip(
            &p,
            EditCommand::SetBookends {
                intro: vec![ClipId(10)],
                outro: vec![ClipId(11)],
                transition: Some(t),
            },
        );
        assert_eq!(after.bookends.intro, vec![ClipId(10)]);
        assert_eq!(after.bookends.outro, vec![ClipId(11)]);
        assert_eq!(after.bookends.transition, Some(t));
    }

    #[test]
    fn set_bookends_refuses_overlap_and_no_change() {
        let mut p = base();
        let bad = |intro: Vec<u64>, outro: Vec<u64>| EditCommand::SetBookends {
            intro: intro.into_iter().map(ClipId).collect(),
            outro: outro.into_iter().map(ClipId).collect(),
            transition: None,
        };
        assert!(try_run(&mut p, bad(vec![10], vec![10])).is_err());
        assert!(try_run(&mut p, bad(vec![], vec![])).is_err());
    }

    fn try_run(p: &mut Project, cmd: EditCommand) -> Result<(), EditError> {
        crate::edit::Executor::execute(p, cmd, Author::User).map(|_| ())
    }

    #[test]
    fn insert_gap_shifts_clips_and_round_trips() {
        let p = base();
        let after = assert_round_trip(
            &p,
            EditCommand::InsertGap {
                at: secs(0),
                len: secs(3),
            },
        );
        assert_eq!(after.clip(ClipId(10)).unwrap().timeline_start, secs(3));
        assert_eq!(after.clip(ClipId(11)).unwrap().timeline_start, secs(8));
        check_invariants(&after).unwrap();
    }

    #[test]
    fn insert_gap_in_the_middle_leaves_earlier_clips() {
        let p = base();
        let after = assert_round_trip(
            &p,
            EditCommand::InsertGap {
                at: secs(5),
                len: secs(2),
            },
        );
        assert_eq!(after.clip(ClipId(10)).unwrap().timeline_start, secs(0));
        assert_eq!(after.clip(ClipId(11)).unwrap().timeline_start, secs(7));
    }

    #[test]
    fn insert_gap_refuses_a_spanned_clip() {
        let mut p = base();
        let e = try_run(
            &mut p,
            EditCommand::InsertGap {
                at: secs(2),
                len: secs(1),
            },
        );
        assert!(e.is_err());
    }

    #[test]
    fn joins_follow_the_remembered_transition() {
        let mut p = base();
        p.bookends = Bookends {
            intro: vec![ClipId(10)],
            outro: vec![ClipId(11)],
            transition: Some(BookendTransition {
                kind: TransitionKind::DipToBlack,
                duration: frames(12),
            }),
        };
        // Intro and outro are adjacent: no footage between, nothing to join.
        assert!(join_transitions(&p).is_empty());
        // Footage between them: a join on each side.
        let mut q = project_with_assets();
        insert(
            &mut q,
            vec![
                vc(10, secs(0), secs(2)),
                vc(12, secs(2), secs(6)),
                vc(11, secs(8), secs(2)),
            ],
        );
        q.bookends = p.bookends.clone();
        let cmds = join_transitions(&q);
        assert_eq!(cmds.len(), 2);
        for c in cmds {
            run(&mut q, c);
        }
        assert_eq!(q.transitions.len(), 2);
        // Running again adds nothing: the cuts already have one.
        assert!(join_transitions(&q).is_empty());
    }

    #[test]
    fn dissolve_without_handles_is_skipped() {
        let mut q = project_with_assets();
        insert(
            &mut q,
            vec![
                crate::model::Clip {
                    source_in: Ns::ZERO,
                    duration: secs(60),
                    ..clip(10, V1, secs(0), secs(60))
                },
                clip(12, V1, secs(60), secs(5)),
            ],
        );
        q.bookends = Bookends {
            intro: vec![ClipId(10)],
            outro: vec![],
            transition: Some(BookendTransition {
                kind: TransitionKind::Dissolve,
                duration: frames(12),
            }),
        };
        assert!(join_transitions(&q).is_empty());
    }
}
