//! The game's voice-over: speech in the Game stream while the mic is quiet
//! (quest dialogue, cutscenes, NPCs talking).
//!
//! Found by transcribing the Game stream with whisper into its own artifact
//! ([`ArtifactKind::VoiceOver`], never mixed with the mic's transcript, so
//! captions, shorts and keywords still only hear the mic). A segment of
//! that transcript is voice-over when it reads like speech (enough real
//! words, whisper fairly sure of them, not one of the phrases it writes over
//! music and noise); the voice-over spans are those segments minus where the
//! mic speaks. `Boost` effects raise the Game track over them (see
//! `vodsmith_core::ducking`), and the rough cut treats them like speech.

use std::path::PathBuf;

use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Asset, AssetId, AudioRole, Project};
use vodsmith_core::time::{Ns, Range};

use crate::cache::{Artifact, ArtifactKind, CacheDb};
use crate::proxy;
use crate::settings::AnalysisSettings;
use crate::speech::{self, SpeechError};
use crate::transcript::{Segment, Transcript, is_filler, is_tag, transcript_params_hash};

/// The Game-role audio stream of `asset` (its index, which names the proxy
/// WAV).
pub fn game_stream(asset: &Asset) -> Option<u32> {
    asset
        .audio
        .iter()
        .find(|a| a.role == AudioRole::Game)
        .map(|a| a.index)
}

/// The game stream's proxy WAV, if the asset has a game stream.
pub fn game_wav(paths: &ProjectPaths, asset: &Asset) -> Option<PathBuf> {
    game_stream(asset).map(|s| proxy::audio_path(&proxy::proxy_dir(paths, &asset.cache_key), s))
}

/// The cached voice-over transcript of `key` made with `model`.
pub fn load_cached(db: &CacheDb, key: &str, model: &str) -> Option<Transcript> {
    let h = transcript_params_hash(model, "en");
    match db.get_artifact(key, ArtifactKind::VoiceOver, &h).ok()? {
        Some(Artifact { data: Some(d), .. }) => Transcript::from_json(&d).ok(),
        _ => None,
    }
}

/// The cached voice-over transcript of `key`: the `preferred` model's
/// first, else any known model's.
pub fn load_any(db: &CacheDb, key: &str, preferred: &str) -> Option<Transcript> {
    std::iter::once(preferred)
        .chain(crate::models::MODELS.iter().map(|m| m.name))
        .find_map(|m| load_cached(db, key, m))
}

/// What counts as voice-over.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VoiceOverParams {
    /// Mean word probability a segment needs (whisper is unsure of what it
    /// "hears" in music and spell effects).
    pub min_prob: f32,
    /// Real words a segment needs.
    pub min_words: usize,
    /// Segments closer than this are one stretch of voice-over.
    pub join_gap: Ns,
    /// Kept clear around the mic's speech.
    pub mic_pad: Ns,
    /// Longest a word can last: whisper stretches a word over the quiet or
    /// music before it (a 13 s "What"), so only its last `max_word` counts.
    pub max_word: Ns,
    /// A line repeated this many times in a row is whisper looping over
    /// music ("Gather your weapons." every 18 s for four minutes), not
    /// voice-over.
    pub max_repeats: usize,
    /// Shorter pieces are dropped, and so are pieces with fewer than
    /// `min_words` whole words left once the mic is cut out (the slivers of
    /// a line the creator talked over).
    pub min_len: Ns,
}

impl Default for VoiceOverParams {
    fn default() -> Self {
        VoiceOverParams {
            min_prob: 0.4,
            min_words: 2,
            join_gap: Ns::from_secs_f64(1.2),
            mic_pad: Ns::from_secs_f64(0.3),
            max_word: Ns::from_secs_f64(1.2),
            max_repeats: 3,
            min_len: Ns::from_secs_f64(1.0),
        }
    }
}

fn is_word(text: &str) -> bool {
    let t = text.trim();
    t.chars().any(char::is_alphanumeric)
        && !(t.starts_with('[') || t.starts_with('(') || t.starts_with('*'))
}

