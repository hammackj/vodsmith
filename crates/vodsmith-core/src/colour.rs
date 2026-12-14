//! The model of basic colour correction: brightness,
//! contrast, saturation, hue and gamma on a clip or a whole track.
//!
//! # Shape
//! - `Colour` is an ordinary per-owner effect (clip or track, video and
//!   overlay tracks). The five values are all animatable, so each is an
//!   [`EffectParam`] (`Brightness` .. `Gamma`); [`ColourParams`] holds them
//!   where a parameter has no keys.
//! - The ranges are `videobalance`'s (and `gamma`'s): brightness and hue
//!   `-1 ..= 1`, contrast and saturation `0 ..= 2`, gamma `0.1 ..= 4`. The
//!   defaults are neutral, so a new colour effect changes nothing.
//! - **Copy and paste** ([`paste_command`]): the settings of one colour
//!   effect are applied to other owners as one `Batch`, so it is one undo
//!   step. An owner that already has a colour effect gets its params
//!   replaced (and its keys on these parameters cleared, since keys would
//!   hide the pasted values); one that has none gets a new effect.

use serde::{Deserialize, Serialize};

use crate::edit::EditCommand;
use crate::effect::{
    Effect, EffectKind, EffectOwner, EffectParam, EffectParams, KindInfo, ParamInfo,
};
use crate::model::Project;

/// Limits of the parameters.
pub const BRIGHTNESS_RANGE: (f64, f64) = (-1.0, 1.0);
pub const CONTRAST_RANGE: (f64, f64) = (0.0, 2.0);
pub const SATURATION_RANGE: (f64, f64) = (0.0, 2.0);
pub const HUE_RANGE: (f64, f64) = (-1.0, 1.0);
pub const GAMMA_RANGE: (f64, f64) = (0.1, 4.0);

/// Parameters of [`EffectKind::Colour`]: the values used where a parameter
/// has no keys.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColourParams {
    pub brightness: f64,
    pub contrast: f64,
    pub saturation: f64,
    pub hue: f64,
    pub gamma: f64,
}

impl ColourParams {
    /// Changes nothing.
    pub const NEUTRAL: ColourParams = ColourParams {
        brightness: 0.0,
        contrast: 1.0,
        saturation: 1.0,
        hue: 0.0,
        gamma: 1.0,
    };

    /// The colour parameters, in the order the inspector lists them.
    pub const PARAMS: [EffectParam; 5] = [
        EffectParam::ColourBrightness,
        EffectParam::ColourContrast,
        EffectParam::ColourSaturation,
        EffectParam::ColourHue,
        EffectParam::ColourGamma,
    ];

    pub fn is_neutral(&self) -> bool {
        *self == Self::NEUTRAL
    }

    pub fn validate(&self) -> Result<(), String> {
        for p in Self::PARAMS {
            let v = self.value(p).unwrap_or(0.0);
            crate::effect::check_value(EffectKind::Colour, p, v)?;
        }
        Ok(())
    }

    pub(crate) fn value(&self, p: EffectParam) -> Option<f64> {
        match p {
            EffectParam::ColourBrightness => Some(self.brightness),
            EffectParam::ColourContrast => Some(self.contrast),
            EffectParam::ColourSaturation => Some(self.saturation),
            EffectParam::ColourHue => Some(self.hue),
            EffectParam::ColourGamma => Some(self.gamma),
            _ => None,
        }
    }

    pub(crate) fn with_value(&self, p: EffectParam, v: f64) -> Option<ColourParams> {
        let mut c = *self;
        match p {
            EffectParam::ColourBrightness => c.brightness = v,
            EffectParam::ColourContrast => c.contrast = v,
            EffectParam::ColourSaturation => c.saturation = v,
            EffectParam::ColourHue => c.hue = v,
            EffectParam::ColourGamma => c.gamma = v,
            _ => return None,
        }
        Some(c)
    }
}

const fn info(param: EffectParam, label: &'static str, r: (f64, f64), neutral: f64) -> ParamInfo {
    ParamInfo {
        param,
        label,
        min: r.0,
        max: r.1,
        neutral,
    }
}

pub static COLOUR_INFO: KindInfo = KindInfo {
    kind: EffectKind::Colour,
    name: "colour",
    label: "Colour",
    audio: false,
    video: true,
    params: &[
        info(
            EffectParam::ColourBrightness,
            "Brightness",
            BRIGHTNESS_RANGE,
            0.0,
        ),
        info(EffectParam::ColourContrast, "Contrast", CONTRAST_RANGE, 1.0),
        info(
            EffectParam::ColourSaturation,
            "Saturation",
            SATURATION_RANGE,
            1.0,
        ),
        info(EffectParam::ColourHue, "Hue", HUE_RANGE, 0.0),
        info(EffectParam::ColourGamma, "Gamma", GAMMA_RANGE, 1.0),
    ],
    // A disabled colour effect is neutral by value; the engine's structure
    // stays the same.
    bypass_by_value: true,
};

/// The colour effect of `owner`, if it has one.
pub fn colour_of(project: &Project, owner: EffectOwner) -> Option<&Effect> {
    project
        .effects
        .iter()
        .find(|e| e.owner == owner && e.kind() == EffectKind::Colour)
}

/// The settings to copy from `owner`: its colour effect's params.
pub fn copy_colour(project: &Project, owner: EffectOwner) -> Option<ColourParams> {
    match colour_of(project, owner)?.params {
        EffectParams::Colour(c) => Some(c),
        _ => None,
    }
}

