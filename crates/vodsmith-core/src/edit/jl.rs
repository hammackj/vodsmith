//! `SetAudioLead` and `SetAudioTail`: J and L cuts.
//!
//! A linked audio clip may start before (J cut) or end after (L cut) the
//! clip it is linked with. The offsets are stored on the audio clip
//! ([`AudioOffsets`](crate::model::AudioOffsets)); its own `timeline_start`,
//! `duration` and `source_in` stay the real range, so nothing downstream
//! (engine, overlap checks, handles) learns a new concept. What a link group
//! shares is the *core* range (`Clip::core_start` .. `core_end`).
//!
//! Decisions:
//! - Stored, not derived. Deriving the offsets from the clips' real ranges
//!   would need a reference clip ("the video") per group; groups of one
//!   video and several audio streams, or audio-only groups, have none, and
//!   every edit would have to guess which edge moved. A field makes "what
//!   did the user ask for" explicit and undo free (`ReplaceClips`).
//! - The value is absolute and in timeline time, so `SetAudioLead` with 0
//!   removes a J cut. Negative values make the audio shorter than the group
//!   (the neighbour of a J or L cut gets those, see below).
//! - The source comes from the clip's handles: a lead of `L` timeline
//!   frames reads `L * speed` source frames before the core's `source_in`
//!   (`Speed::frames_to_source`), and a tail is limited by the end of the
//!   recording the same way. Both are clamped, with a note.
//! - The neighbouring audio on the same track is trimmed underneath, or
//!   removed if it is covered. A neighbour that is itself linked keeps its
//!   link: its own offset takes the cut (an L cut of the clip before turns
//!   into a negative tail of that clip's audio when a J cut covers it).

use crate::model::{Clip, ClipId, Project, TrackId, TrackKind};
use crate::time::Ns;

use super::plan::{Span, Work, max_duration_frames};
use super::{EditCommand, EditError};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Lead,
    Tail,
}

pub(super) fn set_audio_lead(
    p: &mut Project,
    clip: ClipId,
    lead: Ns,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    set(p, clip, Side::Lead, lead, notes)
}

pub(super) fn set_audio_tail(
    p: &mut Project,
    clip: ClipId,
    tail: Ns,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    set(p, clip, Side::Tail, tail, notes)
}

/// The clips a J or L cut "on `clip`" applies to: the clip itself if it is a
/// linked audio clip, otherwise the linked audio clips of the group (every
/// stream of an OBS recording, sorted by id). Empty if there are none.
pub fn cut_targets(p: &Project, clip: ClipId) -> Vec<ClipId> {
    let Some(c) = p.clip(clip) else {
        return Vec::new();
    };
    let is_audio = |c: &Clip| {
        !c.is_title()
            && c.link_group.is_some()
            && p.track(c.track).is_some_and(|t| t.kind == TrackKind::Audio)
    };
    if is_audio(c) {
        return vec![clip];
    }
    let mut v: Vec<ClipId> = p
        .linked(clip)
        .into_iter()
        .filter(|id| p.clip(*id).is_some_and(is_audio))
        .collect();
    v.sort();
    v
}

/// The clip with its J/L offsets undone: its real range cut back (or out)
/// to the group's range. What other commands that work on the group's range
/// (speed) see.
pub(super) fn core_view(w: &Work, c: &Clip) -> Clip {
    if c.jl.is_zero() {
        return c.clone();
    }
    let sp = w.span(c);
    let (l, t) = (w.frame(c.jl.lead), w.frame(c.jl.tail));
    let mut v = c.clone();
    w.put(
        &mut v,
        Span {
            start: sp.start + l,
            dur: sp.dur - l - t,
            src: sp.src + c.speed.frames_to_source(l),
        },
    );
    v.jl = Default::default();
    v
}

