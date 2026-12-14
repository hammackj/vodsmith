//! Dead-air scorer.
//!
//! Combines the per-asset signals already in the analysis cache on a fixed
//! grid (default 0.5 s):
//!
//! | signal            | source                                   | weight |
//! |-------------------|------------------------------------------|--------|
//! | mic silent        | `silence` on the Mic stream              | 0.25   |
//! | low game audio    | `silence` on the Game stream             | 0.20   |
//! | low visual change | `activity` low-activity ranges           | 0.25   |
//! | loading-like      | `activity` static (near-uniform) ranges  | 0.10   |
//! | no game events    | complement of event spans (+- margin)    | 0.10   |
//! | no speech         | complement of transcript words (+- pad)  | 0.10   |
//!
//! Each signal gives, per cell, the fraction of the cell it calls "dead"
//! (0..1). A signal whose source is missing (no log attached, no transcript,
//! no proxy yet) is skipped and the remaining weights are renormalised; fewer
//! than [`DeadAirParams::min_signals`] present signals yields no candidates,
//! so a lone mic-silence track never proposes cuts by itself. The score is the
//! weighted mean (the loading signal only counts in cells where it fires, so
//! a recording without loading screens is not penalised). Runs of cells at or above the threshold (gaps up to
//! [`DeadAirParams::bridge`] are bridged) that last at least
//! [`DeadAirParams::min_cut`] become candidates, padded inward by
//! [`DeadAirParams::pad`] so cuts do not clip speech.
//!
//! **Long quiet**: a narrated video's dead air is often a long
//! stretch where the narrator says nothing while the game goes on (sorting
//! bags in town with the zone music playing), which the three-signal rule
//! never proposes. So any run of at least [`DeadAirParams::long_quiet`]
//! where the mic is silent and nothing is transcribed (both, when both are
//! there) is a candidate too, at [`LONG_QUIET_CONFIDENCE`], unless a
//! dead-air candidate covers it already.
//!
//! **Quiet ends** (the dead space before the first words of a recording and
//! after the last): no talking from the very start (or to the very end) for
//! at least [`DeadAirParams::edge_quiet`] is a candidate, shorter than any
//! other cut since nothing is lost there, and not padded at the recording's
//! edge.
//!
//! Speech is the transcript's words *where the mic is not silent*: Whisper
//! can spread a sentence over the silence before it ("Hello and welcome"
//! from 0:00 to 0:21 when the talking starts at 0:07), and those word times
//! must not keep the silence.
//!
//! The scorer itself ([`score_candidates`]) is pure and deterministic. Results
//! are stored in the cache as `ArtifactKind::DeadAir` (decision Q4), never in
//! the project; they reach the project only through the rough-cut command.
//! All times are source time of the asset, integer nanoseconds.

use serde::{Deserialize, Serialize};
use vodsmith_core::time::{Ns, Range};

use crate::activity::{ActivityParams, ActivityResult};
use crate::cache::{Artifact, ArtifactKind, ArtifactStatus, CacheDb, params_hash};
use crate::error::Result;
use crate::jobs::{AssetKey, Job, JobCtx, JobError, JobKind, Resource};
use crate::logevents::MappedEvent;
use crate::silence::{SilenceParams, SilenceResult};
use crate::transcript::Transcript;

const NS_PER_SEC: i64 = 1_000_000_000;

/// The signals, in the order they are reported in a reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Signal {
    MicSilent,
    GameQuiet,
    VisualLow,
    Loading,
    NoEvents,
    NoSpeech,
}

const SIGNALS: [Signal; 6] = [
    Signal::MicSilent,
    Signal::GameQuiet,
    Signal::VisualLow,
    Signal::Loading,
    Signal::NoEvents,
    Signal::NoSpeech,
];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeadAirWeights {
    pub mic_silent: f32,
    pub game_quiet: f32,
    pub visual_low: f32,
    pub loading: f32,
    pub no_events: f32,
    pub no_speech: f32,
}

impl Default for DeadAirWeights {
    fn default() -> Self {
        DeadAirWeights {
            mic_silent: 0.25,
            game_quiet: 0.20,
            visual_low: 0.25,
            loading: 0.10,
            no_events: 0.10,
            no_speech: 0.10,
        }
    }
}

