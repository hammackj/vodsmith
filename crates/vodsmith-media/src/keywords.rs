//! Transcript keywords: words and phrases the user cares about
//! (boss names, "wipe", catchphrases), found where they are said on the
//! edited timeline. The editor tags them on a lane of their own, the shorts
//! finder counts them as hot moments and chapters can be put at them.
//!
//! Two lists are merged: the global one (`settings.json`, every video) and
//! the series' own (`Series::keywords`). Matching ignores case and
//! punctuation and takes phrases word by word (`"oh no"` matches "Oh, no!").
//! [`suggest`] proposes more from the transcript itself: names (capitalised
//! mid-sentence), and words said unusually often.

use std::collections::HashMap;

use vodsmith_core::captions::Caption;
use vodsmith_core::time::Range;

/// One place a keyword is said, in timeline time.
#[derive(Clone, Debug, PartialEq)]
pub struct KeywordHit {
    /// The keyword as listed.
    pub keyword: String,
    pub range: Range,
    /// The words as said ("Oh, no!").
    pub said: String,
}

/// `word` lower-cased with its punctuation dropped (an inner `'` stays).
pub fn normalize(word: &str) -> String {
    word.chars()
        .filter(|c| c.is_alphanumeric() || *c == '\'')
        .collect::<String>()
        .trim_matches('\'')
        .to_lowercase()
}

/// The list in order, without blanks or repeats (case-insensitive).
pub fn merged<'a>(lists: impl IntoIterator<Item = &'a [String]>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for list in lists {
        for k in list {
            let k = k.trim();
            if k.is_empty() || out.iter().any(|o| o.eq_ignore_ascii_case(k)) {
                continue;
            }
            out.push(k.to_string());
        }
    }
    out
}

/// Every place one of `keywords` is said in `captions` (the timeline's
/// words), in timeline order. A longer keyword wins where two start at the
/// same word.
pub fn find_hits(captions: &[Caption], keywords: &[String]) -> Vec<KeywordHit> {
    let words: Vec<_> = captions.iter().flat_map(|c| &c.words).collect();
    let norm: Vec<String> = words.iter().map(|w| normalize(&w.text)).collect();
    let mut wanted: Vec<(Vec<String>, &String)> = keywords
        .iter()
        .map(|k| {
            let parts: Vec<String> = k
                .split_whitespace()
                .map(normalize)
                .filter(|p| !p.is_empty())
                .collect();
            (parts, k)
        })
        .filter(|(p, _)| !p.is_empty())
        .collect();
    wanted.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    let mut out = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let found = wanted.iter().find(|(parts, _)| {
            i + parts.len() <= words.len() && parts.iter().zip(&norm[i..]).all(|(a, b)| a == b)
        });
        match found {
            Some((parts, k)) => {
                let last = &words[i + parts.len() - 1];
                out.push(KeywordHit {
                    keyword: (*k).clone(),
                    range: Range::new(words[i].range.start, last.range.end),
                    said: words[i..i + parts.len()]
                        .iter()
                        .map(|w| w.text.trim())
                        .collect::<Vec<_>>()
                        .join(" "),
                });
                i += parts.len();
            }
            None => i += 1,
        }
    }
    out
}

/// Common words that are never suggested.
const STOPWORDS: &[&str] = &[
    "the", "and", "you", "that", "this", "with", "have", "for", "not", "but", "are", "was", "what",
    "just", "they", "there", "like", "yeah", "okay", "it's", "i'm", "that's", "don't", "can",
    "get", "got", "going", "gonna", "out", "all", "one", "here", "now", "know", "right", "think",
    "see", "come", "well", "let's", "how", "who", "his", "her", "him", "she", "our", "your",
    "from", "then", "them", "were", "will", "would", "could", "should", "there's", "about", "into",
    "some", "more", "time", "back", "really", "much", "want", "need", "because", "where", "when",
    "why", "did", "does", "doing", "been", "being", "can't", "i'll", "you're", "we're", "they're",
    "he's", "it", "is", "to", "of", "a", "in", "on", "at", "so", "we", "he", "me", "my", "be",
    "do", "go", "no", "yes", "oh", "uh", "um", "an", "or", "if", "up", "as", "by", "am", "us", "i",
    "ok", "hey", "also", "even", "still", "very", "too", "way", "make", "good", "look", "little",
    "thing", "things", "kind", "any", "over", "down", "off", "only", "first", "two", "next",
    "take", "say", "said", "maybe", "sure", "actually", "probably",
];