/// The words of `seg` that count, each cut to its last `max_word`
/// (source-time ranges), if the segment reads like speech; else `None`.
fn voice_words(seg: &Segment, p: &VoiceOverParams) -> Option<Vec<Range>> {
    if is_tag(&seg.text) || is_filler(&seg.text) {
        return None;
    }
    let words: Vec<_> = seg.words.iter().filter(|w| is_word(&w.text)).collect();
    if words.len() < p.min_words.max(1) {
        return None;
    }
    let mean = words.iter().map(|w| w.prob).sum::<f32>() / words.len() as f32;
    if mean < p.min_prob {
        return None;
    }
    Some(
        words
            .iter()
            .map(|w| {
                let end = w.end.max(w.start);
                Range::new(Ns(w.start.max(end - p.max_word.0)), Ns(end))
            })
            .collect(),
    )
}

/// Where `seg` speaks, if it reads like speech: its words (each at most
/// `max_word` long) joined where they are closer than `join_gap`, so a
/// line whisper stretched over a long quiet splits around the quiet.
pub fn voice_spans(seg: &Segment, p: &VoiceOverParams) -> Vec<Range> {
    voice_words(seg, p).map_or_else(Vec::new, |w| join(w, p.join_gap))
}

/// The outer span of [`voice_spans`]: `None` when `seg` is not speech.
pub fn voice_span(seg: &Segment, p: &VoiceOverParams) -> Option<Range> {
    let v = voice_spans(seg, p);
    Some(Range::new(v.first()?.start, v.last()?.end))
}

/// `v` sorted, with ranges closer than `gap` joined.
fn join(mut v: Vec<Range>, gap: Ns) -> Vec<Range> {
    v.sort_by_key(|r| (r.start, r.end));
    let mut joined: Vec<Range> = Vec::with_capacity(v.len());
    for r in v {
        match joined.last_mut() {
            Some(last) if r.start - last.end < gap => last.end = last.end.max(r.end),
            _ => joined.push(r),
        }
    }
    joined
}

