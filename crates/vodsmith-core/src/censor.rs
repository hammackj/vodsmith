//! The model of the censor effect: a box over part of
//! the picture for a range of the timeline, in one of three styles.
//!
//! # Shape
//! - A censor is a **track effect** on a video (or overlay) track, so it
//!   stays put across cuts. Its time range is part of its params
//!   ([`CensorParams::start`] / [`CensorParams::end`], timeline nanoseconds,
//!   `end` exclusive). The effect model has no other notion of a range for
//!   track effects, and a range is not an animated value, so it lives in
//!   the params, next to the style; outside it the engine shows the picture
//!   untouched. `fix_effects` keeps the range inside the timeline.
//! - The box is four animatable parameters ([`EffectParam::CensorX`] ..
//!   `CensorH`), fractions of the frame. The static rect in the params is
//!   what the box is where a parameter has no keys; with keys it follows
//!   them (linear, held outside). Key times are timeline times, like every
//!   track effect. Each side is `0 ..= 1`; a box that reaches past the
//!   frame's edge (`x + w > 1`) is clipped to it, so the four parameters
//!   never constrain each other and can be edited in any order.

use serde::{Deserialize, Serialize};

use crate::effect::{EffectKind, EffectParam, KindInfo, ParamInfo};
use crate::time::Ns;

/// The smallest box side, as a fraction of the frame.
pub const MIN_SIDE: f64 = 0.02;
/// Blur strength limits (a gaussian sigma in pixels of the frame; the
/// engine chains passes above 20).
pub const BLUR_MIN: u32 = 1;
pub const BLUR_MAX: u32 = 60;
/// Pixelate block size limits, in pixels of the frame.
pub const PIXEL_MIN: u32 = 2;
pub const PIXEL_MAX: u32 = 128;

/// How the box hides what is under it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CensorStyle {
    /// A gaussian blur of the region.
    Blur { strength: u32 },
    /// Blocks of `size` pixels.
    Pixelate { size: u32 },
    /// A flat colour (RGB).
    Solid { colour: [u8; 3] },
}

impl CensorStyle {
    pub fn name(self) -> &'static str {
        match self {
            CensorStyle::Blur { .. } => "blur",
            CensorStyle::Pixelate { .. } => "pixelate",
            CensorStyle::Solid { .. } => "solid",
        }
    }

    fn validate(self) -> Result<(), String> {
        match self {
            CensorStyle::Blur { strength } if !(BLUR_MIN..=BLUR_MAX).contains(&strength) => Err(
                format!("blur strength must be between {BLUR_MIN} and {BLUR_MAX}"),
            ),
            CensorStyle::Pixelate { size } if !(PIXEL_MIN..=PIXEL_MAX).contains(&size) => Err(
                format!("pixelate size must be between {PIXEL_MIN} and {PIXEL_MAX} pixels"),
            ),
            _ => Ok(()),
        }
    }
}

/// Parameters of [`EffectKind::Censor`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CensorParams {
    /// First timeline time the box shows at.
    pub start: Ns,
    /// First timeline time it no longer shows at (`> start`).
    pub end: Ns,
    /// The box where its parameter has no keys; fractions of the frame.
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub style: CensorStyle,
}

impl CensorParams {
    /// A blur over the middle of the frame for the first five seconds.
    pub const DEFAULT: CensorParams = CensorParams {
        start: Ns(0),
        end: Ns(5_000_000_000),
        x: 0.4,
        y: 0.4,
        w: 0.2,
        h: 0.2,
        style: CensorStyle::Blur { strength: 30 },
    };

    pub fn validate(&self) -> Result<(), String> {
        if !self.start.is_sane() || !self.end.is_sane() || self.start < Ns::ZERO {
            return Err("a censor's range must be inside the timeline".into());
        }
        if self.end <= self.start {
            return Err(format!(
                "a censor's range must end after it starts ({} .. {})",
                self.start.to_clock(),
                self.end.to_clock()
            ));
        }
        for p in RECT_PARAMS {
            let v = self.rect_value(p).unwrap_or(f64::NAN);
            crate::effect::check_value(EffectKind::Censor, p, v)?;
        }
        self.style.validate()
    }

    /// The static value of a rect parameter.
    pub fn rect_value(&self, p: EffectParam) -> Option<f64> {
        match p {
            EffectParam::CensorX => Some(self.x),
            EffectParam::CensorY => Some(self.y),
            EffectParam::CensorW => Some(self.w),
            EffectParam::CensorH => Some(self.h),
            _ => None,
        }
    }

