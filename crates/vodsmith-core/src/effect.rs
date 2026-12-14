//! Effects on clips and tracks: the model and the per-kind registry
//! (schema 9).
//!
//! # Shape
//! - [`Effect`] is `{ id, owner, enabled, params, keys }`. Effects live in
//!   one list, `Project::effects`; the order of the effects of one owner is
//!   their order in that list (the order they are applied in).
//! - The effect kind is a **closed enum**: [`EffectKind`] names it and
//!   [`EffectParams`] is an enum with data, one variant per kind, so the
//!   project file never holds a raw GStreamer pipeline and the engine knows
//!   every effect there is. `EffectParams::kind()` is the one source of the
//!   kind; the JSON has it as `params.kind`.
//! - **Keys are per animatable parameter**: [`Effect::keys`] holds one
//!   [`ParamKeys`] per [`EffectParam`] that is animated. A parameter without
//!   keys uses its static value from the params; with keys it follows them
//!   (linear between keys, held before the first and after the last).
//! - Key times are nanoseconds **relative to the owner**: the clip's start
//!   for a clip effect, the timeline's zero for a track effect.
//!
//! # Adding a kind (what a later ticket does)
//! 1. Add the variant to [`EffectKind`], [`EffectParams`] (and a params
//!    struct), and, if it animates anything, to [`EffectParam`].
//! 2. Fill the `match` arms in this module that the compiler now demands:
//!    [`EffectKind::info`] (name, which tracks, parameters and their
//!    ranges), [`EffectParams::validate`], [`EffectParams::static_value`],
//!    [`EffectParams::with_static_value`] and [`EffectKind::default_params`].
//! 3. `vodsmith-engine`: one arm in `effects::bin_for` (bin description and
//!    the property each animatable parameter drives).
//! 4. `vodsmith-app`: one arm in `ui::effects::ui_for` returning the kind's
//!    `EffectUi` (its controls).
//!
//! Nothing else changes: the commands, fix-ups after split and trim, the
//! incremental engine sync, the inspector list and the CLI plumbing are
//! generic over the registry.

use serde::{Deserialize, Serialize};

use crate::censor::{CENSOR_INFO, CensorParams};
use crate::colour::{COLOUR_INFO, ColourParams};
use crate::ducking::{BoostParams, DuckParams};
use crate::model::{ClipId, EffectId, TrackId, TrackKind};
use crate::time::Ns;
use crate::zoom::{ZOOM_INFO, ZoomParams};

/// The most keys one parameter may have.
pub const MAX_KEYS: usize = 8192;

/// Linear gain limits of the [`EffectKind::Gain`] effect: 0 up to +12 dB,
/// like a track's gain.
pub const GAIN_MAX: f64 = 4.0;

/// What an effect is attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectOwner {
    /// Keys are relative to the clip's start.
    Clip(ClipId),
    /// Keys are timeline times.
    Track(TrackId),
}

impl std::fmt::Display for EffectOwner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EffectOwner::Clip(c) => write!(f, "clip {c}"),
            EffectOwner::Track(t) => write!(f, "track {t}"),
        }
    }
}

/// Every effect VODsmith has. Closed on purpose (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectKind {
    /// Keyframable volume.
    Gain,
    /// Lowers a track under the mic's speech. Track only; its
    /// keys are generated (see `ducking`).
    Duck,
    /// Raises a track (the Game track) while the game's voice-over plays and
    /// the mic is quiet. Track only; its keys are generated (see
    /// `ducking`).
    Boost,
    /// Noise suppression, gate, compressor and EQ for a microphone.
    VoiceCleanup,
    /// A blur, pixelate or solid box over part of the picture for a range
    /// of the timeline. Video tracks only.
    Censor,
    /// A punch-in: the clip shown larger around a point. Video
    /// clips only.
    Zoom,
    /// Brightness, contrast, saturation, hue and gamma. Video
    /// clips and tracks.
    Colour,
}

