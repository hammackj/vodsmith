//! Gain presets: the maths, the text formats and the
//! command a preset turns into.
//!
//! A preset is a named multiplier on a linear gain. Two common Kdenlive
//! adjustments are built in: "-45 %" to lower music (volume 55 %, so ×0.55,
//! about -5.2 dB) and "+1" for the voice (read as +1 dB). Applying a preset
//! multiplies the gain that is already there, and the commands are the
//! existing `SetClipAudio` / `SetTrackMix` (several in a `Batch`), so it is
//! one undo step and no new `EditCommand` exists.

use serde::{Deserialize, Serialize};

use crate::edit::{EditCommand, EditError, MAX_TRACK_GAIN};
use crate::model::{ClipId, Project, TrackId, TrackKind, format_gain};

/// Kdenlive's "-45 %": the volume left, as a factor.
pub const LOWER_MUSIC_GAIN: f64 = 0.55;
/// Kdenlive's "+1", read as decibels.
pub const VOICE_BOOST_DB: f64 = 1.0;
pub const LOWER_MUSIC_NAME: &str = "Lower music";
pub const VOICE_BOOST_NAME: &str = "Voice boost";

/// A named gain change. `gain` is the linear factor it multiplies by.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GainPreset {
    pub name: String,
    pub gain: f64,
}

impl GainPreset {
    pub fn new(name: impl Into<String>, gain: f64) -> GainPreset {
        GainPreset {
            name: name.into(),
            gain,
        }
    }

    /// "Lower music: -5.19 dB / -45 %"
    pub fn label(&self) -> String {
        format!("{}: {}", self.name, describe_gain(self.gain))
    }
}

/// The two presets that ship with VODsmith.
pub fn builtin_presets() -> Vec<GainPreset> {
    vec![
        GainPreset::new(LOWER_MUSIC_NAME, LOWER_MUSIC_GAIN),
        GainPreset::new(VOICE_BOOST_NAME, db_to_linear(VOICE_BOOST_DB)),
    ]
}

