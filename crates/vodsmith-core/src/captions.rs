//! Captions on the edited timeline: transcript words anchored in
//! source time are mapped through the clips (the same mapping as the API's
//! `/v1/transcript`, [`Project::map_source_range`]), words in cut-out ranges
//! are dropped, and the rest is rebuilt into caption lines.
//!
//! Pure functions; the transcript type lives in `vodsmith-media`, so callers
//! hand in plain [`SourceWord`]s.

use crate::model::{AssetId, Project, SourceRange};
use crate::time::{Ns, Range};

/// Longest caption line, in characters.
pub const MAX_CHARS: usize = 42;
/// Longest caption, in nanoseconds (6 s).
pub const MAX_DURATION: Ns = Ns(6_000_000_000);
/// A silence longer than this between two words starts a new caption.
pub const MAX_GAP: Ns = Ns(1_500_000_000);
/// Source and timeline gaps between neighbours differing by more than this
/// mean a cut lies between them.
const CUT_TOLERANCE: i64 = 1_000_000;

/// A transcript word in source time of `asset`.
#[derive(Clone, Debug, PartialEq)]
pub struct SourceWord {
    pub asset: AssetId,
    pub start: i64,
    pub end: i64,
    pub text: String,
}

/// One spoken word of a [`Caption`] on the timeline: where it is
/// said, for the highlighted-word caption style.
#[derive(Clone, Debug, PartialEq)]
pub struct CaptionWord {
    pub range: Range,
    pub text: String,
}

/// One caption: timeline range and its text.
#[derive(Clone, Debug, PartialEq)]
pub struct Caption {
    pub range: Range,
    pub text: String,
    /// The words of `text` in order, with their own timeline ranges (the
    /// caption's range spans them).
    pub words: Vec<CaptionWord>,
}

struct Placed {
    asset: AssetId,
    src: (i64, i64),
    tl: Range,
    /// Timeline seconds per source second where the word is shown (the
    /// inverse of the clip speed).
    tl_per_src: f64,
    text: String,
}

/// Builds captions for the timeline, or for `range` of it (times are then
/// relative to the range start, like an export of that range). Words that
/// are mostly cut out are omitted; a word that straddles a cut keeps its
/// larger visible piece.
pub fn build_captions(
    project: &Project,
    words: &[SourceWord],
    range: Option<Range>,
) -> Vec<Caption> {
    // Indexed once for the whole batch rather than scanning every clip per
    // word; it maps exactly as `Project::map_source_range_covered` does.
    let index = project.source_index();
    let mut placed: Vec<Placed> = Vec::new();
    for w in words {
        let text = w.text.trim();
        if text.is_empty() {
            continue;
        }
        let (s, e) = (w.start, w.end.max(w.start));
        let pieces = index.map_source_range_covered(SourceRange {
            asset: w.asset,
            range: Range::new(Ns(s), Ns(e.max(s + 1))),
        });
        // Each place the word is shown counts on its own (footage used twice
        // is captioned twice); pieces either side of a cut that meet on the
        // timeline are already merged into one.
        for (tl, covered) in pieces {
            // Mostly cut out here: drop this piece. (`covered` is source
            // time, so a sped-up word is not mistaken for a cut one.)
            if (covered.0 as f64) < 0.5 * ((e - s).max(1) as f64) {
                continue;
            }
            placed.push(Placed {
                asset: w.asset,
                src: (s, e),
                tl,
                tl_per_src: tl.len().0 as f64 / covered.0.max(1) as f64,
                text: text.to_string(),
            });
        }
    }
    placed.sort_by_key(|p| (p.tl.start, p.tl.end));

    if let Some(r) = range {
        placed.retain(|p| p.tl.start >= r.start && p.tl.start < r.end);
    }
    let shift = range.map_or(Ns::ZERO, |r| r.start);

    let mut out: Vec<Caption> = Vec::new();
    let mut cur: Option<(Range, String, Vec<CaptionWord>)> = None;
    let mut prev: Option<&Placed> = None;
    for p in &placed {
        let tl = Range::new(
            p.tl.start - shift,
            range.map_or(p.tl.end, |r| p.tl.end.min(r.end)) - shift,
        );
        let starts_new = match (&cur, prev) {
            (Some((r, text, _)), Some(pr)) => {
                let cut = pr.asset != p.asset || {
                    let src_gap = p.src.0 - pr.src.1;
                    let tl_gap = p.tl.start.0 - pr.tl.end.0;
                    let want_gap = (src_gap as f64 * pr.tl_per_src).round() as i64;
                    (want_gap - tl_gap).abs() > CUT_TOLERANCE
                };
                cut || text.chars().count() + 1 + p.text.chars().count() > MAX_CHARS
                    || tl.end - r.start > MAX_DURATION
                    || tl.start - r.end > MAX_GAP
            }
            _ => false,
        };
        if starts_new {
            let (r, text, words) = cur.take().expect("checked above");
            out.push(Caption {
                range: r,
                text,
                words,
            });
        }
        let word = CaptionWord {
            range: tl,
            text: p.text.clone(),
        };
        match &mut cur {
            Some((r, text, words)) => {
                r.end = r.end.max(tl.end);
                text.push(' ');
                text.push_str(&p.text);
                words.push(word);
            }
            None => cur = Some((tl, p.text.clone(), vec![word])),
        }
        prev = Some(p);
    }
    if let Some((r, text, words)) = cur {
        out.push(Caption {
            range: r,
            text,
            words,
        });
    }
    // Captions must not overlap (words from stacked clips could).
    for i in 1..out.len() {
        let next_start = out[i].range.start;
        if out[i - 1].range.end > next_start {
            let end = next_start.max(out[i - 1].range.start);
            out[i - 1].range.end = end;
            out[i - 1].words.retain(|w| w.range.start < end);
            for w in &mut out[i - 1].words {
                w.range.end = w.range.end.min(end);
            }
        }
    }
    out.retain(|c| c.range.end > c.range.start);
    out
}

