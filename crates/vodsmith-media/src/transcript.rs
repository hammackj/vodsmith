//! Transcript data model and the grouping of whisper tokens into words.
//! Pure data: no whisper dependency, so it is always compiled.
//!
//! All times are integer nanoseconds in the **source time** of the asset
//! (decision Q10), never timeline time.

use serde::{Deserialize, Serialize};

use vodsmith_core::time::{Ns, Range};

use crate::cache::{Artifact, ArtifactKind, CacheDb, params_hash};
use crate::error::Result;

/// Bump when the stored JSON or the decoding parameters change.
const FORMAT: &str = "v1";

/// Params hash of the stored transcript artifact: model + language.
pub fn transcript_params_hash(model: &str, language: &str) -> String {
    params_hash(&["transcript", FORMAT, model, language])
}

/// Loads a cached transcript, if present. Always compiled, so the editor can
/// show transcripts without the `whisper` feature.
pub fn load_cached(
    db: &CacheDb,
    key: &str,
    model: &str,
    language: &str,
) -> Result<Option<Transcript>> {
    let h = transcript_params_hash(model, language);
    match db.get_artifact(key, ArtifactKind::Transcript, &h)? {
        Some(Artifact { data: Some(d), .. }) => Ok(Some(Transcript::from_json(&d)?)),
        _ => Ok(None),
    }
}

/// Cached transcript for `key`: the `preferred` model's first, else any known
/// model's (English), best first.
pub fn load_any(db: &CacheDb, key: &str, preferred: &str) -> Option<Transcript> {
    let names = std::iter::once(preferred).chain(crate::models::MODELS.iter().map(|m| m.name));
    names
        .into_iter()
        .find_map(|m| load_cached(db, key, m, "en").ok().flatten())
}

/// Source-time range to delete for the words `first..=last` of `words` (a
/// transcript's flat word list), snapped to the middle of the inter-word gap
/// on each side so neighbouring words are not clipped. Without a neighbour
/// (first/last word of the transcript) or when the neighbour overlaps, the
/// edge of the word itself is used. Out-of-range indices are clamped; `None`
/// for an empty list. Frame snapping happens after mapping to the timeline.
pub fn word_gap_range(words: &[Word], first: usize, last: usize) -> Option<Range> {
    if words.is_empty() {
        return None;
    }
    let last = last.min(words.len() - 1);
    let first = first.min(last);
    let start = match first.checked_sub(1).map(|i| &words[i]) {
        Some(prev) if prev.end <= words[first].start => (prev.end + words[first].start) / 2,
        _ => words[first].start,
    };
    let end = match words.get(last + 1) {
        Some(next) if words[last].end <= next.start => (words[last].end + next.start) / 2,
        _ => words[last].end,
    };
    Some(Range::new(Ns(start), Ns(end.max(start))))
}

const NS_PER_CS: i64 = 10_000_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub start: i64,
    pub end: i64,
    pub text: String,
    /// Probability of the word: the product of its tokens' probabilities.
    pub prob: f32,
}

/// Whether a segment's text is only a tag Whisper writes for what is not
/// speech: `[BLANK_AUDIO]`, `[MUSIC]`, `(silence)`, `*laughs*`.
pub fn is_tag(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty()
        && [('[', ']'), ('(', ')'), ('*', '*')]
            .iter()
            .any(|(a, b)| t.starts_with(*a) && t.ends_with(*b))
}

