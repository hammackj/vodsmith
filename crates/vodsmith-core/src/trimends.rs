//! "Trim dead ends" planning: remove the dead air before the first
//! thing said and after the last thing said.
//!
//! The speech itself (spans in source time, from a transcript or the Mic
//! silence) is found by `vodsmith-media`; this module maps it through the
//! clips to timeline time, so a speech moment inside an already removed part
//! does not count, and builds the edit: one `Batch` of ripple deletes (tail
//! first, so the head range is still valid), i.e. one undo step that cuts
//! every track and keeps linked audio in sync.
//!
//! The series intro and outro ([`crate::model::Bookends`]) are kept: the
//! head starts after the intro and the tail stops at the outro, which has no
//! speech of its own and would otherwise go with the dead air.
//!
//! Other moments worth keeping (the rough cut's window around a learned
//! sound, e.g. the level-up ding) are added to the speech with
//! [`add_keeps`], so a ding in the quiet at either end is not trimmed.

use crate::edit::{EditCommand, EditError};
use crate::model::{AssetId, ClipId, Project};
use crate::time::{Ns, Range};

/// Speech of one recording, in its source time.
#[derive(Clone, Debug, PartialEq)]
pub struct AssetSpans {
    pub asset: AssetId,
    /// Ascending.
    pub spans: Vec<Range>,
}

/// Adds `keeps` (moments that must stay, in source time) to `speech`, as if
/// something was said there. Each recording keeps one entry, spans sorted.
pub fn add_keeps(speech: &mut Vec<AssetSpans>, keeps: Vec<AssetSpans>) {
    for k in keeps {
        match speech.iter_mut().find(|s| s.asset == k.asset) {
            Some(s) => {
                s.spans.extend(k.spans);
                s.spans.sort_by_key(|r| (r.start, r.end));
            }
            None => speech.push(k),
        }
    }
}

/// How much silence stays around the speech.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrimEndsOptions {
    /// Kept before the first speech.
    pub lead_in: Ns,
    /// Kept after the last speech.
    pub tail_out: Ns,
}

/// What [`plan_trim_ends`] decided. Times are timeline times.
#[derive(Clone, Debug, PartialEq)]
pub struct TrimEndsPlan {
    /// First speech that is on the timeline.
    pub first_speech: Ns,
    /// End of the last speech that is on the timeline.
    pub last_speech: Ns,
    /// Removed from the start (frame aligned, never clips speech).
    pub head: Option<Range>,
    /// Removed from the end.
    pub tail: Option<Range>,
    /// `None` when both sides are already tight (`reason` says so).
    pub command: Option<EditCommand>,
    /// Why there is nothing to do.
    pub reason: Option<String>,
}

fn secs_text(n: Ns) -> String {
    format!("{:.1} s", n.as_secs_f64())
}

impl TrimEndsPlan {
    /// "Trimmed 42.3 s from the start and 18.0 s from the end" (or "Would
    /// trim ..." for `dry_run`).
    pub fn summary(&self, dry_run: bool) -> String {
        let verb = if dry_run { "Would trim" } else { "Trimmed" };
        match (self.head, self.tail) {
            (Some(h), Some(t)) => format!(
                "{verb} {} from the start and {} from the end",
                secs_text(h.len()),
                secs_text(t.len())
            ),
            (Some(h), None) => format!("{verb} {} from the start", secs_text(h.len())),
            (None, Some(t)) => format!("{verb} {} from the end", secs_text(t.len())),
            (None, None) => self
                .reason
                .clone()
                .unwrap_or_else(|| "Nothing to trim".into()),
        }
    }

    /// Total length removed.
    pub fn removed(&self) -> Ns {
        Ns(self.head.map_or(0, |r| r.len().0) + self.tail.map_or(0, |r| r.len().0))
    }
}

/// First and last speech on the timeline: every non-title clip of an asset
/// with speech contributes the part of each span that its source window
/// shows.
pub fn timeline_speech_bounds(p: &Project, speech: &[AssetSpans]) -> Option<(Ns, Ns)> {
    let mut first: Option<Ns> = None;
    let mut last: Option<Ns> = None;
    let bookends = &p.bookends;
    for c in p
        .clips
        .iter()
        .filter(|c| !c.is_title())
        .filter(|c| !bookends.intro.contains(&c.id) && !bookends.outro.contains(&c.id))
    {
        let Some(s) = speech.iter().find(|s| s.asset == c.asset) else {
            continue;
        };
        let window = c.source_range().range;
        for span in &s.spans {
            let Some(vis) = span.intersect(window) else {
                continue;
            };
            if vis.is_empty() {
                continue;
            }
            let Range { start, end } = c.source_span_to_timeline(vis);
            first = Some(first.map_or(start, |f| f.min(start)));
            last = Some(last.map_or(end, |l| l.max(end)));
        }
    }
    first.zip(last)
}