impl EffectKind {
    /// Every kind, in the order the add menu lists them.
    pub const ALL: &'static [EffectKind] = &[
        EffectKind::Gain,
        EffectKind::Duck,
        EffectKind::Boost,
        EffectKind::VoiceCleanup,
        EffectKind::Censor,
        EffectKind::Zoom,
        EffectKind::Colour,
    ];

    /// The registry entry of this kind.
    pub fn info(self) -> &'static KindInfo {
        match self {
            EffectKind::Gain => &GAIN_INFO,
            EffectKind::Duck => &DUCK_INFO,
            EffectKind::Boost => &BOOST_INFO,
            EffectKind::VoiceCleanup => &VOICE_CLEANUP_INFO,
            EffectKind::Censor => &CENSOR_INFO,
            EffectKind::Zoom => &ZOOM_INFO,
            EffectKind::Colour => &COLOUR_INFO,
        }
    }

    /// Stable name for the CLI, the API and the project file (`gain`).
    pub fn name(self) -> &'static str {
        self.info().name
    }

    /// True if the kind can sit on an owner of a track of `kind`.
    pub fn applies_to(self, kind: TrackKind) -> bool {
        let i = self.info();
        match kind {
            TrackKind::Audio => i.audio,
            TrackKind::Video | TrackKind::Overlay => i.video,
        }
    }

    /// The params a new effect of this kind starts with: neutral, so adding
    /// one changes nothing until the user edits it.
    pub fn default_params(self) -> EffectParams {
        match self {
            EffectKind::Gain => EffectParams::Gain(GainParams { gain: 1.0 }),
            EffectKind::Duck => EffectParams::Duck(DuckParams::DEFAULT),
            EffectKind::Boost => EffectParams::Boost(BoostParams::DEFAULT),
            EffectKind::VoiceCleanup => EffectParams::VoiceCleanup(VoiceCleanupParams::NEUTRAL),
            EffectKind::Censor => EffectParams::Censor(CensorParams::DEFAULT),
            EffectKind::Zoom => EffectParams::Zoom(ZoomParams::DEFAULT),
            EffectKind::Colour => EffectParams::Colour(ColourParams::NEUTRAL),
        }
    }
}

impl std::str::FromStr for EffectKind {
    type Err = String;
    fn from_str(s: &str) -> Result<EffectKind, String> {
        let want = s.trim().to_ascii_lowercase();
        EffectKind::ALL
            .iter()
            .copied()
            .find(|k| k.name() == want)
            .ok_or_else(|| {
                let all: Vec<&str> = EffectKind::ALL.iter().map(|k| k.name()).collect();
                format!("unknown effect {s:?} (one of: {})", all.join(", "))
            })
    }
}

/// An animatable parameter, named per kind. A key list belongs to exactly one
/// of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectParam {
    /// [`EffectKind::Gain`]: the linear gain.
    Gain,
    /// [`EffectKind::Duck`]: the generated linear gain, `0 ..= 1`.
    Duck,
    /// [`EffectKind::Boost`]: the generated linear gain, `1 ..= GAIN_MAX`.
    Boost,
    /// [`EffectKind::Censor`]: the box's left edge, a fraction of the frame
    /// width.
    CensorX,
    /// The box's top edge, a fraction of the frame height.
    CensorY,
    /// The box's width, a fraction of the frame width.
    CensorW,
    /// The box's height, a fraction of the frame height.
    CensorH,
    /// [`EffectKind::Zoom`]: the zoom factor, `1 ..= 4`.
    ZoomScale,
    /// The point the zoom looks at, a fraction of the frame width.
    ZoomX,
    /// The point the zoom looks at, a fraction of the frame height.
    ZoomY,
    /// [`EffectKind::Colour`]: `videobalance` brightness, `-1 ..= 1`.
    ColourBrightness,
    /// Contrast, `0 ..= 2`.
    ColourContrast,
    /// Saturation, `0 ..= 2` (0 is greyscale).
    ColourSaturation,
    /// Hue shift, `-1 ..= 1`.
    ColourHue,
    /// Gamma, `0.1 ..= 4`.
    ColourGamma,
}