fn set(
    p: &mut Project,
    clip: ClipId,
    side: Side,
    wanted: Ns,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let c = p.clip(clip).ok_or(EditError::UnknownClip(clip))?.clone();
    let kind = p
        .track(c.track)
        .ok_or(EditError::UnknownTrack(c.track))?
        .kind;
    if c.is_title() || kind != TrackKind::Audio {
        return Err(EditError::InvalidClip {
            clip,
            reason: "only an audio clip can start before or end after its video",
        });
    }
    if c.link_group.is_none() {
        return Err(EditError::InvalidClip {
            clip,
            reason: "link the audio to its video first: a J or L cut is an offset from the link",
        });
    }
    let asset = p.asset(c.asset).ok_or(EditError::UnknownAsset(c.asset))?;
    let mut w = Work::new(p);
    let sp = w.span(&c);
    let (lead0, tail0) = (w.frame(c.jl.lead), w.frame(c.jl.tail));
    let (core_start, core_end) = (sp.start + lead0, sp.end() - tail0);
    let core_src = sp.src + c.speed.frames_to_source(lead0);
    let wanted_f = w.frame(wanted);

    let (cur, lo, hi) = match side {
        Side::Lead => {
            // Room before the core: the timeline start and the source start
            // (mapped through the speed) both stop it.
            let mut hi = core_start.min(c.speed.frames_to_timeline_floor(core_src));
            while hi > 0 && c.speed.frames_to_source(hi) > core_src {
                hi -= 1;
            }
            // The clip keeps a frame, and an overlap with the core.
            let lo = (core_start - (sp.end() - 1)).max(core_start - core_end + 1);
            (lead0, lo, hi)
        }
        Side::Tail => {
            let room = max_duration_frames(p.settings.fps, &c, asset.duration);
            let hi = sp.start + room - core_end;
            let lo = (sp.start + 1 - core_end).max(core_start + 1 - core_end);
            (tail0, lo, hi)
        }
    };
    let used = wanted_f.clamp(lo.min(hi), hi.max(lo.min(hi)));
    if used != wanted_f {
        let limit = if used == hi {
            match side {
                Side::Lead => "the timeline or the recording starts there",
                Side::Tail => "the recording ends there",
            }
        } else {
            "the clip must keep at least a frame inside its link group"
        };
        notes.push(format!(
            "{} of {clip} clamped to {} ({limit})",
            if side == Side::Lead { "lead" } else { "tail" },
            w.ns(used).to_clock()
        ));
    }
    if used == cur {
        return Err(EditError::Nothing(format!(
            "{clip} already {} {}",
            if side == Side::Lead { "starts" } else { "ends" },
            match used {
                0 => "with its group".to_string(),
                n if side == Side::Lead && n > 0 => format!("{} early", w.ns(n).to_clock()),
                n if side == Side::Tail && n > 0 => format!("{} late", w.ns(n).to_clock()),
                n => format!("{} short", w.ns(-n).to_clock()),
            }
        )));
    }

    let (new, from, to) = match side {
        Side::Lead => {
            let start = core_start - used;
            (
                Span {
                    start,
                    dur: sp.end() - start,
                    src: core_src - c.speed.frames_to_source(used),
                },
                start,
                sp.start,
            )
        }
        Side::Tail => {
            let end = core_end + used;
            (
                Span {
                    dur: end - sp.start,
                    ..sp
                },
                sp.end(),
                end,
            )
        }
    };
    // Underneath: whatever the audio now covers on its track.
    if from < to {
        cover(&mut w, c.track, clip, from, to)?;
    }
    let mut moved = w.get(clip).clone();
    w.put(&mut moved, new);
    match side {
        Side::Lead => moved.jl.lead = w.ns(used),
        Side::Tail => moved.jl.tail = w.ns(used),
    }
    let len = moved.duration;
    *w.get(clip) = moved;
    // Keys follow the content: a start that moves earlier pushes them later.
    w.window_effects(clip, w.ns(new.start - sp.start), len);
    w.commit(p)
}