impl DeadAirWeights {
    fn get(&self, s: Signal) -> f32 {
        match s {
            Signal::MicSilent => self.mic_silent,
            Signal::GameQuiet => self.game_quiet,
            Signal::VisualLow => self.visual_low,
            Signal::Loading => self.loading,
            Signal::NoEvents => self.no_events,
            Signal::NoSpeech => self.no_speech,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DeadAirParams {
    pub weights: DeadAirWeights,
    /// Grid cell length.
    pub grid: Ns,
    /// Minimum weighted score for a cell to count as dead air.
    pub threshold: f32,
    /// Shortest run (before padding) that becomes a candidate.
    pub min_cut: Ns,
    /// Candidates shrink by this much at both ends.
    pub pad: Ns,
    /// Dead runs separated by at most this are joined.
    pub bridge: Ns,
    /// A game event (or span) counts as activity this far around it.
    pub event_margin: Ns,
    /// A transcript word counts as speech this far around it.
    pub speech_margin: Ns,
    /// Fewer present signals than this produces no candidates.
    pub min_signals: usize,
    /// No talking (mic silent, no transcript words) at least this long is a
    /// candidate whatever the game does; zero turns that off.
    pub long_quiet: Ns,
    /// No talking from the start of the recording, or to its end, at least
    /// this long is a candidate; zero turns that off.
    pub edge_quiet: Ns,
}

/// The confidence of a quiet-end candidate.
pub const EDGE_QUIET_CONFIDENCE: f32 = 0.8;

/// The confidence of a long-quiet candidate: below dead air proper, so the
/// user sees it is "only" silence.
pub const LONG_QUIET_CONFIDENCE: f32 = 0.6;

impl Default for DeadAirParams {
    /// Threshold 0.75: with mic, game and visual present, any two of them
    /// (at most 0.71 renormalised) fall short, so all three must agree. A
    /// silent narrator over a dark but busy fight (game audio playing) was
    /// the false positive that moved this up from 0.7 on the real recording.
    fn default() -> Self {
        DeadAirParams {
            weights: DeadAirWeights::default(),
            grid: Ns(NS_PER_SEC / 2),
            threshold: 0.75,
            min_cut: Ns(8 * NS_PER_SEC),
            pad: Ns(NS_PER_SEC / 2),
            bridge: Ns(NS_PER_SEC),
            event_margin: Ns(3 * NS_PER_SEC),
            speech_margin: Ns(NS_PER_SEC),
            min_signals: 2,
            long_quiet: Ns(60 * NS_PER_SEC),
            edge_quiet: Ns(2 * NS_PER_SEC),
        }
    }
}

impl DeadAirParams {
    pub fn hash(&self) -> String {
        let w = &self.weights;
        params_hash(&[
            "deadair-v4",
            &w.mic_silent.to_string(),
            &w.game_quiet.to_string(),
            &w.visual_low.to_string(),
            &w.loading.to_string(),
            &w.no_events.to_string(),
            &w.no_speech.to_string(),
            &self.grid.0.to_string(),
            &self.threshold.to_string(),
            &self.min_cut.0.to_string(),
            &self.pad.0.to_string(),
            &self.bridge.0.to_string(),
            &self.event_margin.0.to_string(),
            &self.speech_margin.0.to_string(),
            &self.min_signals.to_string(),
            &self.long_quiet.0.to_string(),
            &self.edge_quiet.0.to_string(),
        ])
    }
}

/// Per-asset signals in source time. `None` means "not available" and the
/// signal is skipped; `Some(vec![])` means "available, and nothing found".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeadAirInputs {
    pub duration: Ns,
    /// Mic stream silent ranges.
    pub mic_silent: Option<Vec<Range>>,
    /// Game stream low-activity ranges.
    pub game_quiet: Option<Vec<Range>>,
    /// Video low-activity ranges.
    pub visual_low: Option<Vec<Range>>,
    /// Video near-uniform (dark / white / flat) ranges: loading screens.
    pub loading: Option<Vec<Range>>,
    /// Spans where game events happen (instants are zero-length at `start`).
    pub events: Option<Vec<Range>>,
    /// Spans where words are spoken.
    pub speech: Option<Vec<Range>>,
}

impl DeadAirInputs {
    fn slot(&self, s: Signal) -> Option<&Vec<Range>> {
        match s {
            Signal::MicSilent => &self.mic_silent,
            Signal::GameQuiet => &self.game_quiet,
            Signal::VisualLow => &self.visual_low,
            Signal::Loading => &self.loading,
            Signal::NoEvents => &self.events,
            Signal::NoSpeech => &self.speech,
        }
        .as_ref()
    }

    /// Number of signals available.
    pub fn present(&self) -> usize {
        SIGNALS.iter().filter(|s| self.slot(**s).is_some()).count()
    }

    /// Content hash, so a cached result is reused only for identical inputs.
    pub fn fingerprint(&self) -> String {
        let mut parts = vec![self.duration.0.to_string()];
        for s in SIGNALS {
            match self.slot(s) {
                None => parts.push("-".into()),
                Some(v) => {
                    let mut t = String::with_capacity(v.len() * 20);
                    for r in v {
                        t.push_str(&format!("{}:{},", r.start.0, r.end.0));
                    }
                    parts.push(t);
                }
            }
        }
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        params_hash(&refs)
    }

    /// Cache key parameters of the stored result.
    pub fn result_hash(&self, p: &DeadAirParams) -> String {
        params_hash(&[&p.hash(), &self.fingerprint()])
    }
}

/// A proposed cut of dead air, in the asset's source time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeadAirCandidate {
    pub range: Range,
    /// Mean score over the run, `threshold..=1`.
    pub confidence: f32,
    /// e.g. "mic silent 42 s, low game audio 30 s, loading screen 10 s".
    pub reason: String,
}

/// Fraction (0..1) of each grid cell covered by `ranges`; cells past
/// `duration` do not exist. Overlapping ranges are clamped to full coverage.
fn coverage(ranges: &[Range], cells: usize, grid: i64, margin: i64) -> Vec<f32> {
    let mut acc = vec![0i64; cells];
    for r in ranges {
        let a = (r.start.0 - margin).max(0);
        let b = (r.end.0.max(r.start.0) + margin).min(cells as i64 * grid);
        if b <= a {
            continue;
        }
        for c in (a / grid)..=((b - 1) / grid).min(cells as i64 - 1) {
            let lo = a.max(c * grid);
            let hi = b.min((c + 1) * grid);
            acc[c as usize] += (hi - lo).max(0);
        }
    }
    acc.into_iter()
        .map(|v| (v as f64 / grid as f64).min(1.0) as f32)
        .collect()
}

fn secs_text(ns: f64) -> String {
    format!("{} s", ns.round() as i64)
}

/// Pure scorer: signals in, candidates out (ascending, non-overlapping).
pub fn score_candidates(inputs: &DeadAirInputs, p: &DeadAirParams) -> Vec<DeadAirCandidate> {
    let grid = p.grid.0.max(1);
    if inputs.duration.0 <= 0 || inputs.present() < p.min_signals.max(1) {
        return Vec::new();
    }
    let cells = ((inputs.duration.0 + grid - 1) / grid) as usize;

    // Per present signal: its weight and per-cell "dead" fraction.
    let mut sigs: Vec<(Signal, f32, Vec<f32>)> = Vec::new();
    for s in SIGNALS {
        let Some(ranges) = inputs.slot(s) else {
            continue;
        };
        let w = p.weights.get(s);
        if w <= 0.0 {
            continue;
        }
        let vals = match s {
            Signal::NoEvents | Signal::NoSpeech => {
                let margin = if s == Signal::NoEvents {
                    p.event_margin.0
                } else {
                    p.speech_margin.0
                };
                coverage(ranges, cells, grid, margin)
                    .into_iter()
                    .map(|c| 1.0 - c)
                    .collect()
            }
            _ => coverage(ranges, cells, grid, 0),
        };
        sigs.push((s, w, vals));
    }
    if sigs.len() < p.min_signals.max(1) {
        return Vec::new();
    }
    // Loading is evidence *for* dead air only: a cell with no loading screen
    // is not counted against it, so its weight joins the denominator only
    // where it fires.
    let score: Vec<f32> = (0..cells)
        .map(|i| {
            let (mut num, mut den) = (0.0, 0.0);
            for (s, w, v) in &sigs {
                if *s == Signal::Loading && v[i] <= 0.0 {
                    continue;
                }
                num += w * v[i];
                den += w;
            }
            if den > 0.0 { num / den } else { 0.0 }
        })
        .collect();

    // Runs at or above the threshold, bridging short gaps.
    let bridge_cells = (p.bridge.0 / grid) as usize;
    let mut runs: Vec<(usize, usize)> = Vec::new(); // inclusive cell indices
    let mut i = 0;
    while i < cells {
        if score[i] < p.threshold {
            i += 1;
            continue;
        }
        let start = i;
        let mut end = i;
        let mut j = i + 1;
        while j < cells {
            if score[j] >= p.threshold {
                end = j;
                j += 1;
            } else if let Some(k) =
                (j..cells.min(j + bridge_cells + 1)).find(|&k| score[k] >= p.threshold)
            {
                end = k;
                j = k + 1;
            } else {
                break;
            }
        }
        runs.push((start, end));
        i = end + 1;
    }

    let mut out = Vec::new();
    for (a, b) in runs {
        let start = a as i64 * grid;
        let end = ((b as i64 + 1) * grid).min(inputs.duration.0);
        if end - start < p.min_cut.0 {
            continue;
        }
        let (ps, pe) = padded(start, end, inputs.duration.0, p.pad.0);
        if pe <= ps {
            continue;
        }
        let n = (b - a + 1) as f32;
        let confidence = (score[a..=b].iter().sum::<f32>() / n).clamp(0.0, 1.0);
        // Every signal's coverage of the run, as a phrase.
        let phrase = |s: &Signal, covered: f32| {
            let secs = covered as f64 * grid as f64 / NS_PER_SEC as f64;
            match s {
                Signal::MicSilent => format!("mic silent {}", secs_text(secs)),
                Signal::GameQuiet => format!("low game audio {}", secs_text(secs)),
                Signal::VisualLow => format!("low visual activity {}", secs_text(secs)),
                Signal::Loading => format!("loading screen {}", secs_text(secs)),
                Signal::NoEvents => "no game events".to_string(),
                Signal::NoSpeech => "no speech".to_string(),
            }
        };
        let cov: Vec<(&Signal, f32)> = sigs
            .iter()
            .map(|(s, _, v)| (s, v[a..=b].iter().sum::<f32>()))
            .collect();
        let mut parts: Vec<String> = cov
            .iter()
            .filter(|(_, covered)| covered / n >= 0.5)
            .map(|(s, covered)| phrase(s, *covered))
            .collect();
        if parts.is_empty() {
            // No single signal dominates the run: name the strongest ones
            // with how much of the run they cover, so the reason is never
            // empty.
            let mut top: Vec<&(&Signal, f32)> = cov.iter().filter(|(_, c)| *c > 0.0).collect();
            top.sort_by(|x, y| y.1.total_cmp(&x.1));
            parts = top
                .into_iter()
                .take(2)
                .map(|(s, covered)| {
                    format!(
                        "{} ({:.0}% of the run)",
                        phrase(s, *covered),
                        100.0 * covered / n
                    )
                })
                .collect();
        }
        if parts.is_empty() {
            parts.push(format!("dead-air score {confidence:.2}"));
        }
        out.push(DeadAirCandidate {
            range: Range::new(Ns(ps), Ns(pe)),
            confidence,
            reason: parts.join(", "),
        });
    }
    let quiet: Vec<DeadAirCandidate> = long_quiet(&sigs, cells, grid, inputs.duration.0, p)
        .into_iter()
        .filter(|q| !out.iter().any(|c| c.range.overlaps(q.range)))
        .collect();
    out.extend(quiet);
    let ends: Vec<DeadAirCandidate> = edge_quiet(&sigs, cells, grid, inputs.duration.0, p)
        .into_iter()
        .filter(|q| !out.iter().any(|c| c.range.overlaps(q.range)))
        .collect();
    out.extend(ends);
    out.sort_by_key(|c| c.range.start);
    out
}

/// `a..b` shrunk by `pad` at both ends, except at the recording's own start
/// and end: nothing there to keep a margin for.
fn padded(a: i64, b: i64, duration: i64, pad: i64) -> (i64, i64) {
    (
        if a <= 0 { 0 } else { a + pad },
        if b >= duration { duration } else { b - pad },
    )
}

/// The cells with no talking: the mic silent and no transcript words
/// (whichever of the two is there; neither: none).
fn talk_signals(sigs: &[(Signal, f32, Vec<f32>)]) -> Vec<&Vec<f32>> {
    sigs.iter()
        .filter(|(s, _, _)| matches!(s, Signal::MicSilent | Signal::NoSpeech))
        .map(|(_, _, v)| v)
        .collect()
}

/// The quiet before the first words and after the last, when at least
/// `p.edge_quiet`: padded only on the side of the talking.
fn edge_quiet(
    sigs: &[(Signal, f32, Vec<f32>)],
    cells: usize,
    grid: i64,
    duration: i64,
    p: &DeadAirParams,
) -> Vec<DeadAirCandidate> {
    let talk = talk_signals(sigs);
    if p.edge_quiet.0 <= 0 || talk.is_empty() || cells == 0 {
        return Vec::new();
    }
    let quiet = |i: usize| talk.iter().all(|v| v[i] >= 0.9);
    let lead = (0..cells).take_while(|&i| quiet(i)).count();
    if lead == cells {
        // No talking at all: the long-quiet rule's business.
        return Vec::new();
    }
    let tail = (0..cells).rev().take_while(|&i| quiet(i)).count();
    let mut out = Vec::new();
    let lead_end = (lead as i64 * grid).min(duration);
    if lead_end >= p.edge_quiet.0 && lead_end - p.pad.0 > 0 {
        out.push(DeadAirCandidate {
            range: Range::new(Ns(0), Ns(lead_end - p.pad.0)),
            confidence: EDGE_QUIET_CONFIDENCE,
            reason: format!(
                "no talking before the first words ({})",
                minutes_text(lead_end)
            ),
        });
    }
    let tail_start = (cells - tail) as i64 * grid;
    if duration - tail_start >= p.edge_quiet.0 && tail_start + p.pad.0 < duration {
        out.push(DeadAirCandidate {
            range: Range::new(Ns(tail_start + p.pad.0), Ns(duration)),
            confidence: EDGE_QUIET_CONFIDENCE,
            reason: format!(
                "no talking after the last words ({})",
                minutes_text(duration - tail_start)
            ),
        });
    }
    out
}

/// "8 m 41 s", "45 s".
fn minutes_text(ns: i64) -> String {
    let s = (ns + NS_PER_SEC / 2) / NS_PER_SEC;
    if s >= 60 {
        format!("{} m {:02} s", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

/// Runs of at least `p.long_quiet` with no talking: the mic silent and no
/// transcript words (whichever of the two is there; neither: none).
fn long_quiet(
    sigs: &[(Signal, f32, Vec<f32>)],
    cells: usize,
    grid: i64,
    duration: i64,
    p: &DeadAirParams,
) -> Vec<DeadAirCandidate> {
    if p.long_quiet.0 <= 0 {
        return Vec::new();
    }
    let talk = talk_signals(sigs);
    if talk.is_empty() {
        return Vec::new();
    }
    let quiet = |i: usize| talk.iter().all(|v| v[i] >= 0.9);
    // A cough or a word that is not transcribed: gaps of 2 s are bridged.
    let bridge = (2 * NS_PER_SEC / grid) as usize;
    let mut out = Vec::new();
    let mut i = 0;
    while i < cells {
        if !quiet(i) {
            i += 1;
            continue;
        }
        let (start, mut end, mut j) = (i, i, i + 1);
        while j < cells {
            if quiet(j) {
                end = j;
                j += 1;
            } else if let Some(k) = (j..cells.min(j + bridge + 1)).find(|&k| quiet(k)) {
                end = k;
                j = k + 1;
            } else {
                break;
            }
        }
        i = end + 1;
        let a = start as i64 * grid;
        let b = ((end as i64 + 1) * grid).min(duration);
        if b - a < p.long_quiet.0 {
            continue;
        }
        let (ps, pe) = padded(a, b, duration, p.pad.0);
        if pe <= ps {
            continue;
        }
        out.push(DeadAirCandidate {
            range: Range::new(Ns(ps), Ns(pe)),
            confidence: LONG_QUIET_CONFIDENCE,
            reason: format!("no talking for {}", minutes_text(b - a)),
        });
    }
    out
}

// ------------------------------------------------------------- input loading

/// Which cached analyses to read for one asset.
#[derive(Clone, Copy, Debug)]
pub struct CacheSources {
    /// Audio stream index with the Mic / Game role, if any.
    pub mic_stream: Option<u32>,
    pub game_stream: Option<u32>,
    /// The asset has video (and so an activity analysis).
    pub has_video: bool,
    pub mic: SilenceParams,
    pub game: SilenceParams,
    pub activity: ActivityParams,
}

impl CacheSources {
    /// The default analysis parameters for the given streams.
    pub fn new(mic_stream: Option<u32>, game_stream: Option<u32>, has_video: bool) -> Self {
        CacheSources {
            mic_stream,
            game_stream,
            has_video,
            mic: SilenceParams::mic(),
            game: SilenceParams::game(),
            activity: ActivityParams::default(),
        }
    }
}

/// Spans of mapped game events (instants are zero length).
pub fn event_spans(events: &[MappedEvent]) -> Vec<Range> {
    events
        .iter()
        .map(|e| Range::new(e.start, e.end.unwrap_or(e.start)))
        .collect()
}

/// Spans of transcript words that are speech: not Whisper's tags
/// (`[BLANK_AUDIO]`), not its filler over silence ("Thank you." while
/// `mic_silent` covers most of it, see [`crate::transcript::is_filler`]),
/// and only where the mic is not silent (word times spread over the silence
/// before a sentence are not speech).
pub fn speech_spans(t: &Transcript, mic_silent: Option<&[Range]>) -> Vec<Range> {
    let silent_most = |a: i64, b: i64| {
        let Some(m) = mic_silent else { return false };
        let len = (b - a).max(1);
        let span = Range::new(Ns(a), Ns(b.max(a + 1)));
        let quiet: i64 = m
            .iter()
            .filter_map(|r| r.intersect(span))
            .map(|r| r.end.0 - r.start.0)
            .sum();
        quiet * 10 >= len * 8
    };
    t.segments
        .iter()
        .filter(|s| !crate::transcript::is_tag(&s.text))
        .filter(|s| !(crate::transcript::is_filler(&s.text) && silent_most(s.start, s.end)))
        .flat_map(|s| s.words.iter())
        .filter(|w| !crate::transcript::is_tag(&w.text))
        .flat_map(|w| {
            outside(
                Range::new(Ns(w.start), Ns(w.end)),
                mic_silent.unwrap_or(&[]),
            )
        })
        .collect()
}

/// The parts of `r` not covered by `holes` (sorted or not). A zero-length
/// `r` is kept when no hole contains it.
fn outside(r: Range, holes: &[Range]) -> Vec<Range> {
    if r.is_empty() {
        let inside = holes.iter().any(|h| h.start <= r.start && r.start < h.end);
        return if inside { Vec::new() } else { vec![r] };
    }
    let mut parts = vec![r];
    for h in holes.iter().filter(|h| h.overlaps(r)) {
        parts = parts
            .into_iter()
            .flat_map(|p| {
                let mut keep = Vec::new();
                if p.start < h.start {
                    keep.push(Range::new(p.start, h.start.min(p.end)));
                }
                if h.end < p.end {
                    keep.push(Range::new(h.end.max(p.start), p.end));
                }
                keep
            })
            .filter(|p| !p.is_empty())
            .collect();
    }
    parts
}

/// Reads the signals from the cache without recomputing anything. Events and
/// transcript are passed in already loaded (their cache keys depend on log
/// and model choices); `None` skips that signal.
pub fn load_inputs(
    db: &CacheDb,
    key: &str,
    duration: Ns,
    src: &CacheSources,
    events: Option<&[MappedEvent]>,
    transcript: Option<&Transcript>,
) -> Result<DeadAirInputs> {
    let silence = |stream: Option<u32>, p: &SilenceParams| -> Result<Option<Vec<Range>>> {
        let Some(s) = stream else { return Ok(None) };
        Ok(SilenceResult::load(db, key, s, p)?.map(|r| r.ranges))
    };
    let mic_silent = silence(src.mic_stream, &src.mic)?;
    let game_quiet = silence(src.game_stream, &src.game)?;
    let (visual_low, loading) = if src.has_video {
        match ActivityResult::load(db, key, &src.activity)? {
            Some(a) => (Some(a.low_activity), Some(a.static_like)),
            None => (None, None),
        }
    } else {
        (None, None)
    };
    let speech = transcript.map(|t| speech_spans(t, mic_silent.as_deref()));
    Ok(DeadAirInputs {
        duration,
        mic_silent,
        game_quiet,
        visual_low,
        loading,
        events: events.map(event_spans),
        speech,
    })
}

fn decode(bytes: &[u8]) -> Result<Vec<DeadAirCandidate>> {
    Ok(serde_json::from_slice(bytes)?)
}

/// Stored candidates for these exact inputs and parameters, if computed.
pub fn load_candidates(
    db: &CacheDb,
    key: &str,
    inputs: &DeadAirInputs,
    p: &DeadAirParams,
) -> Result<Option<Vec<DeadAirCandidate>>> {
    match db.get_artifact(key, ArtifactKind::DeadAir, &inputs.result_hash(p))? {
        Some(Artifact {
            data: Some(d),
            status: ArtifactStatus::Ready,
            ..
        }) => Ok(Some(decode(&d)?)),
        _ => Ok(None),
    }
}

/// Scores `inputs` and stores the result (replacing an equal-keyed one).
pub fn compute_and_store(
    db: &CacheDb,
    key: &str,
    inputs: &DeadAirInputs,
    p: &DeadAirParams,
) -> Result<Vec<DeadAirCandidate>> {
    let c = score_candidates(inputs, p);
    db.put_artifact(&Artifact::ready(
        key,
        ArtifactKind::DeadAir,
        &inputs.result_hash(p),
        None,
        Some(serde_json::to_vec(&c)?),
    ))?;
    Ok(c)
}

/// Cached candidates, or computed (cheap: no media is read) and stored.
pub fn candidates(
    db: &CacheDb,
    key: &str,
    inputs: &DeadAirInputs,
    p: &DeadAirParams,
) -> Result<Vec<DeadAirCandidate>> {
    match load_candidates(db, key, inputs, p)? {
        Some(c) => Ok(c),
        None => compute_and_store(db, key, inputs, p),
    }
}

/// Queue job: score one asset from already-loaded signals and store the
/// candidates.
pub struct DeadAirJob {
    pub key: AssetKey,
    pub inputs: DeadAirInputs,
    pub params: DeadAirParams,
    pub db: CacheDb,
}

impl Job for DeadAirJob {
    fn kind(&self) -> JobKind {
        JobKind::DeadAir
    }
    fn asset(&self) -> AssetKey {
        self.key.clone()
    }
    fn resource(&self) -> Resource {
        Resource::Cpu
    }
    fn artifact(&self) -> Option<(ArtifactKind, String)> {
        Some((ArtifactKind::DeadAir, self.inputs.result_hash(&self.params)))
    }
    fn run(&mut self, ctx: &JobCtx) -> std::result::Result<(), JobError> {
        ctx.progress(0.0, "dead air");
        compute_and_store(&self.db, &self.key, &self.inputs, &self.params)?;
        ctx.progress(1.0, "dead air");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{Segment, Word};

    fn s(n: f64) -> Ns {
        Ns((n * 1e9) as i64)
    }
    fn r(a: f64, b: f64) -> Range {
        Range::new(s(a), s(b))
    }

    fn base(duration: f64) -> DeadAirInputs {
        DeadAirInputs {
            duration: s(duration),
            ..Default::default()
        }
    }

    /// A real-world case: bags sorted in town for minutes: no
    /// talking, but the zone music plays and the picture changes. The
    /// three-signal rule finds nothing; long quiet does.
    #[test]
    fn a_long_stretch_without_talking_is_a_candidate() {
        let mut i = base(1000.0);
        i.mic_silent = Some(vec![r(373.0, 894.0)]);
        i.game_quiet = Some(vec![]);
        i.visual_low = Some(vec![]);
        i.speech = Some(vec![r(300.0, 373.0), r(894.0, 960.0)]);
        let c = score_candidates(&i, &DeadAirParams::default());
        assert_eq!(c.len(), 1, "{c:?}");
        // Speech margin 1 s each side, then the half-second padding.
        assert_eq!(c[0].range, r(374.5, 892.5));
        assert_eq!(c[0].confidence, LONG_QUIET_CONFIDENCE);
        assert_eq!(c[0].reason, "no talking for 8 m 39 s");
        // Shorter than a minute: nothing; off: nothing.
        let mut short = i.clone();
        short.mic_silent = Some(vec![r(373.0, 420.0)]);
        short.speech = Some(vec![r(300.0, 373.0), r(420.0, 960.0)]);
        assert!(score_candidates(&short, &DeadAirParams::default()).is_empty());
        let off = DeadAirParams {
            long_quiet: Ns(0),
            ..DeadAirParams::default()
        };
        assert!(score_candidates(&i, &off).is_empty());
        // A word mid-way (the mic hears it) splits it.
        let mut talk = i.clone();
        talk.mic_silent = Some(vec![r(373.0, 600.0), r(603.0, 894.0)]);
        talk.speech = Some(vec![r(300.0, 373.0), r(600.0, 603.0), r(894.0, 960.0)]);
        assert_eq!(score_candidates(&talk, &DeadAirParams::default()).len(), 2);
    }

    /// The 11/3 patch notes: the mic is silent for the first 7 s, but
    /// Whisper spread "Hello and welcome..." from 0:00 to 0:21. The words
    /// over the silence are not speech, and the quiet start (shorter than
    /// any other cut) is a candidate, cut right from the start.
    #[test]
    fn the_quiet_before_the_first_words_is_cut_despite_spread_word_times() {
        let words: Vec<Word> = (0..14)
            .map(|k| Word {
                start: s(f64::from(k) * 1.5).0,
                end: s(f64::from(k + 1) * 1.5).0,
                text: "w".into(),
                prob: 1.0,
            })
            .collect();
        let t = Transcript {
            model: "m".into(),
            language: "en".into(),
            segments: vec![Segment {
                start: 0,
                end: s(21.0).0,
                text: "Hello and welcome".into(),
                words,
            }],
        };
        let silent = vec![r(0.0, 7.0), r(17.5, 20.0), r(590.0, 600.0)];
        let speech = speech_spans(&t, Some(&silent));
        assert!(
            speech
                .iter()
                .all(|w| w.start >= s(7.0) && !w.overlaps(r(17.5, 20.0)))
        );
        let mut i = base(600.0);
        i.mic_silent = Some(silent);
        i.speech = Some(speech);
        let voice = crate::settings::AnalysisSettings::default().dead_air_params();
        let c = score_candidates(&i, &voice);
        // Speech margin 1 s before the first word, padded half a second on
        // the talking side only.
        assert_eq!(c[0].range, r(0.0, 5.5), "{c:?}");
        assert_eq!(c[0].confidence, EDGE_QUIET_CONFIDENCE);
        assert!(c[0].reason.starts_with("no talking before the first words"));
        // The quiet after the last words goes to the very end.
        assert_eq!(c.last().unwrap().range.end, s(600.0), "{c:?}");
        // Off: neither.
        let off = DeadAirParams {
            edge_quiet: Ns(0),
            ..voice
        };
        assert!(
            score_candidates(&i, &off)
                .iter()
                .all(|c| !c.reason.starts_with("no talking before"))
        );
    }

    #[test]
    fn all_signals_agree_one_candidate_padded_inward() {
        let mut i = base(100.0);
        i.mic_silent = Some(vec![r(20.0, 50.0)]);
        i.game_quiet = Some(vec![r(20.0, 50.0)]);
        i.visual_low = Some(vec![r(20.0, 50.0)]);
        i.loading = Some(vec![r(20.0, 30.0)]);
        i.events = Some(vec![r(5.0, 10.0), r(70.0, 80.0)]);
        i.speech = Some(vec![r(1.0, 9.0), r(60.0, 70.0)]);
        let c = score_candidates(&i, &DeadAirParams::default());
        assert_eq!(c.len(), 1, "{c:?}");
        // Event margin 3 s and speech margin 1 s widen the activity around
        // the quiet block only outside it; the run is 20..50 minus padding.
        assert_eq!(c[0].range, r(20.5, 49.5));
        assert!(c[0].confidence > 0.9);
        assert!(c[0].reason.contains("mic silent 30 s"), "{}", c[0].reason);
        assert!(c[0].reason.contains("low game audio"));
        assert!(c[0].reason.contains("low visual activity"));
        assert!(c[0].reason.contains("no game events"));
        assert!(c[0].reason.contains("no speech"));
        // Loading covers a third of the run: not reported.
        assert!(!c[0].reason.contains("loading"));
    }

    #[test]
    fn reason_is_never_empty_at_threshold_zero() {
        // Each signal covers 10% of the whole-file run: none reaches 50%.
        let mut i = base(100.0);
        i.mic_silent = Some(vec![r(10.0, 20.0)]);
        i.visual_low = Some(vec![r(10.0, 20.0)]);
        let p = DeadAirParams {
            threshold: 0.0,
            min_cut: s(1.0),
            pad: Ns(0),
            ..DeadAirParams::default()
        };
        let c = score_candidates(&i, &p);
        assert!(!c.is_empty());
        for cand in &c {
            assert!(!cand.reason.trim().is_empty(), "{cand:?}");
        }
        assert!(c[0].reason.contains("% of the run"), "{}", c[0].reason);
    }

    #[test]
    fn silent_but_moving_picture_is_not_dead_air() {
        let mut i = base(60.0);
        i.mic_silent = Some(vec![r(10.0, 50.0)]);
        i.game_quiet = Some(vec![r(10.0, 50.0)]);
        i.visual_low = Some(vec![]);
        assert!(score_candidates(&i, &DeadAirParams::default()).is_empty());
    }

    #[test]
    fn missing_signals_renormalise_and_need_two() {
        // Visual low + loading only (a loading screen with no audio data).
        let mut i = base(60.0);
        i.visual_low = Some(vec![r(10.0, 30.0)]);
        i.loading = Some(vec![r(10.0, 30.0)]);
        let c = score_candidates(&i, &DeadAirParams::default());
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].range, r(10.5, 29.5));
        assert!(c[0].confidence > 0.99);
        // One signal alone never cuts.
        let mut one = base(60.0);
        one.mic_silent = Some(vec![r(10.0, 50.0)]);
        assert!(score_candidates(&one, &DeadAirParams::default()).is_empty());
        assert!(score_candidates(&base(60.0), &DeadAirParams::default()).is_empty());
    }

    #[test]
    fn no_loading_screen_is_not_evidence_against() {
        let mut i = base(60.0);
        i.mic_silent = Some(vec![r(10.0, 30.0)]);
        i.visual_low = Some(vec![r(10.0, 30.0)]);
        i.loading = Some(vec![]);
        let c = score_candidates(&i, &DeadAirParams::default());
        assert_eq!(c.len(), 1);
        assert!(!c[0].reason.contains("loading"));
    }

    #[test]
    fn short_runs_dropped_and_gaps_bridged() {
        let mut i = base(60.0);
        let p = DeadAirParams::default();
        // 7 s run: below the 8 s minimum.
        i.mic_silent = Some(vec![r(10.0, 17.0)]);
        i.visual_low = Some(vec![r(10.0, 17.0)]);
        assert!(score_candidates(&i, &p).is_empty());
        // Two 5 s runs 1 s apart join into 11 s; 2 s apart do not.
        i.mic_silent = Some(vec![r(10.0, 15.0), r(16.0, 21.0)]);
        i.visual_low = Some(vec![r(10.0, 15.0), r(16.0, 21.0)]);
        let c = score_candidates(&i, &p);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].range, r(10.5, 20.5));
        i.mic_silent = Some(vec![r(10.0, 15.0), r(17.0, 22.0)]);
        i.visual_low = Some(vec![r(10.0, 15.0), r(17.0, 22.0)]);
        assert!(score_candidates(&i, &p).is_empty());
    }

    #[test]
    fn events_and_speech_veto_the_run() {
        let mut i = base(60.0);
        i.mic_silent = Some(vec![r(10.0, 40.0)]);
        i.game_quiet = Some(vec![r(10.0, 40.0)]);
        i.visual_low = Some(vec![r(10.0, 40.0)]);
        // Without events/speech: one candidate.
        assert_eq!(score_candidates(&i, &DeadAirParams::default()).len(), 1);
        // A fight in the middle splits the run (3 s margin each side).
        i.events = Some(vec![r(24.0, 26.0)]);
        i.speech = Some(vec![r(23.0, 27.0)]);
        let c = score_candidates(&i, &DeadAirParams::default());
        // Events and speech are only 0.2 of the weight: mic, game and visual
        // agreeing (0.7 of 0.9) still carry the cell.
        assert_eq!(c.len(), 1);
        // With visual unavailable the fight and talk do split it: mic and
        // game alone are 0.45 of 0.65.
        i.visual_low = None;
        let c = score_candidates(&i, &DeadAirParams::default());
        assert_eq!(c.len(), 2, "{c:?}");
        assert!(c[0].range.end <= s(22.0) && c[1].range.start >= s(28.0));
    }

    #[test]
    fn candidates_clamp_to_duration_and_are_deterministic() {
        let mut i = base(30.0);
        i.mic_silent = Some(vec![r(10.0, 99.0)]);
        i.visual_low = Some(vec![r(10.0, 99.0)]);
        let a = score_candidates(&i, &DeadAirParams::default());
        let b = score_candidates(&i, &DeadAirParams::default());
        assert_eq!(a, b);
        // Clamped to the end, and not padded there (nothing after it).
        assert_eq!(a[0].range, r(10.5, 30.0));
    }

    #[test]
    fn whispers_tags_and_filler_over_silence_are_not_speech() {
        let seg = |a: f64, b: f64, text: &str| Segment {
            start: s(a).0,
            end: s(b).0,
            text: text.into(),
            words: vec![Word {
                start: s(a).0,
                end: s(b).0,
                text: text.into(),
                prob: 1.0,
            }],
        };
        let t = Transcript {
            model: "m".into(),
            language: "en".into(),
            segments: vec![
                seg(0.0, 2.0, "Let's pull."),
                seg(10.0, 12.0, " [BLANK_AUDIO]"),
                seg(40.0, 41.0, " Thank you."),
                seg(70.0, 71.0, " Thank you."),
            ],
        };
        // The mic is silent from 5 s to 60 s, heard at 70 s.
        let silent = [r(5.0, 60.0)];
        assert_eq!(
            speech_spans(&t, Some(&silent)),
            vec![r(0.0, 2.0), r(70.0, 71.0)],
            "a real thank-you (mic heard) stays"
        );
        assert!(crate::transcript::is_filler("  thank you. "));
        assert!(!crate::transcript::is_filler("Thank you, Brightvale"));
        assert!(crate::transcript::is_tag("[BLANK_AUDIO]"));
        assert!(!crate::transcript::is_tag("[ok] then"));
    }

    #[test]
    fn transcript_words_become_speech_spans() {
        let t = Transcript {
            model: "m".into(),
            language: "en".into(),
            segments: vec![Segment {
                start: 0,
                end: s(2.0).0,
                text: "hi there".into(),
                words: vec![
                    Word {
                        start: 0,
                        end: s(1.0).0,
                        text: "hi".into(),
                        prob: 1.0,
                    },
                    Word {
                        start: s(1.0).0,
                        end: s(2.0).0,
                        text: "there".into(),
                        prob: 1.0,
                    },
                ],
            }],
        };
        assert_eq!(speech_spans(&t, None), vec![r(0.0, 1.0), r(1.0, 2.0)]);
    }

    #[test]
    fn cache_round_trip_and_missing_signals() {
        let db = CacheDb::open_in_memory().unwrap();
        // Nothing cached: every signal missing, no candidates.
        let src = CacheSources::new(Some(0), Some(1), true);
        let none = load_inputs(&db, "k", s(60.0), &src, None, None).unwrap();
        assert_eq!(none.present(), 0);
        assert!(
            candidates(&db, "k", &none, &DeadAirParams::default())
                .unwrap()
                .is_empty()
        );

        // Cache silence for the mic only, with the other signals passed in.
        let sil = SilenceResult {
            window: Ns(50_000_000),
            ranges: vec![r(10.0, 30.0)],
            rms_db: vec![],
        };
        db.put_artifact(&Artifact::ready(
            "k",
            ArtifactKind::Silence,
            &src.mic.hash(0),
            None,
            Some(sil.encode()),
        ))
        .unwrap();
        let ev: Vec<MappedEvent> = vec![];
        let tr = Transcript {
            model: "m".into(),
            language: "en".into(),
            segments: vec![],
        };
        let inp = load_inputs(&db, "k", s(60.0), &src, Some(&ev), Some(&tr)).unwrap();
        assert_eq!(inp.present(), 3);
        let p = DeadAirParams::default();
        assert!(load_candidates(&db, "k", &inp, &p).unwrap().is_none());
        let c = candidates(&db, "k", &inp, &p).unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(load_candidates(&db, "k", &inp, &p).unwrap(), Some(c));
        // Different inputs are a different cache entry.
        let mut other = inp.clone();
        other.mic_silent = Some(vec![]);
        assert!(load_candidates(&db, "k", &other, &p).unwrap().is_none());
    }

    /// Manual check against an ingested project: `VODSMITH_DEADAIR_PROJECT=<dir>
    /// VODSMITH_DEADAIR_KEY=<asset key> MIC=3 GAME=2 cargo test -p vodsmith-media
    /// real_cache -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs an analysed project; run manually"]
    fn real_cache_summary() {
        let (Ok(dir), Ok(key)) = (
            std::env::var("VODSMITH_DEADAIR_PROJECT"),
            std::env::var("VODSMITH_DEADAIR_KEY"),
        ) else {
            return;
        };
        let num = |n: &str| std::env::var(n).ok().and_then(|v| v.parse::<u32>().ok());
        let paths = vodsmith_core::io::ProjectPaths::new(dir);
        let db = CacheDb::open(&paths).unwrap();
        let src = CacheSources::new(num("MIC"), num("GAME"), true);
        let dur = s(num("DUR").unwrap_or(3600) as f64);
        let i = load_inputs(&db, &key, dur, &src, None, None).unwrap();
        let total = |v: &Option<Vec<Range>>| {
            v.as_ref().map(|v| {
                (
                    v.len(),
                    v.iter().map(|r| r.len().0).sum::<i64>() / 1_000_000_000,
                )
            })
        };
        eprintln!("mic {:?}", total(&i.mic_silent));
        eprintln!("game {:?}", total(&i.game_quiet));
        eprintln!("visual {:?}", total(&i.visual_low));
        eprintln!("loading {:?}", total(&i.loading));
        for (n, v) in [
            ("visual", &i.visual_low),
            ("mic", &i.mic_silent),
            ("game", &i.game_quiet),
        ] {
            let txt: Vec<String> = v
                .iter()
                .flatten()
                .map(|r| format!("{:.0}-{:.0}", r.start.as_secs_f64(), r.end.as_secs_f64()))
                .collect();
            eprintln!("{n}: {}", txt.join(" "));
        }
        for min in [2.0, 4.0, 8.0] {
            let p = DeadAirParams {
                min_cut: s(min),
                ..DeadAirParams::default()
            };
            let c = score_candidates(&i, &p);
            eprintln!("min_cut {min}: {} candidates", c.len());
            for c in &c {
                eprintln!(
                    "  {:.1}-{:.1} {:.2} {}",
                    c.range.start.as_secs_f64(),
                    c.range.end.as_secs_f64(),
                    c.confidence,
                    c.reason
                );
            }
        }
    }
}
