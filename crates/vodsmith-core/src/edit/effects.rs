//! Effects on clips and tracks: `AddEffect`,
//! `EditEffect`, `SetEffectKeys`, `RemoveEffect`, `MoveEffect`, the
//! `ReplaceEffects` primitive, and [`fix_effects`], which keeps every effect
//! valid after any other edit.
//!
//! # Validity (checked by [`validate_effects`])
//! - the owner exists, and the kind fits it (`Gain` only on audio clips and
//!   audio tracks);
//! - the params are within the kind's limits;
//! - each parameter has at most one key list, for a parameter the kind has,
//!   strictly increasing in time, inside the owner (`0 ..= clip duration`
//!   for a clip, `>= 0` for a track), with values within the limits.
//!
//! # Edits keep effects valid
//! Effects ride on their owner, so the clip edits take them along:
//! - **Split** copies the effects of each cut clip to its right half (new
//!   ids). Both halves keep the curve they had over their part of the clip:
//!   the right half's keys are shifted by the split offset.
//! - **Trim** of a clip's start shifts its keys the same way; a trim of the
//!   end (and anything else that shortens a clip) clips the keys to the new
//!   length. In all cases a key on the boundary holds the curve's value
//!   there, so the sound at the kept part does not change.
//! - **Duplicate** copies the effects with the clips.
//! - A clip that is removed takes its effects along (undo restores them), and
//!   an effect whose kind no longer fits its owner (a clip moved to another
//!   kind of track) is removed with a note.
//!
//! Split, trim and duplicate do their part in `plan::Work`; the rest is
//! [`fix_effects`], which runs once per top-level command, with
//! `ReplaceEffects` as its inverse (the same scheme as transitions).
//!
//! Every inverse here is a `ReplaceEffects` carrying the whole previous list:
//! simple, exact and order preserving. Effects are few.

use std::collections::HashSet;

use crate::effect::{Effect, EffectKind, EffectOwner, EffectParam, EffectParams, Key, check_keys};
use crate::model::{Clip, EffectId, Project, TrackKind};
use crate::time::Ns;

use super::{EditCommand, EditError, used_ids};

/// The kind of track an owner is on, and its clip if it is one.
fn owner_info(p: &Project, owner: EffectOwner) -> Result<(TrackKind, Option<&Clip>), EditError> {
    match owner {
        EffectOwner::Clip(id) => {
            let clip = p.clip(id).ok_or(EditError::UnknownClip(id))?;
            let track = p
                .track(clip.track)
                .ok_or(EditError::UnknownTrack(clip.track))?;
            Ok((track.kind, Some(clip)))
        }
        EffectOwner::Track(id) => {
            let track = p.track(id).ok_or(EditError::UnknownTrack(id))?;
            Ok((track.kind, None))
        }
    }
}

fn track_kind_name(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Video => "a video track",
        TrackKind::Audio => "an audio track",
        TrackKind::Overlay => "an overlay track",
    }
}

fn check_fits(
    p: &Project,
    owner: EffectOwner,
    params: &EffectParams,
) -> Result<Option<Ns>, EditError> {
    let (track_kind, clip) = owner_info(p, owner)?;
    let kind = params.kind();
    if !kind.applies_to(track_kind) {
        return Err(EditError::Invalid(format!(
            "the {} effect does not work on {} ({owner})",
            kind.name(),
            track_kind_name(track_kind)
        )));
    }
    params.validate().map_err(EditError::Invalid)?;
    if kind == EffectKind::Duck && clip.is_some() {
        return Err(EditError::Invalid(
            "the duck effect works on a track, not on a clip".into(),
        ));
    }
    if kind == EffectKind::Censor && clip.is_some() {
        return Err(EditError::Invalid(
            "the censor effect works on a track, not on a clip (it keeps its place across cuts)"
                .into(),
        ));
    }
    check_zoom_owner(kind, track_kind, clip.is_some()).map_err(EditError::Invalid)?;
    if let EffectParams::Censor(c) = params {
        let end = p
            .clips
            .iter()
            .map(|c| c.timeline_end())
            .max()
            .unwrap_or(Ns::ZERO);
        if c.start >= end {
            return Err(EditError::Invalid(format!(
                "the censor starts at {}, after the end of the timeline ({})",
                c.start.to_clock(),
                end.to_clock()
            )));
        }
    }
    Ok(clip.map(|c| c.duration))
}