/// Most words shown together in the word caption style.
pub const GROUP_WORDS: usize = 3;
/// A pause longer than this between two words ends a word group.
pub const GROUP_GAP: Ns = Ns(700_000_000);

/// One state of the word caption style: a group of words on screen with
/// `active` highlighted, for `range`.
#[derive(Clone, Debug, PartialEq)]
pub struct WordCue {
    pub range: Range,
    pub words: Vec<String>,
    pub active: usize,
}

/// Word groups of 1 to [`GROUP_WORDS`] words (at most `max_chars` characters
/// with spaces, a longer single word stands alone), one cue per word of each
/// group: the cue starts when the word starts and lasts until the next word
/// of the group starts (the last one until its word ends), so the group
/// stays up while its words are spoken and the highlight steps along.
/// Cues never overlap and have a positive length.
pub fn word_groups(captions: &[Caption], max_chars: usize) -> Vec<WordCue> {
    let max_chars = max_chars.max(1);
    let mut cues: Vec<WordCue> = Vec::new();
    for c in captions {
        let mut i = 0;
        while i < c.words.len() {
            let mut j = i + 1;
            let mut chars = c.words[i].text.chars().count();
            while j < c.words.len()
                && j - i < GROUP_WORDS
                && chars + 1 + c.words[j].text.chars().count() <= max_chars
                && c.words[j].range.start - c.words[j - 1].range.end <= GROUP_GAP
            {
                chars += 1 + c.words[j].text.chars().count();
                j += 1;
            }
            let group = &c.words[i..j];
            let texts: Vec<String> = group.iter().map(|w| w.text.clone()).collect();
            for (k, w) in group.iter().enumerate() {
                let mut start = w.range.start;
                if let Some(prev) = cues.last() {
                    start = start.max(prev.range.end);
                }
                let end = group.get(k + 1).map_or(w.range.end, |n| n.range.start);
                if end > start {
                    cues.push(WordCue {
                        range: Range::new(start, end),
                        words: texts.clone(),
                        active: k,
                    });
                }
            }
            i = j;
        }
    }
    cues
}