impl EffectParam {
    pub fn name(self) -> &'static str {
        match self {
            EffectParam::Gain => "gain",
            EffectParam::Duck => "duck",
            EffectParam::Boost => "boost",
            EffectParam::CensorX => "box_x",
            EffectParam::CensorY => "box_y",
            EffectParam::CensorW => "box_w",
            EffectParam::CensorH => "box_h",
            EffectParam::ZoomScale => "zoom_scale",
            EffectParam::ZoomX => "zoom_cx",
            EffectParam::ZoomY => "zoom_cy",
            EffectParam::ColourBrightness => "brightness",
            EffectParam::ColourContrast => "contrast",
            EffectParam::ColourSaturation => "saturation",
            EffectParam::ColourHue => "hue",
            EffectParam::ColourGamma => "gamma",
        }
    }
}

impl std::str::FromStr for EffectParam {
    type Err = String;
    fn from_str(s: &str) -> Result<EffectParam, String> {
        let want = s.trim().to_ascii_lowercase();
        EffectKind::ALL
            .iter()
            .flat_map(|k| k.info().params.iter())
            .map(|p| p.param)
            .find(|p| p.name() == want)
            .ok_or_else(|| format!("unknown effect parameter {s:?}"))
    }
}

/// How a parameter is shown and limited.
#[derive(Debug, PartialEq)]
pub struct ParamInfo {
    pub param: EffectParam,
    pub label: &'static str,
    /// Inclusive limits of the stored (model) value.
    pub min: f64,
    pub max: f64,
    /// The value at which the effect does nothing.
    pub neutral: f64,
}

/// What the core, the engine's generic code and the inspector's generic code
/// know about a kind.
#[derive(Debug, PartialEq)]
pub struct KindInfo {
    pub kind: EffectKind,
    /// Stable machine name.
    pub name: &'static str,
    /// Menu label.
    pub label: &'static str,
    /// Can sit on audio clips and tracks.
    pub audio: bool,
    /// Can sit on video and overlay clips and tracks.
    pub video: bool,
    /// The animatable parameters.
    pub params: &'static [ParamInfo],
    /// A disabled effect is neutral by value (its parameters are set to
    /// their `neutral`), so toggling it never changes the engine's element
    /// structure. A kind that cannot do that sets `false` and the engine
    /// rebuilds the clip when it is toggled.
    pub bypass_by_value: bool,
}

impl KindInfo {
    pub fn param(&self, p: EffectParam) -> Option<&ParamInfo> {
        self.params.iter().find(|i| i.param == p)
    }
}

static GAIN_INFO: KindInfo = KindInfo {
    kind: EffectKind::Gain,
    name: "gain",
    label: "Gain",
    audio: true,
    video: false,
    params: &[ParamInfo {
        param: EffectParam::Gain,
        label: "Gain",
        min: 0.0,
        max: GAIN_MAX,
        neutral: 1.0,
    }],
    bypass_by_value: true,
};

static VOICE_CLEANUP_INFO: KindInfo = KindInfo {
    kind: EffectKind::VoiceCleanup,
    name: "voice_cleanup",
    label: "Voice cleanup",
    audio: true,
    video: false,
    // Everything is a choice, nothing animates.
    params: &[],
    // The bin's elements depend on the choices, so a toggle rebuilds the clip.
    bypass_by_value: false,
};

/// Strength of the noise suppression of [`EffectKind::VoiceCleanup`]
/// (`webrtcdsp`'s levels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoiseLevel {
    #[default]
    Off,
    Low,
    Moderate,
    High,
    VeryHigh,
}

impl NoiseLevel {
    pub const ALL: [NoiseLevel; 5] = [
        NoiseLevel::Off,
        NoiseLevel::Low,
        NoiseLevel::Moderate,
        NoiseLevel::High,
        NoiseLevel::VeryHigh,
    ];

    /// Stable machine name (`very_high`).
    pub fn name(self) -> &'static str {
        match self {
            NoiseLevel::Off => "off",
            NoiseLevel::Low => "low",
            NoiseLevel::Moderate => "moderate",
            NoiseLevel::High => "high",
            NoiseLevel::VeryHigh => "very_high",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            NoiseLevel::Off => "Off",
            NoiseLevel::Low => "Low",
            NoiseLevel::Moderate => "Moderate",
            NoiseLevel::High => "High",
            NoiseLevel::VeryHigh => "Very high",
        }
    }
}

