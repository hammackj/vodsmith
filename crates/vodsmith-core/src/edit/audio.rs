//! `SetClipAudio`: clip gain and fades.
//!
//! Audio clips only (clips on audio tracks); video fades are out of scope for
//! v1. Linked clips are *not* pulled in: a gain change on the mic clip must
//! not touch the video clip it is linked to.
//!
//! Fades are snapped to whole frames. If they would not fit the clip they are
//! clamped (and a note says so): the value being set gives way to the one
//! that stays, and when both are set `fade_in` is placed first.

use std::collections::HashSet;

use crate::model::{ClipId, Project, TrackKind, format_gain};
use crate::time::Ns;

use super::plan::Work;
use super::tracks::valid_gain;
use super::{EditCommand, EditError};

pub(super) fn set_clip_audio(
    p: &mut Project,
    ids: Vec<ClipId>,
    gain: Option<f64>,
    fade_in: Option<Ns>,
    fade_out: Option<Ns>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    if ids.is_empty() || (gain.is_none() && fade_in.is_none() && fade_out.is_none()) {
        return Err(EditError::NothingToDo);
    }
    if let Some(g) = gain
        && !valid_gain(g)
    {
        return Err(EditError::InvalidArgument(
            "clip gain must be -inf to +12.04 dB (0.0 to 4.0 linear)",
        ));
    }
    if fade_in.is_some_and(|f| f.0 < 0) || fade_out.is_some_and(|f| f.0 < 0) {
        return Err(EditError::InvalidArgument("fades must not be negative"));
    }
    let mut wanted = HashSet::new();
    for id in &ids {
        let c = p.clip(*id).ok_or(EditError::UnknownClip(*id))?;
        let is_audio = p.track(c.track).is_some_and(|t| t.kind == TrackKind::Audio);
        if !is_audio {
            return Err(EditError::NotAudioClip(*id));
        }
        wanted.insert(*id);
    }

    let mut w = Work::new(p);
    let mut local_notes = Vec::new();
    let mut changed = false;
    for i in 0..w.clips.len() {
        let c = &w.clips[i];
        if !wanted.contains(&c.id) {
            continue;
        }
        let dur = c.duration;
        let snap = |w: &Work, t: Ns| w.ns(w.frame(t));
        let (mut fi, mut fo) = (c.fade_in, c.fade_out);
        match (fade_in, fade_out) {
            (Some(a), Some(b)) => {
                fi = snap(&w, a).min(dur);
                fo = snap(&w, b).min(dur - fi);
            }
            (Some(a), None) => fi = snap(&w, a).min(dur - fo),
            (None, Some(b)) => fo = snap(&w, b).min(dur - fi),
            (None, None) => {}
        }
        if fade_in.is_some_and(|a| snap(&w, a) != fi) || fade_out.is_some_and(|b| snap(&w, b) != fo)
        {
            local_notes.push(format!(
                "{}: fades clamped to fit the clip (in {}, out {})",
                c.id,
                fi.to_clock(),
                fo.to_clock()
            ));
        }
        let c = &mut w.clips[i];
        changed |= c.fade_in != fi || c.fade_out != fo || gain.is_some_and(|g| g != c.gain);
        c.fade_in = fi;
        c.fade_out = fo;
        if let Some(g) = gain {
            c.gain = g;
        }
    }
    if !changed {
        let mut what = Vec::new();
        if let Some(g) = gain {
            what.push(format!("at {}", format_gain(g)));
        }
        if let Some(f) = fade_in {
            what.push(format!("fading in over {}", f.to_clock()));
        }
        if let Some(f) = fade_out {
            what.push(format!("fading out over {}", f.to_clock()));
        }
        let names: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
        let (subject, verb) = if names.len() == 1 {
            (format!("clip {}", names[0]), "is")
        } else {
            (format!("clips {}", names.join(", ")), "are")
        };
        return Err(EditError::Nothing(format!(
            "{subject} audio {verb} already {}",
            what.join(", ")
        )));
    }
    let inverse = w.commit(p)?;
    notes.extend(local_notes);
    Ok(inverse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Author;
    use crate::testutil::*;

    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(10)),
                clip(11, A1, secs(0), secs(10)),
                clip(12, A2, secs(0), secs(10)),
            ],
        );
        p
    }

    fn set(ids: &[u64], gain: Option<f64>, fi: Option<Ns>, fo: Option<Ns>) -> EditCommand {
        EditCommand::SetClipAudio {
            ids: ids.iter().map(|i| ClipId(*i)).collect(),
            gain,
            fade_in: fi,
            fade_out: fo,
        }
    }

    #[test]
    fn gain_and_fades_round_trip() {
        let p = base();
        let after = assert_round_trip(&p, set(&[11, 12], Some(0.5), Some(secs(1)), Some(secs(2))));
        for id in [11, 12] {
            let c = after.clip(ClipId(id)).unwrap();
            assert_eq!((c.gain, c.fade_in, c.fade_out), (0.5, secs(1), secs(2)));
        }
        // Only the named fields change.
        let after = assert_round_trip(&after, set(&[11], None, None, Some(secs(0))));
        let c = after.clip(ClipId(11)).unwrap();
        assert_eq!((c.gain, c.fade_in, c.fade_out), (0.5, secs(1), secs(0)));
    }

    #[test]
    fn linked_video_clip_is_not_touched() {
        let mut p = base();
        run(
            &mut p,
            EditCommand::Link {
                ids: vec![ClipId(10), ClipId(11)],
            },
        );
        let after = assert_round_trip(&p, set(&[11], Some(2.0), None, None));
        assert_eq!(after.clip(ClipId(10)).unwrap().gain, 1.0);
        assert_eq!(after.clip(ClipId(11)).unwrap().gain, 2.0);
    }

    #[test]
    fn fades_snap_to_frames() {
        let p = base();
        // 0.1 s is 3 frames at 30 fps; 0.101 s snaps to 3 frames too.
        let after = assert_round_trip(&p, set(&[11], None, Some(Ns(101_000_000)), None));
        assert_eq!(after.clip(ClipId(11)).unwrap().fade_in, frames(3));
    }

    #[test]
    fn fades_are_clamped_with_a_note() {
        let p = base();
        let mut work = p.clone();
        let applied = crate::edit::Executor::execute(
            &mut work,
            set(&[11], None, Some(secs(8)), Some(secs(8))),
            Author::User,
        )
        .unwrap();
        let c = work.clip(ClipId(11)).unwrap();
        assert_eq!((c.fade_in, c.fade_out), (secs(8), secs(2)));
        assert_eq!(applied.notes.len(), 1);
        assert!(applied.notes[0].contains("clamped"), "{:?}", applied.notes);

        // A fade longer than the clip is cut to the clip.
        let after = assert_round_trip(&p, set(&[11], None, Some(secs(50)), None));
        assert_eq!(after.clip(ClipId(11)).unwrap().fade_in, secs(10));

        // A new fade_in gives way to the existing fade_out.
        let mut q = p.clone();
        run(&mut q, set(&[11], None, None, Some(secs(4))));
        let after = assert_round_trip(&q, set(&[11], None, Some(secs(9)), None));
        let c = after.clip(ClipId(11)).unwrap();
        assert_eq!((c.fade_in, c.fade_out), (secs(6), secs(4)));
    }

    #[test]
    fn clamping_survives_frame_rounding() {
        // 60 fps: one frame rounds up to 16_666_667 ns, and two of them are
        // one nanosecond longer than two frames.
        let mut p = project_with_assets();
        p.settings.fps = crate::time::FrameRate::new(60, 1);
        let fps = p.settings.fps;
        let f = |n| fps.frame_to_ns(n);
        insert(
            &mut p,
            vec![crate::model::Clip {
                duration: f(2),
                ..clip(11, A1, Ns::ZERO, f(2))
            }],
        );
        assert_round_trip(&p, set(&[11], None, Some(f(1)), Some(f(1))));
    }

    #[test]
    fn rejects_video_clips_and_bad_values() {
        let p = base();
        let mut w = p.clone();
        assert_eq!(
            set(&[10], Some(1.0), None, None).apply(&mut w),
            Err(EditError::NotAudioClip(ClipId(10)))
        );
        // A video id anywhere in the list rejects the whole command.
        assert_eq!(
            set(&[11, 10], Some(0.5), None, None).apply(&mut w),
            Err(EditError::NotAudioClip(ClipId(10)))
        );
        assert_eq!(
            set(&[99], Some(1.0), None, None).apply(&mut w),
            Err(EditError::UnknownClip(ClipId(99)))
        );
        for bad in [-1.0, 4.5, f64::NAN] {
            assert!(matches!(
                set(&[11], Some(bad), None, None).apply(&mut w),
                Err(EditError::InvalidArgument(_))
            ));
        }
        assert!(matches!(
            set(&[11], None, Some(Ns(-1)), None).apply(&mut w),
            Err(EditError::InvalidArgument(_))
        ));
        assert_eq!(
            set(&[11], None, None, None).apply(&mut w),
            Err(EditError::NothingToDo)
        );
        assert_eq!(
            set(&[], Some(1.0), None, None).apply(&mut w),
            Err(EditError::NothingToDo)
        );
        // Setting what is already there is nothing to do, with the reason.
        match set(&[11], Some(1.0), None, None).apply(&mut w) {
            Err(EditError::Nothing(m)) => {
                assert!(m.contains("clip c11 audio is already at 0.00 dB"), "{m}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(w, p);
    }
}