/// The segments of `t` whisper looped on: a run of at least `max_repeats`
/// in a row with the same words (case and punctuation aside).
fn looped(t: &Transcript, p: &VoiceOverParams) -> Vec<bool> {
    let key = |s: &Segment| {
        s.text
            .chars()
            .filter(|c| c.is_alphanumeric() || c.is_whitespace())
            .collect::<String>()
            .to_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let keys: Vec<String> = t.segments.iter().map(key).collect();
    let mut out = vec![false; keys.len()];
    let mut i = 0;
    while i < keys.len() {
        let mut j = i + 1;
        while j < keys.len() && keys[j] == keys[i] {
            j += 1;
        }
        if p.max_repeats > 1 && j - i >= p.max_repeats && !keys[i].is_empty() {
            out[i..j].fill(true);
        }
        i = j;
    }
    out
}

/// The voice-over of a recording (source time): the speech-like segments of
/// its voice-over transcript `t`, joined, without where the mic speaks
/// (`mic`, source time, padded by `mic_pad`). Ascending.
pub fn spans(t: &Transcript, mic: &[Range], p: &VoiceOverParams) -> Vec<Range> {
    let looped = looped(t, p);
    let words: Vec<Range> = t
        .segments
        .iter()
        .zip(&looped)
        .filter(|(_, l)| !**l)
        .filter_map(|(s, _)| voice_words(s, p))
        .flatten()
        .collect();
    let joined = join(words.clone(), p.join_gap);
    let mut mic: Vec<Range> = mic
        .iter()
        .filter(|r| !r.is_empty())
        .map(|r| Range::new(r.start - p.mic_pad, r.end + p.mic_pad))
        .collect();
    mic.sort_by_key(|r| r.start);
    let mut out = Vec::new();
    for r in joined {
        let mut at = r.start;
        for m in mic.iter().filter(|m| m.end > r.start && m.start < r.end) {
            if m.start > at {
                out.push(Range::new(at, m.start));
            }
            at = at.max(m.end);
        }
        if r.end > at {
            out.push(Range::new(at, r.end));
        }
    }
    let whole_words = |r: &Range| {
        words
            .iter()
            .filter(|w| w.start >= r.start && w.end <= r.end)
            .count()
    };
    out.retain(|r| r.end - r.start >= p.min_len && whole_words(r) >= p.min_words.max(1));
    out
}

/// The voice-over of one recording.
#[derive(Clone, Debug, PartialEq)]
pub struct AssetVoiceOver {
    pub asset: AssetId,
    /// The Game stream.
    pub stream: u32,
    /// Ascending, source time: where the game speaks and the mic is quiet.
    pub spans: Vec<Range>,
    /// Every line, also where the mic talks over it.
    pub full: Vec<Range>,
    pub transcript: Transcript,
}

/// What [`cached_for_timeline`] found.
#[derive(Debug, Default)]
pub struct TimelineVoiceOver {
    pub assets: Vec<AssetVoiceOver>,
    /// Recordings on the timeline with a Game stream but no voice-over
    /// transcript yet.
    pub missing: Vec<AssetId>,
    /// Recordings that gave nothing, with the reason.
    pub problems: Vec<String>,
}

fn name(asset: &Asset) -> String {
    asset.path.file_name().map_or_else(
        || asset.id.to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The voice-over of every recording on the timeline, from the cache only.
/// The mic's speech (transcript, else Mic silence) is cut out of it; a
/// recording whose mic is not analyzed yet is a problem, not all voice-over.
pub fn cached_for_timeline(
    db: &CacheDb,
    project: &Project,
    settings: &AnalysisSettings,
    p: &VoiceOverParams,
) -> TimelineVoiceOver {
    let mut out = TimelineVoiceOver::default();
    for a in &project.assets {
        if !project
            .clips
            .iter()
            .any(|c| !c.is_title() && c.asset == a.id)
        {
            continue;
        }
        let Some(stream) = game_stream(a) else {
            continue;
        };
        let Some(t) = load_any(db, &a.cache_key, &settings.whisper_model) else {
            out.missing.push(a.id);
            continue;
        };
        let mic = match speech::cached(db, a, settings) {
            Ok(s) => s.spans,
            Err(SpeechError::NoSpeech(_) | SpeechError::NoMic(_)) => Vec::new(),
            Err(e) => {
                out.problems.push(format!("{}: {e}", name(a)));
                continue;
            }
        };
        out.assets.push(AssetVoiceOver {
            asset: a.id,
            stream,
            spans: spans(&t, &mic, p),
            full: spans(&t, &[], p),
            transcript: t,
        });
    }
    out
}

/// Queues the voice-over transcript of the asset's Game stream. `Ok(None)`:
/// no Game stream. With `force` it runs even when it is cached.
#[cfg(feature = "whisper")]
pub fn submit(
    queue: &crate::jobs::JobQueue,
    db: &CacheDb,
    paths: &ProjectPaths,
    asset: &Asset,
    model: &str,
    force: bool,
) -> crate::error::Result<Option<crate::jobs::JobId>> {
    use crate::transcribe::{TranscribeJob, TranscribeOptions};
    let Some(wav) = game_wav(paths, asset) else {
        return Ok(None);
    };
    if !wav.exists() {
        return Err(crate::error::MediaError::Invalid(
            "the proxy audio is not built yet".into(),
        ));
    }
    let opts = TranscribeOptions {
        model: model.to_string(),
        language: "en".into(),
        ..Default::default()
    };
    let job = TranscribeJob::voice_over(asset.cache_key.clone(), wav, opts, db.clone());
    Ok(Some(if force {
        queue.submit_forced(job)
    } else {
        queue.submit(job)
    }))
}

#[cfg(not(feature = "whisper"))]
pub fn submit(
    _: &crate::jobs::JobQueue,
    _: &CacheDb,
    _: &ProjectPaths,
    _: &Asset,
    _: &str,
    _: bool,
) -> crate::error::Result<Option<crate::jobs::JobId>> {
    Err(crate::error::MediaError::Invalid(
        crate::transcribing::NOT_BUILT_IN.into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Word;

    fn s(v: f64) -> i64 {
        Ns::from_secs_f64(v).0
    }

    fn r(a: f64, b: f64) -> Range {
        Range::new(Ns(s(a)), Ns(s(b)))
    }

    fn seg(text: &str, from: f64, prob: f32) -> Segment {
        let words: Vec<Word> = text
            .split_whitespace()
            .enumerate()
            .map(|(i, w)| Word {
                start: s(from + i as f64 * 0.4),
                end: s(from + i as f64 * 0.4 + 0.35),
                text: format!(" {w}"),
                prob,
            })
            .collect();
        Segment {
            start: words.first().map_or(s(from), |w| w.start),
            end: words.last().map_or(s(from), |w| w.end),
            text: text.to_string(),
            words,
        }
    }

    fn transcript(segments: Vec<Segment>) -> Transcript {
        Transcript {
            model: "tiny.en".into(),
            language: "en".into(),
            segments,
        }
    }

    #[test]
    fn speech_counts_and_noise_does_not() {
        let p = VoiceOverParams::default();
        // A line of dialogue.
        assert_eq!(
            voice_span(&seg("Bring me five wolf pelts", 10.0, 0.8), &p),
            Some(r(10.0, 11.95))
        );
        // Whisper's filler over music, a tag, one word, an unsure guess.
        assert!(voice_span(&seg("Thank you for watching", 0.0, 0.9), &p).is_none());
        assert!(voice_span(&seg("[MUSIC]", 0.0, 0.9), &p).is_none());
        assert!(voice_span(&seg("Hmm", 0.0, 0.9), &p).is_none());
        assert!(voice_span(&seg("the the the the", 0.0, 0.1), &p).is_none());
    }

    #[test]
    fn close_lines_join_and_the_mic_is_cut_out() {
        let p = VoiceOverParams::default();
        let t = transcript(vec![
            seg("You there, traveler", 10.0, 0.8),     // 10.0 - 11.15
            seg("the orcs have taken", 12.0, 0.8),     // 12.0 - 13.55
            seg("Go speak to the captain", 30.0, 0.8), // 30.0 - 31.95
        ]);
        assert_eq!(spans(&t, &[], &p), vec![r(10.0, 13.55), r(30.0, 31.95)]);
        // The creator talks 11.0 - 12.0: the voice-over after it stays, 0.3 s
        // clear of the mic; the 0.7 s left before it (two words, but under
        // a second) is dropped.
        assert_eq!(
            spans(&t, &[r(11.0, 12.0)], &p),
            vec![r(12.3, 13.55), r(30.0, 31.95)]
        );
        // The creator talks over most of a line: the one word left is not
        // voice-over to boost.
        assert_eq!(spans(&t, &[r(29.0, 31.0)], &p), vec![r(10.0, 13.55)]);
        // The creator talks over the whole second line: nothing of it is kept.
        assert_eq!(spans(&t, &[r(29.0, 33.0)], &p), vec![r(10.0, 13.55)]);
    }

    /// A segment whose words whisper stretched to `len` seconds each.
    fn stretched(text: &str, from: f64, len: f64) -> Segment {
        let mut g = seg(text, from, 0.9);
        for (i, w) in g.words.iter_mut().enumerate() {
            w.start = s(from + i as f64 * len);
            w.end = s(from + (i + 1) as f64 * len);
        }
        g.start = g.words[0].start;
        g.end = g.words.last().unwrap().end;
        g
    }

    #[test]
    fn stretched_words_and_looped_lines_are_not_voice_over() {
        let p = VoiceOverParams::default();
        // "Hold the bridge" with each word over 6 s of quiet: only the last
        // 1.2 s of each word counts, so it splits into three short pieces
        // (each one word, so none of them is kept).
        let line = stretched("Hold the bridge", 100.0, 6.0);
        assert_eq!(
            voice_spans(&line, &p),
            vec![r(104.8, 106.0), r(110.8, 112.0), r(116.8, 118.0)]
        );
        assert_eq!(spans(&transcript(vec![line]), &[], &p), vec![]);
        // Whisper looping one line over music: four in a row are dropped,
        // the real lines around them stay.
        let mut segs = vec![seg("You there, traveler", 10.0, 0.8)];
        for i in 0..4 {
            segs.push(seg("Ready the wagons.", 20.0 + i as f64 * 5.0, 0.9));
        }
        segs.push(seg("Go speak to the captain", 60.0, 0.8));
        assert_eq!(
            spans(&transcript(segs.clone()), &[], &p),
            vec![r(10.0, 11.15), r(60.0, 61.95)]
        );
        // Said twice is just said twice.
        segs.drain(3..5);
        assert_eq!(
            spans(&transcript(segs), &[], &p),
            vec![
                r(10.0, 11.15),
                r(20.0, 21.15),
                r(25.0, 26.15),
                r(60.0, 61.95)
            ]
        );
    }
}