/// Plans the trim. `Err(Nothing)` when no speech is on the timeline at all;
/// `Ok` with `command: None` when both ends are already within the margins.
pub fn plan_trim_ends(
    p: &Project,
    speech: &[AssetSpans],
    opts: TrimEndsOptions,
) -> Result<TrimEndsPlan, EditError> {
    if opts.lead_in.0 < 0 || opts.tail_out.0 < 0 {
        return Err(EditError::Invalid(
            "lead-in and tail-out must not be negative".into(),
        ));
    }
    let (first, last) = timeline_speech_bounds(p, speech).ok_or_else(|| {
        EditError::Nothing("no speech from the Mic stream is on the timeline".into())
    })?;
    let fps = p.settings.fps;
    let clips_of = |ids: &[ClipId]| ids.iter().filter_map(|id| p.clip(*id)).collect::<Vec<_>>();
    // The intro and outro stay: the cuts end at their edges.
    let start = clips_of(&p.bookends.intro)
        .iter()
        .map(|c| c.timeline_end())
        .max()
        .filter(|e| *e <= first)
        .map_or(0, |e| fps.ns_to_frame_round(e));
    let end = clips_of(&p.bookends.outro)
        .iter()
        .map(|c| c.timeline_start)
        .min()
        .filter(|s| *s >= last)
        .map_or_else(
            || fps.ns_to_frame_round(p.timeline_duration()),
            |s| fps.ns_to_frame_round(s),
        );

    // Head: round the end of the cut down, so speech is never clipped.
    let head_end = fps.ns_to_frame_floor((first - opts.lead_in).max(Ns::ZERO));
    let head = (head_end - start >= 1)
        .then(|| Range::new(fps.frame_to_ns(start), fps.frame_to_ns(head_end)));

    // Tail: round the start of the cut up.
    let wanted = last + opts.tail_out;
    let mut tail_start = fps.ns_to_frame_floor(wanted);
    if fps.frame_to_ns(tail_start) < wanted {
        tail_start += 1;
    }
    let tail = (end - tail_start >= 1)
        .then(|| Range::new(fps.frame_to_ns(tail_start), fps.frame_to_ns(end)));

    let mut commands = Vec::new();
    // The tail first: removing the head would move it.
    if let Some(t) = tail {
        commands.push(EditCommand::RippleDelete { range: t });
    }
    if let Some(h) = head {
        commands.push(EditCommand::RippleDelete { range: h });
    }
    let reason = commands.is_empty().then(|| {
        format!(
            "already starts within {} of the first word and ends within {} of the last",
            secs_text(opts.lead_in),
            secs_text(opts.tail_out)
        )
    });
    let command = match commands.len() {
        0 => None,
        1 => commands.pop(),
        _ => Some(EditCommand::Batch { commands }),
    };
    Ok(TrimEndsPlan {
        first_speech: first,
        last_speech: last,
        head,
        tail,
        command,
        reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Executor;
    use crate::model::{Author, LinkId};
    use crate::query::check_invariants;
    use crate::testutil::{
        A1, GAME, V1, assert_round_trip, clip, frames, insert, project_with_assets, secs,
    };

    fn opts() -> TrimEndsOptions {
        TrimEndsOptions {
            lead_in: Ns(500_000_000),
            tail_out: secs(1),
        }
    }

    fn spans(v: &[(i64, i64)]) -> Vec<AssetSpans> {
        vec![AssetSpans {
            asset: GAME,
            spans: v
                .iter()
                .map(|(a, b)| Range::new(secs(*a), secs(*b)))
                .collect(),
        }]
    }

    /// V1 and A1 clips of GAME, source 0..60 at 0, linked.
    fn one_clip() -> Project {
        let mut p = project_with_assets();
        let link = Some(LinkId(1));
        insert(
            &mut p,
            vec![
                crate::model::Clip {
                    link_group: link,
                    ..clip(10, V1, Ns::ZERO, secs(60))
                },
                crate::model::Clip {
                    link_group: link,
                    ..clip(11, A1, Ns::ZERO, secs(60))
                },
            ],
        );
        p
    }

    #[test]
    fn cuts_before_the_first_and_after_the_last_word() {
        let p = one_clip();
        let plan = plan_trim_ends(&p, &spans(&[(10, 12), (40, 45)]), opts()).unwrap();
        assert_eq!((plan.first_speech, plan.last_speech), (secs(10), secs(45)));
        // 0.5 s stays before the first word, 1 s after the last.
        assert_eq!(plan.head, Some(Range::new(Ns::ZERO, frames(285))));
        assert_eq!(plan.tail, Some(Range::new(secs(46), secs(60))));
        assert_eq!(
            plan.summary(false),
            "Trimmed 9.5 s from the start and 14.0 s from the end"
        );
        let after = assert_round_trip(&p, plan.command.unwrap());
        assert_eq!(after.timeline_duration(), secs(60) - frames(285) - secs(14));
        // Both tracks were cut: linked audio stays in sync.
        for id in [10, 11] {
            let c = after.clip(crate::model::ClipId(id)).unwrap();
            assert_eq!(c.timeline_start, Ns::ZERO);
            assert_eq!(c.source_in, frames(285));
        }
    }

    #[test]
    fn frames_snap_so_speech_is_never_clipped() {
        let p = one_clip();
        // 10.0166 s is mid frame (30 fps): head end floors, tail start ceils.
        let s = vec![AssetSpans {
            asset: GAME,
            spans: vec![Range::new(Ns(10_016_000_000), Ns(30_010_000_000))],
        }];
        let plan = plan_trim_ends(&p, &s, opts()).unwrap();
        let h = plan.head.unwrap();
        assert!(h.end <= Ns(10_016_000_000) - Ns(500_000_000));
        assert!(p.settings.fps.is_aligned(h.end));
        let t = plan.tail.unwrap();
        assert!(t.start >= Ns(31_010_000_000));
        assert!(t.start.0 - 31_010_000_000 < frames(1).0);
        assert!(p.settings.fps.is_aligned(t.start));
    }

    #[test]
    fn a_side_shorter_than_a_frame_is_skipped() {
        let p = one_clip();
        // Speech starts at 0.52 s: only 0.02 s (< 1 frame) would go.
        let plan = plan_trim_ends(&p, &spans(&[(0, 30)]), opts()).unwrap();
        assert_eq!(plan.head, None);
        assert!(plan.tail.is_some());
        assert!(matches!(
            plan.command,
            Some(EditCommand::RippleDelete { .. })
        ));
        assert_eq!(plan.summary(true), "Would trim 29.0 s from the end");
        let only_head = plan_trim_ends(&p, &spans(&[(20, 60)]), opts()).unwrap();
        assert_eq!(only_head.tail, None);
        assert_eq!(
            only_head.head,
            Some(Range::new(Ns::ZERO, secs(20) - frames(15)))
        );
    }

    #[test]
    fn both_sides_tight_is_nothing_to_do() {
        let p = one_clip();
        let s = vec![AssetSpans {
            asset: GAME,
            spans: vec![Range::new(Ns(500_000_000), secs(59))],
        }];
        let plan = plan_trim_ends(&p, &s, opts()).unwrap();
        assert_eq!(
            (plan.head, plan.tail, plan.command.clone()),
            (None, None, None)
        );
        assert!(plan.reason.unwrap().contains("already starts within 0.5 s"));
    }

    #[test]
    fn no_speech_on_the_timeline_is_an_error() {
        let p = one_clip();
        assert!(matches!(
            plan_trim_ends(&p, &[], opts()),
            Err(EditError::Nothing(_))
        ));
        let other = vec![AssetSpans {
            asset: crate::testutil::BROLL,
            spans: vec![Range::new(secs(1), secs(2))],
        }];
        assert!(plan_trim_ends(&p, &other, opts()).is_err());
    }

    /// Speech that falls into a removed part of the recording does not count:
    /// source 0..20 and 40..60 stay (clips at 0 and 20), the middle is gone.
    #[test]
    fn speech_in_a_removed_gap_is_ignored() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, Ns::ZERO, secs(20)),
                crate::model::Clip {
                    source_in: secs(40),
                    ..clip(11, V1, secs(20), secs(20))
                },
            ],
        );
        // Speech at 25-30 (removed), 5-6 and 50-52 (kept).
        let plan = plan_trim_ends(&p, &spans(&[(5, 6), (25, 30), (50, 52)]), opts()).unwrap();
        assert_eq!(plan.first_speech, secs(5));
        // 50 s of source is 30 s on the timeline; speech ends at 32 s.
        assert_eq!(plan.last_speech, secs(32));
        assert_eq!(plan.tail, Some(Range::new(secs(33), secs(40))));
        // Only gap speech: nothing visible.
        assert!(plan_trim_ends(&p, &spans(&[(25, 30)]), opts()).is_err());
        assert_round_trip(&p, plan.command.unwrap());
    }

    #[test]
    fn works_on_the_edited_timeline_with_three_clips_and_a_leading_gap() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(10), secs(10)),
                crate::model::Clip {
                    source_in: secs(10),
                    ..clip(11, V1, secs(20), secs(10))
                },
                crate::model::Clip {
                    source_in: secs(30),
                    ..clip(12, V1, secs(40), secs(10))
                },
            ],
        );
        // The timeline starts with 10 s of gap; speech at source 3 s is cut
        // out (before the first clip's source_in 0 is fine: 3 s is visible
        // at 13 s).
        let plan = plan_trim_ends(&p, &spans(&[(3, 4), (33, 35)]), opts()).unwrap();
        assert_eq!(plan.first_speech, secs(13));
        assert_eq!(plan.last_speech, secs(45));
        let mut work = p.clone();
        let applied =
            Executor::execute(&mut work, plan.command.clone().unwrap(), Author::User).unwrap();
        check_invariants(&work).unwrap();
        assert_eq!(work.timeline_duration(), secs(46) - frames(375));
        let _ = applied;
        assert_round_trip(&p, plan.command.unwrap());
    }

    /// [`one_clip`] then 10 s of outro (GAME's source 0..10, no speech in
    /// the test spans) marked as the series outro.
    fn with_outro() -> Project {
        let mut p = one_clip();
        let link = Some(LinkId(2));
        insert(
            &mut p,
            vec![
                crate::model::Clip {
                    link_group: link,
                    ..clip(20, V1, secs(60), secs(10))
                },
                crate::model::Clip {
                    link_group: link,
                    ..clip(21, A1, secs(60), secs(10))
                },
            ],
        );
        p.bookends.outro = vec![crate::model::ClipId(20), crate::model::ClipId(21)];
        p
    }

    #[test]
    fn the_outro_is_kept_when_the_end_is_trimmed() {
        let p = with_outro();
        // Speech the outro's source happens to contain does not count.
        let plan = plan_trim_ends(&p, &spans(&[(5, 6), (10, 12), (40, 45)]), opts()).unwrap();
        assert_eq!(plan.last_speech, secs(45));
        assert_eq!(plan.tail, Some(Range::new(secs(46), secs(60))));
        let after = assert_round_trip(&p, plan.command.unwrap());
        for id in [20, 21] {
            let c = after.clip(crate::model::ClipId(id)).unwrap();
            assert_eq!(c.timeline_range().len(), secs(10), "the outro is whole");
            assert_eq!(
                c.timeline_end(),
                after.timeline_duration(),
                "and still last"
            );
        }
    }

    #[test]
    fn the_intro_is_kept_when_the_start_is_trimmed() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(30, V1, Ns::ZERO, secs(5)),
                crate::model::Clip {
                    source_in: secs(5),
                    ..clip(31, V1, secs(5), secs(55))
                },
            ],
        );
        p.bookends.intro = vec![crate::model::ClipId(30)];
        let plan = plan_trim_ends(&p, &spans(&[(1, 2), (20, 30)]), opts()).unwrap();
        assert_eq!(plan.first_speech, secs(20));
        assert_eq!(plan.head, Some(Range::new(secs(5), frames(585))));
        let after = assert_round_trip(&p, plan.command.unwrap());
        let intro = after.clip(crate::model::ClipId(30)).unwrap();
        assert_eq!(intro.timeline_range(), Range::new(Ns::ZERO, secs(5)));
    }

    #[test]
    fn a_kept_sound_at_either_end_is_not_trimmed() {
        let p = one_clip();
        let mut s = spans(&[(20, 30)]);
        // A ding kept 5-10 s, before the first word; one 50-53 s after the
        // last; and one inside the speech that changes nothing.
        add_keeps(
            &mut s,
            vec![AssetSpans {
                asset: GAME,
                spans: vec![
                    Range::new(secs(50), secs(53)),
                    Range::new(secs(5), secs(10)),
                    Range::new(secs(25), secs(26)),
                ],
            }],
        );
        assert_eq!(s.len(), 1, "one entry per recording");
        let plan = plan_trim_ends(&p, &s, opts()).unwrap();
        assert_eq!((plan.first_speech, plan.last_speech), (secs(5), secs(53)));
        assert_eq!(plan.head, Some(Range::new(Ns::ZERO, frames(135))));
        assert_eq!(plan.tail, Some(Range::new(secs(54), secs(60))));
        // A keep alone (no speech yet for that recording) counts too.
        let mut only = Vec::new();
        add_keeps(&mut only, spans(&[(40, 43)]));
        assert_eq!(
            plan_trim_ends(&p, &only, opts()).unwrap().last_speech,
            secs(43)
        );
    }

    #[test]
    fn negative_margins_are_rejected() {
        let p = one_clip();
        let o = TrimEndsOptions {
            lead_in: Ns(-1),
            tail_out: secs(1),
        };
        assert!(matches!(
            plan_trim_ends(&p, &spans(&[(5, 6)]), o),
            Err(EditError::Invalid(_))
        ));
    }
}
