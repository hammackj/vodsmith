//! "Generate rough cut" planning (decision Q4).
//!
//! Dead-air candidates live in the analysis cache; they reach the project
//! only through this command, as one `Batch` of `ClearPendingCuts` (the
//! author's own stale proposals) and `ProposeCuts`, so a single undo removes
//! the whole proposal. Nothing is ever applied to the timeline: the cuts are
//! `Pending` until accepted.
//!
//! Candidates that match a previously `Rejected` cut (same asset, start and
//! end each within [`REJECTED_TOLERANCE`]) are skipped, so a rejected
//! suggestion does not come back on regeneration.

use crate::edit::EditCommand;
use crate::model::{Author, CutStatus, NewSuggestedCut, Project};
use crate::time::{Ns, Range};

/// How close a candidate must be to a rejected cut (at both ends) to count as
/// the same range.
pub const REJECTED_TOLERANCE: Ns = Ns(500_000_000);

/// What [`plan_rough_cut`] decided.
#[derive(Clone, Debug, PartialEq)]
pub struct RoughCutPlan {
    /// `None` when there is nothing to clear and nothing to propose.
    pub command: Option<EditCommand>,
    /// Cuts the command proposes.
    pub proposed: Vec<NewSuggestedCut>,
    /// Candidates dropped because a rejected cut covers the same range, or
    /// they touch a cut kept as voice-over.
    pub skipped_rejected: usize,
    /// Candidates dropped for an unknown asset or an empty range.
    pub skipped_invalid: usize,
    /// Candidates dropped because another author already has a pending cut
    /// for the same range.
    pub skipped_pending: usize,
    /// Notes for the caller to show (e.g. "2 already suggested").
    pub notes: Vec<String>,
    /// Pending cuts by `author` that the command clears first.
    pub cleared: usize,
}

fn same_range(a: Range, b: Range) -> bool {
    (a.start.0 - b.start.0).abs() <= REJECTED_TOLERANCE.0
        && (a.end.0 - b.end.0).abs() <= REJECTED_TOLERANCE.0
}

