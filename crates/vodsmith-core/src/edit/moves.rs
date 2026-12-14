//! `MoveClips`: move clips in time (and optionally to another track) with
//! overwrite semantics.
//!
//! - The delta is snapped to whole frames and clamped so nothing starts
//!   before 0 (reported in the notes).
//! - Linked clips always move together. With `to_track` exactly one clip
//!   moves, to a track of the same kind, and it leaves its link group (its
//!   partners stay behind).
//! - Whatever the moved clips land on is overwritten: clips underneath are
//!   removed, trimmed, or split in two. Clips that stay linked only if they
//!   still agree on start and duration afterwards (see `plan::repair_links`);
//!   the right halves of clips split by the same overwrite form a new group.

use std::collections::HashSet;

use crate::model::{ClipId, Project, TrackId};
use crate::time::Ns;

use super::plan::{Work, expand_linked};
use super::{EditCommand, EditError};

pub(super) fn move_clips(
    p: &mut Project,
    ids: Vec<ClipId>,
    delta: Ns,
    to_track: Option<TrackId>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    if ids.is_empty() {
        return Err(EditError::NothingToDo);
    }
    // A target equal to the clip's current track is no retrack at all, so the
    // linked clips move together and keep their links.
    let to_track = match to_track {
        Some(t)
            if ids
                .iter()
                .all(|id| p.clip(*id).is_some_and(|c| c.track == t)) =>
        {
            None
        }
        other => other,
    };
    let moving: Vec<ClipId> = match to_track {
        None => expand_linked(p, &ids)?,
        Some(target) => {
            let mut unique = ids.clone();
            unique.sort();
            unique.dedup();
            let [id] = unique[..] else {
                return Err(EditError::InvalidArgument(
                    "to_track moves exactly one clip",
                ));
            };
            let c = p.clip(id).ok_or(EditError::UnknownClip(id))?;
            let to = p.track(target).ok_or(EditError::UnknownTrack(target))?;
            let from = p.track(c.track).ok_or(EditError::UnknownTrack(c.track))?;
            if to.kind != from.kind {
                return Err(EditError::TrackKindMismatch {
                    clip: id,
                    track: target,
                    reason: "target track must be the same kind",
                });
            }
            vec![id]
        }
    };
    let moving_set: HashSet<ClipId> = moving.iter().copied().collect();

    let mut w = Work::new(p);
    let mut delta_f = w.frame(delta);
    let first = moving
        .iter()
        .map(|id| {
            w.span(w.clips.iter().find(|c| c.id == *id).expect("exists"))
                .start
        })
        .min()
        .unwrap_or(0);
    if first + delta_f < 0 {
        delta_f = -first;
        notes.push("move clamped at the start of the timeline".to_string());
    }
    let last_end = moving
        .iter()
        .map(|id| {
            w.span(w.clips.iter().find(|c| c.id == *id).expect("exists"))
                .end()
        })
        .max()
        .unwrap_or(0);
    if w.ns(last_end.saturating_add(delta_f)) > crate::time::MAX_TIME {
        return Err(EditError::Invalid(
            "move would go past the time limit (1000 hours)".to_string(),
        ));
    }
    let retrack = to_track.filter(|t| {
        let c = w.clips.iter().find(|c| c.id == moving[0]).expect("exists");
        c.track != *t
    });
    if delta_f == 0 && retrack.is_none() {
        return Err(EditError::Nothing(if delta.0 == 0 {
            "the move is zero".to_string()
        } else if first == 0 && delta.0 < 0 {
            "move clamped to zero: the clip is already at 0:00:00.000".to_string()
        } else {
            "the move is less than one frame".to_string()
        }));
    }

    // Place the moved clips, remembering where each one lands.
    let mut landings = Vec::with_capacity(moving.len());
    for id in &moving {
        let mut c = w.get(*id).clone();
        let mut sp = w.span(&c);
        sp.start += delta_f;
        w.put(&mut c, sp);
        if let Some(t) = retrack {
            c.track = t;
            c.link_group = None;
        }
        landings.push((c.track, sp.start, sp.end()));
        *w.get(*id) = c;
    }

    let mut new_ids = HashSet::new();
    for (track, s, e) in landings {
        let tracks = HashSet::from([track]);
        new_ids.extend(w.clear_span(Some(&tracks), s, e, &moving_set));
    }
    w.regroup_new(&new_ids);
    w.commit(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Clip, LinkId};
    use crate::testutil::*;

    fn mv(ids: &[u64], delta: Ns) -> EditCommand {
        EditCommand::MoveClips {
            ids: ids.iter().map(|i| ClipId(*i)).collect(),
            delta,
            to_track: None,
        }
    }

    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(4)),
                Clip {
                    source_in: secs(10),
                    ..clip(11, V1, secs(10), secs(4))
                },
            ],
        );
        p
    }

    #[test]
    fn into_a_gap() {
        let p = base();
        let after = assert_round_trip(&p, mv(&[10], secs(3)));
        assert_eq!(after.clip(ClipId(10)).unwrap().timeline_start, secs(3));
        assert_eq!(after.clips.len(), 2);
        // Backwards works too, and a frame-sized nudge.
        assert_round_trip(&p, mv(&[11], secs(-5)));
        assert_round_trip(&p, mv(&[11], frames(1)));
    }

    #[test]
    fn overwrites_the_left_part_of_a_clip() {
        let p = base();
        // c10 lands on [8, 12): c11 [10, 14) loses its first two seconds.
        let after = assert_round_trip(&p, mv(&[10], secs(8)));
        let c11 = after.clip(ClipId(11)).unwrap();
        assert_eq!((c11.timeline_start, c11.duration), (secs(12), secs(2)));
        assert_eq!(c11.source_in, secs(12));
    }

    #[test]
    fn overwrites_the_right_part_of_a_clip() {
        let p = base();
        // c11 lands on [2, 6): c10 [0, 4) is cut to [0, 2).
        let after = assert_round_trip(&p, mv(&[11], secs(-8)));
        let c10 = after.clip(ClipId(10)).unwrap();
        assert_eq!((c10.timeline_start, c10.duration), (secs(0), secs(2)));
    }

    #[test]
    fn fully_covered_clip_disappears() {
        let mut p = base();
        insert(&mut p, vec![clip(12, V1, secs(20), secs(10))]);
        let after = assert_round_trip(&p, mv(&[12], secs(-12)));
        // c12 now covers [8, 18): c11 [10, 14) is gone.
        assert!(after.clip(ClipId(11)).is_none());
    }

    #[test]
    fn landing_inside_a_longer_clip_splits_it() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(10)),
                Clip {
                    source_in: secs(30),
                    ..clip(11, V1, secs(20), secs(2))
                },
            ],
        );
        let after = assert_round_trip(&p, mv(&[11], secs(-16)));
        // c11 at [4, 6): c10 becomes [0, 4) and [6, 10).
        let v1: Vec<_> = after
            .clips_on_track(V1)
            .iter()
            .map(|c| (c.timeline_start, c.duration))
            .collect();
        assert_eq!(
            v1,
            [(secs(0), secs(4)), (secs(4), secs(2)), (secs(6), secs(4))]
        );
        assert_eq!(after.clips_on_track(V1)[2].source_in, secs(6));
    }

    #[test]
    fn linked_group_moves_together() {
        let mut p = project_with_assets();
        let mk = |id, track| Clip {
            link_group: Some(LinkId(90)),
            ..clip(id, track, secs(1), secs(3))
        };
        insert(&mut p, vec![mk(10, V1), mk(11, A1), mk(12, A2)]);
        let after = assert_round_trip(&p, mv(&[11], secs(5)));
        for id in [10, 11, 12] {
            assert_eq!(after.clip(ClipId(id)).unwrap().timeline_start, secs(6));
        }
        assert_eq!(after.linked(ClipId(10)).len(), 3);
    }

    #[test]
    fn moved_group_over_a_group_keeps_both_consistent() {
        let mut p = project_with_assets();
        let mk = |id, track, start, group| Clip {
            link_group: Some(LinkId(group)),
            ..clip(id, track, secs(start), secs(10))
        };
        insert(
            &mut p,
            vec![
                mk(10, V1, 0, 90),
                mk(11, A1, 0, 90),
                mk(20, V1, 20, 91),
                mk(21, A1, 20, 91),
            ],
        );
        // 91 lands on [5, 15): 90 loses its tail on both tracks.
        let after = assert_round_trip(&p, mv(&[20], secs(-15)));
        assert_eq!(after.linked(ClipId(10)), [ClipId(10), ClipId(11)]);
        assert_eq!(after.clip(ClipId(10)).unwrap().duration, secs(5));
    }

    #[test]
    fn overwriting_half_a_group_unlinks_it() {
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
                    source_in: secs(20),
                    ..clip(30, V1, secs(20), secs(2))
                },
            ],
        );
        let after = assert_round_trip(&p, mv(&[30], secs(-16)));
        assert_eq!(after.clip(ClipId(10)).unwrap().link_group, None);
        assert_eq!(after.clip(ClipId(11)).unwrap().link_group, None);
    }

    #[test]
    fn clamps_at_zero() {
        let p = base();
        let mut work = p.clone();
        let applied = crate::edit::Executor::execute(
            &mut work,
            mv(&[11], secs(-100)),
            crate::model::Author::User,
        )
        .unwrap();
        assert_eq!(work.clip(ClipId(11)).unwrap().timeline_start, secs(0));
        assert_eq!(applied.notes.len(), 1);
        // c11 covered c10 entirely.
        assert!(work.clip(ClipId(10)).is_none());
        assert_round_trip(&p, mv(&[11], secs(-100)));
    }

    #[test]
    fn to_track_moves_one_clip_and_unlinks_it() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                Clip {
                    link_group: Some(LinkId(90)),
                    ..clip(10, A1, secs(0), secs(4))
                },
                Clip {
                    link_group: Some(LinkId(90)),
                    stream_index: Some(0),
                    ..clip(11, A2, secs(0), secs(4))
                },
            ],
        );
        // Move the A1 clip to A2? Occupied: overwrite it (c11 vanishes).
        let cmd = EditCommand::MoveClips {
            ids: vec![ClipId(10)],
            delta: Ns::ZERO,
            to_track: Some(A2),
        };
        let after = assert_round_trip(&p, cmd);
        assert_eq!(after.clip(ClipId(10)).unwrap().track, A2);
        assert_eq!(after.clip(ClipId(10)).unwrap().link_group, None);
        assert!(after.clip(ClipId(11)).is_none());
    }

    #[test]
    fn errors() {
        let p = base();
        let run = |cmd: EditCommand| cmd.apply(&mut p.clone()).unwrap_err();
        assert_eq!(run(mv(&[], secs(1))), EditError::NothingToDo);
        assert!(matches!(run(mv(&[10], Ns::ZERO)), EditError::Nothing(_)));
        assert_eq!(run(mv(&[99], secs(1))), EditError::UnknownClip(ClipId(99)));
        let to = |ids: &[u64], t| EditCommand::MoveClips {
            ids: ids.iter().map(|i| ClipId(*i)).collect(),
            delta: secs(1),
            to_track: Some(t),
        };
        assert!(matches!(
            run(to(&[10], A1)),
            EditError::TrackKindMismatch { .. }
        ));
        assert!(matches!(
            run(to(&[10], O1)),
            EditError::TrackKindMismatch { .. }
        ));
        assert!(matches!(
            run(to(&[10, 11], O1)),
            EditError::InvalidArgument(_)
        ));
        assert_eq!(
            run(to(&[10], TrackId(99))),
            EditError::UnknownTrack(TrackId(99))
        );
    }

    #[test]
    fn to_track_equal_to_the_current_track_is_no_retrack() {
        let mut p = project_with_assets();
        let mk = |id, track| Clip {
            link_group: Some(LinkId(90)),
            ..clip(id, track, secs(5), secs(4))
        };
        insert(&mut p, vec![mk(10, V1), mk(11, A1)]);
        let cmd = EditCommand::MoveClips {
            ids: vec![ClipId(10)],
            delta: secs(2),
            to_track: Some(V1),
        };
        let after = assert_round_trip(&p, cmd);
        for id in [10, 11] {
            let c = after.clip(ClipId(id)).unwrap();
            assert_eq!(c.timeline_start, secs(7));
            assert_eq!(c.link_group, Some(LinkId(90)));
        }
    }

    #[test]
    fn clamped_to_zero_says_so() {
        let p = base();
        let err = mv(&[10], secs(-1)).apply(&mut p.clone()).unwrap_err();
        assert!(err.to_string().contains("already at 0:00:00"), "{err}");
    }

    #[test]
    fn r06_move_past_the_time_limit_is_rejected() {
        let p = base();
        let e = mv(&[10], crate::time::MAX_TIME)
            .apply(&mut p.clone())
            .unwrap_err();
        assert!(e.to_string().contains("time limit"), "{e}");
    }

    #[test]
    fn r07_clamped_move_labels_show_the_applied_delta() {
        let mut p = base();
        let a = crate::edit::Executor::execute(
            &mut p,
            mv(&[11], secs(-20)),
            crate::model::Author::User,
        )
        .unwrap();
        assert_eq!(a.summary, "Move c11 by -0:00:10.000");
        assert!(!a.notes.is_empty());
    }
}