    pub fn with_rect_value(&self, p: EffectParam, v: f64) -> Option<CensorParams> {
        let mut c = *self;
        match p {
            EffectParam::CensorX => c.x = v,
            EffectParam::CensorY => c.y = v,
            EffectParam::CensorW => c.w = v,
            EffectParam::CensorH => c.h = v,
            _ => return None,
        }
        Some(c)
    }

    /// True if the box shows at timeline time `t`.
    pub fn shows_at(&self, t: Ns) -> bool {
        t >= self.start && t < self.end
    }
}

/// The four parameters of the box, in x y w h order.
pub const RECT_PARAMS: [EffectParam; 4] = [
    EffectParam::CensorX,
    EffectParam::CensorY,
    EffectParam::CensorW,
    EffectParam::CensorH,
];

const fn side(param: EffectParam, label: &'static str, min: f64) -> ParamInfo {
    ParamInfo {
        param,
        label,
        min,
        max: 1.0,
        neutral: min,
    }
}

pub static CENSOR_INFO: KindInfo = KindInfo {
    kind: EffectKind::Censor,
    name: "censor",
    label: "Censor box",
    audio: false,
    video: true,
    params: &[
        side(EffectParam::CensorX, "X", 0.0),
        side(EffectParam::CensorY, "Y", 0.0),
        side(EffectParam::CensorW, "Width", MIN_SIDE),
        side(EffectParam::CensorH, "Height", MIN_SIDE),
    ],
    // A disabled censor is hidden by value (the engine drops the box's
    // opacity to zero), so a toggle never changes the element structure.
    bypass_by_value: true,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_valid_and_round_trips() {
        let c = CensorParams::DEFAULT;
        assert!(c.validate().is_ok());
        let v = serde_json::to_value(crate::effect::EffectParams::Censor(c)).unwrap();
        assert_eq!(v["kind"], "censor");
        assert_eq!(v["style"]["type"], "blur");
        assert_eq!(v["style"]["strength"], 30);
        let back: crate::effect::EffectParams = serde_json::from_value(v).unwrap();
        assert_eq!(back, crate::effect::EffectParams::Censor(c));
        let solid = CensorStyle::Solid {
            colour: [255, 0, 16],
        };
        let j = serde_json::to_value(solid).unwrap();
        assert_eq!(j["colour"], serde_json::json!([255, 0, 16]));
    }

    #[test]
    fn invalid_params_are_rejected() {
        let ok = CensorParams::DEFAULT;
        let bad = [
            CensorParams {
                end: ok.start,
                ..ok
            },
            CensorParams {
                start: Ns(-1),
                ..ok
            },
            CensorParams { w: 0.0, ..ok },
            CensorParams { y: f64::NAN, ..ok },
            CensorParams {
                style: CensorStyle::Blur { strength: 0 },
                ..ok
            },
            CensorParams {
                style: CensorStyle::Pixelate { size: 1 },
                ..ok
            },
        ];
        for b in bad {
            assert!(b.validate().is_err(), "{b:?}");
        }
    }

    mod commands {
        use super::*;
        use crate::edit::EditCommand;
        use crate::effect::{EffectOwner, EffectParams, Key};
        use crate::model::{EffectId, Project};
        use crate::testutil::*;

        const ID: EffectId = EffectId(100);

        fn base() -> Project {
            let mut p = project_with_assets();
            insert(&mut p, vec![clip(10, V1, secs(0), secs(20))]);
            p.next_id = 100;
            p
        }

        fn add(params: CensorParams) -> EditCommand {
            EditCommand::AddEffect {
                owner: EffectOwner::Track(V1),
                params: EffectParams::Censor(params),
                index: None,
            }
        }

        fn with_censor() -> Project {
            let mut p = base();
            run(&mut p, add(CensorParams::DEFAULT));
            p
        }

        fn key(t: i64, v: f64) -> Key {
            Key {
                at: secs(t),
                value: v,
            }
        }

        #[test]
        fn add_round_trips_on_a_video_track_only() {
            let p = base();
            let after = assert_round_trip(&p, add(CensorParams::DEFAULT));
            assert_eq!(after.effects.len(), 1);
            assert_eq!(after.effects[0].kind(), EffectKind::Censor);
            for (cmd, what) in [
                (
                    EditCommand::AddEffect {
                        owner: EffectOwner::Track(A1),
                        params: EffectParams::Censor(CensorParams::DEFAULT),
                        index: None,
                    },
                    "an audio track",
                ),
                (
                    EditCommand::AddEffect {
                        owner: EffectOwner::Clip(crate::model::ClipId(10)),
                        params: EffectParams::Censor(CensorParams::DEFAULT),
                        index: None,
                    },
                    "a clip",
                ),
                (
                    add(CensorParams {
                        start: secs(30),
                        end: secs(40),
                        ..CensorParams::DEFAULT
                    }),
                    "a range after the timeline",
                ),
                (
                    add(CensorParams {
                        w: 0.0,
                        ..CensorParams::DEFAULT
                    }),
                    "an empty box",
                ),
            ] {
                let mut w = p.clone();
                assert!(cmd.apply(&mut w).is_err(), "{what} should be rejected");
                assert_eq!(w, p);
            }
        }

        #[test]
        fn edit_round_trips_range_style_and_enabled() {
            let p = with_censor();
            let edit = |params: CensorParams| EditCommand::EditEffect {
                id: ID,
                enabled: None,
                params: Some(EffectParams::Censor(params)),
            };
            let d = CensorParams::DEFAULT;
            let after = assert_round_trip(
                &p,
                edit(CensorParams {
                    start: secs(2),
                    end: secs(8),
                    style: CensorStyle::Pixelate { size: 16 },
                    ..d
                }),
            );
            let EffectParams::Censor(c) = after.effects[0].params else {
                panic!()
            };
            assert_eq!((c.start, c.end), (secs(2), secs(8)));
            assert_eq!(c.style, CensorStyle::Pixelate { size: 16 });
            assert_round_trip(
                &p,
                edit(CensorParams {
                    style: CensorStyle::Solid { colour: [1, 2, 3] },
                    ..d
                }),
            );
            assert_round_trip(
                &p,
                EditCommand::EditEffect {
                    id: ID,
                    enabled: Some(false),
                    params: None,
                },
            );
            let mut w = p.clone();
            assert!(
                edit(CensorParams { end: d.start, ..d })
                    .apply(&mut w)
                    .is_err()
            );
        }

        #[test]
        fn keys_round_trip() {
            let p = with_censor();
            let set = |param, keys| EditCommand::SetEffectKeys {
                id: ID,
                param,
                keys,
            };
            let after = assert_round_trip(
                &p,
                set(EffectParam::CensorX, vec![key(0, 0.1), key(4, 0.6)]),
            );
            assert_eq!(
                after.effects[0].value_at(EffectParam::CensorX, secs(2)),
                Some(0.35)
            );
            let mut w = p.clone();
            // A parameter of another kind.
            assert!(
                set(EffectParam::Gain, vec![key(0, 1.0)])
                    .apply(&mut w)
                    .is_err()
            );
            // A drag adds the four keys as one undo step.
            let batch = EditCommand::Batch {
                commands: vec![
                    set(EffectParam::CensorX, vec![key(1, 0.2)]),
                    set(EffectParam::CensorY, vec![key(1, 0.3)]),
                    set(EffectParam::CensorW, vec![key(1, 0.25)]),
                    set(EffectParam::CensorH, vec![key(1, 0.3)]),
                ],
            };
            let after = assert_round_trip(&p, batch);
            assert_eq!(after.effects[0].keys.len(), 4);
        }

        #[test]
        fn remove_round_trips() {
            assert_round_trip(&with_censor(), EditCommand::RemoveEffect { id: ID });
        }

        #[test]
        fn the_range_is_clamped_to_the_timeline_and_gone_ranges_are_removed() {
            // Range 15 s .. 30 s on a 20 s timeline: shortened by a note.
            let mut p = base();
            run(
                &mut p,
                add(CensorParams {
                    start: secs(15),
                    end: secs(30),
                    ..CensorParams::DEFAULT
                }),
            );
            let EffectParams::Censor(c) = p.effects[0].params else {
                panic!()
            };
            assert_eq!(c.end, secs(20), "AddEffect already ran the fix-up");
            // Shorten the timeline to 10 s: the range 15 s .. 20 s is gone.
            let applied = run(
                &mut p,
                EditCommand::RippleDelete {
                    range: crate::time::Range::new(secs(10), secs(20)),
                },
            );
            assert!(p.effects.is_empty(), "{:?}", applied.notes);
            assert!(applied.notes.iter().any(|n| n.contains("censor")));
            // Undo brings the clip and the censor back.
            crate::edit::Executor::execute(&mut p, applied.inverse, crate::model::Author::User)
                .unwrap();
            assert_eq!(p.effects.len(), 1);
        }
    }

    #[test]
    fn rect_values_read_and_write() {
        let c = CensorParams::DEFAULT;
        assert_eq!(c.rect_value(EffectParam::CensorW), Some(0.2));
        assert_eq!(c.rect_value(EffectParam::Gain), None);
        let n = c.with_rect_value(EffectParam::CensorX, 0.1).unwrap();
        assert_eq!(n.x, 0.1);
        assert!(c.with_rect_value(EffectParam::Duck, 0.1).is_none());
        assert!(c.shows_at(Ns(0)) && !c.shows_at(c.end));
    }
}