/// Trims the other clips of `track` out of frames `[from, to)` (which `keep`
/// is about to occupy): clips inside are removed, one that reaches in from
/// the left loses its end, one that reaches in from the right its start. A
/// linked clip that loses an end keeps its link and records the cut as a
/// (negative) offset, so a J cut leaves the audio before it still belonging
/// to its video.
fn cover(w: &mut Work, track: TrackId, keep: ClipId, from: i64, to: i64) -> Result<(), EditError> {
    let old = std::mem::take(&mut w.clips);
    let mut out = Vec::with_capacity(old.len());
    let mut result = Ok(());
    for mut n in old {
        let sp = w.span(&n);
        if n.track != track || n.id == keep || sp.end() <= from || sp.start >= to {
            out.push(n);
            continue;
        }
        if sp.start >= from && sp.end() <= to {
            continue; // covered; its effects go with it
        }
        if sp.start < from && sp.end() > to {
            result = Err(EditError::Invalid(format!(
                "{keep} would cut clip {} in two; split or move it first",
                n.id
            )));
            out.push(n);
            continue;
        }
        if sp.start < from {
            // Loses its end.
            let x = sp.end() - from;
            n.fade_out = Ns::ZERO;
            w.put(
                &mut n,
                Span {
                    dur: from - sp.start,
                    ..sp
                },
            );
            if n.link_group.is_some() {
                n.jl.tail = w.ns(w.frame(n.jl.tail) - x);
            }
            w.window_effects(n.id, Ns::ZERO, n.duration);
        } else {
            // Loses its start.
            let x = to - sp.start;
            let adv = n.speed.frames_to_source(x);
            n.fade_in = Ns::ZERO;
            w.put(
                &mut n,
                Span {
                    start: to,
                    dur: sp.end() - to,
                    src: sp.src + adv,
                },
            );
            if n.link_group.is_some() {
                n.jl.lead = w.ns(w.frame(n.jl.lead) - x);
            }
            w.window_effects(n.id, w.ns(x), n.duration);
        }
        out.push(n);
    }
    w.clips = out;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Edge;
    use crate::model::LinkId;
    use crate::query::check_invariants;
    use crate::testutil::*;

    fn lead(clip: u64, t: Ns) -> EditCommand {
        EditCommand::SetAudioLead {
            clip: ClipId(clip),
            lead: t,
        }
    }

    fn tail(clip: u64, t: Ns) -> EditCommand {
        EditCommand::SetAudioTail {
            clip: ClipId(clip),
            tail: t,
        }
    }

    /// V1: 10 [0,10) and 12 [10,20) (source 20..); A1 (linked): 11 [0,10)
    /// and 13 [10,20) (source 20..). Groups 90 and 91.
    fn two_cuts() -> Project {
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
                    link_group: Some(LinkId(91)),
                    source_in: secs(20),
                    ..clip(12, V1, secs(10), secs(10))
                },
                Clip {
                    link_group: Some(LinkId(91)),
                    source_in: secs(20),
                    ..clip(13, A1, secs(10), secs(10))
                },
            ],
        );
        p
    }

    #[test]
    fn l_cut_extends_the_audio_and_trims_the_neighbour() {
        let p = two_cuts();
        let after = assert_round_trip(&p, tail(11, secs(1)));
        let a = after.clip(ClipId(11)).unwrap();
        assert_eq!((a.timeline_start, a.duration), (secs(0), secs(11)));
        assert_eq!(a.jl.tail, secs(1));
        assert_eq!(a.source_in, secs(0));
        // The next clip's audio starts a second later, still linked.
        let b = after.clip(ClipId(13)).unwrap();
        assert_eq!((b.timeline_start, b.duration), (secs(11), secs(9)));
        assert_eq!(b.source_in, secs(21));
        assert_eq!(b.jl.lead, secs(-1));
        assert_eq!(after.linked(ClipId(12)).len(), 2);
        // The video did not move.
        let v = after.clip(ClipId(10)).unwrap();
        assert_eq!(v.duration, secs(10));
        assert_eq!(after.linked(ClipId(10)).len(), 2);
        check_invariants(&after).unwrap();
    }

    #[test]
    fn j_cut_starts_the_audio_early() {
        let p = two_cuts();
        let after = assert_round_trip(&p, lead(13, secs(2)));
        let b = after.clip(ClipId(13)).unwrap();
        assert_eq!((b.timeline_start, b.duration), (secs(8), secs(12)));
        assert_eq!(b.source_in, secs(18));
        assert_eq!(b.core_start(), secs(10));
        // The previous audio ends 2 s early but is still linked.
        let a = after.clip(ClipId(11)).unwrap();
        assert_eq!(a.duration, secs(8));
        assert_eq!(a.jl.tail, secs(-2));
        assert_eq!(after.linked(ClipId(10)).len(), 2);
        check_invariants(&after).unwrap();
    }

    #[test]
    fn zero_restores_the_shared_edge() {
        let p = two_cuts();
        let mut cut = p.clone();
        run(&mut cut, tail(11, secs(1)));
        run(&mut cut, tail(11, Ns::ZERO));
        let a = cut.clip(ClipId(11)).unwrap();
        assert_eq!((a.duration, a.jl.tail), (secs(10), Ns::ZERO));
        // Handing the second back leaves the neighbour short: the gap stays.
        let b = cut.clip(ClipId(13)).unwrap();
        assert_eq!(b.timeline_start, secs(11));
        check_invariants(&cut).unwrap();
    }

    #[test]
    fn handles_limit_the_cut() {
        let mut p = two_cuts();
        // 13 reads source 20.. so a 25 s lead is limited by the clip's
        // start at 10 s (and the source at 20 s).
        let mut notes = Vec::new();
        let inv = lead(13, secs(25)).apply_noted(&mut p, &mut notes).unwrap();
        let b = p.clip(ClipId(13)).unwrap();
        assert_eq!(b.timeline_start, secs(0));
        assert_eq!(b.jl.lead, secs(10));
        assert!(notes.iter().any(|n| n.contains("clamped")), "{notes:?}");
        // 11 was covered entirely and is gone: its video lost the audio.
        assert!(p.clip(ClipId(11)).is_none());
        assert!(p.clip(ClipId(10)).unwrap().link_group.is_none());
        check_invariants(&p).unwrap();
        inv.apply(&mut p).unwrap();
        assert!(p.clip(ClipId(11)).is_some());
        check_invariants(&p).unwrap();
    }

    #[test]
    fn tail_stops_at_the_end_of_the_recording() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                Clip {
                    link_group: Some(LinkId(90)),
                    source_in: secs(45),
                    ..clip(10, V1, secs(0), secs(10))
                },
                Clip {
                    link_group: Some(LinkId(90)),
                    source_in: secs(45),
                    ..clip(11, A1, secs(0), secs(10))
                },
            ],
        );
        let mut notes = Vec::new();
        tail(11, secs(8)).apply_noted(&mut p, &mut notes).unwrap();
        // 60 s asset, 55 s core end: 5 s at most.
        assert_eq!(p.clip(ClipId(11)).unwrap().jl.tail, secs(5));
        assert_eq!(notes.len(), 1);
        check_invariants(&p).unwrap();
    }

    #[test]
    fn a_sped_up_clip_maps_the_lead_through_its_speed() {
        let mut p = project_with_assets();
        let speed = crate::time::Speed::new(2, 1).unwrap();
        insert(
            &mut p,
            vec![
                Clip {
                    link_group: Some(LinkId(90)),
                    source_in: secs(20),
                    speed,
                    ..clip(10, V1, secs(10), secs(5))
                },
                Clip {
                    link_group: Some(LinkId(90)),
                    source_in: secs(20),
                    speed,
                    ..clip(11, A1, secs(10), secs(5))
                },
            ],
        );
        let after = assert_round_trip(&p, lead(11, secs(2)));
        let a = after.clip(ClipId(11)).unwrap();
        // 2 s of timeline at 2x are 4 s of source before the core in-point.
        assert_eq!(a.timeline_start, secs(8));
        assert_eq!(a.duration, secs(7));
        assert_eq!(a.source_in, secs(16));
        assert_eq!(a.source_end(), after.clip(ClipId(10)).unwrap().source_end());
        let after = assert_round_trip(&after, tail(11, secs(1)));
        let a = after.clip(ClipId(11)).unwrap();
        assert_eq!(a.duration, secs(8));
        assert_eq!(a.source_end(), secs(20) + secs(10) + secs(2));
        check_invariants(&after).unwrap();
    }

    #[test]
    fn needs_a_linked_audio_clip() {
        let mut p = two_cuts();
        run(
            &mut p,
            EditCommand::Unlink {
                ids: vec![ClipId(11)],
            },
        );
        assert!(tail(11, secs(1)).apply(&mut p.clone()).is_err());
        assert!(tail(10, secs(1)).apply(&mut p.clone()).is_err());
        assert!(tail(99, secs(1)).apply(&mut p.clone()).is_err());
        // Zero when already zero is nothing to do.
        let p = two_cuts();
        assert!(matches!(
            tail(11, Ns::ZERO).apply(&mut p.clone()),
            Err(EditError::Nothing(_))
        ));
    }

    #[test]
    fn unlinking_drops_the_offset_but_keeps_the_audio() {
        let mut p = two_cuts();
        run(&mut p, tail(11, secs(1)));
        run(
            &mut p,
            EditCommand::Unlink {
                ids: vec![ClipId(11)],
            },
        );
        let a = p.clip(ClipId(11)).unwrap();
        assert!(a.jl.is_zero());
        assert_eq!(a.duration, secs(11));
        check_invariants(&p).unwrap();
    }

    #[test]
    fn move_keeps_the_offset() {
        let mut p = two_cuts();
        run(&mut p, tail(11, secs(1)));
        run(
            &mut p,
            EditCommand::MoveClips {
                ids: vec![ClipId(10)],
                delta: secs(40),
                to_track: None,
            },
        );
        let a = p.clip(ClipId(11)).unwrap();
        assert_eq!(
            (a.timeline_start, a.duration, a.jl.tail),
            (secs(40), secs(11), secs(1))
        );
        check_invariants(&p).unwrap();
    }

    #[test]
    fn trimming_the_video_edge_carries_the_audio_offset() {
        let mut p = two_cuts();
        run(&mut p, tail(11, secs(1)));
        // Pull the video's end in by 3 s (ripple closes the gap).
        run(
            &mut p,
            EditCommand::Trim {
                clip: ClipId(10),
                edge: Edge::Out,
                to: secs(7),
                ripple: true,
            },
        );
        let a = p.clip(ClipId(11)).unwrap();
        assert_eq!((a.duration, a.jl.tail), (secs(8), secs(1)));
        assert_eq!(p.linked(ClipId(10)).len(), 2);
        // The next clip and its audio (which had lost a second) followed.
        assert_eq!(p.clip(ClipId(12)).unwrap().timeline_start, secs(7));
        assert_eq!(p.clip(ClipId(13)).unwrap().timeline_start, secs(8));
        check_invariants(&p).unwrap();
        // Trimming the start: the audio starts early by the same lead.
        run(&mut p, lead(13, secs(1)));
        let before = p.clip(ClipId(13)).unwrap().timeline_start;
        run(
            &mut p,
            EditCommand::Trim {
                clip: ClipId(12),
                edge: Edge::In,
                to: secs(9),
                ripple: false,
            },
        );
        assert_eq!(p.clip(ClipId(13)).unwrap().timeline_start, before + secs(2));
        assert_eq!(p.linked(ClipId(12)).len(), 2);
        check_invariants(&p).unwrap();
    }

    #[test]
    fn trimming_the_audio_clip_itself_targets_its_own_edge() {
        let mut p = two_cuts();
        run(&mut p, tail(11, secs(1)));
        // The audio's own end is at 11 s; trim it to 12 s: the group's end
        // (the video) moves to 11 s.
        run(
            &mut p,
            EditCommand::Trim {
                clip: ClipId(11),
                edge: Edge::Out,
                to: secs(9),
                ripple: true,
            },
        );
        assert_eq!(p.clip(ClipId(10)).unwrap().duration, secs(8));
        assert_eq!(p.clip(ClipId(11)).unwrap().duration, secs(9));
        check_invariants(&p).unwrap();
    }

    #[test]
    fn split_in_the_core_splits_the_offsets() {
        let mut p = two_cuts();
        run(&mut p, tail(11, secs(1)));
        let after = assert_round_trip(
            &p,
            EditCommand::Split {
                at: secs(5),
                clips: None,
            },
        );
        // Left half: no tail. Right half: keeps it, in a new group.
        let left = after.clip(ClipId(11)).unwrap();
        assert!(left.jl.is_zero());
        let right = after
            .clips
            .iter()
            .find(|c| c.track == A1 && c.timeline_start == secs(5))
            .unwrap();
        assert_eq!((right.duration, right.jl.tail), (secs(6), secs(1)));
        assert_eq!(after.linked(right.id).len(), 2);
        check_invariants(&after).unwrap();
    }

    #[test]
    fn split_inside_the_tail_leaves_an_unlinked_stub() {
        let mut p = two_cuts();
        run(&mut p, tail(11, secs(2)));
        // Through the audio only, 1 s before its end.
        let after = assert_round_trip(
            &p,
            EditCommand::Split {
                at: secs(11),
                clips: Some(vec![ClipId(11)]),
            },
        );
        let left = after.clip(ClipId(11)).unwrap();
        assert_eq!((left.duration, left.jl.tail), (secs(11), secs(1)));
        assert_eq!(after.linked(ClipId(10)).len(), 2);
        let stub = after
            .clips
            .iter()
            .find(|c| c.track == A1 && c.timeline_start == secs(11))
            .unwrap();
        assert!(stub.link_group.is_none() && stub.jl.is_zero());
        check_invariants(&after).unwrap();
    }

    #[test]
    fn ripple_delete_through_the_tail() {
        let mut p = two_cuts();
        run(&mut p, tail(11, secs(2)));
        // Remove 9..10.5: the video loses its last second, the audio its
        // last second plus its tail.
        run(
            &mut p,
            EditCommand::RippleDelete {
                range: crate::time::Range::new(secs(9), secs(10) + frames(15)),
            },
        );
        check_invariants(&p).unwrap();
        let a = p.clip(ClipId(11)).unwrap();
        let v = p.clip(ClipId(10)).unwrap();
        assert_eq!(v.duration, secs(9));
        assert_eq!(a.core_duration(), secs(9));
        assert!(a.duration >= secs(9));
    }

    #[test]
    fn speed_change_on_a_cut_group_retracts_the_offset() {
        let mut p = two_cuts();
        run(&mut p, tail(11, secs(1)));
        run(
            &mut p,
            EditCommand::SetClipSpeed {
                clips: vec![ClipId(10)],
                speed: crate::time::Speed::new(2, 1).unwrap(),
                audio: Default::default(),
            },
        );
        let a = p.clip(ClipId(11)).unwrap();
        assert!(a.jl.is_zero());
        assert_eq!(a.duration, p.clip(ClipId(10)).unwrap().duration);
        assert_eq!(p.linked(ClipId(10)).len(), 2);
        check_invariants(&p).unwrap();
    }
}