pub fn db_to_linear(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// Linear to dB; zero is `-inf`.
pub fn linear_to_db(gain: f64) -> f64 {
    if gain <= 0.0 {
        f64::NEG_INFINITY
    } else {
        20.0 * gain.log10()
    }
}

/// A volume change in percent ("-45") as a factor (0.55).
pub fn percent_to_linear(percent: f64) -> f64 {
    1.0 + percent / 100.0
}

/// A factor as the percent change from unity (0.55 is -45).
pub fn linear_to_percent(gain: f64) -> f64 {
    (gain - 1.0) * 100.0
}

/// "-5.19 dB / -45 %": the same gain in both units editors use (Kdenlive shows percent).
pub fn describe_gain(gain: f64) -> String {
    let pct = linear_to_percent(gain);
    let pct = format!("{pct:+.1}");
    let pct = pct.strip_suffix(".0").unwrap_or(&pct);
    let db = format_gain(gain);
    let db = if gain > 0.0 && linear_to_db(gain) > 0.0 {
        format!("+{db}")
    } else {
        db
    };
    format!("{db} / {pct} %")
}

/// Reads a typed gain: `-45%` (a volume change), `+1 dB` / `-5.2db`, or
/// `x0.55` (a factor). A bare number is refused because it could be any of
/// them.
pub fn parse_gain(text: &str) -> Result<f64, String> {
    let t = text.trim().to_lowercase().replace('\u{d7}', "x");
    let num = |s: &str| -> Result<f64, String> {
        s.trim()
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .ok_or_else(|| format!("{text:?} is not a gain: use -45%, +1 dB or x0.55"))
    };
    let gain = if let Some(p) = t.strip_suffix('%') {
        percent_to_linear(num(p)?)
    } else if let Some(d) = t.strip_suffix("db") {
        db_to_linear(num(d)?)
    } else if let Some(f) = t.strip_prefix('x') {
        num(f)?
    } else {
        return Err(format!(
            "{text:?} needs a unit: -45%, +1 dB or x0.55 (a factor)"
        ));
    };
    if !(0.0..=MAX_TRACK_GAIN).contains(&gain) {
        return Err(format!(
            "{} is outside the allowed gain, silence to +12 dB",
            describe_gain(gain)
        ));
    }
    Ok(gain)
}

/// What a preset is applied to.
#[derive(Clone, Copy, Debug)]
pub enum GainTarget<'a> {
    Clips(&'a [ClipId]),
    Track(TrackId),
}

/// Rounds away the noise of repeated multiplication (0.55 × 0.55).
fn tidy(g: f64) -> f64 {
    (g * 1e12).round() / 1e12
}

/// The edit that multiplies the gain of `target` by `factor`: one
/// `SetClipAudio` per clip or one `SetTrackMix`, in a `Batch` when there is
/// more than one. Refuses a result above +12 dB, and clips or tracks that
/// carry no volume.
pub fn apply_preset(
    p: &Project,
    target: GainTarget<'_>,
    factor: f64,
) -> Result<EditCommand, EditError> {
    if !factor.is_finite() || factor < 0.0 {
        return Err(EditError::InvalidArgument(
            "a gain preset must be a finite factor, not negative",
        ));
    }
    const TOO_LOUD: EditError =
        EditError::InvalidArgument("the preset would raise the gain above +12 dB");
    let mut commands = Vec::new();
    match target {
        GainTarget::Clips(ids) => {
            if ids.is_empty() {
                return Err(EditError::NothingToDo);
            }
            for id in ids {
                let c = p.clip(*id).ok_or(EditError::UnknownClip(*id))?;
                if !p.track(c.track).is_some_and(|t| t.kind == TrackKind::Audio) {
                    return Err(EditError::NotAudioClip(*id));
                }
            }
            for id in ids {
                let c = p.clip(*id).ok_or(EditError::UnknownClip(*id))?;
                let g = tidy(c.gain * factor);
                if g > MAX_TRACK_GAIN {
                    return Err(TOO_LOUD);
                }
                if g != c.gain {
                    commands.push(EditCommand::SetClipAudio {
                        ids: vec![*id],
                        gain: Some(g),
                        fade_in: None,
                        fade_out: None,
                    });
                }
            }
        }
        GainTarget::Track(id) => {
            let t = p.track(id).ok_or(EditError::UnknownTrack(id))?;
            if t.kind != TrackKind::Audio {
                return Err(EditError::NotAudioTrack {
                    track: id,
                    kind: match t.kind {
                        TrackKind::Video => "a video",
                        TrackKind::Audio => "an audio",
                        TrackKind::Overlay => "an overlay",
                    },
                });
            }
            let g = tidy(t.gain * factor);
            if g > MAX_TRACK_GAIN {
                return Err(TOO_LOUD);
            }
            if g != t.gain {
                commands.push(EditCommand::SetTrackMix {
                    id,
                    muted: None,
                    solo: None,
                    gain: Some(g),
                });
            }
        }
    }
    match commands.len() {
        0 => Err(EditError::Nothing(
            "the preset changes no gain (it is unity, or the gain is silent)".into(),
        )),
        1 => Ok(commands.remove(0)),
        _ => Ok(EditCommand::Batch { commands }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{A1, V1, assert_round_trip, clip, insert, project_with_assets, run};
    use crate::time::Ns;

    fn secs(s: i64) -> Ns {
        Ns(s * 1_000_000_000)
    }

    #[test]
    fn the_owners_presets_in_both_units() {
        let p = builtin_presets();
        assert_eq!(p[0].gain, 0.55);
        assert!((linear_to_db(p[0].gain) + 5.1927).abs() < 1e-3);
        assert_eq!(describe_gain(0.55), "-5.19 dB / -45 %");
        assert!((p[1].gain - 1.122_018).abs() < 1e-5);
        assert_eq!(describe_gain(p[1].gain), "+1.00 dB / +12.2 %");
        assert_eq!(p[0].label(), "Lower music: -5.19 dB / -45 %");
        assert_eq!(describe_gain(1.0), "0.00 dB / +0 %");
    }

    #[test]
    fn typed_gains() {
        assert!((parse_gain("-45%").unwrap() - 0.55).abs() < 1e-12);
        assert!((parse_gain(" +1 dB ").unwrap() - 1.122_018).abs() < 1e-5);
        assert!((parse_gain("x0.55").unwrap() - 0.55).abs() < 1e-12);
        assert!((parse_gain("\u{d7}2").unwrap() - 2.0).abs() < 1e-12);
        assert!(parse_gain("0.5").is_err(), "a bare number is ambiguous");
        assert!(parse_gain("abc%").is_err());
        assert!(parse_gain("+13 dB").is_err());
        assert!(parse_gain("-120%").is_err());
    }

    fn music_project() -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, A1, secs(0), secs(5))]);
        p
    }

    #[test]
    fn lower_music_twice_on_a_clip_is_one_undo_step_each() {
        let mut p = music_project();
        let id = ClipId(10);
        let cmd = |p: &Project| apply_preset(p, GainTarget::Clips(&[id]), 0.55).unwrap();
        let first = assert_round_trip(&p, cmd(&p));
        assert!((first.clip(id).unwrap().gain - 0.55).abs() < 1e-12);
        let c = cmd(&p);
        run(&mut p, c);
        let second = assert_round_trip(&p, cmd(&p));
        assert!((second.clip(id).unwrap().gain - 0.3025).abs() < 1e-12);
    }

    #[test]
    fn several_clips_are_one_batch_and_one_undo() {
        let mut p = music_project();
        insert(&mut p, vec![clip(11, A1, secs(6), secs(2))]);
        run(
            &mut p,
            EditCommand::SetClipAudio {
                ids: vec![ClipId(11)],
                gain: Some(2.0),
                fade_in: None,
                fade_out: None,
            },
        );
        let cmd = apply_preset(&p, GainTarget::Clips(&[ClipId(10), ClipId(11)]), 0.55).unwrap();
        assert!(matches!(cmd, EditCommand::Batch { .. }));
        let after = assert_round_trip(&p, cmd);
        assert!((after.clip(ClipId(10)).unwrap().gain - 0.55).abs() < 1e-12);
        assert!((after.clip(ClipId(11)).unwrap().gain - 1.1).abs() < 1e-12);
    }

    #[test]
    fn a_track_multiplies_its_gain() {
        let mut p = music_project();
        let cmd = apply_preset(&p, GainTarget::Track(A1), 0.55).unwrap();
        let after = assert_round_trip(&p, cmd.clone());
        assert!((after.track(A1).unwrap().gain - 0.55).abs() < 1e-12);
        run(&mut p, cmd);
        let again = apply_preset(&p, GainTarget::Track(A1), 0.55).unwrap();
        let after = assert_round_trip(&p, again);
        assert!((after.track(A1).unwrap().gain - 0.3025).abs() < 1e-12);
    }

    #[test]
    fn refusals() {
        let p = music_project();
        let f = |t, x| apply_preset(&p, t, x);
        assert!(matches!(
            f(GainTarget::Track(V1), 0.5),
            Err(EditError::NotAudioTrack { .. })
        ));
        assert!(matches!(
            f(GainTarget::Clips(&[ClipId(99)]), 0.5),
            Err(EditError::UnknownClip(_))
        ));
        assert!(matches!(
            f(GainTarget::Clips(&[]), 0.5),
            Err(EditError::NothingToDo)
        ));
        assert!(matches!(
            f(GainTarget::Clips(&[ClipId(10)]), 1.0),
            Err(EditError::Nothing(_))
        ));
        assert!(matches!(
            f(GainTarget::Clips(&[ClipId(10)]), 5.0),
            Err(EditError::InvalidArgument(_))
        ));
        assert!(matches!(
            f(GainTarget::Track(A1), f64::NAN),
            Err(EditError::InvalidArgument(_))
        ));
    }
}