/// `HH:MM:SS,mmm`, rounded to the millisecond.
pub fn srt_time(t: Ns) -> String {
    let ms_total = (t.0.max(0) + 500_000) / 1_000_000;
    let (ms, s_total) = (ms_total % 1000, ms_total / 1000);
    let (s, m_total) = (s_total % 60, s_total / 60);
    let (m, h) = (m_total % 60, m_total / 60);
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

/// The SubRip file for `captions` (CRLF-free, trailing newline).
pub fn to_srt(captions: &[Caption]) -> String {
    let mut s = String::new();
    for (i, c) in captions.iter().enumerate() {
        s.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            srt_time(c.range.start),
            srt_time(c.range.end),
            c.text
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Clip, TrackId};
    use crate::query::check_invariants;
    use crate::testutil::*;

    #[test]
    fn srt_time_format() {
        assert_eq!(srt_time(Ns(0)), "00:00:00,000");
        assert_eq!(srt_time(Ns(3_723_456_000_000)), "01:02:03,456");
        assert_eq!(srt_time(Ns(1_999_600_000)), "00:00:02,000");
    }

    #[test]
    fn srt_layout() {
        let c = vec![
            Caption {
                range: Range::new(secs(1), secs(2)),
                text: "hello there".into(),
                words: Vec::new(),
            },
            Caption {
                range: Range::new(secs(3), secs(4)),
                text: "bye".into(),
                words: Vec::new(),
            },
        ];
        assert_eq!(
            to_srt(&c),
            "1\n00:00:01,000 --> 00:00:02,000\nhello there\n\n2\n00:00:03,000 --> 00:00:04,000\nbye\n\n"
        );
    }

    fn w(start_ms: i64, end_ms: i64, text: &str) -> SourceWord {
        SourceWord {
            asset: GAME,
            start: start_ms * 1_000_000,
            end: end_ms * 1_000_000,
            text: format!(" {text}"),
        }
    }

    /// Source 0..10 at timeline 0, source 20..30 at timeline 10 (10..20 cut).
    fn edited() -> Project {
        let mut p = project_with_assets();
        let second = Clip {
            source_in: secs(20),
            ..clip(11, V1, secs(10), secs(10))
        };
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10)), second]);
        p
    }

    fn texts(c: &[Caption]) -> Vec<&str> {
        c.iter().map(|c| c.text.as_str()).collect()
    }

    #[test]
    fn words_merge_into_lines_and_cut_text_is_omitted() {
        let p = edited();
        let words = [
            w(1000, 1400, "hello"),
            w(1500, 1900, "world"),
            w(12_000, 12_400, "deleted"), // inside the cut
            w(21_000, 21_400, "after"),
            w(21_500, 21_900, "cut"),
        ];
        let c = build_captions(&p, &words, None);
        // "world" and "after" are 19.1 s apart in source, 9.1 s on the
        // timeline: a cut, so they never share a line.
        assert_eq!(texts(&c), ["hello world", "after cut"]);
        assert_eq!(c[0].range, Range::new(secs(1), Ns(1_900_000_000)));
        assert_eq!(c[1].range, Range::new(secs(11), Ns(11_900_000_000)));
    }

    #[test]
    fn a_cut_splits_a_line_even_without_a_timeline_gap() {
        let p = edited();
        // 9.6..10 ends at the cut; 20.0.. begins right after on the timeline.
        let words = [w(9_600, 10_000, "before"), w(20_000, 20_400, "after")];
        let c = build_captions(&p, &words, None);
        assert_eq!(texts(&c), ["before", "after"]);
    }

    #[test]
    fn captions_keep_each_words_timeline_range() {
        let p = edited();
        let c = build_captions(
            &p,
            &[w(1000, 1400, "hello"), w(1500, 1900, "world")],
            Some(Range::new(secs(1), secs(5))),
        );
        // Relative to the range start (1 s).
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].words.len(), 2);
        assert_eq!(c[0].words[0].text, "hello");
        assert_eq!(c[0].words[0].range, Range::new(Ns(0), Ns(400_000_000)));
        assert_eq!(
            c[0].words[1].range,
            Range::new(Ns(500_000_000), Ns(900_000_000))
        );
    }

    fn cw(a: i64, b: i64, t: &str) -> CaptionWord {
        CaptionWord {
            range: Range::new(Ns(a), Ns(b)),
            text: t.into(),
        }
    }

    #[test]
    fn word_groups_step_the_highlight_through_groups_of_three() {
        let words = vec![
            cw(0, 300, "one"),
            cw(400, 700, "two"),
            cw(800, 1000, "three"),
            cw(1100, 1400, "four"),
            cw(1500, 1900, "five"),
        ];
        let cap = Caption {
            range: Range::new(Ns(0), Ns(1900)),
            text: "one two three four five".into(),
            words,
        };
        let cues = word_groups(&[cap], 32);
        let got: Vec<(i64, i64, usize, usize)> = cues
            .iter()
            .map(|c| (c.range.start.0, c.range.end.0, c.words.len(), c.active))
            .collect();
        assert_eq!(
            got,
            vec![
                (0, 400, 3, 0), // the group stays up through the gap
                (400, 800, 3, 1),
                (800, 1000, 3, 2),
                (1100, 1500, 2, 0),
                (1500, 1900, 2, 1),
            ]
        );
        assert_eq!(cues[0].words, ["one", "two", "three"]);
    }

    #[test]
    fn word_groups_respect_width_pauses_and_never_overlap() {
        // Width: "abcd efgh" is 9 chars, more than 8 with a third word.
        let cap = Caption {
            range: Range::new(Ns(0), Ns(10)),
            text: String::new(),
            words: vec![cw(0, 10, "abcd"), cw(10, 20, "efgh"), cw(20, 30, "ij")],
        };
        let cues = word_groups(std::slice::from_ref(&cap), 9);
        assert_eq!(
            cues.iter().map(|c| c.words.len()).collect::<Vec<_>>(),
            [2, 2, 1]
        );
        // A long pause starts a new group.
        let cap = Caption {
            range: Range::new(Ns(0), Ns(0)),
            text: String::new(),
            words: vec![cw(0, 100, "a"), cw(2_000_000_000, 2_000_000_100, "b")],
        };
        let cues = word_groups(&[cap], 32);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[1].words, ["b"]);
        // Overlapping words are clamped to the previous cue's end.
        let cap = Caption {
            range: Range::new(Ns(0), Ns(0)),
            text: String::new(),
            words: vec![cw(0, 500, "x"), cw(300, 800, "y")],
        };
        let cues = word_groups(&[cap], 32);
        assert!(cues.windows(2).all(|w| w[0].range.end <= w[1].range.start));
        assert!(cues.iter().all(|c| c.range.end > c.range.start));
    }

    #[test]
    fn word_across_a_cut_keeps_its_larger_visible_part() {
        let p = edited();
        let kept = build_captions(&p, &[w(9_500, 10_100, "kept")], None);
        assert_eq!(texts(&kept), ["kept"]);
        assert_eq!(kept[0].range, Range::new(Ns(9_500_000_000), secs(10)));
        let dropped = build_captions(&p, &[w(9_800, 10_400, "gone")], None);
        assert!(dropped.is_empty());
    }

    #[test]
    fn lines_obey_length_and_duration_limits() {
        let p = edited();
        // 10 words of 6 chars, 0.3 s apart: 42-char limit hits at 6 words.
        let words: Vec<SourceWord> = (0..10)
            .map(|i| w(i * 300, i * 300 + 250, "abcdef"))
            .collect();
        let c = build_captions(&p, &words, None);
        assert!(c.iter().all(|c| c.text.chars().count() <= MAX_CHARS));
        assert_eq!(c.len(), 2);
        // Slow speech: one word per second hits the 6 s limit.
        let slow: Vec<SourceWord> = (0..9).map(|i| w(i * 1000, i * 1000 + 500, "x")).collect();
        let c = build_captions(&p, &slow, None);
        assert!(c.iter().all(|c| c.range.len() <= MAX_DURATION));
        assert!(c.len() >= 2);
    }

    /// Source 0..10 placed twice on V1, at timeline 0 and 10.
    fn repeated() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(10)),
                clip(11, V1, secs(10), secs(10)),
            ],
        );
        p
    }

    #[test]
    fn footage_used_twice_is_captioned_at_both_places() {
        let p = repeated();
        let words = [w(1000, 2000, "hello")];
        let c = build_captions(&p, &words, None);
        assert_eq!(texts(&c), ["hello", "hello"]);
        assert_eq!(c[0].range, Range::new(secs(1), secs(2)));
        assert_eq!(c[1].range, Range::new(secs(11), secs(12)));
        // An export of the first use keeps its caption.
        let first = build_captions(&p, &words, Some(Range::new(secs(0), secs(10))));
        assert_eq!(texts(&first), ["hello"]);
        assert_eq!(first[0].range, Range::new(secs(1), secs(2)));
        let second = build_captions(&p, &words, Some(Range::new(secs(10), secs(20))));
        assert_eq!(texts(&second), ["hello"]);
        assert_eq!(second[0].range, Range::new(secs(1), secs(2)));
    }

    #[test]
    fn a_repeated_word_is_still_dropped_where_it_is_mostly_cut() {
        // Source 0..10 at timeline 0, then only source 1.8..10 at 10: the
        // second use shows 0.2 s of the 1 s word.
        let mut p = project_with_assets();
        let tail = Clip {
            source_in: Ns(1_800_000_000),
            ..clip(11, V1, secs(10), Ns(8_200_000_000))
        };
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10)), tail]);
        let c = build_captions(&p, &[w(1000, 2000, "hello")], None);
        assert_eq!(texts(&c), ["hello"]);
        assert_eq!(c[0].range, Range::new(secs(1), secs(2)));
    }

    /// `build_captions` as it was before the source index: one full clip
    /// scan per word through [`Project::map_source_range_covered`]. Kept as
    /// the reference the indexed version must match exactly.
    fn build_captions_reference(
        project: &Project,
        words: &[SourceWord],
        range: Option<Range>,
    ) -> Vec<Caption> {
        let mut placed: Vec<Placed> = Vec::new();
        for w in words {
            let text = w.text.trim();
            if text.is_empty() {
                continue;
            }
            let (s, e) = (w.start, w.end.max(w.start));
            let pieces = project.map_source_range_covered(SourceRange {
                asset: w.asset,
                range: Range::new(Ns(s), Ns(e.max(s + 1))),
            });
            // Each place the word is shown counts on its own (footage used twice
            // is captioned twice); pieces either side of a cut that meet on the
            // timeline are already merged into one.
            for (tl, covered) in pieces {
                // Mostly cut out here: drop this piece. (`covered` is source
                // time, so a sped-up word is not mistaken for a cut one.)
                if (covered.0 as f64) < 0.5 * ((e - s).max(1) as f64) {
                    continue;
                }
                placed.push(Placed {
                    asset: w.asset,
                    src: (s, e),
                    tl,
                    tl_per_src: tl.len().0 as f64 / covered.0.max(1) as f64,
                    text: text.to_string(),
                });
            }
        }
        placed.sort_by_key(|p| (p.tl.start, p.tl.end));

        if let Some(r) = range {
            placed.retain(|p| p.tl.start >= r.start && p.tl.start < r.end);
        }
        let shift = range.map_or(Ns::ZERO, |r| r.start);

        let mut out: Vec<Caption> = Vec::new();
        let mut cur: Option<(Range, String, Vec<CaptionWord>)> = None;
        let mut prev: Option<&Placed> = None;
        for p in &placed {
            let tl = Range::new(
                p.tl.start - shift,
                range.map_or(p.tl.end, |r| p.tl.end.min(r.end)) - shift,
            );
            let starts_new = match (&cur, prev) {
                (Some((r, text, _)), Some(pr)) => {
                    let cut = pr.asset != p.asset || {
                        let src_gap = p.src.0 - pr.src.1;
                        let tl_gap = p.tl.start.0 - pr.tl.end.0;
                        let want_gap = (src_gap as f64 * pr.tl_per_src).round() as i64;
                        (want_gap - tl_gap).abs() > CUT_TOLERANCE
                    };
                    cut || text.chars().count() + 1 + p.text.chars().count() > MAX_CHARS
                        || tl.end - r.start > MAX_DURATION
                        || tl.start - r.end > MAX_GAP
                }
                _ => false,
            };
            if starts_new {
                let (r, text, words) = cur.take().expect("checked above");
                out.push(Caption {
                    range: r,
                    text,
                    words,
                });
            }
            let word = CaptionWord {
                range: tl,
                text: p.text.clone(),
            };
            match &mut cur {
                Some((r, text, words)) => {
                    r.end = r.end.max(tl.end);
                    text.push(' ');
                    text.push_str(&p.text);
                    words.push(word);
                }
                None => cur = Some((tl, p.text.clone(), vec![word])),
            }
            prev = Some(p);
        }
        if let Some((r, text, words)) = cur {
            out.push(Caption {
                range: r,
                text,
                words,
            });
        }
        // Captions must not overlap (words from stacked clips could).
        for i in 1..out.len() {
            let next_start = out[i].range.start;
            if out[i - 1].range.end > next_start {
                let end = next_start.max(out[i - 1].range.start);
                out[i - 1].range.end = end;
                out[i - 1].words.retain(|w| w.range.start < end);
                for w in &mut out[i - 1].words {
                    w.range.end = w.range.end.min(end);
                }
            }
        }
        out.retain(|c| c.range.end > c.range.start);
        out
    }

    /// A small deterministic generator (xorshift64*), so failures replay.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        /// A number in `lo..hi`.
        fn range(&mut self, lo: i64, hi: i64) -> i64 {
            lo + (self.next() % (hi - lo) as u64) as i64
        }

        fn chance(&mut self, percent: u64) -> bool {
            self.next() % 100 < percent
        }
    }

    /// A random but valid timeline: one to three video tracks plus overlay
    /// and audio clips (which must be ignored), with gaps, cuts that skip
    /// source, footage reused from a few fixed takes, retimed clips, and
    /// clips on different video tracks stacked over each other.
    fn random_project(rng: &mut Rng) -> Project {
        use crate::model::{Track, TrackKind};
        use crate::time::Speed;
        let mut p = project_with_assets();
        let mut video = vec![V1];
        for _ in 0..rng.range(0, 3) {
            let id = TrackId(p.alloc_id());
            p.tracks.push(Track {
                id,
                kind: TrackKind::Video,
                name: format!("V{}", video.len() + 1),
                role: None,
                muted: false,
                solo: false,
                gain: 1.0,
            });
            video.push(id);
        }
        let speeds = [
            (1, 1),
            (1, 1),
            (1, 1),
            (2, 1),
            (1, 2),
            (3, 2),
            (4, 1),
            (1, 4),
            (5, 4),
        ];
        let mut clips = Vec::new();
        for &track in video.iter().chain([&O1, &A1]) {
            let mut t = rng.range(0, 60);
            for _ in 0..rng.range(0, 12) {
                let (asset, len) = if rng.chance(80) {
                    (GAME, 60 * 30)
                } else {
                    (BROLL, 30 * 30)
                };
                let (num, den) = speeds[rng.range(0, speeds.len() as i64) as usize];
                let speed = Speed::new(num, den).expect("valid speed");
                let dur = rng.range(3, 240);
                // Source frames played, rounded up, must fit in the asset.
                let src_len = (dur * num + den - 1) / den + 1;
                if src_len >= len {
                    continue;
                }
                // Reuse one of a few takes often, so footage repeats.
                let source_in = if rng.chance(40) {
                    [0, 90, 300][rng.range(0, 3) as usize].min(len - src_len)
                } else {
                    rng.range(0, len - src_len)
                };
                let id = p.alloc_id();
                clips.push(Clip {
                    asset,
                    source_in: frames(source_in),
                    speed,
                    ..clip(id, track, frames(t), frames(dur))
                });
                t += dur + if rng.chance(50) { 0 } else { rng.range(1, 90) };
            }
        }
        clips.sort_by_key(|c| (c.track, c.timeline_start));
        p.clips = clips;
        p
    }

    /// Words in source time, mostly in order like a transcript, with some
    /// overlapping, zero-length, reversed, blank and other-asset words.
    fn random_words(rng: &mut Rng) -> Vec<SourceWord> {
        let mut out = Vec::new();
        let mut t = rng.range(0, 2_000);
        for i in 0..rng.range(0, 200) {
            let asset = if rng.chance(85) { GAME } else { BROLL };
            let len = match rng.range(0, 10) {
                0 => 0,
                1 => -rng.range(1, 200),
                _ => rng.range(30, 1_500),
            };
            let start = if rng.chance(10) {
                rng.range(0, 60_000)
            } else {
                t
            };
            let text = match rng.range(0, 20) {
                0 => "  ".to_string(),
                1 => "a-rather-long-word-that-fills-a-line-alone".to_string(),
                _ => format!(" w{i}"),
            };
            out.push(SourceWord {
                asset,
                start: start * 1_000_000,
                end: (start + len) * 1_000_000,
                text,
            });
            t += len.max(0) + rng.range(0, 2_500);
        }
        out
    }

    #[test]
    fn indexed_captions_match_the_per_word_scan() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let (mut nonempty, mut repeated) = (0, 0);
        for case in 0..2_000 {
            let p = random_project(&mut rng);
            check_invariants(&p).unwrap_or_else(|e| panic!("case {case}: {e}"));
            let words = random_words(&mut rng);
            let range = rng.chance(30).then(|| {
                let a = rng.range(0, 400);
                Range::new(frames(a), frames(a + rng.range(1, 900)))
            });
            let want = build_captions_reference(&p, &words, range);
            assert_eq!(build_captions(&p, &words, range), want, "case {case}");
            nonempty += usize::from(!want.is_empty());
            repeated += usize::from(words.iter().any(|w| {
                let r = Range::new(Ns(w.start), Ns(w.end.max(w.start + 1)));
                p.map_source_range(SourceRange {
                    asset: w.asset,
                    range: r,
                })
                .len()
                    > 1
            }));
        }
        // The generator must actually produce captions, and words shown in
        // more than one place, most of the time.
        assert!(nonempty > 1_000, "only {nonempty} cases had captions");
        assert!(repeated > 500, "only {repeated} cases repeated a word");
    }

    /// Prints how long both versions take on 2,000 contiguous ten-second
    /// clips and 20,000 words. Run with
    /// `cargo test -p vodsmith-core --release -- --ignored --nocapture caption_timing`.
    #[test]
    #[ignore]
    fn caption_timing() {
        let mut p = project_with_assets();
        p.assets[0].duration = secs(20_000);
        let clips = (0..2_000)
            .map(|i| Clip {
                source_in: secs(10 * i),
                ..clip(100 + i as u64, V1, secs(10 * i), secs(10))
            })
            .collect();
        p.clips = clips;
        p.next_id = 3_000;
        check_invariants(&p).expect("valid timeline");
        let words: Vec<SourceWord> = (0..20_000)
            .map(|i| w(i * 1_000, i * 1_000 + 400, "word"))
            .collect();
        let time = |f: &dyn Fn() -> Vec<Caption>| {
            let mut best = std::time::Duration::MAX;
            let mut out = Vec::new();
            for _ in 0..3 {
                let t = std::time::Instant::now();
                out = f();
                best = best.min(t.elapsed());
            }
            (best, out)
        };
        let (old, want) = time(&|| build_captions_reference(&p, &words, None));
        let (new, got) = time(&|| build_captions(&p, &words, None));
        assert_eq!(got, want);
        println!(
            "{} captions: per-word scan {old:?}, indexed {new:?}",
            got.len()
        );
    }

    #[test]
    fn range_shifts_times() {
        let p = edited();
        let words = [w(1000, 1400, "early"), w(21_000, 21_400, "late")];
        let c = build_captions(&p, &words, Some(Range::new(secs(10), secs(20))));
        assert_eq!(texts(&c), ["late"]);
        assert_eq!(c[0].range.start, secs(1));
    }
}
