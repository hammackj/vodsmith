//! Highlight scorer for shorts.
//!
//! Proposes candidate ranges for vertical shorts from what is on the edited
//! timeline: game log events, transcript energy and visual activity. Like
//! the dead-air scorer ([`crate::dead_air`]) it is a pure, deterministic
//! function over signals that were already analysed; nothing is read from
//! media here. All times are timeline time, integer nanoseconds.
//!
//! # Rules
//! The timeline is cut into 1 s cells and each cell gets a *heat*:
//!
//! | signal            | heat                                                    |
//! |-------------------|---------------------------------------------------------|
//! | death             | +4.0 at its cell                                        |
//! | level up          | +3.0 at its cell                                        |
//! | loot              | +2.0 at its cell                                        |
//! | fight (span)      | +1.5 per cell it covers (at least one cell)             |
//! | zone change       | +1.0 at its cell                                        |
//! | other event kinds | +1.0 at its cell                                        |
//! | speech density    | up to +0.4 per cell of a transcript line (2.5 words/s)  |
//! | exclamations      | +0.6 per `!` in a line (at most 3), at the line's start |
//! | laughter          | +2.0 at the start of a line with "haha", "lol", ...     |
//! | keywords          | +1.2 per listed keyword said                  |
//! | reactions         | +1.2 per reaction ("no way", "let's go", "omg", a swear  |
//! |                   | word, ...; at most 2) at the line's start     |
//! | video activity    | +0.2 on a cell that is not low-activity, -0.5 on one    |
//!
//! Event heat in one cell is capped at 6. A signal that is not available
//! (`None`: no log, no transcript, no activity analysis) is skipped; with
//! neither events nor transcript there is nothing to go on and no suggestion
//! is made (activity alone never proposes a highlight).
//!
//! A window only counts if something happens in it: a cell with event or
//! speech heat of 1.0 or more (a death, loot, a fight, two exclamations, a
//! reaction or laughter). Chatter and a busy picture alone never make a highlight.
//!
//! A window of the target length (30 s, never more than the limit) slides
//! over the timeline; its score is the sum of the heat in it. The best
//! window scoring at least [`HighlightParams::min_score`] (3.0: one death, a
//! fight of two seconds, or a reaction with lively talk around it is enough;
//! one zone change is not) is taken, then
//! trimmed to start [`HighlightParams::lead_in`] before the first hot cell
//! (heat of 1.0 or more) and to end [`HighlightParams::tail_out`] after the
//! last one, but never shorter than [`HighlightParams::min_len`]. Windows
//! overlapping a taken one (or closer than [`HighlightParams::gap`]) are
//! skipped; this repeats up to [`HighlightParams::max_count`] times. The
//! result is sorted best first, every range is whole seconds, inside the
//! timeline and at most the limit long, and has a reason that names what is
//! in it.

use vodsmith_core::time::{Ns, Range};

const SEC: i64 = 1_000_000_000;

/// Event heat in one cell is capped here.
const EVENT_CAP: f32 = 6.0;
/// Words per second at which speech counts as fully lively.
const LIVELY_WPS: f32 = 2.5;
/// Heat of a cell with lively speech.
const SPEECH_HEAT: f32 = 0.4;
const EXCLAIM_HEAT: f32 = 0.6;
const EXCLAIM_MAX: usize = 3;
const LAUGH_HEAT: f32 = 2.0;
/// Heat of a spoken reaction.
const REACTION_HEAT: f32 = 1.2;
const REACTION_MAX: usize = 2;
/// Heat of a listed keyword said.
const KEYWORD_HEAT: f32 = 1.2;
const BUSY_HEAT: f32 = 0.2;
const LOW_HEAT: f32 = -0.5;
/// A cell with at least this much heat is "hot".
const HOT: f32 = 1.0;

/// Words that mark laughter in a transcript line (lower case).
const LAUGH_WORDS: [&str; 6] = ["haha", "hehe", "lol", "lmao", "[laughter]", "(laughs)"];