/// A suggested keyword and how often it is said.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub keyword: String,
    pub count: usize,
    /// "name" (capitalised mid-sentence) or "often said".
    pub why: &'static str,
}

/// Up to `max` keywords worth tagging that are not in `known`: names
/// (capitalised other than at a sentence start, at least twice) first, then
/// words said at least five times; never stopwords or words under 4
/// letters. Most said first.
pub fn suggest(captions: &[Caption], known: &[String], max: usize) -> Vec<Suggestion> {
    let known: Vec<String> = known.iter().map(|k| normalize(k)).collect();
    let mut counts: HashMap<String, (usize, usize, String)> = HashMap::new();
    let mut sentence_start = true;
    for w in captions.iter().flat_map(|c| &c.words) {
        let text = w.text.trim();
        let n = normalize(text);
        let capital = text
            .trim_start_matches(|c: char| !c.is_alphanumeric())
            .starts_with(|c: char| c.is_uppercase());
        if n.chars().count() >= 4 && !STOPWORDS.contains(&n.as_str()) && !known.contains(&n) {
            let e = counts.entry(n).or_insert((0, 0, text.to_string()));
            e.0 += 1;
            if capital && !sentence_start {
                e.1 += 1;
                e.2 = text
                    .trim_matches(|c: char| !c.is_alphanumeric() && c != '\'')
                    .to_string();
            }
        }
        sentence_start = text.ends_with(['.', '!', '?']);
    }
    let mut out: Vec<Suggestion> = counts
        .into_iter()
        .filter_map(|(n, (count, caps, shown))| {
            if caps >= 2 && caps * 2 >= count {
                Some(Suggestion {
                    keyword: shown,
                    count,
                    why: "name",
                })
            } else if count >= 5 {
                Some(Suggestion {
                    keyword: n,
                    count,
                    why: "often said",
                })
            } else {
                None
            }
        })
        .collect();
    out.sort_by(|a, b| {
        (a.why != "name")
            .cmp(&(b.why != "name"))
            .then(b.count.cmp(&a.count))
            .then(a.keyword.cmp(&b.keyword))
    });
    out.truncate(max);
    out
}

/// Where chapters go at keyword hits: the first time each keyword is said
/// (or, with `every`, each time), at least `min_gap` apart and that far from
/// the chapters already in `existing`. Named after the keyword. In timeline
/// order.
pub fn chapter_points(
    hits: &[KeywordHit],
    every: bool,
    min_gap: vodsmith_core::time::Ns,
    existing: &[vodsmith_core::time::Ns],
) -> Vec<(vodsmith_core::time::Ns, String)> {
    let mut taken: Vec<vodsmith_core::time::Ns> = existing.to_vec();
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for h in hits {
        let key = h.keyword.to_lowercase();
        if !every && seen.contains(&key) {
            continue;
        }
        let at = h.range.start;
        if taken.iter().any(|t| (t.0 - at.0).abs() < min_gap.0) {
            continue;
        }
        seen.push(key);
        taken.push(at);
        out.push((at, h.keyword.clone()));
    }
    out
}

/// The words of every cached transcript of `project`, mapped onto the
/// edited timeline (as captions; cut words are left out). Recordings without
/// a transcript give nothing.
pub fn timeline_captions(
    project: &vodsmith_core::model::Project,
    db: &crate::cache::CacheDb,
) -> crate::error::Result<Vec<Caption>> {
    let mut words = Vec::new();
    for a in &project.assets {
        let Some(art) = db.latest_artifact(&a.cache_key, crate::cache::ArtifactKind::Transcript)?
        else {
            continue;
        };
        let Some(data) = art.data else { continue };
        let tr = crate::transcript::Transcript::from_json(&data)?;
        words.extend(crate::shorts::source_words(a.id, &tr));
    }
    Ok(vodsmith_core::captions::build_captions(
        project, &words, None,
    ))
}

