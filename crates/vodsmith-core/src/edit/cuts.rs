//! Suggested cuts: `ProposeCuts`, `AcceptCuts`, `RejectCuts`,
//! `ClearPendingCuts` and the `ReplaceCuts` primitive (decisions Q4, Q10).
//!
//! Cuts are anchored in source time. Accepting maps them through the video
//! clips to timeline ranges (`Project::cut_timeline_ranges`), merges ranges
//! that overlap or touch, and ripple-deletes them back to front in one
//! `Batch` together with the status change, so one undo restores both.
//! Cuts with no timeline mapping are *stale*: skipped, with a note.
//!
//! `ProposeCuts` stamps the author of the executor call on the cuts.

use std::collections::HashSet;

use crate::model::{Author, CutId, CutStatus, NewSuggestedCut, Project, SuggestedCut};
use crate::time::Range;

use super::{EditCommand, EditError, used_ids};

pub(super) fn propose_cuts(
    p: &mut Project,
    cuts: Vec<NewSuggestedCut>,
    author: Author,
) -> Result<EditCommand, EditError> {
    if cuts.is_empty() {
        return Err(EditError::NothingToDo);
    }
    for c in &cuts {
        let asset = p
            .asset(c.source.asset)
            .ok_or(EditError::UnknownAsset(c.source.asset))?;
        let r = c.source.range;
        if r.is_empty() || r.start.0 < 0 || r.end > asset.duration {
            return Err(EditError::InvalidArgument(
                "a cut needs a non-empty source range inside its asset",
            ));
        }
        if !c.confidence.is_finite() || !(0.0..=1.0).contains(&c.confidence) {
            return Err(EditError::InvalidArgument(
                "cut confidence must be between 0.0 and 1.0",
            ));
        }
    }
    let new: Vec<SuggestedCut> = cuts
        .into_iter()
        .map(|c| SuggestedCut {
            id: CutId(p.alloc_id()),
            source: c.source,
            reason: c.reason,
            confidence: c.confidence,
            author,
            status: CutStatus::Pending,
        })
        .collect();
    let ids = new.iter().map(|c| c.id).collect();
    p.suggested_cuts.extend(new);
    Ok(EditCommand::ReplaceCuts {
        remove: ids,
        insert: Vec::new(),
    })
}

/// Removes `remove`, then inserts `insert`; returns the inverse. Same shape
/// and checks as `replace_markers`.
pub(super) fn replace_cuts(
    p: &mut Project,
    remove: Vec<CutId>,
    insert: Vec<SuggestedCut>,
) -> Result<EditCommand, EditError> {
    if remove.is_empty() && insert.is_empty() {
        return Err(EditError::NothingToDo);
    }
    let mut removing = HashSet::new();
    for id in &remove {
        if p.suggested_cuts.iter().all(|c| c.id != *id) {
            return Err(EditError::UnknownCut(*id));
        }
        if !removing.insert(*id) {
            return Err(EditError::DuplicateCut(*id));
        }
    }
    let mut taken = used_ids(p, &HashSet::new());
    // Ids being removed are free again.
    for id in &removing {
        taken.remove(&id.0);
    }
    for c in &insert {
        if !taken.insert(c.id.0) {
            let clash = p
                .suggested_cuts
                .iter()
                .any(|e| e.id == c.id && !removing.contains(&e.id))
                || insert.iter().filter(|o| o.id == c.id).count() > 1;
            return Err(if clash {
                EditError::DuplicateCut(c.id)
            } else {
                EditError::IdInUse(c.id.0)
            });
        }
        if !c.confidence.is_finite() {
            return Err(EditError::InvalidArgument("cut confidence must be finite"));
        }
    }
    let mut removed = Vec::with_capacity(remove.len());
    for id in &remove {
        if let Some(i) = p.suggested_cuts.iter().position(|c| c.id == *id) {
            removed.push(p.suggested_cuts.remove(i));
        }
    }
    let inserted = insert.iter().map(|c| c.id).collect();
    for c in &insert {
        p.reserve_id(c.id.0);
    }
    p.suggested_cuts.extend(insert);
    Ok(EditCommand::ReplaceCuts {
        remove: inserted,
        insert: removed,
    })
}

/// Unique ids in the given order, each checked to exist.
fn unique_existing(p: &Project, ids: &[CutId]) -> Result<Vec<CutId>, EditError> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in ids {
        if p.suggested_cuts.iter().all(|c| c.id != *id) {
            return Err(EditError::UnknownCut(*id));
        }
        if seen.insert(*id) {
            out.push(*id);
        }
    }
    Ok(out)
}

