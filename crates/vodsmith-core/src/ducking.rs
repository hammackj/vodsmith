//! Auto-ducking under the mic: the pure envelope
//! computation and the mapping of the mic's speech to the timeline.
//!
//! # Where the data lives (and why)
//! - The mic's speech regions are **source-time spans per recording**
//!   ([`SpeechSpans`], `Project::speech`), copied from the analysis cache by
//!   the app with `SetSpeech` when the analysis changes. The core cannot read
//!   the cache and the engine does not get the analysis, so the project is
//!   the one place both can see it.
//! - A `Duck` effect keeps its **generated keys** (`EffectParam::Duck`, a
//!   linear gain 0..=1 in timeline time). They are derived data, and they
//!   are regenerated inside the same command that changes the timeline
//!   ([`refresh_ducks`], called from the effect fix-up that runs once per
//!   top-level command). So a cut moves the envelope in the same undo
//!   step, undo restores the exact keys, nothing needs debouncing for
//!   timeline edits, and the renderer, the CLI and the API need no
//!   analysis access. Only an analysis change needs a command (`SetSpeech`),
//!   and that is rare.
//!
//! The envelope is [`envelope`], a pure function of speech regions and
//! parameters.
//!
//! # Boosting the game's voice-over
//! A `Boost` effect is the same machinery the other way up: it raises a
//! track (the Game track) while the game's own voice-over plays and the mic
//! is quiet. Its spans are `Project::voice_over` (source time per
//! recording, from the voice-over transcript of the Game stream, set with
//! `SetVoiceOver`), and its keys are regenerated with the ducks'.
//!
//! # The voice-over first
//! Each recording's voice-over is stored twice: `spans`, where the game
//! speaks and the mic is quiet, and `full`, every line of it, also where the
//! mic talks over it. A boost with [`BoostParams::over_mic`] follows `full`,
//! and a duck with [`DuckUnder::VoiceOver`] (on the Mic track) goes down
//! under `full`: together they put the game's dialogue in front of the mic
//! (the rough cut's "voice-over" option adds both).

use serde::{Deserialize, Serialize};

use crate::effect::{EffectParam, EffectParams, Key, window_keys};
use crate::gain::db_to_linear;
use crate::model::{AssetId, AudioRole, CutStatus, Project};
use crate::time::{Ns, Range};

/// The most keys a generated envelope may have. When the speech has more
/// regions than fit, the closest ones are merged until it does.
pub const MAX_DUCK_KEYS: usize = 4096;

/// Parameters of `EffectKind::Duck`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DuckParams {
    /// How far the track drops while the mic speaks, `-60 ..= 0` dB.
    pub amount_db: f64,
    /// Time to reach the ducked level, ending when the speech starts.
    pub attack: Ns,
    /// Time to come back up after the hold.
    pub release: Ns,
    /// How long the level stays down after the speech ends.
    pub hold: Ns,
    /// What it ducks under: the mic's speech (the default), or the game's
    /// voice-over (a duck on the Mic track).
    #[serde(default, skip_serializing_if = "DuckUnder::is_mic")]
    pub under: DuckUnder,
}

/// See [`DuckParams::under`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuckUnder {
    #[default]
    Mic,
    /// Every line of the game's voice-over (`SpeechSpans::full`).
    VoiceOver,
}

impl DuckUnder {
    fn is_mic(&self) -> bool {
        *self == DuckUnder::Mic
    }
}

impl DuckParams {
    pub const MIN_DB: f64 = -60.0;
    /// Shortest attack or release.
    pub const MIN_RAMP: Ns = Ns(1_000_000);
    /// Longest attack, release or hold.
    pub const MAX_TIME: Ns = Ns(10_000_000_000);

    /// The brief's defaults: -12 dB, attack 150 ms, release 400 ms, hold
    /// 300 ms.
    pub const DEFAULT: DuckParams = DuckParams {
        amount_db: -12.0,
        attack: Ns(150_000_000),
        release: Ns(400_000_000),
        hold: Ns(300_000_000),
        under: DuckUnder::Mic,
    };