#[cfg(test)]
mod tests {
    use vodsmith_core::captions::CaptionWord;
    use vodsmith_core::time::Ns;

    use super::*;

    /// Captions with one word a second from `t0` seconds.
    fn said(t0: i64, text: &str) -> Caption {
        let words: Vec<CaptionWord> = text
            .split_whitespace()
            .enumerate()
            .map(|(i, w)| {
                let s = (t0 + i as i64) * 1_000_000_000;
                CaptionWord {
                    range: Range::new(Ns(s), Ns(s + 800_000_000)),
                    text: w.to_string(),
                }
            })
            .collect();
        Caption {
            range: Range::new(words[0].range.start, words.last().unwrap().range.end),
            text: text.into(),
            words,
        }
    }

    #[test]
    fn keywords_and_phrases_are_found_whatever_the_case_and_punctuation() {
        let caps = vec![
            said(10, "Oh, no! The Wurm is up."),
            said(30, "we wiped on the wurm again"),
        ];
        let kw = vec!["wurm".to_string(), "oh no".to_string(), "wipe".to_string()];
        let hits = find_hits(&caps, &kw);
        let found: Vec<(&str, i64)> = hits
            .iter()
            .map(|h| (h.keyword.as_str(), h.range.start.0 / 1_000_000_000))
            .collect();
        assert_eq!(found, [("oh no", 10), ("wurm", 13), ("wurm", 34)]);
        assert_eq!(hits[0].said, "Oh, no!");
        assert_eq!(hits[0].range.end, Ns(11_800_000_000));
        // "wiped" is not "wipe".
        assert!(!hits.iter().any(|h| h.keyword == "wipe"));
    }

    #[test]
    fn chapters_go_at_the_first_hit_of_each_keyword() {
        let caps = vec![
            said(5, "the wurm"),
            said(30, "wurm again"),
            said(100, "now Nagafen"),
            said(400, "Nagafen down, then the wurm"),
        ];
        let kw = vec!["wurm".to_string(), "nagafen".to_string()];
        let hits = find_hits(&caps, &kw);
        let gap = Ns(60_000_000_000);
        let first = chapter_points(&hits, false, gap, &[]);
        let at: Vec<(i64, &str)> = first
            .iter()
            .map(|(t, n)| (t.0 / 1_000_000_000, n.as_str()))
            .collect();
        assert_eq!(at, [(6, "wurm"), (101, "nagafen")]);
        // Every hit, a minute apart; an existing chapter near 400 s blocks it.
        let every = chapter_points(&hits, true, gap, &[Ns(390_000_000_000)]);
        let at: Vec<i64> = every.iter().map(|(t, _)| t.0 / 1_000_000_000).collect();
        assert_eq!(at, [6, 101]);
    }

    #[test]
    fn lists_merge_without_repeats() {
        let global = ["Wurm".to_string(), " ".to_string()];
        let series = ["wurm".to_string(), "Nagafen".to_string()];
        assert_eq!(merged([&global[..], &series[..]]), ["Wurm", "Nagafen"]);
    }

    #[test]
    fn names_and_often_said_words_are_suggested() {
        let caps = vec![
            said(0, "we are going to fight Nagafen today."),
            said(20, "Nagafen hits hard, watch Nagafen closely"),
            said(40, "pull pull pull pull pull the trash"),
            said(60, "Nagafen is down."),
        ];
        let s = suggest(&caps, &[], 10);
        assert_eq!(s[0].keyword, "Nagafen");
        assert_eq!(s[0].why, "name");
        assert!(
            s.iter()
                .any(|x| x.keyword == "pull" && x.why == "often said")
        );
        // Known ones are not suggested again; stopwords never.
        let s = suggest(&caps, &["nagafen".to_string()], 10);
        assert!(!s.iter().any(|x| x.keyword == "Nagafen"));
        assert!(!s.iter().any(|x| x.keyword == "today"));
    }
}