/// A zoom belongs to a clip of a video track: the shot, not the
/// track, is what gets punched in, and an overlay clip has its own frame.
fn check_zoom_owner(kind: EffectKind, track: TrackKind, on_clip: bool) -> Result<(), String> {
    if kind != EffectKind::Zoom {
        return Ok(());
    }
    if !on_clip {
        return Err("the zoom effect works on a clip, not on a track".into());
    }
    if track != TrackKind::Video {
        return Err("the zoom effect works on clips of a video track".into());
    }
    Ok(())
}

fn restore(old: Vec<Effect>) -> EditCommand {
    EditCommand::ReplaceEffects { effects: old }
}

fn find(p: &Project, id: EffectId) -> Result<usize, EditError> {
    p.effects
        .iter()
        .position(|e| e.id == id)
        .ok_or(EditError::UnknownEffect(id))
}

/// Index in `p.effects` where the `index`th effect of `owner` goes (`None`:
/// after the owner's last one; with no effects of the owner, the end).
fn insert_position(
    p: &Project,
    owner: EffectOwner,
    index: Option<usize>,
) -> Result<usize, EditError> {
    let mine: Vec<usize> = p
        .effects
        .iter()
        .enumerate()
        .filter(|(_, e)| e.owner == owner)
        .map(|(i, _)| i)
        .collect();
    let n = index.unwrap_or(mine.len());
    if n > mine.len() {
        return Err(EditError::Invalid(format!(
            "{owner} has {} effects; position {n} is past the end",
            mine.len()
        )));
    }
    Ok(match mine.get(n) {
        Some(i) => *i,
        None => mine.last().map_or(p.effects.len(), |i| i + 1),
    })
}

pub(super) fn add_effect(
    p: &mut Project,
    owner: EffectOwner,
    params: EffectParams,
    index: Option<usize>,
) -> Result<EditCommand, EditError> {
    check_fits(p, owner, &params)?;
    let at = insert_position(p, owner, index)?;
    let old = p.effects.clone();
    let id = EffectId(p.alloc_id());
    p.effects.insert(
        at,
        Effect {
            id,
            owner,
            enabled: true,
            params,
            keys: Vec::new(),
        },
    );
    Ok(restore(old))
}

pub(super) fn edit_effect(
    p: &mut Project,
    id: EffectId,
    enabled: Option<bool>,
    params: Option<EffectParams>,
) -> Result<EditCommand, EditError> {
    let i = find(p, id)?;
    if enabled.is_none() && params.is_none() {
        return Err(EditError::NothingToDo);
    }
    if let Some(new) = &params {
        let cur = p.effects[i].kind();
        if new.kind() != cur {
            return Err(EditError::Invalid(format!(
                "{id} is a {} effect; its kind cannot change (remove it and add a {} one)",
                cur.name(),
                new.kind().name()
            )));
        }
        check_fits(p, p.effects[i].owner, new)?;
    }
    let before = p.effects[i].clone();
    let e = &mut p.effects[i];
    if let Some(v) = enabled {
        e.enabled = v;
    }
    if let Some(v) = params {
        e.params = v;
    }
    if *e == before {
        return Err(EditError::Nothing(format!(
            "{id} already has these settings"
        )));
    }
    let mut old = p.effects.clone();
    old[i] = before;
    Ok(restore(old))
}

pub(super) fn set_effect_keys(
    p: &mut Project,
    id: EffectId,
    param: EffectParam,
    mut keys: Vec<Key>,
) -> Result<EditCommand, EditError> {
    let i = find(p, id)?;
    let kind = p.effects[i].kind();
    if kind.info().param(param).is_none() {
        return Err(EditError::Invalid(format!(
            "a {} effect has no parameter {}",
            kind.name(),
            param.name()
        )));
    }
    if kind == EffectKind::Duck {
        return Err(EditError::Invalid(
            "the keys of a duck are generated from the mic's speech; bake it to edit them".into(),
        ));
    }
    let max_at = owner_info(p, p.effects[i].owner)?.1.map(|c| c.duration);
    keys.sort_by_key(|k| k.at);
    check_keys(kind, param, &keys, max_at).map_err(EditError::Invalid)?;
    let before = p.effects[i].clone();
    p.effects[i].set_keys(param, keys);
    if p.effects[i] == before {
        return Err(EditError::Nothing(format!(
            "{id} already has these {} keys",
            param.name()
        )));
    }
    let mut old = p.effects.clone();
    old[i] = before;
    Ok(restore(old))
}