    /// The mic under the game's voice-over: -12 dB, a quick attack, a
    /// slower release.
    pub const UNDER_VOICE_OVER: DuckParams = DuckParams {
        amount_db: -12.0,
        attack: Ns(200_000_000),
        release: Ns(600_000_000),
        hold: Ns(400_000_000),
        under: DuckUnder::VoiceOver,
    };

    pub fn validate(&self) -> Result<(), String> {
        if !self.amount_db.is_finite() || !(Self::MIN_DB..=0.0).contains(&self.amount_db) {
            return Err(format!(
                "duck amount must be between {} and 0 dB",
                Self::MIN_DB
            ));
        }
        for (name, v, min) in [
            ("attack", self.attack, Self::MIN_RAMP),
            ("release", self.release, Self::MIN_RAMP),
            ("hold", self.hold, Ns::ZERO),
        ] {
            if v < min || v > Self::MAX_TIME {
                return Err(format!(
                    "duck {name} must be between {} and {} ms",
                    min.0 / 1_000_000,
                    Self::MAX_TIME.0 / 1_000_000
                ));
            }
        }
        Ok(())
    }

    /// The ducked level as a linear gain.
    pub fn level(&self) -> f64 {
        db_to_linear(self.amount_db)
    }
}

impl Default for DuckParams {
    fn default() -> DuckParams {
        DuckParams::DEFAULT
    }
}

/// Parameters of `EffectKind::Boost`: how a track is raised while the game's
/// voice-over plays.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BoostParams {
    /// How far the track goes up during the voice-over, `0 ..= MAX_DB` dB.
    pub amount_db: f64,
    /// Time to reach the boosted level, ending when the voice-over starts.
    pub attack: Ns,
    /// Time to come back down after the hold.
    pub release: Ns,
    /// How long the level stays up after the voice-over ends.
    pub hold: Ns,
    /// Also while the mic talks over the voice-over (`SpeechSpans::full`),
    /// not only where the mic is quiet.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub over_mic: bool,
}

impl BoostParams {
    /// The most a boost may add: the gain limit of a `Gain` effect (4x), so
    /// a baked boost is still a valid gain.
    pub const MAX_DB: f64 = 12.0;

    /// +6 dB, attack 200 ms, release 600 ms, hold 400 ms.
    pub const DEFAULT: BoostParams = BoostParams {
        amount_db: 6.0,
        attack: Ns(200_000_000),
        release: Ns(600_000_000),
        hold: Ns(400_000_000),
        over_mic: false,
    };

    pub fn validate(&self) -> Result<(), String> {
        if !self.amount_db.is_finite() || !(0.0..=Self::MAX_DB).contains(&self.amount_db) {
            return Err(format!(
                "boost amount must be between 0 and {} dB",
                Self::MAX_DB
            ));
        }
        for (name, v, min) in [
            ("attack", self.attack, DuckParams::MIN_RAMP),
            ("release", self.release, DuckParams::MIN_RAMP),
            ("hold", self.hold, Ns::ZERO),
        ] {
            if v < min || v > DuckParams::MAX_TIME {
                return Err(format!(
                    "boost {name} must be between {} and {} ms",
                    min.0 / 1_000_000,
                    DuckParams::MAX_TIME.0 / 1_000_000
                ));
            }
        }
        Ok(())
    }

    /// The boosted level as a linear gain.
    pub fn level(&self) -> f64 {
        db_to_linear(self.amount_db)
    }

    /// The same shape as a duck, for [`shaped`].
    fn shape(&self) -> Shape {
        Shape {
            level: self.level(),
            attack: self.attack,
            hold: self.hold,
            release: self.release,
        }
    }
}

impl Default for BoostParams {
    fn default() -> BoostParams {
        BoostParams::DEFAULT
    }
}

/// The level and timing of a generated envelope (a duck or a boost).
#[derive(Clone, Copy)]
struct Shape {
    level: f64,
    attack: Ns,
    hold: Ns,
    release: Ns,
}

impl DuckParams {
    fn shape(&self) -> Shape {
        Shape {
            level: self.level(),
            attack: self.attack,
            hold: self.hold,
            release: self.release,
        }
    }
}