/// Compressor preset of [`EffectKind::VoiceCleanup`] (`audiodynamic`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompressorPreset {
    #[default]
    Off,
    Gentle,
    Strong,
}

impl CompressorPreset {
    pub const ALL: [CompressorPreset; 3] = [
        CompressorPreset::Off,
        CompressorPreset::Gentle,
        CompressorPreset::Strong,
    ];

    pub fn name(self) -> &'static str {
        match self {
            CompressorPreset::Off => "off",
            CompressorPreset::Gentle => "gentle",
            CompressorPreset::Strong => "strong",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            CompressorPreset::Off => "Off",
            CompressorPreset::Gentle => "Gentle",
            CompressorPreset::Strong => "Strong",
        }
    }

    /// `(threshold, ratio)` of `audiodynamic mode=compressor`; the threshold
    /// is a linear sample level, a ratio below 1 compresses (0.5 is 2:1).
    pub fn settings(self) -> Option<(f64, f64)> {
        match self {
            CompressorPreset::Off => None,
            CompressorPreset::Gentle => Some((0.25, 0.6)),
            CompressorPreset::Strong => Some((0.12, 0.3)),
        }
    }
}

/// EQ preset of [`EffectKind::VoiceCleanup`] (`equalizer-10bands`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EqPreset {
    #[default]
    Flat,
    VoiceClarity,
    DeBoom,
}

impl EqPreset {
    pub const ALL: [EqPreset; 3] = [EqPreset::Flat, EqPreset::VoiceClarity, EqPreset::DeBoom];

    pub fn name(self) -> &'static str {
        match self {
            EqPreset::Flat => "flat",
            EqPreset::VoiceClarity => "voice_clarity",
            EqPreset::DeBoom => "de_boom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            EqPreset::Flat => "Flat",
            EqPreset::VoiceClarity => "Voice clarity",
            EqPreset::DeBoom => "De-boom",
        }
    }

    /// Gains in dB of the ten bands of `equalizer-10bands`
    /// (29, 59, 119, 237, 474, 947, 1889, 3770, 7523, 15011 Hz).
    ///
    /// - Voice clarity: rolls off rumble below 120 Hz, takes the mud out of
    ///   the low mids (237 and 474 Hz) and adds presence and air.
    /// - De-boom: cuts the proximity and room boom below 240 Hz, leaving
    ///   the rest alone.
    pub fn bands(self) -> [f64; 10] {
        match self {
            EqPreset::Flat => [0.0; 10],
            EqPreset::VoiceClarity => [-12.0, -9.0, -4.0, -2.0, -3.0, 0.0, 2.0, 4.0, 2.0, 1.0],
            EqPreset::DeBoom => [-12.0, -10.0, -7.0, -4.0, -1.5, 0.0, 0.0, 0.0, 0.0, 0.0],
        }
    }
}

/// Parameters of [`EffectKind::VoiceCleanup`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VoiceCleanupParams {
    pub noise: NoiseLevel,
    /// Expander that pushes the quiet parts (breath, room tone) down.
    pub gate: bool,
    pub compressor: CompressorPreset,
    pub eq: EqPreset,
}

impl VoiceCleanupParams {
    /// Does nothing: what "Add" in the inspector starts with.
    pub const NEUTRAL: VoiceCleanupParams = VoiceCleanupParams {
        noise: NoiseLevel::Off,
        gate: false,
        compressor: CompressorPreset::Off,
        eq: EqPreset::Flat,
    };

    /// The default chain of the one-click "Clean up voice" action.
    pub const CLEAN_UP: VoiceCleanupParams = VoiceCleanupParams {
        noise: NoiseLevel::Moderate,
        gate: false,
        compressor: CompressorPreset::Gentle,
        eq: EqPreset::VoiceClarity,
    };

    /// True if the chain has no stage (the effect passes audio through).
    pub fn is_neutral(&self) -> bool {
        *self == Self::NEUTRAL
    }
}

static DUCK_INFO: KindInfo = KindInfo {
    kind: EffectKind::Duck,
    name: "duck",
    label: "Duck under the mic",
    audio: true,
    video: false,
    // The generated envelope: a gain from silence to unity.
    params: &[ParamInfo {
        param: EffectParam::Duck,
        label: "Duck",
        min: 0.0,
        max: 1.0,
        neutral: 1.0,
    }],
    bypass_by_value: true,
};