/// Builds the rough-cut command for `candidates` (source time) as `author`.
/// Ranges are clamped to their asset; the command is meant to be executed as
/// the same `author`.
pub fn plan_rough_cut(
    p: &Project,
    candidates: Vec<NewSuggestedCut>,
    author: Author,
) -> RoughCutPlan {
    let mut proposed = Vec::new();
    let (mut skipped_rejected, mut skipped_invalid, mut skipped_pending) = (0, 0, 0);
    for mut c in candidates {
        let Some(asset) = p.asset(c.source.asset) else {
            skipped_invalid += 1;
            continue;
        };
        let r = &mut c.source.range;
        r.start = Ns(r.start.0.max(0));
        r.end = Ns(r.end.0.min(asset.duration.0));
        if r.is_empty() || !c.confidence.is_finite() {
            skipped_invalid += 1;
            continue;
        }
        c.confidence = c.confidence.clamp(0.0, 1.0);
        let rejected = p.suggested_cuts.iter().any(|s| {
            s.source.asset == c.source.asset
                && match s.status {
                    CutStatus::Rejected => same_range(s.source.range, c.source.range),
                    // Kept as voice-over: no cut lands on any of it again.
                    CutStatus::VoiceOver => s
                        .source
                        .range
                        .intersect(c.source.range)
                        .is_some_and(|r| !r.is_empty()),
                    _ => false,
                }
        });
        if rejected {
            skipped_rejected += 1;
            continue;
        }
        // Another author's pending cut is not cleared by this run, so a
        // duplicate would sit next to it.
        let pending = p.suggested_cuts.iter().any(|s| {
            s.status == CutStatus::Pending
                && s.author != author
                && s.source.asset == c.source.asset
                && same_range(s.source.range, c.source.range)
        });
        if pending {
            skipped_pending += 1;
            continue;
        }
        proposed.push(c);
    }
    let mut notes = Vec::new();
    if skipped_pending > 0 {
        notes.push(format!("{skipped_pending} already suggested"));
    }
    let mine: Vec<_> = p
        .suggested_cuts
        .iter()
        .filter(|s| s.status == CutStatus::Pending && s.author == author)
        .collect();
    // A re-run that would put back exactly what this author already has
    // pending changes nothing: no new ids, no undo step.
    let same = |s: &&crate::model::SuggestedCut, c: &NewSuggestedCut| {
        s.source.asset == c.source.asset
            && same_range(s.source.range, c.source.range)
            && s.reason == c.reason
            && s.confidence == c.confidence
    };
    if !proposed.is_empty()
        && mine.len() == proposed.len()
        && proposed.iter().all(|c| mine.iter().any(|s| same(s, c)))
        && mine.iter().all(|s| proposed.iter().any(|c| same(s, c)))
    {
        skipped_pending += proposed.len();
        proposed.clear();
        notes.clear();
        if skipped_pending > 0 {
            notes.push(format!("{skipped_pending} already suggested"));
        }
        return RoughCutPlan {
            command: None,
            proposed,
            skipped_rejected,
            skipped_invalid,
            skipped_pending,
            notes,
            cleared: 0,
        };
    }
    let cleared = mine.len();

    let mut commands = Vec::new();
    if cleared > 0 {
        commands.push(EditCommand::ClearPendingCuts {
            author: Some(author),
        });
    }
    if !proposed.is_empty() {
        commands.push(EditCommand::ProposeCuts {
            cuts: proposed.clone(),
        });
    }
    RoughCutPlan {
        command: (!commands.is_empty()).then_some(EditCommand::Batch { commands }),
        proposed,
        skipped_rejected,
        skipped_invalid,
        skipped_pending,
        notes,
        cleared,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Executor;
    use crate::model::{ProjectSettings, SourceRange};
    use crate::session::ProjectSession;
    use crate::testutil::*;

    fn cand(a: f64, b: f64) -> NewSuggestedCut {
        NewSuggestedCut {
            source: SourceRange {
                asset: GAME,
                range: Range::new(Ns((a * 1e9) as i64), Ns((b * 1e9) as i64)),
            },
            reason: "dead air".into(),
            confidence: 0.9,
        }
    }

    #[test]
    fn proposes_pending_cuts_and_round_trips() {
        let p = project_with_assets();
        let plan = plan_rough_cut(&p, vec![cand(10.0, 20.0), cand(30.0, 45.0)], Author::User);
        assert_eq!(plan.proposed.len(), 2);
        assert_eq!(plan.cleared, 0);
        let after = assert_round_trip(&p, plan.command.unwrap());
        assert_eq!(after.suggested_cuts.len(), 2);
        assert!(
            after
                .suggested_cuts
                .iter()
                .all(|c| c.status == CutStatus::Pending && c.author == Author::User)
        );
        // The timeline is untouched.
        assert_eq!(after.clips, p.clips);
    }

    #[test]
    fn rejected_cuts_do_not_come_back_but_near_misses_do() {
        let mut p = project_with_assets();
        let first = plan_rough_cut(&p, vec![cand(10.0, 20.0), cand(30.0, 45.0)], Author::User);
        run(&mut p, first.command.unwrap());
        let ids: Vec<_> = p
            .suggested_cuts
            .iter()
            .filter(|c| c.source.range.start == Ns(10_000_000_000))
            .map(|c| c.id)
            .collect();
        run(&mut p, EditCommand::RejectCuts { ids });

        // Regenerate: the rejected range reappears 0.4 s off, plus a cut whose
        // start is 0.6 s off (not the same), plus the other old one.
        let plan = plan_rough_cut(
            &p,
            vec![cand(10.4, 19.6), cand(10.6, 20.0), cand(30.0, 45.0)],
            Author::User,
        );
        assert_eq!(plan.skipped_rejected, 1);
        assert_eq!(plan.proposed.len(), 2);
        assert_eq!(plan.cleared, 1, "the old pending cut is replaced");
        let after = assert_round_trip(&p, plan.command.unwrap());
        let pending: Vec<_> = after
            .suggested_cuts
            .iter()
            .filter(|c| c.status == CutStatus::Pending)
            .collect();
        assert_eq!(pending.len(), 2);
        assert_eq!(
            after
                .suggested_cuts
                .iter()
                .filter(|c| c.status == CutStatus::Rejected)
                .count(),
            1
        );
    }

    #[test]
    fn only_the_authors_pending_cuts_are_cleared() {
        let mut p = project_with_assets();
        Executor::execute(
            &mut p,
            EditCommand::ProposeCuts {
                cuts: vec![cand(1.0, 9.0)],
            },
            Author::Agent,
        )
        .unwrap();
        let plan = plan_rough_cut(&p, vec![cand(20.0, 30.0)], Author::User);
        assert_eq!(plan.cleared, 0);
        let after = assert_round_trip(&p, plan.command.unwrap());
        assert_eq!(after.suggested_cuts.len(), 2);
    }

    #[test]
    fn u18_an_identical_rerun_by_the_same_author_is_a_no_op() {
        let mut p = project_with_assets();
        let cands = || vec![cand(1.0, 9.0), cand(20.0, 30.0)];
        let first = plan_rough_cut(&p, cands(), Author::User);
        Executor::execute(&mut p, first.command.unwrap(), Author::User).unwrap();
        let again = plan_rough_cut(&p, cands(), Author::User);
        assert!(again.command.is_none());
        assert_eq!(again.skipped_pending, 2);
        assert_eq!(again.cleared, 0);
        // A different set still replaces.
        let other = plan_rough_cut(&p, vec![cand(1.0, 9.0)], Author::User);
        assert!(other.command.is_some());
        assert_eq!(other.cleared, 2);
    }

    #[test]
    fn clamps_and_drops_invalid_candidates() {
        let p = project_with_assets();
        let mut bad_asset = cand(1.0, 5.0);
        bad_asset.source.asset = crate::model::AssetId(999);
        let plan = plan_rough_cut(
            &p,
            vec![cand(55.0, 70.0), cand(70.0, 80.0), bad_asset],
            Author::User,
        );
        assert_eq!(plan.skipped_invalid, 2);
        assert_eq!(plan.proposed[0].source.range.end, secs(60));
        assert!(plan.command.is_some());
    }

    #[test]
    fn nothing_to_do_gives_no_command() {
        let p = project_with_assets();
        assert!(plan_rough_cut(&p, vec![], Author::User).command.is_none());
    }

    #[test]
    fn empty_candidates_still_clear_stale_pending() {
        let mut p = project_with_assets();
        let first = plan_rough_cut(&p, vec![cand(10.0, 20.0)], Author::User);
        run(&mut p, first.command.unwrap());
        let plan = plan_rough_cut(&p, vec![], Author::User);
        assert_eq!(plan.cleared, 1);
        let after = assert_round_trip(&p, plan.command.unwrap());
        assert!(after.suggested_cuts.is_empty());
    }

    /// Through a real session: one undo step restores clear + propose.
    #[test]
    fn one_undo_step_through_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut s =
            ProjectSession::create(dir.path().join("p"), ProjectSettings::new(FPS, 1920, 1080))
                .unwrap();
        let asset = project_with_assets().assets[0].clone();
        let id = asset.id;
        s.execute(EditCommand::AddAsset { asset }, Author::User, None, None)
            .unwrap();
        let mut c = cand(10.0, 20.0);
        c.source.asset = id;
        let plan = plan_rough_cut(s.project(), vec![c.clone()], Author::User);
        s.execute(plan.command.unwrap(), Author::User, None, None)
            .unwrap();
        assert_eq!(s.project().suggested_cuts.len(), 1);
        let old = s.project().suggested_cuts[0].id;

        let mut c2 = cand(30.0, 40.0);
        c2.source.asset = id;
        let plan = plan_rough_cut(s.project(), vec![c2], Author::User);
        s.execute(plan.command.unwrap(), Author::User, None, None)
            .unwrap();
        assert_eq!(s.project().suggested_cuts.len(), 1);
        assert_ne!(s.project().suggested_cuts[0].id, old);

        s.undo().unwrap().unwrap();
        assert_eq!(s.project().suggested_cuts.len(), 1);
        assert_eq!(s.project().suggested_cuts[0].id, old);
        s.undo().unwrap().unwrap();
        assert!(s.project().suggested_cuts.is_empty());
    }

    #[test]
    fn r21_candidates_matching_another_authors_pending_cut_are_skipped() {
        let mut p = project_with_assets();
        let first = plan_rough_cut(&p, vec![cand(10.0, 20.0)], Author::User);
        run(&mut p, first.command.unwrap());
        // The agent proposes the same range plus a new one.
        let plan = plan_rough_cut(&p, vec![cand(10.0, 20.0), cand(30.0, 40.0)], Author::Agent);
        assert_eq!(plan.skipped_pending, 1);
        assert_eq!(plan.proposed.len(), 1);
        assert_eq!(plan.notes, ["1 already suggested"]);
        // Re-running as the same author with the same cuts changes nothing;
        // a different set replaces its own cuts.
        let again = plan_rough_cut(&p, vec![cand(10.0, 20.0)], Author::User);
        assert_eq!(again.skipped_pending, 1);
        assert!(again.command.is_none());
        let other = plan_rough_cut(&p, vec![cand(11.0, 25.0)], Author::User);
        assert_eq!(other.proposed.len(), 1);
        assert_eq!(other.cleared, 1);
    }
}