fn with_status(p: &Project, ids: &[CutId], status: CutStatus) -> Vec<SuggestedCut> {
    ids.iter()
        .filter_map(|id| p.suggested_cuts.iter().find(|c| c.id == *id))
        .map(|c| SuggestedCut {
            status,
            ..c.clone()
        })
        .collect()
}

pub(super) fn accept_cuts(
    p: &mut Project,
    ids: Vec<CutId>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let ids = unique_existing(p, &ids)?;
    if ids.is_empty() {
        return Err(EditError::NothingToDo);
    }
    let mut local_notes = Vec::new();
    let (mut stale, mut accept, mut ranges) = (Vec::new(), Vec::new(), Vec::new());
    for id in &ids {
        let cut = p
            .suggested_cuts
            .iter()
            .find(|c| c.id == *id)
            .expect("checked above");
        if cut.status == CutStatus::Accepted {
            local_notes.push(format!("{id} was already accepted"));
            continue;
        }
        let mapped = p.cut_timeline_ranges(cut);
        if mapped.is_empty() {
            local_notes.push(format!(
                "{id} is stale (its source is no longer on the timeline) and was skipped"
            ));
            stale.push(*id);
            continue;
        }
        ranges.extend(mapped);
        accept.push(*id);
    }
    if accept.is_empty() {
        return if stale.is_empty() {
            Err(if local_notes.is_empty() {
                EditError::NothingToDo
            } else {
                EditError::Nothing(local_notes.join("; "))
            })
        } else {
            Err(EditError::StaleCuts(stale))
        };
    }

    // Merge overlapping and touching ranges; delete back to front so the
    // earlier ranges are still where they were measured.
    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<Range> = Vec::new();
    for r in ranges {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    let mut commands: Vec<EditCommand> = merged
        .into_iter()
        .rev()
        .map(|range| EditCommand::RippleDelete { range })
        .collect();
    commands.push(EditCommand::ReplaceCuts {
        insert: with_status(p, &accept, CutStatus::Accepted),
        remove: accept,
    });
    let inverse = EditCommand::Batch { commands }.apply_noted(p, notes)?;
    notes.extend(local_notes);
    Ok(inverse)
}

pub(super) fn reject_cuts(
    p: &mut Project,
    ids: Vec<CutId>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let ids = unique_existing(p, &ids)?;
    let mut change = Vec::new();
    for id in ids {
        let cut = p
            .suggested_cuts
            .iter()
            .find(|c| c.id == id)
            .expect("exists");
        match cut.status {
            CutStatus::Pending | CutStatus::VoiceOver => change.push(id),
            CutStatus::Rejected => {}
            CutStatus::Accepted => notes.push(format!(
                "{id} is already accepted and was skipped (undo the accept instead)"
            )),
        }
    }
    let insert = with_status(p, &change, CutStatus::Rejected);
    replace_cuts(p, change, insert)
}

/// Keeps cuts as the game's voice-over: pending or rejected cuts become
/// `CutStatus::VoiceOver` (the timeline is untouched; the effect fix-up
/// regenerates the boost and duck envelopes in the same step).
pub(super) fn keep_as_voice_over(
    p: &mut Project,
    ids: Vec<CutId>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let ids = unique_existing(p, &ids)?;
    let mut change = Vec::new();
    for id in ids {
        let cut = p
            .suggested_cuts
            .iter()
            .find(|c| c.id == id)
            .expect("exists");
        match cut.status {
            CutStatus::Pending | CutStatus::Rejected => change.push(id),
            CutStatus::VoiceOver => {}
            CutStatus::Accepted => notes.push(format!(
                "{id} is already accepted (cut) and was skipped (undo the accept instead)"
            )),
        }
    }
    let insert = with_status(p, &change, CutStatus::VoiceOver);
    replace_cuts(p, change, insert)
}

pub(super) fn clear_pending_cuts(
    p: &mut Project,
    author: Option<Author>,
) -> Result<EditCommand, EditError> {
    let ids: Vec<CutId> = p
        .suggested_cuts
        .iter()
        .filter(|c| c.status == CutStatus::Pending && author.is_none_or(|a| a == c.author))
        .map(|c| c.id)
        .collect();
    replace_cuts(p, ids, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Executor;
    use crate::model::{ClipId, LinkId, SourceRange};
    use crate::query::check_invariants;
    use crate::testutil::*;
    use crate::time::Ns;

    fn new_cut(a: i64, b: i64) -> NewSuggestedCut {
        NewSuggestedCut {
            source: SourceRange {
                asset: GAME,
                range: Range::new(secs(a), secs(b)),
            },
            reason: "silence".into(),
            confidence: 0.8,
        }
    }

    fn propose(p: &mut Project, cuts: &[(i64, i64)]) -> Vec<CutId> {
        let cuts = cuts.iter().map(|&(a, b)| new_cut(a, b)).collect();
        run(p, EditCommand::ProposeCuts { cuts });
        p.suggested_cuts.iter().map(|c| c.id).collect()
    }

    /// V1 c10 [0,20) = source 0..20, c11 [20,40) = source 40..60 (a cut in
    /// the source between 20 and 40); A1 under the first; A1 c13 [20,40).
    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                Clip2::v(10, 0, 20, 0),
                Clip2::v(11, 20, 20, 40),
                Clip2::a(12, 0, 20, 0),
                Clip2::a(13, 20, 20, 40),
            ],
        );
        p
    }

    struct Clip2;
    impl Clip2 {
        fn v(id: u64, start: i64, dur: i64, src: i64) -> crate::model::Clip {
            crate::model::Clip {
                source_in: secs(src),
                link_group: Some(LinkId(80 + start as u64)),
                ..clip(id, V1, secs(start), secs(dur))
            }
        }
        fn a(id: u64, start: i64, dur: i64, src: i64) -> crate::model::Clip {
            crate::model::Clip {
                source_in: secs(src),
                link_group: Some(LinkId(80 + start as u64)),
                ..clip(id, A1, secs(start), secs(dur))
            }
        }
    }

    #[test]
    fn propose_stamps_author_and_round_trips() {
        let p = base();
        let cmd = EditCommand::ProposeCuts {
            cuts: vec![new_cut(2, 4), new_cut(6, 7)],
        };
        let after = assert_round_trip(&p, cmd.clone());
        assert_eq!(after.suggested_cuts.len(), 2);
        assert!(
            after
                .suggested_cuts
                .iter()
                .all(|c| c.author == Author::User && c.status == CutStatus::Pending)
        );

        let mut work = p.clone();
        let applied = Executor::execute(&mut work, cmd, Author::Agent).unwrap();
        assert!(
            work.suggested_cuts
                .iter()
                .all(|c| c.author == Author::Agent)
        );
        // Redo is the resolved form: same ids, same author.
        assert!(matches!(applied.command, EditCommand::ReplaceCuts { .. }));
        let mut again = p.clone();
        applied.command.apply(&mut again).unwrap();
        assert_eq!(again.suggested_cuts, work.suggested_cuts);
    }

    #[test]
    fn propose_validates() {
        let p = base();
        let mut w = p.clone();
        let bad = |f: fn(&mut NewSuggestedCut)| {
            let mut c = new_cut(2, 4);
            f(&mut c);
            EditCommand::ProposeCuts { cuts: vec![c] }
        };
        assert_eq!(
            EditCommand::ProposeCuts { cuts: vec![] }.apply(&mut w),
            Err(EditError::NothingToDo)
        );
        assert!(matches!(
            bad(|c| c.source.asset = crate::model::AssetId(77)).apply(&mut w),
            Err(EditError::UnknownAsset(_))
        ));
        for cmd in [
            bad(|c| c.source.range = Range::new(secs(4), secs(4))),
            bad(|c| c.source.range = Range::new(secs(50), secs(70))),
            bad(|c| c.source.range = Range::new(Ns(-1), secs(1))),
            bad(|c| c.confidence = 1.5),
            bad(|c| c.confidence = f32::NAN),
        ] {
            assert!(matches!(
                cmd.apply(&mut w),
                Err(EditError::InvalidArgument(_))
            ));
        }
        // One bad cut rejects all and does not consume ids.
        let both = EditCommand::ProposeCuts {
            cuts: vec![new_cut(1, 2), new_cut(50, 70)],
        };
        assert!(both.apply(&mut w).is_err());
        assert_eq!(w, p);
    }

    #[test]
    fn accept_ripple_deletes_and_undo_restores_everything() {
        let mut p = base();
        let ids = propose(&mut p, &[(5, 8)]);
        let after = assert_round_trip(&p, EditCommand::AcceptCuts { ids: ids.clone() });
        assert_eq!(after.timeline_duration(), secs(37));
        assert_eq!(after.suggested_cuts[0].status, CutStatus::Accepted);
        // The audio went with it (c12 keeps the part before the cut), and the
        // clip after the cut moved.
        assert_eq!(after.clip(ClipId(12)).unwrap().duration, secs(5));
        assert_eq!(
            after
                .clips_on_track(A1)
                .iter()
                .map(|c| c.duration.0)
                .sum::<i64>(),
            secs(37).0
        );
        assert_eq!(after.clip(ClipId(11)).unwrap().timeline_start, secs(17));
        // Undo restored the Pending status too (assert_round_trip compared).
        assert_eq!(p.suggested_cuts[0].status, CutStatus::Pending);
    }

    #[test]
    fn overlapping_and_touching_cuts_merge_before_deleting() {
        let mut p = base();
        // (2,6) and (4,9) overlap; (9,10) touches; (12,13) is separate.
        let ids = propose(&mut p, &[(2, 6), (4, 9), (9, 10), (12, 13)]);
        let mut work = p.clone();
        let applied =
            Executor::execute(&mut work, EditCommand::AcceptCuts { ids }, Author::User).unwrap();
        // 2..10 and 12..13 gone: 40 - 8 - 1.
        assert_eq!(work.timeline_duration(), secs(31));
        let EditCommand::Batch { commands } = &applied.inverse else {
            panic!("{:?}", applied.inverse)
        };
        assert!(commands.len() >= 3);
        // Cut 2..10 (merged) and 12..13: the first clip keeps only [0,2).
        assert_eq!(work.clip(ClipId(10)).map(|c| c.duration), Some(secs(2)));
        check_invariants(&work).unwrap();
        assert_round_trip(
            &p,
            EditCommand::AcceptCuts {
                ids: p.suggested_cuts.iter().map(|c| c.id).collect(),
            },
        );
    }

    #[test]
    fn cut_spanning_a_clip_edge() {
        let mut p = base();
        // Source 15..45 covers the end of c10 (15..20) and the start of c11
        // (40..45): two timeline pieces [15,20) and [20,25) that merge.
        let ids = propose(&mut p, &[(15, 45)]);
        assert_eq!(p.cut_timeline_ranges(&p.suggested_cuts[0]).len(), 1);
        let after = assert_round_trip(&p, EditCommand::AcceptCuts { ids });
        assert_eq!(after.timeline_duration(), secs(30));
    }

    #[test]
    fn stale_cuts_are_skipped_with_a_note() {
        let mut p = base();
        // Source 25..35 is not on the timeline; 5..6 is.
        let ids = propose(&mut p, &[(25, 35), (5, 6)]);
        assert!(p.is_stale(&p.suggested_cuts[0]));
        assert!(!p.is_stale(&p.suggested_cuts[1]));
        let mut work = p.clone();
        let applied = Executor::execute(
            &mut work,
            EditCommand::AcceptCuts { ids: ids.clone() },
            Author::User,
        )
        .unwrap();
        assert_eq!(applied.notes.len(), 1);
        assert!(applied.notes[0].contains("stale"));
        assert_eq!(work.suggested_cuts[0].status, CutStatus::Pending);
        assert_eq!(work.suggested_cuts[1].status, CutStatus::Accepted);
        assert_eq!(work.timeline_duration(), secs(39));
        assert_round_trip(&p, EditCommand::AcceptCuts { ids: ids.clone() });

        // Only stale ones: an error naming them; nothing changes.
        let mut w = p.clone();
        assert_eq!(
            EditCommand::AcceptCuts { ids: vec![ids[0]] }.apply(&mut w),
            Err(EditError::StaleCuts(vec![ids[0]]))
        );
        assert_eq!(w, p);
    }

    #[test]
    fn accept_twice_and_unknown_ids() {
        let mut p = base();
        let ids = propose(&mut p, &[(5, 8)]);
        run(&mut p, EditCommand::AcceptCuts { ids: ids.clone() });
        let mut w = p.clone();
        assert_eq!(
            EditCommand::AcceptCuts { ids: ids.clone() }.apply(&mut w),
            Err(EditError::Nothing(format!(
                "{} was already accepted",
                ids[0]
            )))
        );
        assert_eq!(
            EditCommand::AcceptCuts {
                ids: vec![CutId(999)]
            }
            .apply(&mut w),
            Err(EditError::UnknownCut(CutId(999)))
        );
        assert_eq!(
            EditCommand::AcceptCuts { ids: vec![] }.apply(&mut w),
            Err(EditError::NothingToDo)
        );
        // Duplicate ids in one call are harmless.
        let mut q = base();
        let ids = propose(&mut q, &[(5, 8)]);
        assert_round_trip(
            &q,
            EditCommand::AcceptCuts {
                ids: vec![ids[0], ids[0]],
            },
        );
    }

    #[test]
    fn reject_and_clear_round_trip() {
        let mut p = base();
        let ids = propose(&mut p, &[(1, 2), (3, 4), (5, 6)]);
        let after = assert_round_trip(
            &p,
            EditCommand::RejectCuts {
                ids: vec![ids[0], ids[1]],
            },
        );
        assert_eq!(after.suggested_cuts[0].status, CutStatus::Rejected);
        assert_eq!(after.suggested_cuts[2].status, CutStatus::Pending);
        // Rejecting twice is nothing to do; rejecting nothing new too.
        let mut w = after.clone();
        assert_eq!(
            EditCommand::RejectCuts { ids: vec![ids[0]] }.apply(&mut w),
            Err(EditError::NothingToDo)
        );

        // Clearing keeps the rejected ones.
        let cleared = assert_round_trip(&after, EditCommand::ClearPendingCuts { author: None });
        assert_eq!(cleared.suggested_cuts.len(), 2);
        assert!(
            cleared
                .suggested_cuts
                .iter()
                .all(|c| c.status == CutStatus::Rejected)
        );
        let mut w = cleared.clone();
        assert_eq!(
            EditCommand::ClearPendingCuts { author: None }.apply(&mut w),
            Err(EditError::NothingToDo)
        );
    }

    #[test]
    fn clear_by_author_and_reject_skips_accepted() {
        let mut p = base();
        let user = propose(&mut p, &[(1, 2)]);
        Executor::execute(
            &mut p,
            EditCommand::ProposeCuts {
                cuts: vec![new_cut(3, 4), new_cut(5, 6)],
            },
            Author::Agent,
        )
        .unwrap();
        let after = assert_round_trip(
            &p,
            EditCommand::ClearPendingCuts {
                author: Some(Author::Agent),
            },
        );
        assert_eq!(after.suggested_cuts.len(), 1);
        assert_eq!(after.suggested_cuts[0].id, user[0]);

        run(&mut p, EditCommand::AcceptCuts { ids: user.clone() });
        let agent_ids: Vec<_> = p.suggested_cuts.iter().map(|c| c.id).collect();
        let mut work = p.clone();
        let applied = Executor::execute(
            &mut work,
            EditCommand::RejectCuts { ids: agent_ids },
            Author::User,
        )
        .unwrap();
        assert_eq!(applied.notes.len(), 1);
        assert_eq!(work.suggested_cuts[0].status, CutStatus::Accepted);
    }

    #[test]
    fn selectors() {
        let mut p = base();
        let ids = propose(&mut p, &[(1, 2), (25, 35), (45, 55)]);
        // c11 shows source 40..60 at timeline 20..40, so 45..55 is 25..35.
        p.suggested_cuts[0].confidence = 0.9;
        p.suggested_cuts[1].confidence = 0.4;
        p.suggested_cuts[2].confidence = 0.6;
        assert_eq!(p.cuts_with_confidence_at_least(0.6), [ids[0], ids[2]]);
        assert_eq!(p.cuts_with_confidence_at_least(0.0).len(), 3);
        assert!(p.cuts_with_confidence_at_least(0.95).is_empty());
        assert_eq!(p.cuts_in_range(Range::new(secs(0), secs(5))), [ids[0]]);
        assert_eq!(p.cuts_in_range(Range::new(secs(30), secs(31))), [ids[2]]);
        assert!(p.cuts_in_range(Range::new(secs(10), secs(20))).is_empty());
        assert!(p.is_stale(&p.suggested_cuts[1]));
    }

    #[test]
    fn replace_cuts_checks_ids() {
        let mut p = base();
        let ids = propose(&mut p, &[(1, 2)]);
        let cut = p.suggested_cuts[0].clone();
        let mut w = p.clone();
        // Id of a track.
        let clash = SuggestedCut {
            id: CutId(1),
            ..cut.clone()
        };
        assert_eq!(
            EditCommand::ReplaceCuts {
                remove: vec![],
                insert: vec![clash]
            }
            .apply(&mut w),
            Err(EditError::IdInUse(1))
        );
        // Existing cut id.
        assert_eq!(
            EditCommand::ReplaceCuts {
                remove: vec![],
                insert: vec![cut.clone()]
            }
            .apply(&mut w),
            Err(EditError::DuplicateCut(ids[0]))
        );
        // Same id removed and reinserted is fine.
        assert!(
            EditCommand::ReplaceCuts {
                remove: vec![ids[0]],
                insert: vec![cut]
            }
            .apply(&mut w)
            .is_ok()
        );
        assert_eq!(
            EditCommand::ReplaceCuts {
                remove: vec![CutId(404)],
                insert: vec![]
            }
            .apply(&mut w),
            Err(EditError::UnknownCut(CutId(404)))
        );
    }
}