/// The command that gives every owner in `targets` the settings `params`:
/// one `Batch`, so one undo step. `None` when there is nothing to do (no
/// targets, or every target already has exactly these settings, enabled and
/// without keys).
pub fn paste_command(
    project: &Project,
    targets: &[EffectOwner],
    params: ColourParams,
) -> Option<EditCommand> {
    let mut commands = Vec::new();
    for &owner in targets {
        match colour_of(project, owner) {
            None => commands.push(EditCommand::AddEffect {
                owner,
                params: EffectParams::Colour(params),
                index: None,
            }),
            Some(e) => {
                let same = e.params == EffectParams::Colour(params);
                if !same || !e.enabled {
                    commands.push(EditCommand::EditEffect {
                        id: e.id,
                        enabled: (!e.enabled).then_some(true),
                        params: (!same).then_some(EffectParams::Colour(params)),
                    });
                }
                for k in &e.keys {
                    commands.push(EditCommand::SetEffectKeys {
                        id: e.id,
                        param: k.param,
                        keys: Vec::new(),
                    });
                }
            }
        }
    }
    match commands.len() {
        0 => None,
        1 => commands.pop(),
        _ => Some(EditCommand::Batch { commands }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::Key;
    use crate::model::ClipId;
    use crate::testutil::*;

    fn project() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(5)),
                clip(11, V1, secs(5), secs(5)),
            ],
        );
        p
    }

    fn warm() -> ColourParams {
        ColourParams {
            brightness: 0.1,
            contrast: 1.2,
            saturation: 0.0,
            hue: -0.2,
            gamma: 1.4,
        }
    }

    fn own(n: u64) -> EffectOwner {
        EffectOwner::Clip(ClipId(n))
    }

    #[test]
    fn add_edit_and_undo_round_trip() {
        let mut p = project();
        let add = EditCommand::AddEffect {
            owner: own(10),
            params: EffectKind::Colour.default_params(),
            index: None,
        };
        assert_round_trip(&p, add.clone());
        run(&mut p, add);
        let id = p.effects[0].id;
        assert_round_trip(
            &p,
            EditCommand::EditEffect {
                id,
                enabled: None,
                params: Some(EffectParams::Colour(warm())),
            },
        );
        run(
            &mut p,
            EditCommand::EditEffect {
                id,
                enabled: None,
                params: Some(EffectParams::Colour(warm())),
            },
        );
        assert_eq!(copy_colour(&p, own(10)), Some(warm()));
        assert!(copy_colour(&p, own(11)).is_none());
    }

    #[test]
    fn values_outside_the_limits_are_refused() {
        let mut p = project();
        for bad in [
            ColourParams {
                saturation: 2.5,
                ..ColourParams::NEUTRAL
            },
            ColourParams {
                brightness: -1.5,
                ..ColourParams::NEUTRAL
            },
            ColourParams {
                gamma: 0.0,
                ..ColourParams::NEUTRAL
            },
            ColourParams {
                hue: f64::NAN,
                ..ColourParams::NEUTRAL
            },
        ] {
            let r = crate::edit::Executor::execute(
                &mut p,
                EditCommand::AddEffect {
                    owner: own(10),
                    params: EffectParams::Colour(bad),
                    index: None,
                },
                crate::model::Author::User,
            );
            assert!(r.is_err(), "{bad:?}");
        }
        assert!(p.effects.is_empty());
    }

    #[test]
    fn colour_does_not_fit_an_audio_track() {
        let mut p = project();
        let r = crate::edit::Executor::execute(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Track(A1),
                params: EffectKind::Colour.default_params(),
                index: None,
            },
            crate::model::Author::User,
        );
        assert!(r.is_err());
        // A video track takes one.
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Track(V1),
                params: EffectKind::Colour.default_params(),
                index: None,
            },
        );
    }

    #[test]
    fn a_parameter_can_be_keyed() {
        let mut p = project();
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: own(10),
                params: EffectKind::Colour.default_params(),
                index: None,
            },
        );
        let id = p.effects[0].id;
        let cmd = EditCommand::SetEffectKeys {
            id,
            param: EffectParam::ColourSaturation,
            keys: vec![
                Key {
                    at: secs(0),
                    value: 1.0,
                },
                Key {
                    at: secs(2),
                    value: 0.0,
                },
            ],
        };
        assert_round_trip(&p, cmd.clone());
        run(&mut p, cmd);
        let v = p.effects[0].value_at(EffectParam::ColourSaturation, secs(1));
        assert!((v.unwrap() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn paste_is_one_undo_step_across_clips() {
        let mut p = project();
        // Clip 10 has warm colour; 11 has none; the track has an old one
        // with keys.
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: own(10),
                params: EffectParams::Colour(warm()),
                index: None,
            },
        );
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Track(V1),
                params: EffectKind::Colour.default_params(),
                index: None,
            },
        );
        let track_fx = p.effects[1].id;
        run(
            &mut p,
            EditCommand::SetEffectKeys {
                id: track_fx,
                param: EffectParam::ColourHue,
                keys: vec![Key {
                    at: secs(0),
                    value: 0.5,
                }],
            },
        );
        let src = copy_colour(&p, own(10)).unwrap();
        let cmd = paste_command(&p, &[own(11), EffectOwner::Track(V1)], src).unwrap();
        assert!(matches!(cmd, EditCommand::Batch { .. }));
        let before = p.clone();
        let applied = run(&mut p, cmd);
        assert_eq!(copy_colour(&p, own(11)), Some(warm()));
        assert_eq!(copy_colour(&p, EffectOwner::Track(V1)), Some(warm()));
        assert!(
            colour_of(&p, EffectOwner::Track(V1))
                .unwrap()
                .keys
                .is_empty()
        );
        // One undo step restores everything.
        run(&mut p, applied.inverse);
        assert!(same_content(&p, &before));
        // Pasting what is already there is nothing to do.
        assert!(paste_command(&p, &[own(10)], src).is_none());
    }
}