static BOOST_INFO: KindInfo = KindInfo {
    kind: EffectKind::Boost,
    name: "boost",
    label: "Boost the voice-over",
    audio: true,
    video: false,
    // The generated envelope: a gain from unity up.
    params: &[ParamInfo {
        param: EffectParam::Boost,
        label: "Boost",
        min: 1.0,
        max: GAIN_MAX,
        neutral: 1.0,
    }],
    bypass_by_value: true,
};

/// Parameters of [`EffectKind::Gain`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GainParams {
    /// Linear (1.0 = unity), `0 ..= GAIN_MAX`. The UI shows dB. Used where the
    /// effect has no keys.
    pub gain: f64,
}

/// The typed parameters of an effect; the variant is the kind.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EffectParams {
    Gain(GainParams),
    Duck(DuckParams),
    Boost(BoostParams),
    VoiceCleanup(VoiceCleanupParams),
    Censor(CensorParams),
    Zoom(ZoomParams),
    Colour(ColourParams),
}

impl EffectParams {
    pub fn kind(&self) -> EffectKind {
        match self {
            EffectParams::Gain(_) => EffectKind::Gain,
            EffectParams::Duck(_) => EffectKind::Duck,
            EffectParams::Boost(_) => EffectKind::Boost,
            EffectParams::VoiceCleanup(_) => EffectKind::VoiceCleanup,
            EffectParams::Censor(_) => EffectKind::Censor,
            EffectParams::Zoom(_) => EffectKind::Zoom,
            EffectParams::Colour(_) => EffectKind::Colour,
        }
    }

    /// Checks the values against the kind's limits.
    pub fn validate(&self) -> Result<(), String> {
        match self {
            EffectParams::Gain(g) => {
                check_value(EffectKind::Gain, EffectParam::Gain, g.gain)?;
            }
            EffectParams::Duck(d) => d.validate()?,
            EffectParams::Boost(b) => b.validate()?,
            // Every combination of the closed choices is valid.
            EffectParams::VoiceCleanup(_) => {}
            EffectParams::Censor(c) => c.validate()?,
            EffectParams::Zoom(z) => z.validate()?,
            EffectParams::Colour(c) => c.validate()?,
        }
        Ok(())
    }

    /// The static value of a parameter; `None` if the kind has no such one.
    pub fn static_value(&self, param: EffectParam) -> Option<f64> {
        match (self, param) {
            (EffectParams::Gain(g), EffectParam::Gain) => Some(g.gain),
            // Where the envelope has no keys the track is not ducked.
            (EffectParams::Duck(_), EffectParam::Duck) => Some(1.0),
            // Where the envelope has no keys there is no voice-over.
            (EffectParams::Boost(_), EffectParam::Boost) => Some(1.0),
            (EffectParams::Censor(c), p) => c.rect_value(p),
            (EffectParams::Zoom(z), p) => z.value(p),
            (EffectParams::Colour(c), p) => c.value(p),
            _ => None,
        }
    }

    /// These params with one static value replaced; `None` if the kind has no
    /// such parameter.
    pub fn with_static_value(&self, param: EffectParam, value: f64) -> Option<EffectParams> {
        match (self, param) {
            (EffectParams::Gain(_), EffectParam::Gain) => {
                Some(EffectParams::Gain(GainParams { gain: value }))
            }
            // The level of a duck is not a static value (it comes from its
            // amount); there is nothing to set.
            (EffectParams::Censor(c), p) => c.with_rect_value(p, value).map(EffectParams::Censor),
            (EffectParams::Zoom(z), p) => z.with_value(p, value).map(EffectParams::Zoom),
            (EffectParams::Colour(c), p) => c.with_value(p, value).map(EffectParams::Colour),
            _ => None,
        }
    }
}

/// Checks `value` against the limits of `param` of `kind`.
pub fn check_value(kind: EffectKind, param: EffectParam, value: f64) -> Result<(), String> {
    let info = kind
        .info()
        .param(param)
        .ok_or_else(|| format!("{} has no parameter {}", kind.name(), param.name()))?;
    if value.is_finite() && (info.min..=info.max).contains(&value) {
        Ok(())
    } else {
        Err(format!(
            "{} {} must be between {} and {}",
            kind.name(),
            param.name(),
            info.min,
            info.max
        ))
    }
}

