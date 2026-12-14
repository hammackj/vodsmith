//! `SetSpeech` and `BakeDuck` (see `crate::ducking`).
//!
//! `SetSpeech` stores the mic's speech of one recording. It goes through the
//! normal clean-up, so every `Duck` effect gets its keys regenerated in the
//! same undo step. `BakeDuck` turns a `Duck` into a `Gain` effect that keeps
//! the generated keys, which are then ordinary, editable keys.

use crate::ducking::SpeechSpans;
use crate::effect::{Effect, EffectParam, EffectParams, GainParams};
use crate::model::{AssetId, EffectId, Project};
use crate::time::Range;

use super::{EditCommand, EditError};

/// The most spans one recording may have.
pub const MAX_SPEECH_SPANS: usize = 100_000;

pub(super) fn set_speech(
    p: &mut Project,
    asset: AssetId,
    stream: u32,
    spans: Vec<Range>,
) -> Result<EditCommand, EditError> {
    let (before, _) = store(p, asset, stream, spans, None)?;
    Ok(EditCommand::SetSpeech {
        asset,
        stream,
        spans: before,
    })
}

/// `SetVoiceOver`: like [`set_speech`], into `Project::voice_over`, with
/// every line in `full` (empty: the same as `spans`).
pub(super) fn set_voice_over(
    p: &mut Project,
    asset: AssetId,
    stream: u32,
    spans: Vec<Range>,
    full: Vec<Range>,
) -> Result<EditCommand, EditError> {
    let (before, before_full) = store(p, asset, stream, spans, Some(full))?;
    Ok(EditCommand::SetVoiceOver {
        asset,
        stream,
        spans: before,
        full: before_full,
    })
}

/// Checks and sorts one list of spans.
fn clean(mut spans: Vec<Range>) -> Result<Vec<Range>, EditError> {
    if spans.len() > MAX_SPEECH_SPANS {
        return Err(EditError::Invalid(format!(
            "at most {MAX_SPEECH_SPANS} speech spans per recording"
        )));
    }
    if spans
        .iter()
        .any(|r| !r.start.is_sane() || !r.end.is_sane() || r.start < crate::time::Ns::ZERO)
    {
        return Err(EditError::Invalid("a speech span is out of range".into()));
    }
    spans.retain(|r| !r.is_empty());
    spans.sort_by_key(|r| (r.start, r.end));
    Ok(spans)
}

/// Stores `spans` for (asset, stream) in the speech list (or, with
/// `full: Some`, the voice-over list) and returns what was there.
fn store(
    p: &mut Project,
    asset: AssetId,
    stream: u32,
    spans: Vec<Range>,
    full: Option<Vec<Range>>,
) -> Result<(Vec<Range>, Vec<Range>), EditError> {
    if p.asset(asset).is_none() {
        return Err(EditError::UnknownAsset(asset));
    }
    let spans = clean(spans)?;
    let voice = full.is_some();
    let mut full = clean(full.unwrap_or_default())?;
    if full == spans {
        full.clear();
    }
    let list = if voice {
        &mut p.voice_over
    } else {
        &mut p.speech
    };
    let at = list
        .iter()
        .position(|s| s.asset == asset && s.stream == stream);
    let before = at
        .map(|i| (list[i].spans.clone(), list[i].full.clone()))
        .unwrap_or_default();
    if before.0 == spans && before.1 == full {
        return Err(EditError::Nothing(format!(
            "the {} of this recording is unchanged",
            if voice { "voice-over" } else { "speech" }
        )));
    }
    let empty = spans.is_empty() && full.is_empty();
    match (at, empty) {
        (Some(i), true) => {
            list.remove(i);
        }
        (Some(i), false) => {
            list[i].spans = spans;
            list[i].full = full;
        }
        (None, true) => {}
        (None, false) => {
            list.push(SpeechSpans {
                asset,
                stream,
                spans,
                full,
            });
            list.sort_by_key(|s| (s.asset.0, s.stream));
        }
    }
    Ok(before)
}

