//! `Split`: cut clips in two at a frame.
//!
//! Each split clip becomes two: the left half keeps the id, the right half
//! gets a new one. Linked clips split together and their right halves share
//! one new link group. The left half keeps `fade_in`, the right half keeps
//! `fade_out`. A clip whose edge is at `at` is left alone; if no clip is cut
//! the command is `NothingToDo`. Inverse: `ReplaceClips`.

use std::collections::HashSet;

use crate::model::{ClipId, Project};
use crate::time::Ns;

use super::plan::{Work, expand_linked};
use super::{EditCommand, EditError};

pub(super) fn split(
    p: &mut Project,
    at: Ns,
    clips: Option<Vec<ClipId>>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let explicit = clips.clone();
    let timeline_end = p.timeline_duration();
    let targets: Option<HashSet<ClipId>> = match clips {
        None => None,
        Some(ids) => Some(expand_linked(p, &ids)?.into_iter().collect()),
    };
    let mut w = Work::new(p);
    let at = w.frame(at);

    let old = std::mem::take(&mut w.clips);
    let mut new_ids = HashSet::new();
    let mut split_ids = HashSet::new();
    for c in old {
        let sp = w.span(&c);
        let wanted = targets.as_ref().is_none_or(|t| t.contains(&c.id));
        if wanted && sp.start < at && at < sp.end() {
            let (left, right) = w.split_clip(c, at);
            new_ids.insert(right.id);
            split_ids.insert(left.id);
            w.clips.push(left);
            w.clips.push(right);
        } else {
            w.clips.push(c);
        }
    }
    if new_ids.is_empty() {
        let at = w.ns(at).to_clock();
        return Err(EditError::Nothing(match explicit {
            Some(v) if !v.is_empty() => {
                format!("no selected clip spans {at} (a clip edge or a gap is not a split point)")
            }
            _ => format!(
                "no clip spans {at} (timeline ends at {}; a clip edge or a gap is not a split point)",
                timeline_end.to_clock()
            ),
        }));
    }
    // Say which explicitly requested clips were left alone.
    if let Some(v) = &explicit {
        let mut seen = HashSet::new();
        for id in v {
            if seen.insert(*id) && !split_ids.contains(id) {
                notes.push(format!(
                    "{id} not split: it does not span {}",
                    w.ns(at).to_clock()
                ));
            }
        }
    }
    w.regroup_new(&new_ids);
    w.commit(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Clip, LinkId};
    use crate::testutil::*;

    fn split_cmd(at: Ns) -> EditCommand {
        EditCommand::Split { at, clips: None }
    }

    /// V1 + A1 + A2 linked, 10 s from source 5 s, starting at timeline 2 s.
    fn linked() -> Project {
        let mut p = project_with_assets();
        let mk = |id, track| Clip {
            source_in: secs(5),
            link_group: Some(LinkId(90)),
            fade_in: secs(1),
            fade_out: secs(2),
            ..clip(id, track, secs(2), secs(10))
        };
        insert(&mut p, vec![mk(10, V1), mk(11, A1), mk(12, A2)]);
        p.next_id = 100;
        p
    }

    #[test]
    fn single_clip() {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10))]);
        let after = assert_round_trip(&p, split_cmd(secs(4)));
        let (l, r) = (after.clip(ClipId(10)).unwrap(), &after.clips[1]);
        assert_eq!((l.timeline_start, l.duration), (secs(0), secs(4)));
        assert_eq!(r.id, ClipId(11));
        assert_eq!(
            (r.timeline_start, r.duration, r.source_in),
            (secs(4), secs(6), secs(4))
        );
        assert_eq!(after.next_id, 12);
    }

    #[test]
    fn linked_clips_split_together_with_a_new_group() {
        let p = linked();
        let after = assert_round_trip(&p, split_cmd(secs(6)));
        assert_eq!(after.clips.len(), 6);
        let (l, r) = (
            after.clip(ClipId(10)).unwrap(),
            after.clip(ClipId(100)).unwrap(),
        );
        // Left halves keep the group, right halves share a new one.
        assert_eq!(l.link_group, Some(LinkId(90)));
        let new_group = r.link_group.unwrap();
        assert_ne!(new_group, LinkId(90));
        assert_eq!(after.linked(ClipId(100)).len(), 3);
        assert_eq!(after.linked(ClipId(10)).len(), 3);
        // Fades: left keeps fade_in, right keeps fade_out.
        assert_eq!((l.fade_in, l.fade_out), (secs(1), Ns::ZERO));
        assert_eq!((r.fade_in, r.fade_out), (Ns::ZERO, secs(2)));
        assert_eq!(r.source_in, secs(9));
    }

    #[test]
    fn selected_clip_brings_its_linked_clips() {
        let mut p = linked();
        insert(&mut p, vec![clip(20, O1, secs(0), secs(20))]);
        let cmd = EditCommand::Split {
            at: secs(6),
            clips: Some(vec![ClipId(11)]),
        };
        let after = assert_round_trip(&p, cmd);
        // The three linked clips split, the overlay clip did not.
        assert_eq!(after.clips.len(), 3 + 3 + 1);
        assert_eq!(after.clips_on_track(O1).len(), 1);
    }

    #[test]
    fn all_tracks_by_default() {
        let mut p = linked();
        insert(&mut p, vec![clip(20, O1, secs(0), secs(20))]);
        let after = assert_round_trip(&p, split_cmd(secs(6)));
        assert_eq!(after.clips.len(), 8);
    }

    #[test]
    fn edges_and_gaps_are_nothing_to_do() {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(2), secs(2))]);
        for at in [secs(2), secs(4), secs(1), secs(9)] {
            let mut work = p.clone();
            let err = split_cmd(at).apply(&mut work).unwrap_err();
            assert!(matches!(err, EditError::Nothing(_)), "{at:?}");
            assert_eq!(work, p);
        }
        // A selected clip that is not under `at` is skipped; none cut = no-op.
        let cmd = EditCommand::Split {
            at: secs(9),
            clips: Some(vec![ClipId(10)]),
        };
        assert!(matches!(
            cmd.apply(&mut p.clone()),
            Err(EditError::Nothing(_))
        ));
        let unknown = EditCommand::Split {
            at: secs(3),
            clips: Some(vec![ClipId(99)]),
        };
        assert_eq!(
            unknown.apply(&mut p.clone()),
            Err(EditError::UnknownClip(ClipId(99)))
        );
    }

    #[test]
    fn unaligned_at_is_snapped() {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10))]);
        // 4 s + 5 ns snaps back to 4 s; 4.02 s snaps to frame 121 (4.0333 s).
        let after = assert_round_trip(&p, split_cmd(Ns(4_000_000_005)));
        assert_eq!(after.clips[1].timeline_start, secs(4));
        let after = assert_round_trip(&p, split_cmd(Ns(4_020_000_000)));
        assert_eq!(after.clips[1].timeline_start, frames(121));
        assert!(FPS.is_aligned(after.clips[0].duration));
    }

    #[test]
    fn odd_frame_rates_stay_consistent() {
        // 29.97: frame boundaries are not whole nanoseconds.
        let mut p = project_with_assets();
        p.settings.fps = crate::time::FrameRate::new(30000, 1001);
        let fps = p.settings.fps;
        let c = Clip {
            timeline_start: fps.frame_to_ns(3),
            duration: fps.frame_to_ns(101),
            source_in: fps.frame_to_ns(7),
            ..clip(10, V1, secs(0), secs(1))
        };
        insert(&mut p, vec![c]);
        for at in 4..103 {
            assert_round_trip(&p, split_cmd(fps.frame_to_ns(at)));
        }
    }

    #[test]
    fn redo_form_reuses_the_same_ids() {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10))]);
        let before = p.clone();
        let applied = run(&mut p, split_cmd(secs(4)));
        let after = p.clone();
        run(&mut p, applied.inverse);
        assert!(same_content(&p, &before));
        // Replaying the recorded command gives the original ids again.
        run(&mut p, applied.command);
        assert!(same_content(&p, &after));
        assert_eq!(p.clips[1].id, ClipId(11));
    }

    #[test]
    fn summary_lists_only_the_clips_actually_split() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(10)),
                clip(12, O1, secs(20), secs(5)),
            ],
        );
        let cmd = EditCommand::Split {
            at: secs(3),
            clips: Some(vec![ClipId(10), ClipId(12)]),
        };
        let a = crate::edit::Executor::execute(&mut p, cmd, crate::model::Author::User).unwrap();
        assert_eq!(a.summary, "Split c10 at 0:00:03.000");
    }

    #[test]
    fn t07_summaries_show_the_snapped_times() {
        use crate::edit::Executor;
        use crate::model::Author;
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10))]);
        let a = Executor::execute(
            &mut p,
            EditCommand::Split {
                at: Ns(1_008_300_000),
                clips: None,
            },
            Author::User,
        )
        .unwrap();
        assert_eq!(a.summary, "Split at 0:00:01.000");
        let a = Executor::execute(
            &mut p,
            EditCommand::RippleDelete {
                range: crate::time::Range::new(Ns(2_008_300_000), secs(3)),
            },
            Author::User,
        )
        .unwrap();
        assert_eq!(a.summary, "Ripple delete 0:00:02.000 - 0:00:03.000");
    }

    #[test]
    fn t09_duplicate_ids_are_deduplicated_in_summaries() {
        use crate::edit::Executor;
        use crate::model::Author;
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10))]);
        let a = Executor::execute(
            &mut p,
            EditCommand::Lift {
                ids: vec![ClipId(10), ClipId(10)],
            },
            Author::User,
        )
        .unwrap();
        assert_eq!(a.summary, "Lift c10");
    }

    #[test]
    fn nothing_to_split_says_why() {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10))]);
        let err = split_cmd(secs(20)).apply(&mut p).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("0:00:20.000") && msg.contains("timeline ends at 0:00:10.000"),
            "{msg}"
        );
    }

    #[test]
    fn r09_unsplit_requested_clips_get_a_note_and_ids_are_deduped() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(10)),
                clip(12, O1, secs(20), secs(5)),
            ],
        );
        let cmd = EditCommand::Split {
            at: secs(3),
            clips: Some(vec![ClipId(10), ClipId(12), ClipId(12)]),
        };
        let a = crate::edit::Executor::execute(&mut p, cmd, crate::model::Author::User).unwrap();
        assert_eq!(a.notes, ["c12 not split: it does not span 0:00:03.000"]);

        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10))]);
        let cmd = EditCommand::Split {
            at: secs(1),
            clips: Some(vec![ClipId(10), ClipId(10)]),
        };
        let a = crate::edit::Executor::execute(&mut p, cmd, crate::model::Author::User).unwrap();
        assert_eq!(a.summary, "Split c10 at 0:00:01.000");
    }

    #[test]
    fn r10_negative_split_time_is_rejected() {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10))]);
        let e = split_cmd(secs(-1)).apply(&mut p).unwrap_err();
        assert!(e.to_string().contains("must not be negative"), "{e}");
    }
}