pub(super) fn remove_effect(p: &mut Project, id: EffectId) -> Result<EditCommand, EditError> {
    let i = find(p, id)?;
    let old = p.effects.clone();
    p.effects.remove(i);
    Ok(restore(old))
}

/// Moves an effect to position `index` among the effects of its owner.
pub(super) fn move_effect(
    p: &mut Project,
    id: EffectId,
    index: usize,
) -> Result<EditCommand, EditError> {
    let i = find(p, id)?;
    let owner = p.effects[i].owner;
    let mine: Vec<usize> = p
        .effects
        .iter()
        .enumerate()
        .filter(|(_, e)| e.owner == owner)
        .map(|(i, _)| i)
        .collect();
    if index >= mine.len() {
        return Err(EditError::Invalid(format!(
            "{owner} has {} effects; position {index} is past the end",
            mine.len()
        )));
    }
    if mine[index] == i {
        return Err(EditError::Nothing(format!(
            "{id} is already at position {index}"
        )));
    }
    let old = p.effects.clone();
    let moved = p.effects.remove(i);
    let mut mine: Vec<usize> = p
        .effects
        .iter()
        .enumerate()
        .filter(|(_, e)| e.owner == owner)
        .map(|(i, _)| i)
        .collect();
    // After the removal, `mine` lists the others; the effect goes before the
    // one now at `index`, or after the last.
    let at = match mine.get(index) {
        Some(j) => *j,
        None => mine.pop().map_or(p.effects.len(), |j| j + 1),
    };
    p.effects.insert(at, moved);
    Ok(restore(old))
}

/// Low-level primitive and the inverse of the others: replaces the whole
/// effect list exactly as given. Validity is not checked (an undo passes
/// through states where the clips are not back yet); the ids must be unique
/// and not used by anything else.
pub(super) fn replace_effects(
    p: &mut Project,
    effects: Vec<Effect>,
) -> Result<EditCommand, EditError> {
    let mut taken = used_ids(p, &HashSet::new());
    for e in &p.effects {
        taken.remove(&e.id.0);
    }
    for e in &effects {
        if !taken.insert(e.id.0) {
            return Err(EditError::IdInUse(e.id.0));
        }
    }
    for e in &effects {
        p.reserve_id(e.id.0);
    }
    Ok(restore(std::mem::replace(&mut p.effects, effects)))
}

/// Why `e` is not valid in `p`, if it is not.
fn problem(p: &Project, e: &Effect) -> Option<String> {
    let (track_kind, clip) = match owner_info(p, e.owner) {
        Ok(v) => v,
        Err(_) => return Some(format!("{} does not exist", e.owner)),
    };
    let kind = e.kind();
    if !kind.applies_to(track_kind) {
        return Some(format!(
            "the {} effect does not work on {}",
            kind.name(),
            track_kind_name(track_kind)
        ));
    }
    if let Err(m) = e.params.validate() {
        return Some(m);
    }
    let max_at = clip.map(|c| c.duration);
    if let Err(m) = check_zoom_owner(kind, track_kind, clip.is_some()) {
        return Some(m);
    }
    if kind == EffectKind::Censor && clip.is_some() {
        return Some("the censor effect works on a track, not on a clip".into());
    }
    let mut seen = HashSet::new();
    for k in &e.keys {
        if !seen.insert(k.param) {
            return Some(format!("two key lists for {}", k.param.name()));
        }
        if k.points.is_empty() {
            return Some(format!("an empty key list for {}", k.param.name()));
        }
        if let Err(m) = check_keys(kind, k.param, &k.points, max_at) {
            return Some(m);
        }
    }
    None
}

/// Checks every effect of the project: what the property tests and
/// `check_invariants` rely on.
pub fn validate_effects(p: &Project) -> Result<(), (EffectId, String)> {
    for e in &p.effects {
        if let Some(m) = problem(p, e) {
            return Err((e.id, m));
        }
    }
    Ok(())
}