pub(super) fn bake_duck(p: &mut Project, id: EffectId) -> Result<EditCommand, EditError> {
    let i = p
        .effects
        .iter()
        .position(|e| e.id == id)
        .ok_or(EditError::UnknownEffect(id))?;
    let param = match p.effects[i].params {
        EffectParams::Duck(_) => EffectParam::Duck,
        EffectParams::Boost(_) => EffectParam::Boost,
        _ => {
            return Err(EditError::Invalid(format!(
                "{id} is not a duck or boost effect"
            )));
        }
    };
    let points = p.effects[i]
        .keys_of(param)
        .map(<[_]>::to_vec)
        .filter(|k| !k.is_empty())
        .ok_or_else(|| {
            EditError::Invalid(format!(
                "{id} has no envelope to bake (the mic's speech or the voice-over has not been analyzed, or there is none)"
            ))
        })?;
    let old = p.effects.clone();
    let baked = Effect {
        params: EffectParams::Gain(GainParams { gain: 1.0 }),
        keys: Vec::new(),
        ..p.effects[i].clone()
    };
    p.effects[i] = baked;
    p.effects[i].set_keys(EffectParam::Gain, points);
    Ok(EditCommand::ReplaceEffects { effects: old })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ducking::DuckParams;
    use crate::effect::{EffectOwner, Key};
    use crate::model::ClipId;
    use crate::testutil::*;
    use crate::time::Ns;

    fn r(a: i64, b: i64) -> Range {
        Range::new(secs(a), secs(b))
    }

    /// Mic (A1, stream 0) and game (A2) clips over 0..30 s of GAME, and the
    /// mic speaking 10-12 s and 20-22 s.
    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, A1, secs(0), secs(30)),
                clip(11, A2, secs(0), secs(30)),
            ],
        );
        p.next_id = 100;
        p
    }

    fn speak(spans: Vec<Range>) -> EditCommand {
        EditCommand::SetSpeech {
            asset: GAME,
            stream: 0,
            spans,
        }
    }

    fn add_duck(owner: EffectOwner) -> EditCommand {
        EditCommand::AddEffect {
            owner,
            params: EffectParams::Duck(DuckParams::DEFAULT),
            index: None,
        }
    }

    fn with_duck() -> Project {
        let mut p = base();
        run(&mut p, speak(vec![r(10, 12), r(20, 22)]));
        run(&mut p, add_duck(EffectOwner::Track(A2)));
        p
    }

    fn duck_keys(p: &Project) -> Vec<Key> {
        p.effects[0]
            .keys_of(EffectParam::Duck)
            .map(<[_]>::to_vec)
            .unwrap_or_default()
    }

    #[test]
    fn set_speech_round_trips_and_sorts() {
        let p = base();
        let after = assert_round_trip(&p, speak(vec![r(20, 22), r(10, 12), r(5, 5)]));
        assert_eq!(after.speech.len(), 1);
        assert_eq!(after.speech[0].spans, vec![r(10, 12), r(20, 22)]);
        // Replacing and clearing round-trip too.
        assert_round_trip(&after, speak(vec![r(1, 2)]));
        let cleared = assert_round_trip(&after, speak(vec![]));
        assert!(cleared.speech.is_empty());
        for (cmd, what) in [
            (speak(vec![]), "unchanged (nothing stored)"),
            (
                EditCommand::SetSpeech {
                    asset: AssetId(99),
                    stream: 0,
                    spans: vec![r(1, 2)],
                },
                "unknown asset",
            ),
            (speak(vec![Range::new(Ns(-5), secs(1))]), "negative time"),
        ] {
            let mut w = p.clone();
            assert!(cmd.apply(&mut w).is_err(), "{what}");
            assert_eq!(w, p);
        }
    }

    #[test]
    fn adding_a_duck_generates_its_keys_and_undo_removes_them() {
        let p = with_duck();
        let keys = duck_keys(&p);
        assert_eq!(keys.len(), 8, "two regions, four keys each");
        let level = DuckParams::DEFAULT.level();
        assert_eq!(
            keys[1],
            Key {
                at: secs(10),
                value: level
            }
        );
        // The effect add is one undo step that also removes the keys.
        assert_round_trip(
            &{
                let mut q = base();
                run(&mut q, speak(vec![r(10, 12), r(20, 22)]));
                q
            },
            add_duck(EffectOwner::Track(A2)),
        );
    }

    #[test]
    fn a_ducks_amount_edit_regenerates_in_one_step() {
        let p = with_duck();
        let mut deeper = DuckParams::DEFAULT;
        deeper.amount_db = -24.0;
        let after = assert_round_trip(
            &p,
            EditCommand::EditEffect {
                id: p.effects[0].id,
                enabled: None,
                params: Some(EffectParams::Duck(deeper)),
            },
        );
        assert!((duck_keys(&after)[1].value - deeper.level()).abs() < 1e-12);
    }

    #[test]
    fn cutting_the_timeline_moves_the_envelope_with_it() {
        let p = with_duck();
        let before = duck_keys(&p);
        // Ripple-delete 0..5 s: the speech moves 5 s earlier.
        let after = assert_round_trip(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(secs(0), secs(5)),
            },
        );
        let moved = duck_keys(&after);
        assert_eq!(moved.len(), before.len());
        for (a, b) in before.iter().zip(&moved) {
            assert_eq!(a.at - secs(5), b.at);
            assert_eq!(a.value, b.value);
        }
        // Deleting the first spoken part removes its keys.
        let after = assert_round_trip(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(secs(8), secs(15)),
            },
        );
        assert_eq!(duck_keys(&after).len(), 4);
    }

    #[test]
    fn a_new_analysis_regenerates_and_undo_restores_the_keys() {
        let p = with_duck();
        let after = assert_round_trip(&p, speak(vec![r(3, 4)]));
        assert_eq!(duck_keys(&after).len(), 4);
        assert_eq!(duck_keys(&after)[1].at, secs(3));
        // Clearing the analysis keeps the keys (nothing is known).
        let cleared = assert_round_trip(&p, speak(vec![]));
        assert_eq!(duck_keys(&cleared).len(), 8);
    }

    #[test]
    fn a_duck_is_track_only_and_its_keys_are_not_hand_edited() {
        let mut p = with_duck();
        let mut w = p.clone();
        assert!(
            add_duck(EffectOwner::Clip(ClipId(11)))
                .apply(&mut w)
                .is_err()
        );
        let id = p.effects[0].id;
        let err = EditCommand::SetEffectKeys {
            id,
            param: EffectParam::Duck,
            keys: vec![Key {
                at: secs(1),
                value: 0.5,
            }],
        }
        .apply(&mut p)
        .unwrap_err();
        assert!(err.to_string().contains("bake"), "{err}");
    }

    #[test]
    fn bake_turns_the_duck_into_gain_with_the_same_keys_in_one_step() {
        let p = with_duck();
        let id = p.effects[0].id;
        let keys = duck_keys(&p);
        let after = assert_round_trip(&p, EditCommand::BakeDuck { id });
        let e = &after.effects[0];
        assert_eq!(e.id, id);
        assert_eq!(e.params, EffectParams::Gain(GainParams { gain: 1.0 }));
        assert_eq!(e.keys_of(EffectParam::Gain), Some(keys.as_slice()));
        // The baked keys are editable and no longer follow the timeline.
        let mut q = after.clone();
        run(
            &mut q,
            EditCommand::RippleDelete {
                range: Range::new(secs(0), secs(5)),
            },
        );
        assert_eq!(
            q.effects[0].keys_of(EffectParam::Gain),
            Some(keys.as_slice())
        );
        run(
            &mut q,
            EditCommand::SetEffectKeys {
                id,
                param: EffectParam::Gain,
                keys: vec![Key {
                    at: secs(1),
                    value: 0.5,
                }],
            },
        );
        // Baking something that is not a duck, or a duck without speech, fails.
        let mut w = after.clone();
        assert!(EditCommand::BakeDuck { id }.apply(&mut w).is_err());
        let mut none = base();
        run(&mut none, add_duck(EffectOwner::Track(A2)));
        let id = none.effects[0].id;
        assert!(EditCommand::BakeDuck { id }.apply(&mut none).is_err());
    }

    /// The game stream of A2's clip speaking 10-12 s and 20-22 s, with a
    /// boost on A2 (and no mic speech at all).
    fn with_boost() -> Project {
        let mut p = base();
        let stream = p.clip(ClipId(11)).unwrap().stream_index.unwrap();
        run(
            &mut p,
            EditCommand::SetVoiceOver {
                asset: GAME,
                stream,
                spans: vec![r(10, 12), r(20, 22)],
                full: vec![],
            },
        );
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Track(A2),
                params: EffectParams::Boost(crate::ducking::BoostParams::DEFAULT),
                index: None,
            },
        );
        p
    }

    fn boost_keys(p: &Project) -> Vec<Key> {
        p.effects[0]
            .keys_of(EffectParam::Boost)
            .map(<[_]>::to_vec)
            .unwrap_or_default()
    }

    #[test]
    fn a_boost_follows_the_voice_over_through_cuts_and_bakes() {
        let p = with_boost();
        assert!(p.speech.is_empty(), "no mic speech needed");
        let keys = boost_keys(&p);
        assert_eq!(keys.len(), 8, "two stretches, four keys each");
        let level = crate::ducking::BoostParams::DEFAULT.level();
        assert!(level > 1.9 && keys[1].value == level, "{keys:?}");
        // A cut before it moves it, in the same undo step.
        let after = assert_round_trip(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(secs(0), secs(5)),
            },
        );
        assert_eq!(boost_keys(&after)[1].at, secs(5));
        // A new voice-over round-trips and regenerates.
        let stream = p.voice_over[0].stream;
        let after = assert_round_trip(
            &p,
            EditCommand::SetVoiceOver {
                asset: GAME,
                stream,
                spans: vec![r(3, 4)],
                full: vec![],
            },
        );
        assert_eq!(boost_keys(&after).len(), 4);
        assert!(after.speech.is_empty(), "the mic's speech is untouched");
        // Baking keeps the envelope as a Gain within its limits.
        let id = p.effects[0].id;
        let baked = assert_round_trip(&p, EditCommand::BakeDuck { id });
        assert!(matches!(baked.effects[0].params, EffectParams::Gain(_)));
        assert!(baked.effects[0].params.validate().is_ok());
        assert_eq!(
            baked.effects[0].keys_of(EffectParam::Gain).map(<[_]>::len),
            Some(8)
        );
    }

    /// The voice-over first: the game speaks 10-14 s and the mic talks over
    /// it 12-14 s. A boost over the mic follows every line; one that is not
    /// stops where the mic talks; the mic's duck goes down under all of it.
    #[test]
    fn the_voice_over_first_boosts_over_the_mic_and_ducks_it() {
        use crate::ducking::{BoostParams, DuckParams};
        let mut p = base();
        let stream = p.clip(ClipId(11)).unwrap().stream_index.unwrap();
        let set = EditCommand::SetVoiceOver {
            asset: GAME,
            stream,
            spans: vec![r(10, 12)],
            full: vec![r(10, 14)],
        };
        let after = assert_round_trip(&p, set.clone());
        assert_eq!(after.voice_over[0].full, vec![r(10, 14)]);
        run(&mut p, set);
        for params in [
            EffectParams::Boost(BoostParams::DEFAULT),
            EffectParams::Boost(BoostParams {
                over_mic: true,
                ..BoostParams::DEFAULT
            }),
            EffectParams::Duck(DuckParams::UNDER_VOICE_OVER),
        ] {
            run(
                &mut p,
                EditCommand::AddEffect {
                    owner: EffectOwner::Track(A2),
                    params,
                    index: None,
                },
            );
        }
        let ends: Vec<_> = p
            .effects
            .iter()
            .map(|e| {
                let param = match e.params {
                    EffectParams::Boost(_) => EffectParam::Boost,
                    _ => EffectParam::Duck,
                };
                let k = e.keys_of(param).unwrap();
                k[2].at
            })
            .collect();
        let hold = BoostParams::DEFAULT.hold;
        assert_eq!(
            ends,
            vec![
                secs(12) + hold,
                secs(14) + hold,
                secs(14) + DuckParams::UNDER_VOICE_OVER.hold
            ]
        );
        // The same full as the spans is stored as none.
        let mut q = base();
        run(
            &mut q,
            EditCommand::SetVoiceOver {
                asset: GAME,
                stream,
                spans: vec![r(10, 12)],
                full: vec![r(10, 12)],
            },
        );
        assert!(q.voice_over[0].full.is_empty());
    }
}