/// The mic's speech in one recording's source time (`Project::speech`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpeechSpans {
    pub asset: AssetId,
    /// The audio stream with the Mic role.
    pub stream: u32,
    /// Ascending, source time.
    pub spans: Vec<Range>,
    /// Voice-over only: every line, also where the mic talks over it
    /// (`spans` leaves those out). Empty: the same as `spans`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub full: Vec<Range>,
}

impl SpeechSpans {
    /// [`full`](Self::full), or `spans` when it is empty.
    pub fn full_or_spans(&self) -> &[Range] {
        if self.full.is_empty() {
            &self.spans
        } else {
            &self.full
        }
    }
}

/// Sorts `regions`, drops empty ones and joins those that touch or are
/// closer than `gap` (`next.start - prev.end < gap`).
fn merged(regions: &[Range], gap: Ns) -> Vec<Range> {
    let mut v: Vec<Range> = regions.iter().copied().filter(|r| !r.is_empty()).collect();
    v.sort_by_key(|r| (r.start, r.end));
    let mut out: Vec<Range> = Vec::with_capacity(v.len());
    for r in v {
        match out.last_mut() {
            Some(last) if r.start - last.end < gap || r.start <= last.end => {
                last.end = last.end.max(r.end);
            }
            _ => out.push(r),
        }
    }
    out
}

/// The ducking envelope for the mic speech `speech` (timeline time): gain
/// points, strictly increasing in time, starting at unity.
///
/// Each region goes down over `attack` so that the level is reached when the
/// speech starts, stays down for the speech plus `hold`, and comes back over
/// `release`. Regions too close for the level to come back up before the next
/// one has to go down again (closer than `attack + hold + release`) are
/// joined, so the music does not pump between words. Nothing before time 0
/// is kept (the curve there is cut without changing it). No speech gives no
/// points, i.e. unity.
pub fn envelope(speech: &[Range], p: &DuckParams) -> Vec<Key> {
    shaped(speech, p.shape())
}

/// The boost envelope for the voice-over `voice` (timeline time): the same
/// shape as [`envelope`], going up to the boosted level instead of down.
pub fn boost_envelope(voice: &[Range], p: &BoostParams) -> Vec<Key> {
    shaped(voice, p.shape())
}

fn shaped(speech: &[Range], p: Shape) -> Vec<Key> {
    let level = p.level;
    let mut gap = p.attack + p.hold + p.release;
    loop {
        let regions = merged(speech, gap);
        let mut keys: Vec<Key> = Vec::with_capacity(regions.len() * 4);
        let mut push = |at: Ns, value: f64| {
            if keys.last().is_none_or(|k| at > k.at) {
                keys.push(Key { at, value });
            }
        };
        for r in &regions {
            push(r.start - p.attack, 1.0);
            push(r.start, level);
            push(r.end + p.hold, level);
            push(r.end + p.hold + p.release, 1.0);
        }
        if keys.len() > MAX_DUCK_KEYS {
            gap = Ns(gap.0.saturating_mul(2).max(1_000_000_000));
            continue;
        }
        let Some(last) = keys.last().map(|k| k.at) else {
            return keys;
        };
        return window_keys(&keys, Ns::ZERO, Ns::ZERO, last);
    }
}

/// The mic's speech mapped to the timeline: for every media clip of a
/// recording with `Project::speech` on that recording's mic stream, the part
/// of each span its source window shows. Sorted and merged.
pub fn mic_speech_on_timeline(p: &Project) -> Vec<Range> {
    on_timeline(p, &p.speech, |s| &s.spans)
}

/// The game's voice-over (`Project::voice_over`) mapped to the timeline the
/// same way, through the clips of each recording's game stream, plus the
/// cuts kept as voice-over ([`kept_voice_over_on_timeline`]).
pub fn voice_over_on_timeline(p: &Project) -> Vec<Range> {
    with_kept(p, on_timeline(p, &p.voice_over, |s| &s.spans))
}

/// Every line of the voice-over on the timeline, also where the mic talks
/// over it ([`SpeechSpans::full`]), plus the cuts kept as voice-over.
pub fn full_voice_over_on_timeline(p: &Project) -> Vec<Range> {
    with_kept(p, on_timeline(p, &p.voice_over, SpeechSpans::full_or_spans))
}

