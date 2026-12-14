//! `SetClipFades`: video and overlay clip fades.
//!
//! The twin of `SetClipAudio` for clips on video and overlay tracks; audio
//! clips are refused (their fades are set with `SetClipAudio`). Fades go from
//! and to black on video tracks and from and to transparent on overlay
//! tracks; the engine draws them. Same rules as the audio fades: snapped to
//! whole frames, clamped to the clip with a note (the value being set gives
//! way to the one that stays; when both are set `fade_in` is placed first).
//! Linked clips are not pulled in: the caller batches the linked audio.

use std::collections::HashSet;

use crate::model::{ClipId, Project, TrackKind};
use crate::time::Ns;

use super::plan::Work;
use super::{EditCommand, EditError};

pub(super) fn set_clip_fades(
    p: &mut Project,
    ids: Vec<ClipId>,
    fade_in: Option<Ns>,
    fade_out: Option<Ns>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    if ids.is_empty() || (fade_in.is_none() && fade_out.is_none()) {
        return Err(EditError::NothingToDo);
    }
    if fade_in.is_some_and(|f| f.0 < 0) || fade_out.is_some_and(|f| f.0 < 0) {
        return Err(EditError::InvalidArgument("fades must not be negative"));
    }
    let mut wanted = HashSet::new();
    for id in &ids {
        let c = p.clip(*id).ok_or(EditError::UnknownClip(*id))?;
        let is_audio = p.track(c.track).is_none_or(|t| t.kind == TrackKind::Audio);
        if is_audio {
            return Err(EditError::NotVideoClip(*id));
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
        changed |= c.fade_in != fi || c.fade_out != fo;
        c.fade_in = fi;
        c.fade_out = fo;
    }
    if !changed {
        let names: Vec<String> = ids.iter().map(|i| i.to_string()).collect();
        return Err(EditError::Nothing(format!(
            "fades of {} are already as asked",
            names.join(", ")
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
            ],
        );
        p
    }

    fn set(ids: &[u64], fi: Option<Ns>, fo: Option<Ns>) -> EditCommand {
        EditCommand::SetClipFades {
            clips: ids.iter().map(|i| ClipId(*i)).collect(),
            fade_in: fi,
            fade_out: fo,
        }
    }

    #[test]
    fn video_fades_round_trip() {
        let p = base();
        let after = assert_round_trip(&p, set(&[10], Some(secs(1)), Some(secs(2))));
        let c = after.clip(ClipId(10)).unwrap();
        assert_eq!((c.fade_in, c.fade_out), (secs(1), secs(2)));
        // Only the named field changes.
        let after = assert_round_trip(&after, set(&[10], None, Some(secs(0))));
        let c = after.clip(ClipId(10)).unwrap();
        assert_eq!((c.fade_in, c.fade_out), (secs(1), secs(0)));
    }

    #[test]
    fn overlay_titles_can_fade() {
        let mut p = base();
        run(
            &mut p,
            EditCommand::AddTitle {
                track: O1,
                range: crate::time::Range::new(secs(1), secs(4)),
                text: "Hi".into(),
                style: Default::default(),
            },
        );
        let title = p.clips.iter().find(|c| c.is_title()).unwrap().id;
        let after = assert_round_trip(&p, set(&[title.0], Some(secs(1)), None));
        assert_eq!(after.clip(title).unwrap().fade_in, secs(1));
    }

    #[test]
    fn fades_snap_and_clamp_with_a_note() {
        let p = base();
        let after = assert_round_trip(&p, set(&[10], Some(Ns(101_000_000)), None));
        assert_eq!(after.clip(ClipId(10)).unwrap().fade_in, frames(3));

        let mut work = p.clone();
        let applied = crate::edit::Executor::execute(
            &mut work,
            set(&[10], Some(secs(8)), Some(secs(8))),
            Author::User,
        )
        .unwrap();
        let c = work.clip(ClipId(10)).unwrap();
        assert_eq!((c.fade_in, c.fade_out), (secs(8), secs(2)));
        assert!(applied.notes[0].contains("clamped"), "{:?}", applied.notes);
    }

    #[test]
    fn audio_clips_and_bad_values_are_refused() {
        let p = base();
        let mut w = p.clone();
        assert_eq!(
            set(&[11], Some(secs(1)), None).apply(&mut w),
            Err(EditError::NotVideoClip(ClipId(11)))
        );
        assert_eq!(
            set(&[10, 11], Some(secs(1)), None).apply(&mut w),
            Err(EditError::NotVideoClip(ClipId(11)))
        );
        assert_eq!(
            set(&[99], Some(secs(1)), None).apply(&mut w),
            Err(EditError::UnknownClip(ClipId(99)))
        );
        assert!(matches!(
            set(&[10], Some(Ns(-1)), None).apply(&mut w),
            Err(EditError::InvalidArgument(_))
        ));
        assert_eq!(
            set(&[10], None, None).apply(&mut w),
            Err(EditError::NothingToDo)
        );
        assert!(matches!(
            set(&[10], Some(secs(0)), None).apply(&mut w),
            Err(EditError::Nothing(_))
        ));
        assert_eq!(w, p);
    }

    #[test]
    fn works_inside_a_batch() {
        let p = base();
        assert_round_trip(
            &p,
            EditCommand::Batch {
                commands: vec![
                    set(&[10], Some(secs(1)), None),
                    EditCommand::SetClipAudio {
                        ids: vec![ClipId(11)],
                        gain: None,
                        fade_in: Some(secs(1)),
                        fade_out: None,
                    },
                ],
            },
        );
    }
}