/// One keyframe: the value of a parameter at a time relative to the owner.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Key {
    pub at: Ns,
    pub value: f64,
}

/// The keys of one parameter. Sorted by `at`, strictly increasing, never
/// empty (a parameter without keys has no entry).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParamKeys {
    pub param: EffectParam,
    pub points: Vec<Key>,
}

/// An effect on a clip or a track.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub id: EffectId,
    pub owner: EffectOwner,
    pub enabled: bool,
    pub params: EffectParams,
    /// One entry per animated parameter, ordered by parameter.
    #[serde(default)]
    pub keys: Vec<ParamKeys>,
}

impl Effect {
    pub fn kind(&self) -> EffectKind {
        self.params.kind()
    }

    /// The keys of `param`, if it is animated.
    pub fn keys_of(&self, param: EffectParam) -> Option<&[Key]> {
        self.keys
            .iter()
            .find(|k| k.param == param)
            .map(|k| k.points.as_slice())
    }

    /// The value of `param` at `t` (relative to the owner): the keyed curve
    /// if there is one, else the static value. `None` for a parameter the
    /// kind does not have. Ignores `enabled`.
    pub fn value_at(&self, param: EffectParam, t: Ns) -> Option<f64> {
        let fixed = self.params.static_value(param)?;
        Some(match self.keys_of(param) {
            Some(k) => eval_keys(k, t).unwrap_or(fixed),
            None => fixed,
        })
    }

    /// Replaces the keys of `param` (empty removes the entry), keeping the
    /// list ordered by parameter.
    pub fn set_keys(&mut self, param: EffectParam, points: Vec<Key>) {
        self.keys.retain(|k| k.param != param);
        if !points.is_empty() {
            self.keys.push(ParamKeys { param, points });
            self.keys.sort_by_key(|k| k.param);
        }
    }

    /// The same effect seen through a window of its owner that starts at
    /// `offset` and is `len` long: keys are moved by `-offset` and clipped
    /// to `0 ..= len` ([`window_keys`]). What a split, a trim of the start
    /// and the clean-up after an end trim use.
    pub fn windowed(&self, offset: Ns, len: Ns) -> Effect {
        let mut e = self.clone();
        for k in &mut e.keys {
            k.points = window_keys(&k.points, offset, Ns::ZERO, len);
        }
        e.keys.retain(|k| !k.points.is_empty());
        if let EffectParams::Censor(c) = &mut e.params {
            // A censor's range moves with the window and is cut to it (empty
            // when it is outside; the caller drops such a censor).
            c.start = (c.start - offset).clamp(Ns::ZERO, len);
            c.end = (c.end - offset).clamp(Ns::ZERO, len);
        }
        e
    }
}

/// The curve of `keys` at `t`: linear between keys, held outside. `None`
/// for no keys.
pub fn eval_keys(keys: &[Key], t: Ns) -> Option<f64> {
    let first = keys.first()?;
    let last = keys.last()?;
    if t <= first.at {
        return Some(first.value);
    }
    if t >= last.at {
        return Some(last.value);
    }
    let i = keys.partition_point(|k| k.at <= t);
    let (a, b) = (keys[i - 1], keys[i]);
    let span = (b.at.0 - a.at.0) as f64;
    let f = (t.0 - a.at.0) as f64 / span;
    Some(a.value + (b.value - a.value) * f)
}