/// Phrases that mark a reaction (lower case, matched inside the line).
const REACTION_PHRASES: [&str; 14] = [
    "oh my god",
    "no way",
    "let's go",
    "lets go",
    "oh no",
    "what the",
    "holy",
    "are you kidding",
    "look at that",
    "did you see",
    "i can't believe",
    "we did it",
    "here we go",
    "get out",
];
/// Words that mark a reaction (lower case, whole words).
const REACTION_WORDS: [&str; 16] = [
    "omg", "wow", "whoa", "woah", "wtf", "yes", "nooo", "noo", "dude", "insane", "crazy", "clutch",
    "shit", "fuck", "damn", "run",
];

/// How many reactions a line holds (phrases and whole words).
fn reactions(lower: &str) -> usize {
    let phrases = REACTION_PHRASES
        .iter()
        .filter(|p| lower.contains(*p))
        .count();
    let words = lower
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| REACTION_WORDS.contains(w))
        .count();
    phrases + words
}

/// What a game log event is, as far as highlights care.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HighlightKind {
    Fight,
    Death,
    LevelUp,
    Loot,
    Zone,
    Other,
}

impl HighlightKind {
    /// From the API's event kind names (`fight`, `death`, `level_up`, ...).
    pub fn from_name(name: &str) -> HighlightKind {
        match name {
            "fight" => HighlightKind::Fight,
            "death" => HighlightKind::Death,
            "level_up" => HighlightKind::LevelUp,
            "loot" => HighlightKind::Loot,
            "zone" => HighlightKind::Zone,
            _ => HighlightKind::Other,
        }
    }

    fn heat(self) -> f32 {
        match self {
            HighlightKind::Death => 4.0,
            HighlightKind::LevelUp => 3.0,
            HighlightKind::Loot => 2.0,
            HighlightKind::Fight => 1.5,
            HighlightKind::Zone | HighlightKind::Other => 1.0,
        }
    }
}

/// A game log event on the timeline (instants are zero length).
#[derive(Clone, Debug, PartialEq)]
pub struct HighlightEvent {
    pub kind: HighlightKind,
    pub range: Range,
}

/// A transcript line on the timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct SpeechLine {
    pub range: Range,
    pub text: String,
}

/// The signals, in timeline time. `None` is "not available", `Some(vec![])`
/// is "available, nothing found".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HighlightInputs {
    /// The timeline's length.
    pub duration: Ns,
    pub events: Option<Vec<HighlightEvent>>,
    pub speech: Option<Vec<SpeechLine>>,
    /// Video low-activity ranges.
    pub low_activity: Option<Vec<Range>>,
    /// Where a listed keyword is said.
    pub keywords: Vec<Range>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HighlightParams {
    /// No candidate is longer than this (the per-user short limit).
    pub limit: Ns,
    /// Preferred window length (capped at `limit`).
    pub target: Ns,
    /// No candidate is shorter than this (capped at `limit`), unless the
    /// timeline is.
    pub min_len: Ns,
    /// Start this long before the first hot cell.
    pub lead_in: Ns,
    /// End this long after the last hot cell.
    pub tail_out: Ns,
    /// Windows below this heat sum are not proposed.
    pub min_score: f32,
    pub max_count: usize,
    /// Candidates are at least this far apart.
    pub gap: Ns,
}

impl Default for HighlightParams {
    fn default() -> Self {
        HighlightParams {
            limit: Ns(60 * SEC),
            target: Ns(30 * SEC),
            min_len: Ns(10 * SEC),
            lead_in: Ns(3 * SEC),
            tail_out: Ns(3 * SEC),
            min_score: 3.0,
            max_count: 10,
            gap: Ns(5 * SEC),
        }
    }
}

impl HighlightParams {
    /// The defaults with another length limit.
    pub fn with_limit(limit: Ns) -> Self {
        HighlightParams {
            limit,
            ..HighlightParams::default()
        }
    }
}