/// Makes every effect valid after an edit, adding a note for each thing
/// changed. Keys beyond a clip's new end are clipped (a boundary key keeps
/// the curve); effects whose owner is gone or whose kind no longer fits are
/// removed. Returns true if anything changed.
pub fn fix_effects(p: &mut Project, notes: &mut Vec<String>) -> bool {
    if p.effects.is_empty() {
        return false;
    }
    let mut changed = false;
    // The timeline's end, for the range of a censor.
    let timeline_end = p
        .clips
        .iter()
        .map(|c| c.timeline_end())
        .max()
        .unwrap_or(Ns::ZERO);
    let old = std::mem::take(&mut p.effects);
    let mut out = Vec::with_capacity(old.len());
    for mut e in old {
        let (track_kind, clip) = match owner_info(p, e.owner) {
            Ok(v) => v,
            Err(_) => {
                // The owner was deleted: no note, the user saw it go.
                changed = true;
                continue;
            }
        };
        if !e.kind().applies_to(track_kind) {
            notes.push(format!(
                "removed the {} effect {} from {}: it does not work on {}",
                e.kind().name(),
                e.id,
                e.owner,
                track_kind_name(track_kind)
            ));
            changed = true;
            continue;
        }
        if let EffectParams::Censor(c) = &mut e.params {
            // A censor's range stays inside the timeline; one that has no
            // part left on it is removed.
            let end = c.end.min(timeline_end);
            if c.start >= end {
                notes.push(format!(
                    "removed the censor {}: its range ({} .. {}) is past the end of the timeline",
                    e.id,
                    c.start.to_clock(),
                    c.end.to_clock()
                ));
                changed = true;
                continue;
            }
            if end != c.end {
                notes.push(format!(
                    "shortened the censor {} to end at {}, the end of the timeline",
                    e.id,
                    end.to_clock()
                ));
                c.end = end;
                changed = true;
            }
        }
        if let Some(c) = clip {
            let fitted = e.windowed(Ns::ZERO, c.duration);
            if fitted != e {
                e = fitted;
                changed = true;
            }
        }
        out.push(e);
    }
    p.effects = out;
    // Ducks follow the speech and the timeline.
    changed |= crate::ducking::refresh_ducks(p);
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::{EffectKind, GainParams};
    use crate::model::{ClipId, TrackId};
    use crate::testutil::*;

    const C: ClipId = ClipId(10);

    fn gain(g: f64) -> EffectParams {
        EffectParams::Gain(GainParams { gain: g })
    }

    fn k(secs_: i64, value: f64) -> Key {
        Key {
            at: secs(secs_),
            value,
        }
    }

    /// An audio clip c10 on A1 (5 s .. 15 s, source 5 s) and a video clip.
    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                Clip {
                    source_in: secs(5),
                    ..clip(10, A1, secs(5), secs(10))
                },
                clip(11, V1, secs(5), secs(10)),
            ],
        );
        p.next_id = 100;
        p
    }

    fn add(owner: EffectOwner, g: f64) -> EditCommand {
        EditCommand::AddEffect {
            owner,
            params: gain(g),
            index: None,
        }
    }

    fn with_effect() -> Project {
        let mut p = base();
        run(&mut p, add(EffectOwner::Clip(C), 0.5));
        p
    }

    fn keyed(p: &mut Project, id: u64, keys: Vec<Key>) {
        run(
            p,
            EditCommand::SetEffectKeys {
                id: EffectId(id),
                param: EffectParam::Gain,
                keys,
            },
        );
    }

    #[test]
    fn add_effect_round_trips_and_takes_an_id() {
        let p = base();
        let after = assert_round_trip(&p, add(EffectOwner::Clip(C), 0.5));
        assert_eq!(after.effects.len(), 1);
        let e = &after.effects[0];
        assert_eq!(e.id, EffectId(100));
        assert!(e.enabled);
        assert_eq!(e.kind(), EffectKind::Gain);
        assert_eq!(after.next_id, 101);
        // On a track too.
        assert_round_trip(&p, add(EffectOwner::Track(A1), 2.0));
    }

    #[test]
    fn add_effect_errors() {
        let p = base();
        for (cmd, what) in [
            (add(EffectOwner::Clip(ClipId(99)), 1.0), "unknown clip"),
            (add(EffectOwner::Track(TrackId(99)), 1.0), "unknown track"),
            // Gain is audio only.
            (add(EffectOwner::Clip(ClipId(11)), 1.0), "video clip"),
            (add(EffectOwner::Track(V1), 1.0), "video track"),
            (add(EffectOwner::Clip(C), 5.0), "gain above +12 dB"),
            (add(EffectOwner::Clip(C), f64::NAN), "nan gain"),
            (
                EditCommand::AddEffect {
                    owner: EffectOwner::Clip(C),
                    params: gain(1.0),
                    index: Some(3),
                },
                "position past the end",
            ),
        ] {
            let mut w = p.clone();
            assert!(cmd.apply(&mut w).is_err(), "{what} should be rejected");
            assert_eq!(w, p, "{what} left the project changed");
        }
    }

    #[test]
    fn effects_keep_their_order_per_owner() {
        let mut p = base();
        run(&mut p, add(EffectOwner::Clip(C), 0.1));
        run(&mut p, add(EffectOwner::Track(A1), 0.2));
        run(&mut p, add(EffectOwner::Clip(C), 0.3));
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Clip(C),
                params: gain(0.4),
                index: Some(0),
            },
        );
        let order: Vec<f64> = p
            .effects_of(EffectOwner::Clip(C))
            .iter()
            .map(|e| e.params.static_value(EffectParam::Gain).unwrap())
            .collect();
        assert_eq!(order, [0.4, 0.1, 0.3]);
        // The track's effect is untouched by the clip's list.
        assert_eq!(p.effects_of(EffectOwner::Track(A1)).len(), 1);
    }

    #[test]
    fn edit_effect_round_trips() {
        let p = with_effect();
        let id = EffectId(100);
        let after = assert_round_trip(
            &p,
            EditCommand::EditEffect {
                id,
                enabled: Some(false),
                params: Some(gain(2.0)),
            },
        );
        let e = after.effect(id).unwrap();
        assert!(!e.enabled);
        assert_eq!(e.params, gain(2.0));
        // Nothing to change, an out-of-range value and an unknown id fail.
        for cmd in [
            EditCommand::EditEffect {
                id,
                enabled: None,
                params: None,
            },
            EditCommand::EditEffect {
                id,
                enabled: Some(true),
                params: Some(gain(0.5)),
            },
            EditCommand::EditEffect {
                id,
                enabled: None,
                params: Some(gain(-1.0)),
            },
            EditCommand::EditEffect {
                id: EffectId(7),
                enabled: Some(false),
                params: None,
            },
        ] {
            let mut w = p.clone();
            assert!(cmd.apply(&mut w).is_err());
            assert_eq!(w, p);
        }
    }

    #[test]
    fn set_effect_keys_round_trips_sorts_and_clears() {
        let p = with_effect();
        // Unsorted input is sorted.
        let after = assert_round_trip(
            &p,
            EditCommand::SetEffectKeys {
                id: EffectId(100),
                param: EffectParam::Gain,
                keys: vec![k(4, 2.0), k(0, 1.0)],
            },
        );
        let keys = after
            .effect(EffectId(100))
            .unwrap()
            .keys_of(EffectParam::Gain);
        assert_eq!(keys, Some(&[k(0, 1.0), k(4, 2.0)][..]));
        // Clearing removes the entry.
        let mut w = after.clone();
        run(
            &mut w,
            EditCommand::SetEffectKeys {
                id: EffectId(100),
                param: EffectParam::Gain,
                keys: Vec::new(),
            },
        );
        assert!(w.effect(EffectId(100)).unwrap().keys.is_empty());
        // Bad lists.
        for keys in [
            vec![k(1, 1.0), k(1, 2.0)], // duplicate time
            vec![k(11, 1.0)],           // after the clip's 10 s
            vec![k(0, 9.0)],            // above +12 dB
            vec![k(-1, 1.0)],           // before the clip
        ] {
            let mut w = p.clone();
            let cmd = EditCommand::SetEffectKeys {
                id: EffectId(100),
                param: EffectParam::Gain,
                keys,
            };
            assert!(cmd.apply(&mut w).is_err());
            assert_eq!(w, p);
        }
    }

    #[test]
    fn remove_and_move_round_trip() {
        let mut p = base();
        for g in [0.1, 0.2, 0.3] {
            run(&mut p, add(EffectOwner::Clip(C), g));
        }
        assert_round_trip(&p, EditCommand::RemoveEffect { id: EffectId(101) });
        for (id, to, want) in [
            (100, 2, [101, 102, 100]),
            (102, 0, [102, 100, 101]),
            (101, 0, [101, 100, 102]),
        ] {
            let after = assert_round_trip(
                &p,
                EditCommand::MoveEffect {
                    id: EffectId(id),
                    index: to,
                },
            );
            let ids: Vec<u64> = after.effects.iter().map(|e| e.id.0).collect();
            assert_eq!(ids, want);
        }
        for cmd in [
            EditCommand::MoveEffect {
                id: EffectId(100),
                index: 0,
            },
            EditCommand::MoveEffect {
                id: EffectId(100),
                index: 3,
            },
            EditCommand::RemoveEffect { id: EffectId(9) },
        ] {
            let mut w = p.clone();
            assert!(cmd.apply(&mut w).is_err());
        }
    }

    #[test]
    fn move_keeps_other_owners_in_place() {
        let mut p = base();
        run(&mut p, add(EffectOwner::Clip(C), 0.1)); // 100
        run(&mut p, add(EffectOwner::Track(A1), 0.2)); // 101
        run(&mut p, add(EffectOwner::Clip(C), 0.3)); // 102
        let after = assert_round_trip(
            &p,
            EditCommand::MoveEffect {
                id: EffectId(102),
                index: 0,
            },
        );
        let mine: Vec<u64> = after
            .effects_of(EffectOwner::Clip(C))
            .iter()
            .map(|e| e.id.0)
            .collect();
        assert_eq!(mine, [102, 100]);
    }

    #[test]
    fn removing_the_clip_removes_its_effects_and_undo_restores_them() {
        let mut p = with_effect();
        keyed(&mut p, 100, vec![k(0, 1.0), k(5, 2.0)]);
        let after = assert_round_trip(&p, EditCommand::RemoveClips { ids: vec![C] });
        assert!(after.effects.is_empty());
        let after = assert_round_trip(&p, EditCommand::RippleDeleteClips { ids: vec![C] });
        assert!(after.effects.is_empty());
    }

    #[test]
    fn moving_to_a_video_track_drops_an_audio_effect_with_a_note() {
        // A clip on A1 cannot move to V1 anyway (kind mismatch), so test the
        // fix-up directly on a broken project.
        let mut p = with_effect();
        p.clips.retain(|c| c.id != C);
        p.clips.push(clip(10, V1, secs(5), secs(10)));
        let mut notes = Vec::new();
        assert!(fix_effects(&mut p, &mut notes));
        assert!(p.effects.is_empty());
        assert_eq!(notes.len(), 1, "{notes:?}");
    }

    #[test]
    fn split_copies_effects_to_both_halves_with_keys_shifted() {
        let mut p = with_effect();
        keyed(&mut p, 100, vec![k(0, 1.0), k(10, 3.0)]);
        // Split at 9 s: 4 s into the clip.
        let after = assert_round_trip(
            &p,
            EditCommand::Split {
                at: secs(9),
                clips: None,
            },
        );
        let left = after.effects_of(EffectOwner::Clip(C));
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].id, EffectId(100), "the left half keeps the effect");
        let right_clip = after
            .clips
            .iter()
            .find(|c| c.id.0 > 100 && c.track == A1)
            .unwrap()
            .id;
        let right = after.effects_of(EffectOwner::Clip(right_clip));
        assert_eq!(right.len(), 1);
        assert_ne!(right[0].id, left[0].id);
        assert_eq!(right[0].params, left[0].params);
        assert!(right[0].enabled);
        // Left: 0..4 s of the ramp 1 -> 3 (value 1.8 at 4 s).
        let l = left[0].keys_of(EffectParam::Gain).unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0], k(0, 1.0));
        assert_eq!(l[1].at, secs(4));
        assert!((l[1].value - 1.8).abs() < 1e-9);
        // Right: 4..10 s shifted to 0..6 s.
        let r = right[0].keys_of(EffectParam::Gain).unwrap();
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].at, Ns::ZERO);
        assert!((r[0].value - 1.8).abs() < 1e-9);
        assert_eq!(r[1], k(6, 3.0));
        // Both curves agree with the original at the same source moment.
        let orig = p.effect(EffectId(100)).unwrap();
        for t in [0, 1, 3, 4] {
            assert!(
                (left[0].value_at(EffectParam::Gain, secs(t)).unwrap()
                    - orig.value_at(EffectParam::Gain, secs(t)).unwrap())
                .abs()
                    < 1e-9
            );
        }
        for t in [0, 2, 6] {
            assert!(
                (right[0].value_at(EffectParam::Gain, secs(t)).unwrap()
                    - orig.value_at(EffectParam::Gain, secs(t + 4)).unwrap())
                .abs()
                    < 1e-9
            );
        }
    }

    #[test]
    fn split_copies_track_effects_nowhere() {
        let mut p = base();
        run(&mut p, add(EffectOwner::Track(A1), 0.5));
        let after = assert_round_trip(
            &p,
            EditCommand::Split {
                at: secs(9),
                clips: None,
            },
        );
        assert_eq!(after.effects.len(), 1);
    }

    #[test]
    fn trim_out_clips_the_keys() {
        let mut p = with_effect();
        keyed(&mut p, 100, vec![k(0, 1.0), k(10, 3.0)]);
        let after = assert_round_trip(
            &p,
            EditCommand::Trim {
                clip: C,
                edge: super::super::Edge::Out,
                to: secs(9),
                ripple: false,
            },
        );
        let keys = after
            .effect(EffectId(100))
            .unwrap()
            .keys_of(EffectParam::Gain)
            .unwrap();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], k(0, 1.0));
        assert_eq!(keys[1].at, secs(4));
        assert!((keys[1].value - 1.8).abs() < 1e-9);
        validate_effects(&after).unwrap();
    }

    #[test]
    fn trim_in_shifts_the_keys() {
        let mut p = with_effect();
        keyed(&mut p, 100, vec![k(0, 1.0), k(10, 3.0)]);
        for ripple in [false, true] {
            let after = assert_round_trip(
                &p,
                EditCommand::Trim {
                    clip: C,
                    edge: super::super::Edge::In,
                    to: secs(7),
                    ripple,
                },
            );
            let e = after.effect(EffectId(100)).unwrap();
            // The clip now starts 2 s into its old content.
            let keys = e.keys_of(EffectParam::Gain).unwrap();
            assert!((keys[0].value - 1.4).abs() < 1e-9, "{keys:?}");
            assert_eq!(keys[0].at, Ns::ZERO);
            assert_eq!(keys[1], k(8, 3.0));
            validate_effects(&after).unwrap();
        }
    }

    #[test]
    fn duplicate_copies_the_effects() {
        let mut p = with_effect();
        keyed(&mut p, 100, vec![k(0, 1.0), k(5, 2.0)]);
        let after = assert_round_trip(
            &p,
            EditCommand::Duplicate {
                ids: vec![C],
                at: Some(secs(30)),
            },
        );
        assert_eq!(after.effects.len(), 2);
        let copy = after
            .clips
            .iter()
            .find(|c| c.id.0 > 100 && c.track == A1)
            .unwrap();
        let e = after.effects_of(EffectOwner::Clip(copy.id));
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].keys, after.effect(EffectId(100)).unwrap().keys);
    }

    #[test]
    fn overwrite_that_trims_the_start_shifts_the_keys() {
        // Moving another clip over the first 2 s of c10 trims its start.
        let mut p = with_effect();
        keyed(&mut p, 100, vec![k(0, 1.0), k(10, 3.0)]);
        insert(&mut p, vec![clip(20, A1, secs(20), secs(2))]);
        let after = assert_round_trip(
            &p,
            EditCommand::MoveClips {
                ids: vec![ClipId(20)],
                delta: secs(-17),
                to_track: None,
            },
        );
        // c20 now covers 3..5 s? it lands at 3 s, before c10 (5 s): no overlap.
        validate_effects(&after).unwrap();
        // Land it on the start of c10 instead.
        let after = assert_round_trip(
            &p,
            EditCommand::MoveClips {
                ids: vec![ClipId(20)],
                delta: secs(-15),
                to_track: None,
            },
        );
        validate_effects(&after).unwrap();
        let moved = after.clip(C).unwrap();
        assert_eq!(moved.timeline_start, secs(7));
        let e = after.effect(EffectId(100)).unwrap();
        let keys = e.keys_of(EffectParam::Gain).unwrap();
        assert!((keys[0].value - 1.4).abs() < 1e-9, "{keys:?}");
        assert_eq!(keys[1], k(8, 3.0));
    }

    #[test]
    fn slip_does_not_move_keys() {
        let mut p = with_effect();
        keyed(&mut p, 100, vec![k(0, 1.0), k(5, 2.0)]);
        let after = assert_round_trip(
            &p,
            EditCommand::Slip {
                clip: C,
                delta: secs(2),
            },
        );
        assert_eq!(
            after.effect(EffectId(100)).unwrap().keys,
            p.effect(EffectId(100)).unwrap().keys
        );
    }

    #[test]
    fn redo_of_add_effect_is_resolved_to_the_same_id() {
        let mut p = base();
        let applied = crate::edit::Executor::execute(
            &mut p,
            add(EffectOwner::Clip(C), 0.5),
            crate::model::Author::User,
        )
        .unwrap();
        let mut redo = base();
        applied.inverse.clone().apply(&mut redo.clone()).unwrap();
        // The recorded command replays to the very same project content.
        applied.command.apply(&mut redo).unwrap();
        assert_eq!(redo.effects, p.effects);
    }

    #[test]
    fn replace_effects_rejects_an_id_in_use() {
        let p = with_effect();
        let mut e = p.effects[0].clone();
        e.id = EffectId(C.0);
        let mut w = p.clone();
        let r = EditCommand::ReplaceEffects { effects: vec![e] }.apply(&mut w);
        assert!(matches!(r, Err(EditError::IdInUse(_))));
    }

    #[test]
    fn validate_flags_a_broken_project() {
        let mut p = with_effect();
        validate_effects(&p).unwrap();
        p.effects[0].keys = vec![crate::effect::ParamKeys {
            param: EffectParam::Gain,
            points: vec![k(20, 1.0)],
        }];
        assert!(validate_effects(&p).is_err());
        p.effects[0].keys.clear();
        p.effects[0].owner = EffectOwner::Clip(ClipId(99));
        assert!(validate_effects(&p).is_err());
    }

    fn voice(v: crate::effect::VoiceCleanupParams) -> EffectParams {
        EffectParams::VoiceCleanup(v)
    }

    #[test]
    fn voice_cleanup_round_trips_edits_and_is_audio_only() {
        use crate::effect::{CompressorPreset, EqPreset, NoiseLevel, VoiceCleanupParams};
        let p = base();
        let add_voice = |owner, v| EditCommand::AddEffect {
            owner,
            params: voice(v),
            index: None,
        };
        // On the mic track and on a clip, with the default chain.
        let after = assert_round_trip(
            &p,
            add_voice(EffectOwner::Track(A1), VoiceCleanupParams::CLEAN_UP),
        );
        assert_eq!(after.effects[0].kind(), EffectKind::VoiceCleanup);
        assert_round_trip(
            &p,
            add_voice(EffectOwner::Clip(C), VoiceCleanupParams::CLEAN_UP),
        );
        // Not on video.
        for owner in [EffectOwner::Track(V1), EffectOwner::Clip(ClipId(11))] {
            assert!(
                crate::edit::Executor::execute(
                    &mut p.clone(),
                    add_voice(owner, VoiceCleanupParams::CLEAN_UP),
                    crate::model::Author::User
                )
                .is_err()
            );
        }
        // Editing the choices is one command and undoes.
        let mut with = after.clone();
        let id = with.effects[0].id;
        let strong = VoiceCleanupParams {
            noise: NoiseLevel::VeryHigh,
            gate: true,
            compressor: CompressorPreset::Strong,
            eq: EqPreset::DeBoom,
        };
        let edited = assert_round_trip(
            &with,
            EditCommand::EditEffect {
                id,
                enabled: None,
                params: Some(voice(strong)),
            },
        );
        assert_eq!(edited.effects[0].params, voice(strong));
        // The kind cannot change through an edit.
        assert!(
            crate::edit::Executor::execute(
                &mut with,
                EditCommand::EditEffect {
                    id,
                    enabled: None,
                    params: Some(gain(1.0)),
                },
                crate::model::Author::User
            )
            .is_err()
        );
        // Disable and remove.
        assert_round_trip(
            &with,
            EditCommand::EditEffect {
                id,
                enabled: Some(false),
                params: None,
            },
        );
        assert_round_trip(&with, EditCommand::RemoveEffect { id });
    }
}