/// Moves `keys` by `-shift`, then keeps the part inside `lo ..= hi` without
/// changing the curve there: where keys fell outside, a key on the boundary
/// holds the curve's value; when all keys fell outside on one side, a single
/// key at `lo` holds the held value. Idempotent.
pub fn window_keys(keys: &[Key], shift: Ns, lo: Ns, hi: Ns) -> Vec<Key> {
    if keys.is_empty() {
        return Vec::new();
    }
    let moved: Vec<Key> = keys
        .iter()
        .map(|k| Key {
            at: k.at - shift,
            value: k.value,
        })
        .collect();
    let mut out: Vec<Key> = Vec::with_capacity(moved.len() + 2);
    let any_before = moved.iter().any(|k| k.at < lo);
    let any_after = moved.iter().any(|k| k.at > hi);
    if any_before && !moved.iter().any(|k| k.at == lo) {
        out.push(Key {
            at: lo,
            value: eval_keys(&moved, lo).unwrap_or(0.0),
        });
    }
    out.extend(moved.iter().copied().filter(|k| k.at >= lo && k.at <= hi));
    if any_after && !moved.iter().any(|k| k.at == hi) {
        out.push(Key {
            at: hi,
            value: eval_keys(&moved, hi).unwrap_or(0.0),
        });
    }
    if out.is_empty() {
        out.push(Key {
            at: lo,
            value: eval_keys(&moved, lo).unwrap_or(0.0),
        });
    }
    out
}