/// Where the suggested cuts kept as voice-over (`CutStatus::VoiceOver`) are
/// on the timeline: the user marked them in review, so they count whether
/// or not the transcript heard anything there. Mapped through the clips of
/// the recording's Game-role stream (else where the cut lands, through its
/// video). Sorted and merged.
pub fn kept_voice_over_on_timeline(p: &Project) -> Vec<Range> {
    let mut by_stream: Vec<SpeechSpans> = Vec::new();
    let mut out: Vec<Range> = Vec::new();
    for c in p
        .suggested_cuts
        .iter()
        .filter(|c| c.status == CutStatus::VoiceOver)
    {
        let game = p.asset(c.source.asset).and_then(|a| {
            a.audio
                .iter()
                .find(|s| s.role == AudioRole::Game)
                .map(|s| s.index)
        });
        match game {
            Some(stream) => by_stream.push(SpeechSpans {
                asset: c.source.asset,
                stream,
                spans: vec![c.source.range],
                full: Vec::new(),
            }),
            None => out.extend(p.cut_timeline_ranges(c)),
        }
    }
    out.extend(on_timeline(p, &by_stream, |s| &s.spans));
    merged(&out, Ns::ZERO)
}

fn has_kept(p: &Project) -> bool {
    p.suggested_cuts
        .iter()
        .any(|c| c.status == CutStatus::VoiceOver)
}

fn with_kept(p: &Project, mut found: Vec<Range>) -> Vec<Range> {
    if !has_kept(p) {
        return found;
    }
    found.extend(kept_voice_over_on_timeline(p));
    merged(&found, Ns::ZERO)
}

fn on_timeline(
    p: &Project,
    list: &[SpeechSpans],
    pick: impl Fn(&SpeechSpans) -> &[Range],
) -> Vec<Range> {
    let mut out = Vec::new();
    for s in list {
        for c in p
            .clips
            .iter()
            .filter(|c| !c.is_title() && c.asset == s.asset && c.stream_index == Some(s.stream))
        {
            let window = c.source_range().range;
            for span in pick(s) {
                let Some(vis) = span.intersect(window) else {
                    continue;
                };
                if vis.is_empty() {
                    continue;
                }
                out.push(c.source_span_to_timeline(vis));
            }
        }
    }
    merged(&out, Ns::ZERO)
}

/// The envelope a `Duck` with `p` has over the project's timeline now.
pub fn envelope_for(project: &Project, p: &DuckParams) -> Vec<Key> {
    let under = match p.under {
        DuckUnder::Mic => mic_speech_on_timeline(project),
        DuckUnder::VoiceOver => full_voice_over_on_timeline(project),
    };
    envelope(&under, p)
}

/// The envelope a `Boost` with `p` has over the project's timeline now.
pub fn boost_envelope_for(project: &Project, p: &BoostParams) -> Vec<Key> {
    let voice = if p.over_mic {
        full_voice_over_on_timeline(project)
    } else {
        voice_over_on_timeline(project)
    };
    boost_envelope(&voice, p)
}

