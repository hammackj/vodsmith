//! `SetClipSpeed`: constant clip speed.
//!
//! The source a clip plays stays the same, so its timeline length becomes
//! `source / speed` (see [`crate::time::Speed`] and `Clip::source_to_timeline`).
//! Linked clips change together. The clips after a changed clip ripple the
//! way a ripple trim ripples them (every clip on every track that starts at
//! or after the old end, and markers), all in one undo step.
//!
//! Decisions:
//! - Lengths are computed in whole frames, rounded to the nearest frame, and
//!   never past the end of the recording (the clip is shortened a frame then).
//! - Linked clips always end up with the same length: the shortest of the
//!   group wins.
//! - When unlinked changed clips end at the same time with different
//!   changes, the first (lowest id) decides how far the rest ripples.
//! - A clip's effect keys scale with its length, so a ducking or gain
//!   envelope stays on the same content.
//! - Setting normal speed also resets the audio choice to `Auto`.
//! - Titles have no source and cannot change speed.

use std::collections::{BTreeMap, HashMap};

use crate::model::{Clip, ClipId, EffectOwner, Project, SpeedAudio};
use crate::time::{Ns, Range, Speed};

use super::plan::{Work, expand_linked, max_duration_frames};
use super::{EditCommand, EditError};

pub(super) fn set_clip_speed(
    p: &mut Project,
    clips: Vec<ClipId>,
    speed: Speed,
    audio: SpeedAudio,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    if !speed.is_valid() {
        return Err(EditError::InvalidArgument(
            "speed must be between 0.25x and 16x",
        ));
    }
    let audio = if speed.is_normal() {
        SpeedAudio::Auto
    } else {
        audio
    };
    if audio == SpeedAudio::Keep && audio.muted_at(speed) {
        notes.push(format!(
            "audio cannot be kept above {}: the clips are silent at {}",
            SpeedAudio::MAX_KEPT.label(),
            speed.label()
        ));
    }
    let ids = expand_linked(p, &clips)?;
    for id in &ids {
        let c = p.clip(*id).expect("checked by expand_linked");
        if c.is_title() {
            return Err(EditError::InvalidClip {
                clip: *id,
                reason: "a title cannot change speed",
            });
        }
    }

    let mut w = Work::new(p);
    let fps = p.settings.fps;
    // A group with J/L cuts is sped up as the group: the audio
    // goes back to the shared range first (the cut is not scaled).
    let views: HashMap<ClipId, Clip> = ids
        .iter()
        .map(|id| (*id, super::jl::core_view(&w, p.clip(*id).expect("exists"))))
        .collect();
    for id in &ids {
        let jl = p.clip(*id).expect("exists").jl;
        if !jl.is_zero() {
            let len = views[id].duration;
            w.window_effects(*id, w.ns(w.frame(jl.lead)), len);
        }
    }

    // New length of each clip in frames; the shortest of a link group wins.
    let mut new_dur: HashMap<ClipId, i64> = HashMap::new();
    for id in &ids {
        let c = &views[id];
        let asset = p.asset(c.asset).ok_or(EditError::UnknownAsset(c.asset))?;
        let dur = w.span(c).dur;
        let src_frames = c.speed.frames_to_source(dur);
        let mut want = speed.frames_to_timeline(src_frames).max(1);
        let probe = Clip { speed, ..c.clone() };
        let fit = max_duration_frames(fps, &probe, asset.duration);
        if fit < 1 {
            return Err(EditError::InvalidClip {
                clip: *id,
                reason: "no room left in the recording at this speed",
            });
        }
        if want > fit {
            want = fit;
            notes.push(format!(
                "{id} shortened to {} frames: the recording ends there",
                fit
            ));
        }
        new_dur.insert(*id, want);
    }
    let mut group_min: BTreeMap<crate::model::LinkId, i64> = BTreeMap::new();
    for id in &ids {
        if let Some(g) = p.clip(*id).and_then(|c| c.link_group) {
            let e = group_min.entry(g).or_insert(i64::MAX);
            *e = (*e).min(new_dur[id]);
        }
    }
    for id in &ids {
        if let Some(g) = p.clip(*id).and_then(|c| c.link_group) {
            new_dur.insert(*id, group_min[&g]);
        }
    }

    // Apply to the working copy; collect the ripple events.
    let mut events: BTreeMap<i64, (i64, ClipId)> = BTreeMap::new();
    let mut changed_ids: Vec<ClipId> = Vec::new();
    for id in &ids {
        let old = &views[id];
        let sp = w.span(old);
        let dur = new_dur[id];
        let mut c = old.clone();
        c.speed = speed;
        c.speed_audio = audio;
        let mut nsp = sp;
        nsp.dur = dur;
        w.put(&mut c, nsp);
        if c != *old || p.clip(*id).is_some_and(|o| !o.jl.is_zero()) {
            changed_ids.push(*id);
        }
        // Keys keep their place on the content: scale them with the length.
        if dur != sp.dur {
            let (a, b) = (i128::from(w.ns(dur).0), i128::from(w.ns(sp.dur).0));
            for e in &mut w.effects {
                if e.owner == EffectOwner::Clip(*id) {
                    for k in &mut e.keys {
                        for pt in &mut k.points {
                            pt.at = Ns(((i128::from(pt.at.0) * a + b / 2) / b) as i64);
                        }
                    }
                }
            }
        }
        let new_len = c.duration;
        *w.get(*id) = c;
        w.window_effects(*id, Ns::ZERO, new_len);
        let delta = dur - sp.dur;
        if delta != 0 {
            match events.get(&sp.end()) {
                Some((d, first)) if *d != delta => notes.push(format!(
                    "{id} ends where {first} does but changes by a different amount; the \
                     clips after them ripple by {first}'s change"
                )),
                Some(_) => {}
                None => {
                    events.insert(sp.end(), (delta, *id));
                }
            }
        }
    }
    if changed_ids.is_empty() {
        return Err(EditError::Nothing(format!(
            "{} already {}",
            if ids.len() == 1 {
                format!("clip {}", ids[0])
            } else {
                format!("the {} clips", ids.len())
            },
            if speed.is_normal() {
                "play at normal speed".to_string()
            } else {
                format!("play at {}", speed.label())
            }
        )));
    }

    // Ripple, last event first so each one compares against original
    // positions (a clip shifted by a later event stays after this one).
    for (old_end, (delta, _)) in events.iter().rev() {
        let marker_from = w.ns(*old_end);
        w.shift_clips(*delta, |_, s| s.start >= *old_end);
        w.shift_markers_from(marker_from, *delta);
    }
    w.commit(p)
}

