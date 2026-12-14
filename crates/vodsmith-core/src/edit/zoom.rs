//! `PunchIn`: a zoom of a few seconds on one clip,
//! easing in and out, as one undo step. See [`crate::zoom`] for the model.
//!
//! The clip's `Zoom` effect is created when it has none; when it has one the
//! punch-in's keys are merged into its key lists (a second stretch). The
//! inverse is `ReplaceEffects` with the whole previous list, like the other
//! effect commands.

use crate::effect::{EffectOwner, EffectParam, EffectParams, Key};
use crate::model::{ClipId, Effect, Project, TrackKind};
use crate::time::Ns;
use crate::zoom::{self, ZOOM_MAX, ZoomParams};

use super::{EditCommand, EditError};

fn invalid(m: impl Into<String>) -> EditError {
    EditError::Invalid(m.into())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn punch_in(
    p: &mut Project,
    clip: ClipId,
    at: Ns,
    duration: Ns,
    scale: f64,
    cx: f64,
    cy: f64,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let c = p.clip(clip).ok_or(EditError::UnknownClip(clip))?.clone();
    let kind = p
        .track(c.track)
        .ok_or(EditError::UnknownTrack(c.track))?
        .kind;
    if kind != TrackKind::Video || c.is_title() {
        return Err(invalid(format!(
            "{clip} is not a clip of a video track; only those can be zoomed"
        )));
    }
    if !(scale.is_finite() && scale > 1.0 + zoom::EPS && scale <= ZOOM_MAX) {
        return Err(invalid(format!(
            "the zoom factor must be above 1 and at most {ZOOM_MAX}"
        )));
    }
    if !(cx.is_finite() && cy.is_finite() && (0.0..=1.0).contains(&cx) && (0.0..=1.0).contains(&cy))
    {
        return Err(invalid("the zoom centre must be inside the frame (0 to 1)"));
    }
    if at < c.timeline_start || at >= c.timeline_end() {
        return Err(invalid(format!(
            "{} is not inside {clip} ({} .. {})",
            at.to_clock(),
            c.timeline_start.to_clock(),
            c.timeline_end().to_clock()
        )));
    }
    let rel = at - c.timeline_start;
    let mut len = duration;
    if rel + len > c.duration {
        len = c.duration - rel;
        notes.push(format!(
            "shortened the punch-in to {} so it ends with {clip}",
            len.to_clock()
        ));
    }
    if len < zoom::PUNCH_MIN {
        return Err(invalid(format!(
            "a punch-in must last at least {} (this one has {} left in the clip)",
            zoom::PUNCH_MIN.to_clock(),
            len.to_clock()
        )));
    }
    let owner = EffectOwner::Clip(clip);
    let old = p.effects.clone();
    let existing = p
        .effects
        .iter()
        .position(|e| e.owner == owner && e.kind() == crate::effect::EffectKind::Zoom);
    if let Some(i) = existing
        && let Some(m) = zoom::merge_problem(&p.effects[i], rel, len)
    {
        return Err(invalid(m));
    }
    let (s_keys, x_keys, y_keys) = zoom::punch_in_keys(rel, len, scale, cx, cy);
    let i = match existing {
        Some(i) => i,
        None => {
            let id = crate::model::EffectId(p.alloc_id());
            let at = p
                .effects
                .iter()
                .rposition(|e| e.owner == owner)
                .map_or(p.effects.len(), |i| i + 1);
            p.effects.insert(
                at,
                Effect {
                    id,
                    owner,
                    enabled: true,
                    params: EffectParams::Zoom(ZoomParams::DEFAULT),
                    keys: Vec::new(),
                },
            );
            at
        }
    };
    p.effects[i].enabled = true;
    for (param, new) in [
        (EffectParam::ZoomScale, s_keys),
        (EffectParam::ZoomX, x_keys),
        (EffectParam::ZoomY, y_keys),
    ] {
        let mut keys: Vec<Key> = p.effects[i].keys_of(param).unwrap_or(&[]).to_vec();
        keys.extend(new);
        keys.sort_by_key(|k| k.at);
        if let Err(m) = zoom::check(param, &keys, Some(c.duration)) {
            // The command must leave the project alone on error.
            p.effects = old;
            return Err(invalid(m));
        }
        p.effects[i].set_keys(param, keys);
    }
    Ok(EditCommand::ReplaceEffects { effects: old })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::EffectKind;
    use crate::testutil::*;

    const C: ClipId = ClipId(10);

    fn project() -> Project {
        let mut p = project_with_assets();
        // A 20 s clip from 10 s on the video track.
        insert(&mut p, vec![clip(10, V1, secs(10), secs(20))]);
        p
    }

    fn punch(at: i64, len: i64) -> EditCommand {
        EditCommand::PunchIn {
            clip: C,
            at: secs(at),
            duration: secs(len),
            scale: 1.3,
            cx: 0.4,
            cy: 0.6,
        }
    }

    fn zoom_of(p: &Project) -> &Effect {
        p.effects
            .iter()
            .find(|e| e.kind() == EffectKind::Zoom)
            .expect("a zoom effect")
    }

    #[test]
    fn a_punch_in_adds_a_zoom_with_eased_keys_and_undoes_in_one_step() {
        let p = project();
        let after = assert_round_trip(&p, punch(12, 3));
        assert_eq!(after.effects.len(), 1);
        let z = zoom_of(&after);
        assert!(z.enabled);
        let s = z.keys_of(EffectParam::ZoomScale).unwrap();
        // Clip time: the clip starts at 10 s, so 12 s is 2 s in.
        let at: Vec<f64> = s.iter().map(|k| k.at.as_secs_f64()).collect();
        assert_eq!(at, [2.0, 2.25, 4.75, 5.0]);
        assert_eq!(s[1].value, 1.3);
        assert_eq!(z.keys_of(EffectParam::ZoomX).unwrap()[0].value, 0.4);
        assert_eq!(z.keys_of(EffectParam::ZoomY).unwrap()[1].value, 0.6);
        // The curve: 1 before, 1.3 in the middle, eased at the edges.
        assert_eq!(z.value_at(EffectParam::ZoomScale, secs(0)), Some(1.0));
        assert_eq!(z.value_at(EffectParam::ZoomScale, secs(3)), Some(1.3));
        let mid = z
            .value_at(EffectParam::ZoomScale, Ns(2_125_000_000))
            .unwrap();
        assert!((mid - 1.15).abs() < 1e-9, "half way up the ease: {mid}");
    }

    #[test]
    fn a_second_punch_in_joins_the_same_effect() {
        let mut p = project();
        run(&mut p, punch(11, 2));
        let after = assert_round_trip(&p, punch(20, 3));
        assert_eq!(after.effects.len(), 1);
        assert_eq!(
            zoom_of(&after)
                .keys_of(EffectParam::ZoomScale)
                .unwrap()
                .len(),
            8
        );
        // Overlapping one is refused and changes nothing.
        let before = p.clone();
        let err = crate::edit::Executor::execute(&mut p, punch(12, 3), crate::model::Author::User);
        assert!(err.is_err());
        assert!(same_content(&p, &before));
    }

    #[test]
    fn it_is_clipped_to_the_clip_and_refuses_bad_input() {
        let mut p = project();
        // 28 s is 18 s into a 20 s clip: only 2 s are left.
        let applied =
            crate::edit::Executor::execute(&mut p, punch(28, 5), crate::model::Author::User)
                .unwrap();
        assert!(applied.notes.iter().any(|n| n.contains("shortened")));
        let s = zoom_of(&p)
            .keys_of(EffectParam::ZoomScale)
            .unwrap()
            .to_vec();
        assert_eq!(s.last().unwrap().at, secs(20));
        for bad in [
            EditCommand::PunchIn {
                clip: C,
                at: secs(12),
                duration: secs(3),
                scale: 1.0,
                cx: 0.5,
                cy: 0.5,
            },
            punch(5, 3),
            punch(30, 3),
            EditCommand::PunchIn {
                clip: C,
                at: secs(12),
                duration: Ns(1000),
                scale: 1.3,
                cx: 0.5,
                cy: 0.5,
            },
            EditCommand::PunchIn {
                clip: C,
                at: secs(12),
                duration: secs(3),
                scale: 1.3,
                cx: 1.5,
                cy: 0.5,
            },
        ] {
            let mut q = project();
            let before = q.clone();
            assert!(
                crate::edit::Executor::execute(&mut q, bad.clone(), crate::model::Author::User)
                    .is_err(),
                "{bad:?}"
            );
            assert!(same_content(&q, &before));
        }
    }

    #[test]
    fn only_video_clips_can_be_zoomed() {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(11, A1, secs(0), secs(10))]);
        let err = crate::edit::Executor::execute(
            &mut p,
            EditCommand::PunchIn {
                clip: ClipId(11),
                at: secs(1),
                duration: secs(3),
                scale: 1.3,
                cx: 0.5,
                cy: 0.5,
            },
            crate::model::Author::User,
        );
        assert!(err.is_err());
    }

    #[test]
    fn splitting_keeps_each_half_curve() {
        let mut p = project();
        run(&mut p, punch(12, 3)); // 12..15 s, clip 10..30 s
        run(
            &mut p,
            EditCommand::Split {
                at: secs(13),
                clips: Some(vec![C]),
            },
        );
        let zooms: Vec<&Effect> = p
            .effects
            .iter()
            .filter(|e| e.kind() == EffectKind::Zoom)
            .collect();
        assert_eq!(zooms.len(), 2, "the right half gets a copy");
        crate::edit::validate_effects(&p).expect("valid after the split");
    }
}