/// Regenerates the keys of every `Duck` effect from the project's speech (or,
/// under the voice-over, its voice-over) and of every `Boost` effect from its
/// voice-over. Without `Project::speech`, a mic duck's keys are left alone
/// (nothing is known, so nothing is discarded); the voice-over is always
/// known (none found and no cut kept as voice-over is none). Returns true if
/// any keys changed.
pub fn refresh_ducks(p: &mut Project) -> bool {
    /// Which spans an effect follows.
    #[derive(Clone, Copy, PartialEq)]
    enum Source {
        Speech,
        Voice,
        FullVoice,
    }
    let source = |e: &EffectParams| match e {
        EffectParams::Duck(d) if d.under == DuckUnder::Mic => Some(Source::Speech),
        EffectParams::Duck(_) => Some(Source::FullVoice),
        EffectParams::Boost(b) if b.over_mic => Some(Source::FullVoice),
        EffectParams::Boost(_) => Some(Source::Voice),
        _ => None,
    };
    let known = |src: Source| match src {
        Source::Speech => !p.speech.is_empty(),
        // The voice-over is the project's own (found, or cuts kept as
        // voice-over), so an empty one is known: none (undoing the last
        // "Keep as voice-over" clears the boost).
        Source::Voice | Source::FullVoice => true,
    };
    let wanted: Vec<Source> = p
        .effects
        .iter()
        .filter_map(|e| source(&e.params))
        .filter(|s| known(*s))
        .collect();
    if wanted.is_empty() {
        return false;
    }
    let get = |src: Source| -> Vec<Range> {
        if !wanted.contains(&src) {
            return Vec::new();
        }
        match src {
            Source::Speech => mic_speech_on_timeline(p),
            Source::Voice => voice_over_on_timeline(p),
            Source::FullVoice => full_voice_over_on_timeline(p),
        }
    };
    let (speech, voice, full) = (
        get(Source::Speech),
        get(Source::Voice),
        get(Source::FullVoice),
    );
    let mut changed = false;
    for e in &mut p.effects {
        let Some(src) = source(&e.params).filter(|s| wanted.contains(s)) else {
            continue;
        };
        let spans = match src {
            Source::Speech => &speech,
            Source::Voice => &voice,
            Source::FullVoice => &full,
        };
        let (param, keys) = match e.params {
            EffectParams::Duck(d) => (EffectParam::Duck, envelope(spans, &d)),
            EffectParams::Boost(b) => (EffectParam::Boost, boost_envelope(spans, &b)),
            _ => continue,
        };
        if e.keys_of(param) != Some(keys.as_slice())
            && !(keys.is_empty() && e.keys_of(param).is_none())
        {
            e.set_keys(param, keys);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: f64) -> Ns {
        Ns::from_secs_f64(v)
    }

    fn r(a: f64, b: f64) -> Range {
        Range::new(s(a), s(b))
    }

    fn at(keys: &[Key], t: f64) -> f64 {
        crate::effect::eval_keys(keys, s(t)).unwrap()
    }

    fn params() -> DuckParams {
        DuckParams {
            amount_db: -12.0,
            attack: s(0.2),
            release: s(0.5),
            hold: s(0.3),
            under: DuckUnder::Mic,
        }
    }

    #[test]
    fn no_speech_is_no_keys() {
        assert!(envelope(&[], &params()).is_empty());
        assert!(envelope(&[r(3.0, 3.0)], &params()).is_empty());
    }

    #[test]
    fn one_region_attacks_holds_and_releases() {
        let p = params();
        let k = envelope(&[r(10.0, 12.0)], &p);
        let lvl = p.level();
        assert_eq!(k.len(), 4);
        assert_eq!(
            k[0],
            Key {
                at: s(9.8),
                value: 1.0
            }
        );
        assert_eq!(
            k[1],
            Key {
                at: s(10.0),
                value: lvl
            }
        );
        assert_eq!(
            k[2],
            Key {
                at: s(12.3),
                value: lvl
            }
        );
        assert_eq!(
            k[3],
            Key {
                at: s(12.8),
                value: 1.0
            }
        );
        assert!((at(&k, 5.0) - 1.0).abs() < 1e-12, "before: unity");
        assert!((at(&k, 9.9) - (1.0 + lvl) / 2.0).abs() < 1e-9, "mid attack");
        assert!((at(&k, 11.0) - lvl).abs() < 1e-12, "during speech");
        assert!((at(&k, 12.2) - lvl).abs() < 1e-12, "during hold");
        assert!(
            (at(&k, 12.55) - (1.0 + lvl) / 2.0).abs() < 1e-9,
            "mid release"
        );
        assert!((at(&k, 20.0) - 1.0).abs() < 1e-12, "after: unity");
        assert!((lvl - 0.2512).abs() < 1e-3, "-12 dB is about 0.251");
    }

    #[test]
    fn close_regions_merge_and_far_ones_do_not() {
        let p = params(); // gap threshold 1.0 s
        // 0.9 s apart: one dip.
        let k = envelope(&[r(10.0, 11.0), r(11.9, 13.0)], &p);
        assert_eq!(k.len(), 4);
        assert!(
            (at(&k, 11.5) - p.level()).abs() < 1e-12,
            "stays down between"
        );
        // 1.5 s apart: it comes back to unity in between.
        let k = envelope(&[r(10.0, 11.0), r(12.5, 13.0)], &p);
        assert_eq!(k.len(), 8);
        assert!((at(&k, 11.9) - 1.0).abs() < 1e-12);
        // Unsorted and overlapping input gives the same as sorted.
        assert_eq!(
            envelope(&[r(12.5, 13.0), r(10.0, 11.0), r(10.5, 10.7)], &p),
            k
        );
    }

    #[test]
    fn keys_are_strictly_increasing_and_never_before_zero() {
        let p = params();
        // Speech right at the start: the attack would start before 0.
        let k = envelope(&[r(0.05, 1.0), r(2.0, 3.0)], &p);
        assert!(k[0].at >= Ns::ZERO);
        assert!(k.windows(2).all(|w| w[0].at < w[1].at));
        // The curve over 0.. is the same as the uncut one: 0.05 s is a quarter
        // into the 0.2 s attack, which started at -0.15 s.
        assert!((at(&k, 0.0) - (1.0 + (p.level() - 1.0) * 0.75)).abs() < 1e-9);
        // Release ending exactly when the next attack starts keeps increasing.
        let k = envelope(
            &[r(0.0, 1.0), r(1.0 + 0.3 + 0.5 + 0.2, 4.0)],
            &DuckParams {
                amount_db: -6.0,
                ..p
            },
        );
        assert!(k.windows(2).all(|w| w[0].at < w[1].at));
    }

    #[test]
    fn too_many_regions_are_merged_to_fit() {
        let speech: Vec<Range> = (0..3000)
            .map(|i| r(i as f64 * 5.0, i as f64 * 5.0 + 1.0))
            .collect();
        let k = envelope(&speech, &params());
        assert!(!k.is_empty() && k.len() <= MAX_DUCK_KEYS);
        assert!(k.windows(2).all(|w| w[0].at < w[1].at));
    }

    #[test]
    fn a_boost_goes_up_over_the_voice_over_and_back() {
        let p = BoostParams {
            amount_db: 6.0,
            attack: s(0.2),
            release: s(0.5),
            hold: s(0.3),
            over_mic: false,
        };
        let k = boost_envelope(&[r(10.0, 12.0)], &p);
        assert_eq!(k.len(), 4);
        assert!((p.level() - 1.995).abs() < 1e-2, "+6 dB is about 2x");
        assert!((at(&k, 5.0) - 1.0).abs() < 1e-12, "before: unity");
        assert!((at(&k, 11.0) - p.level()).abs() < 1e-12, "during: boosted");
        assert!((at(&k, 20.0) - 1.0).abs() < 1e-12, "after: unity");
        assert!(BoostParams::DEFAULT.validate().is_ok());
        for bad in [-1.0, 12.5, f64::NAN] {
            let b = BoostParams {
                amount_db: bad,
                ..BoostParams::DEFAULT
            };
            assert!(b.validate().is_err(), "{bad}");
        }
        // The most it may add is still a valid gain once baked.
        assert!(
            BoostParams {
                amount_db: BoostParams::MAX_DB,
                ..BoostParams::DEFAULT
            }
            .level()
                <= crate::effect::GAIN_MAX
        );
    }

    #[test]
    fn params_are_validated() {
        assert!(DuckParams::DEFAULT.validate().is_ok());
        for bad in [
            DuckParams {
                amount_db: 3.0,
                ..DuckParams::DEFAULT
            },
            DuckParams {
                amount_db: -90.0,
                ..DuckParams::DEFAULT
            },
            DuckParams {
                amount_db: f64::NAN,
                ..DuckParams::DEFAULT
            },
            DuckParams {
                attack: Ns::ZERO,
                ..DuckParams::DEFAULT
            },
            DuckParams {
                release: Ns(-1),
                ..DuckParams::DEFAULT
            },
            DuckParams {
                hold: s(11.0),
                ..DuckParams::DEFAULT
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
    }
}