/// A proposed short, in timeline time.
#[derive(Clone, Debug, PartialEq)]
pub struct Highlight {
    pub range: Range,
    /// The heat sum over `range`, rounded to one decimal.
    pub score: f32,
    /// e.g. "2 deaths, 3 fights, laughter".
    pub reason: String,
}

fn cell_of(t: Ns, cells: usize) -> usize {
    ((t.0.max(0) / SEC) as usize).min(cells.saturating_sub(1))
}

/// Cells `[a, b]` (inclusive) a range touches; an empty range is its cell.
fn cell_span(r: Range, cells: usize) -> (usize, usize) {
    let a = cell_of(r.start, cells);
    let b = if r.end > r.start {
        cell_of(Ns(r.end.0 - 1), cells)
    } else {
        a
    };
    (a, b.max(a))
}

fn is_laughter(lower: &str) -> bool {
    LAUGH_WORDS.iter().any(|w| lower.contains(w))
}

/// The heat of every cell: from events and speech (`drive`), and the
/// adjustment for the picture (`activity`).
fn heat(inputs: &HighlightInputs, cells: usize) -> (Vec<f32>, Vec<f32>) {
    let mut events = vec![0.0f32; cells];
    let mut other = vec![0.0f32; cells];
    for e in inputs.events.iter().flatten() {
        let (a, b) = cell_span(e.range, cells);
        if e.kind == HighlightKind::Fight {
            for cell in &mut events[a..=b] {
                *cell += e.kind.heat();
            }
        } else {
            events[a] += e.kind.heat();
        }
    }
    for line in inputs.speech.iter().flatten() {
        let (a, b) = cell_span(line.range, cells);
        let secs = (line.range.len().0 as f32 / SEC as f32).max(1.0);
        let words = line.text.split_whitespace().count() as f32;
        let density = (words / secs / LIVELY_WPS).min(1.0);
        for cell in &mut other[a..=b] {
            *cell += SPEECH_HEAT * density;
        }
        let bangs = line.text.matches('!').count().min(EXCLAIM_MAX);
        other[a] += EXCLAIM_HEAT * bangs as f32;
        let lower = line.text.to_lowercase();
        if is_laughter(&lower) {
            other[a] += LAUGH_HEAT;
        }
        other[a] += REACTION_HEAT * reactions(&lower).min(REACTION_MAX) as f32;
    }
    for k in &inputs.keywords {
        other[cell_of(k.start, cells)] += KEYWORD_HEAT;
    }
    let mut low = vec![0i64; cells];
    if let Some(ranges) = &inputs.low_activity {
        for r in ranges {
            let (s, e) = (r.start.0.max(0), r.end.0.min(cells as i64 * SEC));
            if e <= s {
                continue;
            }
            for c in (s / SEC)..=((e - 1) / SEC) {
                let lo = s.max(c * SEC);
                let hi = e.min((c + 1) * SEC);
                low[c as usize] += hi - lo;
            }
        }
    }
    let drive = (0..cells)
        .map(|c| events[c].min(EVENT_CAP) + other[c])
        .collect();
    let activity = (0..cells)
        .map(|c| match &inputs.low_activity {
            None => 0.0,
            Some(_) if low[c] * 2 >= SEC => LOW_HEAT,
            Some(_) => BUSY_HEAT,
        })
        .collect();
    (drive, activity)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// What is in `range`, for the reason.
fn reason(inputs: &HighlightInputs, range: Range, heat: &[f32]) -> String {
    let inside = |r: Range| {
        if r.end > r.start {
            r.overlaps(range)
        } else {
            range.contains(r.start)
        }
    };
    let mut parts = Vec::new();
    let count = |k: HighlightKind| {
        inputs
            .events
            .iter()
            .flatten()
            .filter(|e| e.kind == k && inside(e.range))
            .count()
    };
    for (k, one, many) in [
        (HighlightKind::Death, "death", "deaths"),
        (HighlightKind::LevelUp, "level up", "level ups"),
        (HighlightKind::Fight, "fight", "fights"),
        (HighlightKind::Loot, "loot drop", "loot drops"),
        (HighlightKind::Zone, "zone change", "zone changes"),
        (HighlightKind::Other, "other event", "other events"),
    ] {
        let n = count(k);
        if n > 0 {
            parts.push(plural(n, one, many));
        }
    }
    let lines: Vec<&SpeechLine> = inputs
        .speech
        .iter()
        .flatten()
        .filter(|l| inside(l.range))
        .collect();
    if lines.iter().any(|l| is_laughter(&l.text.to_lowercase())) {
        parts.push("laughter".to_string());
    }
    let keywords = inputs.keywords.iter().filter(|k| inside(**k)).count();
    if keywords > 0 {
        parts.push(plural(keywords, "keyword", "keywords"));
    }
    if lines.iter().any(|l| reactions(&l.text.to_lowercase()) > 0) {
        parts.push("reactions".to_string());
    }
    let bangs: usize = lines.iter().map(|l| l.text.matches('!').count()).sum();
    if bangs > 0 {
        parts.push("exclamations".to_string());
    }
    if !lines.is_empty()
        && !parts
            .iter()
            .any(|p| p == "laughter" || p == "exclamations" || p == "reactions")
    {
        let words: usize = lines
            .iter()
            .map(|l| l.text.split_whitespace().count())
            .sum();
        let secs = range.len().0 as f32 / SEC as f32;
        if words as f32 / secs.max(1.0) >= 1.5 {
            parts.push("lively talk".to_string());
        }
    }
    if let Some(low) = &inputs.low_activity {
        let (a, b) = cell_span(range, heat.len());
        let total = (b - a + 1) as f32;
        let mut quiet = 0i64;
        for r in low {
            if let Some(x) = r.intersect(range) {
                quiet += x.len().0;
            }
        }
        if quiet as f32 / SEC as f32 <= total * 0.25 {
            parts.push("busy video".to_string());
        }
    }
    if parts.is_empty() {
        "steady talk".to_string()
    } else {
        parts.join(", ")
    }
}

/// Proposes highlight ranges (see the module docs for the rules). Sorted
/// best first; empty when nothing scores enough or no event or transcript
/// signal is available.
pub fn suggest_highlights(inputs: &HighlightInputs, p: &HighlightParams) -> Vec<Highlight> {
    if inputs.events.is_none() && inputs.speech.is_none() {
        return Vec::new();
    }
    let total_cells = (inputs.duration.0.max(0) / SEC) as usize;
    let limit_cells = (p.limit.0.max(0) / SEC) as usize;
    if total_cells == 0 || limit_cells == 0 || p.max_count == 0 {
        return Vec::new();
    }
    let (drive, activity) = heat(inputs, total_cells);
    let h: Vec<f32> = drive.iter().zip(&activity).map(|(d, a)| d + a).collect();
    let mut prefix = vec![0.0f32; total_cells + 1];
    let mut hots = vec![0usize; total_cells + 1];
    for (i, v) in h.iter().enumerate() {
        prefix[i + 1] = prefix[i] + v;
        hots[i + 1] = hots[i] + usize::from(drive[i] >= HOT);
    }
    let sum = |a: usize, b: usize| prefix[b] - prefix[a];

    let secs = |n: Ns| (n.0.max(0) / SEC) as usize;
    let win = secs(p.target).clamp(1, limit_cells).min(total_cells);
    let min_len = secs(p.min_len).clamp(1, limit_cells).min(win);
    let (lead, tail) = (secs(p.lead_in), secs(p.tail_out));
    // Far enough apart that the lead-in, tail-out and minimum length of one
    // never reach the next.
    let gap = secs(p.gap).max(lead).max(tail).max(min_len / 2 + 1);

    let mut taken: Vec<(usize, usize)> = Vec::new();
    let mut out = Vec::new();
    while out.len() < p.max_count {
        let mut best: Option<(usize, f32)> = None;
        for s in 0..=(total_cells - win) {
            let e = s + win;
            let clash = taken
                .iter()
                .any(|&(a, b)| s < b.saturating_add(gap) && a.saturating_sub(gap) < e);
            // A window needs something that happens in it; a busy picture
            // and chatter alone never make a highlight.
            if clash || hots[e] == hots[s] {
                continue;
            }
            let v = sum(s, e);
            if best.is_none_or(|(_, bv)| v > bv + 1e-6) {
                best = Some((s, v));
            }
        }
        let Some((s, v)) = best else { break };
        if v < p.min_score {
            break;
        }
        let e = s + win;
        let hot: Vec<usize> = (s..e).filter(|&c| drive[c] >= HOT).collect();
        let (mut a, mut b) = match (hot.first(), hot.last()) {
            (Some(&f), Some(&l)) => {
                let (mut a, mut b) = (f.saturating_sub(lead), (l + 1 + tail).min(total_cells));
                // The lead-in and tail-out must not push it over the limit.
                let mut excess = (b - a).saturating_sub(limit_cells);
                let cut = excess.min(b - (l + 1));
                b -= cut;
                excess -= cut;
                a += excess.min(f - a);
                (a, b)
            }
            _ => (s, e),
        };
        // Keep the minimum length: grow around the middle, inside the
        // timeline.
        if b - a < min_len {
            let mid = (a + b) / 2;
            a = mid.saturating_sub(min_len / 2);
            b = a + min_len;
            if b > total_cells {
                b = total_cells;
                a = b - min_len;
            }
        }
        let range = Range::new(Ns(a as i64 * SEC), Ns(b as i64 * SEC));
        let score = (sum(a, b) * 10.0).round() / 10.0;
        out.push(Highlight {
            range,
            score,
            reason: reason(inputs, range, &h),
        });
        taken.push((a, b));
    }
    out.sort_by(|x, y| {
        y.score
            .partial_cmp(&x.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(x.range.start.cmp(&y.range.start))
    });
    out
}

/// Settings of [`suggest_punch_ins`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PunchInParams {
    /// How long a punch-in lasts (ease included).
    pub len: Ns,
    /// The punch-in starts this long before the peak, so the zoom has
    /// arrived when it happens.
    pub lead: Ns,
    /// A second of event and speech heat below this is not a peak.
    pub min_score: f32,
    pub max_count: usize,
    /// Suggestions are at least this far apart (start to start).
    pub gap: Ns,
}

impl Default for PunchInParams {
    fn default() -> Self {
        PunchInParams {
            len: Ns(3 * SEC),
            lead: Ns(SEC),
            min_score: 2.0,
            max_count: 6,
            gap: Ns(8 * SEC),
        }
    }
}

/// A proposed punch-in, in timeline time.
#[derive(Clone, Debug, PartialEq)]
pub struct PunchInSuggestion {
    /// Where the zoom starts.
    pub at: Ns,
    pub len: Ns,
    /// The heat of the peak second, rounded to one decimal.
    pub score: f32,
    /// e.g. "death", "laughter".
    pub reason: String,
}

/// Proposes punch-ins at the peaks of the same heat the highlight scorer
/// uses: the hottest 1 s cells of events and speech (a death is 4, a level
/// up 3, loot and laughter 2, see the module docs), each at least
/// `min_score`. Taken best first, with `gap` between the starts, then sorted
/// best first. Needs events or a transcript (the picture alone proposes
/// nothing). A punch-in starts `lead` before its peak cell, never before the
/// timeline's start, and never runs past its end.
pub fn suggest_punch_ins(inputs: &HighlightInputs, p: &PunchInParams) -> Vec<PunchInSuggestion> {
    if inputs.events.is_none() && inputs.speech.is_none() {
        return Vec::new();
    }
    let cells = (inputs.duration.0.max(0) / SEC) as usize;
    if cells == 0 || p.max_count == 0 || p.len.0 <= 0 {
        return Vec::new();
    }
    let (drive, activity) = heat(inputs, cells);
    let all: Vec<f32> = drive.iter().zip(&activity).map(|(d, a)| d + a).collect();
    let mut order: Vec<usize> = (0..cells).filter(|c| drive[*c] >= p.min_score).collect();
    order.sort_by(|a, b| {
        drive[*b]
            .partial_cmp(&drive[*a])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.cmp(b))
    });
    let mut out: Vec<PunchInSuggestion> = Vec::new();
    for c in order {
        if out.len() >= p.max_count {
            break;
        }
        let peak = Ns(c as i64 * SEC);
        let start = Ns((peak.0 - p.lead.0).max(0));
        let end = Ns((start.0 + p.len.0).min(inputs.duration.0));
        if end.0 - start.0 < p.len.0 / 2 {
            continue;
        }
        if out.iter().any(|o| (o.at.0 - start.0).abs() < p.gap.0) {
            continue;
        }
        out.push(PunchInSuggestion {
            at: start,
            len: Ns(end.0 - start.0),
            score: (drive[c] * 10.0).round() / 10.0,
            reason: reason(inputs, Range::new(peak, Ns(peak.0 + SEC)), &all),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: i64) -> Ns {
        Ns(s * SEC)
    }

    fn ev(kind: HighlightKind, s: i64, e: i64) -> HighlightEvent {
        HighlightEvent {
            kind,
            range: Range::new(at(s), at(e)),
        }
    }

    fn line(s: i64, e: i64, text: &str) -> SpeechLine {
        SpeechLine {
            range: Range::new(at(s), at(e)),
            text: text.to_string(),
        }
    }

    fn inputs(events: Vec<HighlightEvent>) -> HighlightInputs {
        HighlightInputs {
            duration: at(600),
            events: Some(events),
            speech: None,
            low_activity: None,
            keywords: Vec::new(),
        }
    }

    #[test]
    fn a_death_gets_a_range_around_it_with_a_reason() {
        let out = suggest_highlights(
            &inputs(vec![ev(HighlightKind::Death, 100, 100)]),
            &HighlightParams::default(),
        );
        assert_eq!(out.len(), 1);
        let r = out[0].range;
        // 3 s before, the cell of the death, 3 s after is 7 s: grown to the
        // 10 s minimum around its middle.
        assert_eq!((r.start, r.end), (at(95), at(105)));
        assert_eq!(out[0].reason, "1 death");
        assert_eq!(out[0].score, 4.0);
    }

    /// Spoken reactions count, with no game log at all.
    #[test]
    fn reactions_in_the_talk_make_a_highlight() {
        let talk = |lines: Vec<SpeechLine>| HighlightInputs {
            duration: at(600),
            events: None,
            speech: Some(lines),
            low_activity: None,
            keywords: Vec::new(),
        };
        let out = suggest_highlights(
            &talk(vec![
                line(200, 202, "no way, did you see that"),
                line(203, 205, "oh my god dude"),
            ]),
            &HighlightParams::default(),
        );
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(out[0].range.contains(at(201)));
        assert!(out[0].reason.contains("reactions"), "{}", out[0].reason);
        // Calm talk with the same words inside others is not a reaction.
        let calm = suggest_highlights(
            &talk(vec![line(
                200,
                205,
                "the runway is snowy and the yesterday sky",
            )]),
            &HighlightParams::default(),
        );
        assert!(calm.is_empty(), "{calm:?}");
        assert_eq!(reactions("let's go! wow"), 2);
        assert_eq!(reactions("yesterday"), 0);
    }

    /// Listed keywords said close together make a highlight.
    #[test]
    fn keywords_said_make_a_highlight() {
        let mut i = inputs(Vec::new());
        i.speech = Some(vec![line(300, 306, "the wurm is up, pull the wurm")]);
        assert!(suggest_highlights(&i, &HighlightParams::default()).is_empty());
        i.keywords = vec![Range::new(at(301), at(302)), Range::new(at(305), at(306))];
        let out = suggest_highlights(&i, &HighlightParams::default());
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(out[0].reason.contains("2 keywords"), "{}", out[0].reason);
    }

    #[test]
    fn a_single_loot_is_not_enough() {
        let out = suggest_highlights(
            &inputs(vec![ev(HighlightKind::Loot, 100, 100)]),
            &HighlightParams::default(),
        );
        assert!(out.is_empty());
    }

    #[test]
    fn a_cluster_is_one_range_and_never_exceeds_the_limit() {
        let events = vec![
            ev(HighlightKind::Fight, 100, 108),
            ev(HighlightKind::Death, 109, 109),
            ev(HighlightKind::Loot, 112, 112),
            ev(HighlightKind::Loot, 114, 114),
        ];
        let p = HighlightParams::with_limit(at(20));
        let out = suggest_highlights(&inputs(events), &p);
        assert_eq!(out.len(), 1);
        let r = out[0].range;
        assert!(r.len() <= at(20), "{r:?}");
        assert!(r.start <= at(100) && r.end >= at(115), "{r:?}");
        assert_eq!(out[0].reason, "1 death, 1 fight, 2 loot drops");
    }

    #[test]
    fn candidates_are_apart_sorted_best_first_and_limited_in_count() {
        let mut events = vec![ev(HighlightKind::Death, 50, 50)];
        // A better one: death + level up + fight.
        events.extend([
            ev(HighlightKind::Death, 200, 200),
            ev(HighlightKind::LevelUp, 203, 203),
            ev(HighlightKind::Fight, 196, 200),
        ]);
        // Close to the first: part of its window or kept away by the gap.
        events.push(ev(HighlightKind::Death, 400, 400));
        let p = HighlightParams {
            max_count: 2,
            ..HighlightParams::default()
        };
        let out = suggest_highlights(&inputs(events), &p);
        assert_eq!(out.len(), 2);
        assert!(out[0].score >= out[1].score);
        assert!(out[0].range.start <= at(200) && out[0].range.end > at(203));
        for w in out.windows(2) {
            assert!(!w[0].range.overlaps(w[1].range));
        }
    }

    #[test]
    fn ranges_stay_inside_the_timeline_and_on_whole_seconds() {
        let mut i = inputs(vec![ev(HighlightKind::Death, 0, 0)]);
        i.duration = at(8);
        let out = suggest_highlights(&i, &HighlightParams::default());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].range, Range::new(at(0), at(8)));
        let mut i = inputs(vec![ev(HighlightKind::Death, 599, 599)]);
        i.duration = Ns(599 * SEC + SEC / 2);
        let out = suggest_highlights(&i, &HighlightParams::default());
        assert!(out[0].range.end <= i.duration);
        assert_eq!(out[0].range.start.0 % SEC, 0);
        assert_eq!(out[0].range.end.0 % SEC, 0);
    }

    #[test]
    fn laughter_and_exclamations_count_as_energy() {
        let i = HighlightInputs {
            duration: at(300),
            events: Some(Vec::new()),
            speech: Some(vec![
                line(100, 103, "oh my god we did it!!!"),
                line(103, 106, "haha that was insane"),
                line(200, 210, "so I think we should go left here"),
            ]),
            low_activity: None,
            keywords: Vec::new(),
        };
        let out = suggest_highlights(&i, &HighlightParams::default());
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(out[0].range.start <= at(100) && out[0].range.end >= at(106));
        assert!(out[0].reason.contains("laughter"), "{}", out[0].reason);
        assert!(out[0].reason.contains("exclamations"), "{}", out[0].reason);
        assert!(out[0].range.end < at(150), "calm talk is not a highlight");
    }

    #[test]
    fn dead_video_lowers_a_window_and_busy_video_is_noted() {
        let events = vec![
            ev(HighlightKind::Loot, 100, 100),
            ev(HighlightKind::Loot, 102, 102),
        ];
        // 4.0 from the loot alone passes; a quiet picture takes it below.
        let mut quiet = inputs(events.clone());
        quiet.low_activity = Some(vec![Range::new(at(0), at(600))]);
        assert!(suggest_highlights(&quiet, &HighlightParams::default()).is_empty());
        let mut busy = inputs(events);
        busy.low_activity = Some(Vec::new());
        let out = suggest_highlights(&busy, &HighlightParams::default());
        assert_eq!(out.len(), 1);
        assert!(out[0].reason.ends_with("busy video"), "{}", out[0].reason);
    }

    #[test]
    fn without_events_or_transcript_nothing_is_proposed() {
        let i = HighlightInputs {
            duration: at(300),
            events: None,
            speech: None,
            low_activity: Some(Vec::new()),
            keywords: Vec::new(),
        };
        assert!(suggest_highlights(&i, &HighlightParams::default()).is_empty());
        assert!(
            suggest_highlights(&HighlightInputs::default(), &HighlightParams::default()).is_empty()
        );
    }

    #[test]
    fn it_is_deterministic() {
        let i = inputs(vec![
            ev(HighlightKind::Death, 100, 100),
            ev(HighlightKind::Death, 300, 300),
        ]);
        let p = HighlightParams::default();
        assert_eq!(suggest_highlights(&i, &p), suggest_highlights(&i, &p));
    }

    #[test]
    fn punch_ins_sit_on_the_peaks_with_a_lead_and_a_reason() {
        let i = inputs(vec![
            ev(HighlightKind::Death, 100, 100),
            ev(HighlightKind::Loot, 200, 200),
            // Too weak on its own (a zone change is 1.0).
            ev(HighlightKind::Zone, 300, 300),
        ]);
        let out = suggest_punch_ins(&i, &PunchInParams::default());
        assert_eq!(out.len(), 2, "{out:?}");
        // Best first: the death (4.0), 1 s lead, 3 s long.
        assert_eq!((out[0].at, out[0].len), (at(99), at(3)));
        assert_eq!(out[0].score, 4.0);
        assert_eq!(out[0].reason, "1 death");
        assert_eq!(out[1].at, at(199));
        assert_eq!(out[1].reason, "1 loot drop");
    }

    #[test]
    fn punch_ins_keep_apart_and_stay_inside_the_timeline() {
        let i = inputs(vec![
            ev(HighlightKind::Death, 100, 100),
            ev(HighlightKind::LevelUp, 104, 104),
            ev(HighlightKind::Death, 0, 0),
            ev(HighlightKind::Death, 599, 599),
        ]);
        let out = suggest_punch_ins(&i, &PunchInParams::default());
        // 104 is within the 8 s gap of 100: dropped. 0 starts at 0 (no lead
        // before the start); 599 has only 1 s left after its lead, which is
        // less than half of 3 s: skipped... it keeps 2 s here, so it stays.
        let starts: Vec<i64> = out.iter().map(|s| s.at.0 / SEC).collect();
        assert!(starts.contains(&99) && !starts.contains(&103), "{starts:?}");
        assert!(starts.contains(&0));
        for s in &out {
            assert!(s.at.0 >= 0 && s.at.0 + s.len.0 <= at(600).0, "{s:?}");
        }
        // Count limit.
        let one = suggest_punch_ins(
            &i,
            &PunchInParams {
                max_count: 1,
                ..PunchInParams::default()
            },
        );
        assert_eq!(one.len(), 1);
    }

    #[test]
    fn punch_ins_follow_laughter_and_need_a_signal() {
        let i = HighlightInputs {
            duration: at(100),
            events: None,
            speech: Some(vec![line(40, 42, "haha that was great")]),
            low_activity: None,
            keywords: Vec::new(),
        };
        let out = suggest_punch_ins(&i, &PunchInParams::default());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].at, at(39));
        assert_eq!(out[0].reason, "laughter");
        // Nothing to go on: nothing proposed, and a busy picture is not one.
        let none = HighlightInputs {
            duration: at(100),
            events: None,
            speech: None,
            low_activity: Some(Vec::new()),
            keywords: Vec::new(),
        };
        assert!(suggest_punch_ins(&none, &PunchInParams::default()).is_empty());
        // Deterministic.
        assert_eq!(out, suggest_punch_ins(&i, &PunchInParams::default()));
    }
}