#[cfg(test)]
mod props {
    //! Links stay valid with J/L offsets under random edits. The
    //! general `tests/model_props.rs` run drives these commands too; this
    //! one starts from a project that has cuts and uses a command mix that
    //! keeps them around.

    use super::*;
    use crate::edit::Edge;
    use crate::model::LinkId;
    use crate::query::check_invariants;
    use crate::testutil::*;
    use crate::time::{Range, Speed};
    use proptest::prelude::*;

    fn start() -> Project {
        let mut p = project_with_assets();
        let mut clips = Vec::new();
        for i in 0..4u64 {
            let at = secs(i as i64 * 10);
            let link = Some(LinkId(100 + i));
            let src = secs(i as i64 * 12);
            for (n, track) in [(0, V1), (1, A1), (2, A2)] {
                clips.push(Clip {
                    link_group: link,
                    source_in: src,
                    stream_index: (track != V1).then(|| n as u32 - 1),
                    ..clip(10 + i * 3 + n, track, at, secs(10))
                });
            }
        }
        insert(&mut p, clips);
        p
    }

    fn command(op: (u8, u8, i16, i16)) -> EditCommand {
        let (kind, pick, a, b) = op;
        let id = ClipId(10 + u64::from(pick) % 12);
        let t = |f: i16| frames(i64::from(f).abs());
        match kind % 11 {
            0 | 1 => EditCommand::SetAudioLead {
                clip: id,
                lead: frames(i64::from(a) % 90),
            },
            2 | 3 => EditCommand::SetAudioTail {
                clip: id,
                tail: frames(i64::from(a) % 90),
            },
            4 => EditCommand::Split {
                at: t(a.rem_euclid(1300)),
                clips: None,
            },
            5 => EditCommand::Trim {
                clip: id,
                edge: if b % 2 == 0 { Edge::In } else { Edge::Out },
                to: t(a.rem_euclid(1300)),
                ripple: b % 3 == 0,
            },
            6 => EditCommand::MoveClips {
                ids: vec![id],
                delta: frames(i64::from(a) % 300),
                to_track: None,
            },
            7 => EditCommand::RippleDelete {
                range: Range::new(
                    t(a.rem_euclid(1000)),
                    t(a.rem_euclid(1000)) + t(b % 200 + 1),
                ),
            },
            8 => EditCommand::SetClipSpeed {
                clips: vec![id],
                speed: Speed::new(
                    1 + i64::from(b.rem_euclid(3)),
                    1 + i64::from(a.rem_euclid(2)),
                )
                .unwrap(),
                audio: Default::default(),
            },
            9 => EditCommand::Duplicate {
                ids: vec![id],
                at: Some(t(a.rem_euclid(1500))),
            },
            _ => EditCommand::Slip {
                clip: id,
                delta: frames(i64::from(a) % 60),
            },
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(96))]

        #[test]
        fn links_stay_valid_with_offsets(ops in proptest::collection::vec(any::<(u8, u8, i16, i16)>(), 1..40)) {
            let mut p = start();
            check_invariants(&p).unwrap();
            let mut undo: Vec<(EditCommand, Project)> = Vec::new();
            for op in ops {
                let before = p.clone();
                match command(op).apply(&mut p) {
                    Ok(inverse) => {
                        check_invariants(&p).map_err(|e| TestCaseError::fail(format!("{e}")))?;
                        undo.push((inverse, before));
                    }
                    Err(_) => prop_assert!(same_content(&before, &p)),
                }
            }
            // Undo everything: each step lands on the state before it.
            while let Some((inverse, before)) = undo.pop() {
                inverse.apply(&mut p).unwrap();
                prop_assert!(same_content(&before, &p));
                check_invariants(&p).map_err(|e| TestCaseError::fail(format!("{e}")))?;
            }
        }
    }
}