/// Why a key list is unusable, if it is: sorted, strictly increasing times
/// inside `0 ..= max_at` (`None`: no upper limit), values within the
/// parameter's limits, at most [`MAX_KEYS`] keys.
pub fn check_keys(
    kind: EffectKind,
    param: EffectParam,
    keys: &[Key],
    max_at: Option<Ns>,
) -> Result<(), String> {
    if keys.len() > MAX_KEYS {
        return Err(format!("at most {MAX_KEYS} keys per parameter"));
    }
    let mut prev: Option<Ns> = None;
    for k in keys {
        if !k.at.is_sane() || k.at < Ns::ZERO {
            return Err(format!("key time {} is out of range", k.at.0));
        }
        if let Some(m) = max_at
            && k.at > m
        {
            return Err(format!(
                "key at {} is after the end of its clip ({})",
                k.at.to_clock(),
                m.to_clock()
            ));
        }
        if prev.is_some_and(|p| p >= k.at) {
            return Err("keys must be at strictly increasing times".to_string());
        }
        prev = Some(k.at);
        check_value(kind, param, k.value)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(at: i64, value: f64) -> Key {
        Key { at: Ns(at), value }
    }

    #[test]
    fn eval_is_linear_and_held() {
        let keys = [k(10, 1.0), k(20, 3.0)];
        assert_eq!(eval_keys(&keys, Ns(0)), Some(1.0));
        assert_eq!(eval_keys(&keys, Ns(15)), Some(2.0));
        assert_eq!(eval_keys(&keys, Ns(99)), Some(3.0));
        assert_eq!(eval_keys(&[], Ns(0)), None);
    }

    #[test]
    fn window_keeps_the_curve() {
        let keys = [k(0, 0.0), k(100, 1.0)];
        // Window 50..150 shifted to 0..100: starts at 0.5, key at 50 (value 1).
        let w = window_keys(&keys, Ns(50), Ns(0), Ns(100));
        assert_eq!(w, vec![k(0, 0.5), k(50, 1.0)]);
        // Window 0..40: a boundary key at 40 holds 0.4.
        let w = window_keys(&keys, Ns(0), Ns(0), Ns(40));
        assert_eq!(w, vec![k(0, 0.0), k(40, 0.4)]);
        // Idempotent.
        assert_eq!(window_keys(&w, Ns(0), Ns(0), Ns(40)), w);
    }

    #[test]
    fn window_with_all_keys_outside_holds_one() {
        let keys = [k(100, 2.0), k(200, 3.0)];
        assert_eq!(window_keys(&keys, Ns(0), Ns(0), Ns(50)), vec![k(50, 2.0)]);
        let late = [k(0, 2.0), k(10, 3.0)];
        assert_eq!(window_keys(&late, Ns(100), Ns(0), Ns(50)), vec![k(0, 3.0)]);
    }

    #[test]
    fn json_shape_and_round_trip() {
        let mut e = Effect {
            id: EffectId(9),
            owner: EffectOwner::Clip(ClipId(3)),
            enabled: true,
            params: EffectParams::Gain(GainParams { gain: 0.5 }),
            keys: Vec::new(),
        };
        e.set_keys(EffectParam::Gain, vec![k(0, 1.0), k(5, 2.0)]);
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["params"]["kind"], "gain");
        assert_eq!(v["keys"][0]["param"], "gain");
        assert_eq!(v["owner"]["clip"], 3);
        let back: Effect = serde_json::from_value(v).unwrap();
        assert_eq!(back, e);
    }

    #[test]
    fn kind_names_parse_and_every_kind_is_registered() {
        for kind in EffectKind::ALL {
            assert_eq!(kind.info().kind, *kind);
            assert_eq!(kind.name().parse::<EffectKind>(), Ok(*kind));
            assert!(kind.default_params().validate().is_ok());
            assert_eq!(kind.default_params().kind(), *kind);
            for p in kind.info().params {
                assert_eq!(p.param.name().parse::<EffectParam>(), Ok(p.param));
                assert!(
                    check_value(*kind, p.param, p.neutral).is_ok(),
                    "neutral is in range"
                );
                // Every parameter has a static value.
                assert!(kind.default_params().static_value(p.param).is_some());
            }
        }
        assert!("nope".parse::<EffectKind>().is_err());
    }

    #[test]
    fn voice_cleanup_json_shape_and_presets() {
        let p = EffectParams::VoiceCleanup(VoiceCleanupParams::CLEAN_UP);
        let v = serde_json::to_value(p).unwrap();
        assert_eq!(v["kind"], "voice_cleanup");
        assert_eq!(v["noise"], "moderate");
        assert_eq!(v["gate"], false);
        assert_eq!(v["compressor"], "gentle");
        assert_eq!(v["eq"], "voice_clarity");
        assert_eq!(serde_json::from_value::<EffectParams>(v).unwrap(), p);
        let hi = serde_json::json!({"kind":"voice_cleanup","noise":"very_high","gate":true,
            "compressor":"strong","eq":"de_boom"});
        let q: EffectParams = serde_json::from_value(hi).unwrap();
        assert!(matches!(
            q,
            EffectParams::VoiceCleanup(VoiceCleanupParams {
                noise: NoiseLevel::VeryHigh,
                gate: true,
                compressor: CompressorPreset::Strong,
                eq: EqPreset::DeBoom
            })
        ));
        assert!(EffectKind::VoiceCleanup.default_params().validate().is_ok());
        assert!(VoiceCleanupParams::NEUTRAL.is_neutral());
        assert!(!VoiceCleanupParams::CLEAN_UP.is_neutral());
        assert_eq!(EqPreset::Flat.bands(), [0.0; 10]);
        for eq in EqPreset::ALL {
            assert!(eq.bands().iter().all(|g| (-24.0..=12.0).contains(g)));
        }
        for n in NoiseLevel::ALL {
            assert_eq!(
                serde_json::to_value(n).unwrap(),
                serde_json::Value::from(n.name())
            );
        }
    }

    #[test]
    fn value_at_falls_back_to_the_static_value() {
        let mut e = Effect {
            id: EffectId(1),
            owner: EffectOwner::Track(TrackId(1)),
            enabled: true,
            params: EffectParams::Gain(GainParams { gain: 0.5 }),
            keys: Vec::new(),
        };
        assert_eq!(e.value_at(EffectParam::Gain, Ns(7)), Some(0.5));
        e.set_keys(EffectParam::Gain, vec![k(0, 1.0), k(10, 2.0)]);
        assert_eq!(e.value_at(EffectParam::Gain, Ns(5)), Some(1.5));
        e.set_keys(EffectParam::Gain, Vec::new());
        assert!(e.keys.is_empty());
    }

    #[test]
    fn check_keys_rejects_bad_lists() {
        let g = EffectKind::Gain;
        let p = EffectParam::Gain;
        assert!(check_keys(g, p, &[k(0, 1.0), k(5, 2.0)], Some(Ns(5))).is_ok());
        assert!(check_keys(g, p, &[k(5, 1.0), k(5, 2.0)], None).is_err());
        assert!(check_keys(g, p, &[k(0, 9.0)], None).is_err());
        assert!(check_keys(g, p, &[k(0, f64::NAN)], None).is_err());
        assert!(check_keys(g, p, &[k(-1, 1.0)], None).is_err());
        assert!(check_keys(g, p, &[k(6, 1.0)], Some(Ns(5))).is_err());
    }
}