/// What Whisper tends to write over silence or noise ("Thank you." every 30
/// s through a quiet stretch): such a segment is only speech when the mic
/// was heard during it.
pub fn is_filler(text: &str) -> bool {
    let t: String = text
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .to_lowercase();
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    matches!(
        t.as_str(),
        "" | "you"
            | "thank you"
            | "thank you very much"
            | "thanks"
            | "thanks for watching"
            | "thank you for watching"
            | "bye"
            | "so"
            | "okay"
            | "the end"
    )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Segment {
    pub start: i64,
    pub end: i64,
    pub text: String,
    pub words: Vec<Word>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    /// Model name, e.g. `medium.en`.
    pub model: String,
    pub language: String,
    pub segments: Vec<Segment>,
}

impl Transcript {
    pub fn to_json(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    pub fn from_json(bytes: &[u8]) -> Result<Transcript> {
        Ok(serde_json::from_slice(bytes)?)
    }

    pub fn words(&self) -> impl Iterator<Item = &Word> {
        self.segments.iter().flat_map(|s| s.words.iter())
    }

    /// [`word_gap_range`] over this transcript's words.
    pub fn word_gap_range(&self, first: usize, last: usize) -> Option<Range> {
        let words: Vec<Word> = self.words().cloned().collect();
        word_gap_range(&words, first, last)
    }

    /// The whole text, segments joined by a space.
    pub fn text(&self) -> String {
        let parts: Vec<&str> = self.segments.iter().map(|s| s.text.as_str()).collect();
        parts.join(" ")
    }
}

/// A text token as whisper reports it. Times are centiseconds from the start
/// of the audio handed to whisper. Special tokens (timestamps, `[_BEG_]`, ...)
/// must already be filtered out by the caller.
#[derive(Clone, Debug, PartialEq)]
pub struct RawToken {
    pub text: String,
    pub t0_cs: i64,
    pub t1_cs: i64,
    pub prob: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RawSegment {
    pub t0_cs: i64,
    pub t1_cs: i64,
    pub text: String,
    pub tokens: Vec<RawToken>,
}

fn cs_to_ns(cs: i64, offset_ns: i64) -> i64 {
    cs * NS_PER_CS + offset_ns
}

/// Groups tokens into words (a token with a leading space starts a new word;
/// punctuation and word pieces attach to the previous one), converts to
/// source-time nanoseconds (`offset_ns` is the source time of sample 0) and
/// makes the word times monotonic: whisper sometimes reports a zero-length or
/// slightly backwards token.
pub fn build_segments(raw: &[RawSegment], offset_ns: i64) -> Vec<Segment> {
    let mut out = Vec::new();
    let mut prev_end = i64::MIN;
    for seg in raw {
        let text = seg.text.trim().to_string();
        if text.is_empty() {
            continue;
        }
        let mut words: Vec<Word> = Vec::new();
        for t in &seg.tokens {
            if t.text.is_empty() {
                continue;
            }
            let starts_word = t.text.starts_with(char::is_whitespace);
            let piece = t.text.trim();
            if piece.is_empty() {
                continue;
            }
            match words.last_mut() {
                Some(w) if !starts_word => {
                    w.text.push_str(piece);
                    w.end = cs_to_ns(t.t1_cs, offset_ns);
                    w.prob *= t.prob;
                }
                _ => words.push(Word {
                    start: cs_to_ns(t.t0_cs, offset_ns),
                    end: cs_to_ns(t.t1_cs, offset_ns),
                    text: piece.to_string(),
                    prob: t.prob,
                }),
            }
        }
        let start = cs_to_ns(seg.t0_cs, offset_ns).max(prev_end);
        let mut cursor = start;
        for w in &mut words {
            w.start = w.start.max(cursor);
            w.end = w.end.max(w.start);
            cursor = w.end;
        }
        let end = cs_to_ns(seg.t1_cs, offset_ns).max(cursor).max(start);
        prev_end = end;
        out.push(Segment {
            start,
            end,
            text,
            words,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(text: &str, t0: i64, t1: i64) -> RawToken {
        RawToken {
            text: text.into(),
            t0_cs: t0,
            t1_cs: t1,
            prob: 0.5,
        }
    }

    fn w(start: i64, end: i64) -> Word {
        Word {
            start,
            end,
            text: "x".into(),
            prob: 1.0,
        }
    }

    #[test]
    fn gap_range_snaps_to_gap_middles() {
        let ws = [w(100, 200), w(300, 400), w(600, 700)];
        // Middle word: halfway through both gaps.
        assert_eq!(
            word_gap_range(&ws, 1, 1),
            Some(Range::new(Ns(250), Ns(500)))
        );
        // Adjacent words 0..=1: no neighbour before, gap after.
        assert_eq!(
            word_gap_range(&ws, 0, 1),
            Some(Range::new(Ns(100), Ns(500)))
        );
        // Last word (clip edge): keeps its own end.
        assert_eq!(
            word_gap_range(&ws, 2, 2),
            Some(Range::new(Ns(500), Ns(700)))
        );
        // Clamped indices, empty list.
        assert_eq!(
            word_gap_range(&ws, 2, 9),
            Some(Range::new(Ns(500), Ns(700)))
        );
        assert_eq!(word_gap_range(&[], 0, 0), None);
    }

    #[test]
    fn gap_range_touching_and_overlapping_neighbours() {
        // Touching: boundary is the shared edge. Overlapping: word edge.
        let ws = [w(0, 100), w(100, 200), w(150, 300)];
        assert_eq!(
            word_gap_range(&ws, 1, 1),
            Some(Range::new(Ns(100), Ns(200)))
        );
        assert_eq!(
            word_gap_range(&ws, 2, 2),
            Some(Range::new(Ns(150), Ns(300)))
        );
    }

    #[test]
    fn cached_transcript_roundtrip_without_whisper() {
        let db = CacheDb::open_in_memory().unwrap();
        assert!(load_cached(&db, "k", "tiny.en", "en").unwrap().is_none());
        let t = Transcript {
            model: "tiny.en".into(),
            language: "en".into(),
            segments: vec![],
        };
        db.put_artifact(&Artifact::ready(
            "k",
            ArtifactKind::Transcript,
            &transcript_params_hash("tiny.en", "en"),
            None,
            Some(t.to_json().unwrap()),
        ))
        .unwrap();
        assert_eq!(load_cached(&db, "k", "tiny.en", "en").unwrap(), Some(t));
    }

    #[test]
    fn groups_pieces_and_punctuation_into_words() {
        let raw = [RawSegment {
            t0_cs: 0,
            t1_cs: 100,
            text: " We'll see.".into(),
            tokens: vec![
                tok(" We", 0, 30),
                tok("'ll", 30, 50),
                tok(" see", 60, 90),
                tok(".", 90, 100),
            ],
        }];
        let s = build_segments(&raw, 0);
        let w: Vec<&str> = s[0].words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(w, ["We'll", "see."]);
        assert_eq!(s[0].words[0].start, 0);
        assert_eq!(s[0].words[0].end, 500_000_000);
        assert_eq!(s[0].words[1].end, 1_000_000_000);
        assert!((s[0].words[0].prob - 0.25).abs() < 1e-6);
        assert_eq!(s[0].text, "We'll see.");
    }

    #[test]
    fn applies_source_offset_and_stays_monotonic() {
        let raw = [
            RawSegment {
                t0_cs: 100,
                t1_cs: 300,
                text: " a b c".into(),
                tokens: vec![
                    tok(" a", 100, 200),
                    tok(" b", 150, 150),
                    tok(" c", 140, 300),
                ],
            },
            // Starts before the previous segment ended.
            RawSegment {
                t0_cs: 250,
                t1_cs: 400,
                text: " d".into(),
                tokens: vec![tok(" d", 250, 400)],
            },
        ];
        let off = 5_000_000_000;
        let s = build_segments(&raw, off);
        assert_eq!(s[0].start, off + 1_000_000_000);
        let times: Vec<(i64, i64)> = s
            .iter()
            .flat_map(|x| x.words.iter().map(|w| (w.start, w.end)))
            .collect();
        for p in times.windows(2) {
            assert!(p[1].0 >= p[0].1, "{p:?}");
        }
        assert!(times.iter().all(|(a, b)| b >= a));
        assert!(s[1].start >= s[0].end);
    }

    #[test]
    fn drops_empty_segments() {
        let raw = [RawSegment {
            t0_cs: 0,
            t1_cs: 10,
            text: "  ".into(),
            tokens: vec![],
        }];
        assert!(build_segments(&raw, 0).is_empty());
    }

    #[test]
    fn json_round_trip() {
        let t = Transcript {
            model: "tiny.en".into(),
            language: "en".into(),
            segments: build_segments(
                &[RawSegment {
                    t0_cs: 0,
                    t1_cs: 50,
                    text: " hi".into(),
                    tokens: vec![tok(" hi", 0, 50)],
                }],
                7,
            ),
        };
        assert_eq!(Transcript::from_json(&t.to_json().unwrap()).unwrap(), t);
        assert_eq!(t.text(), "hi");
        assert_eq!(t.words().count(), 1);
    }
}