/// "Speed up" instead of cutting: the command that
/// plays the timeline `ranges` at `speed`, splitting the clips at their edges
/// first. One `Batch`, so it is one undo step; add other commands (rejecting
/// the dead-air suggestion the ranges came from) to the batch if needed.
///
/// The ids of the new halves are not known to the caller, so the plan is
/// worked out on a copy: the same steps on the real project allocate the same
/// ids. Ranges are snapped to frames and handled last-first, so speeding up a
/// later range does not move an earlier one. Titles inside a range keep their
/// place and length.
pub fn plan_speed_up(
    p: &Project,
    ranges: &[Range],
    speed: Speed,
    audio: SpeedAudio,
) -> Result<EditCommand, EditError> {
    let fps = p.settings.fps;
    let mut snapped: Vec<Range> = ranges
        .iter()
        .map(|r| Range::new(fps.snap(r.start), fps.snap(r.end)))
        .filter(|r| !r.is_empty())
        .collect();
    snapped.sort_by_key(|r| r.start);
    // Merge ranges that touch or overlap.
    let mut merged: Vec<Range> = Vec::new();
    for r in snapped {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    if merged.is_empty() {
        return Err(EditError::Nothing(
            "the range to speed up is shorter than a frame".into(),
        ));
    }
    let mut work = p.clone();
    let mut commands: Vec<EditCommand> = Vec::new();
    for r in merged.iter().rev() {
        // The splits are staged with the range: if nothing in it needs a new
        // speed they are dropped too, so a range already at `speed` leaves
        // the timeline (and the ids the later steps allocate) as it was.
        let mut staged = work.clone();
        let mut splits: Vec<EditCommand> = Vec::new();
        for at in [r.end, r.start] {
            let split = EditCommand::Split { at, clips: None };
            match split.clone().apply_noted(&mut staged, &mut Vec::new()) {
                Ok(_) => splits.push(split),
                // A clip edge or a gap there: nothing to cut.
                Err(EditError::Nothing(_) | EditError::NothingToDo) => {}
                Err(e) => return Err(e),
            }
        }
        let ids: Vec<ClipId> = staged
            .clips
            .iter()
            .filter(|c| {
                !c.is_title()
                    && c.timeline_start >= r.start
                    && c.timeline_end_on(fps) <= r.end
                    && c.speed != speed
            })
            .map(|c| c.id)
            .collect();
        if ids.is_empty() {
            continue;
        }
        let set = EditCommand::SetClipSpeed {
            clips: ids,
            speed,
            audio,
        };
        set.clone().apply_noted(&mut staged, &mut Vec::new())?;
        work = staged;
        commands.extend(splits);
        commands.push(set);
    }
    if commands.is_empty() {
        return Err(EditError::Nothing(format!(
            "nothing in the range plays at a speed other than {}",
            speed.label()
        )));
    }
    Ok(EditCommand::Batch { commands })
}

/// "Speed up" on dead-air suggestions: plays what the pending `cuts` cover at
/// `speed` instead of cutting it, and rejects the suggestions (they are
/// settled, and a rejected one is not proposed again). One undo step.
pub fn plan_speed_up_cuts(
    p: &Project,
    cuts: &[crate::model::CutId],
    speed: Speed,
    audio: SpeedAudio,
) -> Result<EditCommand, EditError> {
    let mut ranges = Vec::new();
    let mut pending = Vec::new();
    for id in cuts {
        let cut = p
            .suggested_cuts
            .iter()
            .find(|c| c.id == *id)
            .ok_or(EditError::UnknownCut(*id))?;
        let r = p.cut_timeline_ranges(cut);
        if r.is_empty() {
            return Err(EditError::Nothing(format!(
                "suggestion {id} is not on the timeline any more"
            )));
        }
        ranges.extend(r);
        if cut.status == crate::model::CutStatus::Pending {
            pending.push(*id);
        }
    }
    let speed_up = plan_speed_up(p, &ranges, speed, audio)?;
    if pending.is_empty() {
        return Ok(speed_up);
    }
    Ok(EditCommand::Batch {
        commands: vec![speed_up, EditCommand::RejectCuts { ids: pending }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Executor;
    use crate::model::{Author, LinkId, Marker, MarkerId, MarkerKind};
    use crate::query::check_invariants;
    use crate::testutil::*;

    fn cmd(ids: &[u64], num: i64, den: i64, audio: SpeedAudio) -> EditCommand {
        EditCommand::SetClipSpeed {
            clips: ids.iter().map(|i| ClipId(*i)).collect(),
            speed: Speed::new(num, den).unwrap(),
            audio,
        }
    }

    /// c10 V1 + c11 A1 linked [2, 12) from source 10 s; c12 V1 + c13 A1
    /// linked [12, 16) from source 30 s; a marker at 13 s.
    fn base() -> Project {
        let mut p = project_with_assets();
        let mk = |id, track, start, src, dur, group| Clip {
            source_in: secs(src),
            link_group: Some(LinkId(group)),
            ..clip(id, track, secs(start), secs(dur))
        };
        insert(
            &mut p,
            vec![
                mk(10, V1, 2, 10, 10, 90),
                mk(11, A1, 2, 10, 10, 90),
                mk(12, V1, 12, 30, 4, 91),
                mk(13, A1, 12, 30, 4, 91),
            ],
        );
        p.markers = vec![Marker {
            id: MarkerId(20),
            at: secs(13),
            name: "m".into(),
            kind: MarkerKind::Note,
        }];
        p.next_id = 30;
        p
    }

    #[test]
    fn four_times_makes_the_clip_a_quarter_as_long_and_ripples() {
        let p = base();
        let after = assert_round_trip(&p, cmd(&[10], 4, 1, SpeedAudio::Auto));
        let c10 = after.clip(ClipId(10)).unwrap();
        // 10 s of source at 4x is 2.5 s.
        assert_eq!(c10.duration, frames(75));
        assert_eq!(c10.source_in, secs(10));
        assert_eq!(c10.source_len(), secs(10));
        assert_eq!(c10.speed, Speed::times(4).unwrap());
        // The linked audio changed with it and the next pair closed up.
        assert_eq!(after.clip(ClipId(11)).unwrap().duration, frames(75));
        let c12 = after.clip(ClipId(12)).unwrap();
        assert_eq!(c12.timeline_start, secs(2) + frames(75));
        assert_eq!(c12.speed, Speed::NORMAL);
        assert_eq!(after.markers[0].at, secs(13) - frames(225));
    }

    #[test]
    fn slowing_down_lengthens_and_back_to_normal_restores() {
        let p = base();
        let slow = assert_round_trip(&p, cmd(&[12], 1, 2, SpeedAudio::Auto));
        assert_eq!(slow.clip(ClipId(12)).unwrap().duration, secs(8));
        let mut w = slow.clone();
        Executor::execute(&mut w, cmd(&[12], 1, 1, SpeedAudio::Auto), Author::User).unwrap();
        assert!(same_content(&w, &p));
    }

    #[test]
    fn audio_choice_is_stored_and_resets_at_normal_speed() {
        let p = base();
        let after = assert_round_trip(&p, cmd(&[10], 4, 1, SpeedAudio::Keep));
        assert_eq!(
            after.clip(ClipId(11)).unwrap().speed_audio,
            SpeedAudio::Keep
        );
        let mut w = after;
        Executor::execute(&mut w, cmd(&[10], 1, 1, SpeedAudio::Keep), Author::User).unwrap();
        assert_eq!(w.clip(ClipId(11)).unwrap().speed_audio, SpeedAudio::Auto);
    }

    #[test]
    fn audio_is_muted_by_default_above_two_times_only() {
        let t = |n, d| SpeedAudio::Auto.muted_at(Speed::new(n, d).unwrap());
        assert!(!t(1, 1) && !t(2, 1) && !t(3, 2));
        assert!(t(3, 1) && t(4, 1) && t(16, 1));
        assert!(!SpeedAudio::Keep.muted_at(Speed::times(8).unwrap()));
        assert!(!SpeedAudio::Keep.muted_at(Speed::times(10).unwrap()));
        assert!(SpeedAudio::Keep.muted_at(Speed::times(16).unwrap()));
        assert!(SpeedAudio::Mute.muted_at(Speed::new(3, 2).unwrap()));
        assert!(!SpeedAudio::Mute.muted_at(Speed::NORMAL));
    }

    #[test]
    fn a_clip_at_the_end_of_the_recording_stays_inside_it() {
        // c12 plays the last 10 s of the 60 s recording; slowing it to 1/4x
        // makes it 40 s long and speeding it up shortens it: either way its
        // source end stays exactly at the end of the recording.
        let mut p = base();
        for c in p.clips.iter_mut().filter(|c| c.id.0 >= 12) {
            c.source_in = secs(50);
            c.duration = secs(10);
        }
        for (n, d, len) in [(1, 4, 40), (2, 1, 5), (16, 1, 0)] {
            let mut w = p.clone();
            let r = Executor::execute(&mut w, cmd(&[12], n, d, SpeedAudio::Auto), Author::User);
            check_invariants(&w).unwrap();
            if len > 0 {
                r.unwrap();
                assert_eq!(w.clip(ClipId(12)).unwrap().duration, secs(len));
                assert_eq!(w.clip(ClipId(12)).unwrap().source_end(), secs(60));
            } else {
                // 10 s at 16x is 0.625 s = 18.75 frames: rounds to 19, one
                // frame too many for the recording, so it is shortened.
                r.unwrap();
                assert_eq!(w.clip(ClipId(12)).unwrap().duration, frames(18));
            }
        }
    }

    #[test]
    fn speeding_up_a_range_splits_and_ripples_in_one_step() {
        let p = base();
        // 4 s..8 s of the first pair (timeline 2..12) at 4x: 1 s instead of 4.
        let cmd = plan_speed_up(
            &p,
            &[Range::new(secs(4), secs(8))],
            Speed::times(4).unwrap(),
            SpeedAudio::Auto,
        )
        .unwrap();
        let after = assert_round_trip(&p, cmd.clone());
        assert_eq!(after.timeline_duration(), p.timeline_duration() - secs(3));
        let mid: Vec<_> = after
            .clips
            .iter()
            .filter(|c| c.track == V1 && c.timeline_start >= secs(4) && c.timeline_start < secs(5))
            .collect();
        assert_eq!(mid.len(), 1);
        assert_eq!((mid[0].timeline_start, mid[0].duration), (secs(4), secs(1)));
        assert_eq!(mid[0].source_in, secs(12));
        assert_eq!(mid[0].source_len(), secs(4));
        // The tail follows right after, its source untouched.
        let tail = after
            .clips
            .iter()
            .find(|c| c.track == V1 && c.timeline_start == secs(5))
            .unwrap();
        assert_eq!((tail.source_in, tail.speed), (secs(16), Speed::NORMAL));
        // Linked audio changed with the video.
        assert!(
            after
                .clips
                .iter()
                .filter(|c| c.speed != Speed::NORMAL)
                .count()
                >= 2
        );
        // One undo step.
        let mut w = p.clone();
        let applied = Executor::execute(&mut w, cmd, Author::User).unwrap();
        assert!(matches!(applied.inverse, EditCommand::Batch { .. }));
    }

    #[test]
    fn speeding_up_two_ranges_and_edges() {
        let p = base();
        let r = |a, b| Range::new(secs(a), secs(b));
        // The second range starts exactly on a clip edge; the first covers
        // the whole of nothing else.
        let cmd = plan_speed_up(
            &p,
            &[r(3, 5), r(12, 14)],
            Speed::times(2).unwrap(),
            SpeedAudio::Auto,
        )
        .unwrap();
        let after = assert_round_trip(&p, cmd);
        assert_eq!(after.timeline_duration(), p.timeline_duration() - secs(2));
        // Nothing to speed up (already at the speed), or an empty range.
        assert!(
            plan_speed_up(
                &after,
                &[r(3, 4)],
                Speed::times(2).unwrap(),
                SpeedAudio::Auto
            )
            .is_err()
        );
        assert!(plan_speed_up(&p, &[r(5, 5)], Speed::times(2).unwrap(), SpeedAudio::Auto).is_err());
    }

    /// One 10 s V1 clip already playing at 2x.
    fn one_clip_at_2x() -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10))]);
        run(&mut p, cmd(&[10], 2, 1, SpeedAudio::Auto));
        p
    }

    #[test]
    fn a_range_inside_a_clip_already_at_the_speed_is_nothing_to_do() {
        let p = one_clip_at_2x();
        let r = Range::new(secs(2), secs(4));
        let err = plan_speed_up(&p, &[r], Speed::times(2).unwrap(), SpeedAudio::Auto);
        assert!(
            matches!(err, Err(EditError::Nothing(_))),
            "no splits without a speed change: {err:?}"
        );
    }

    #[test]
    fn only_the_range_that_needs_a_new_speed_is_split() {
        // 0..5 s at 2x (2.5 s on the timeline), then 5..10 s at normal speed.
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(5)),
                clip(11, V1, secs(5), secs(5)),
            ],
        );
        run(&mut p, cmd(&[10], 2, 1, SpeedAudio::Auto));
        let first = p.clips.iter().find(|c| c.id == ClipId(10)).unwrap().clone();
        let second = p.clips.iter().find(|c| c.id == ClipId(11)).unwrap().clone();
        let r = |a: Ns, b: Ns| Range::new(a, b);
        // One range inside the 2x clip, one inside the normal one.
        let inside_first = r(
            first.timeline_start + Ns(500_000_000),
            first.timeline_start + secs(1),
        );
        let inside_second = r(
            second.timeline_start + secs(1),
            second.timeline_start + secs(2),
        );
        let EditCommand::Batch { commands } = plan_speed_up(
            &p,
            &[inside_first, inside_second],
            Speed::times(2).unwrap(),
            SpeedAudio::Auto,
        )
        .unwrap() else {
            panic!("a batch");
        };
        let splits: Vec<Ns> = commands
            .iter()
            .filter_map(|c| match c {
                EditCommand::Split { at, .. } => Some(*at),
                _ => None,
            })
            .collect();
        assert_eq!(splits, [inside_second.end, inside_second.start]);
        let after = assert_round_trip(&p, EditCommand::Batch { commands });
        // The 2x clip is untouched; the normal one became three pieces.
        assert_eq!(after.clips.iter().filter(|c| c.id == ClipId(10)).count(), 1);
        assert_eq!(after.clips.len(), 4);
    }

    #[test]
    fn rejects_bad_input() {
        let p = base();
        let bad = EditCommand::SetClipSpeed {
            clips: vec![ClipId(10)],
            speed: Speed { num: 17, den: 1 },
            audio: SpeedAudio::Auto,
        };
        assert!(bad.apply(&mut p.clone()).is_err());
        assert!(
            cmd(&[999], 2, 1, SpeedAudio::Auto)
                .apply(&mut p.clone())
                .is_err()
        );
        // Unchanged speed is nothing to do.
        assert!(
            cmd(&[10], 1, 1, SpeedAudio::Auto)
                .apply(&mut p.clone())
                .is_err()
        );
        assert_eq!(Speed::new(1, 5), None);
        assert_eq!(Speed::new(17, 1), None);
        assert_eq!(Speed::new(0, 1), None);
    }

    #[test]
    fn a_title_cannot_change_speed() {
        use crate::model::{ClipContent, TitleStyle};
        let mut p = base();
        let mut t = clip(40, V1, secs(30), secs(2));
        t.asset = crate::model::AssetId::NONE;
        t.content = ClipContent::Title {
            text: "x".into(),
            style: TitleStyle::default(),
        };
        p.clips.push(t);
        p.next_id = 41;
        let e = cmd(&[40], 2, 1, SpeedAudio::Auto)
            .apply(&mut p)
            .unwrap_err();
        assert!(matches!(e, EditError::InvalidClip { .. }), "{e}");
    }

    #[test]
    fn split_and_trim_follow_the_speed() {
        let p = base();
        let fast = assert_round_trip(&p, cmd(&[10], 4, 1, SpeedAudio::Auto));
        // Split at 1 s into the 2.5 s clip: the right half starts 4 s of
        // source later.
        let mut w = fast.clone();
        Executor::execute(
            &mut w,
            EditCommand::Split {
                at: secs(3),
                clips: Some(vec![ClipId(10)]),
            },
            Author::User,
        )
        .unwrap();
        check_invariants(&w).unwrap();
        let left = w.clip(ClipId(10)).unwrap();
        assert_eq!(left.duration, secs(1));
        let right = w
            .clips
            .iter()
            .find(|c| c.track == V1 && c.timeline_start == secs(3))
            .unwrap();
        assert_eq!(right.source_in, secs(14));
        assert_eq!(right.speed, left.speed);
        assert_eq!(right.duration, frames(45));
        // Trimming the start by 1 s moves the source in by 4 s.
        let mut w = fast;
        Executor::execute(
            &mut w,
            EditCommand::Trim {
                clip: ClipId(10),
                edge: crate::edit::Edge::In,
                to: secs(3),
                ripple: false,
            },
            Author::User,
        )
        .unwrap();
        check_invariants(&w).unwrap();
        let c = w.clip(ClipId(10)).unwrap();
        assert_eq!((c.timeline_start, c.source_in), (secs(3), secs(14)));
    }

    #[test]
    fn trim_out_stops_at_the_end_of_the_recording() {
        let mut p = base();
        for c in p.clips.iter_mut().filter(|c| c.id.0 >= 12) {
            c.source_in = secs(40);
            c.duration = secs(4);
        }
        let fast = assert_round_trip(&p, cmd(&[12], 4, 1, SpeedAudio::Auto));
        let mut w = fast;
        let applied = Executor::execute(
            &mut w,
            EditCommand::Trim {
                clip: ClipId(12),
                edge: crate::edit::Edge::Out,
                to: secs(100),
                ripple: true,
            },
            Author::User,
        )
        .unwrap();
        check_invariants(&w).unwrap();
        // 20 s of recording left at 4x is 5 s of timeline.
        assert_eq!(w.clip(ClipId(12)).unwrap().duration, secs(5));
        assert!(!applied.notes.is_empty());
    }
}
