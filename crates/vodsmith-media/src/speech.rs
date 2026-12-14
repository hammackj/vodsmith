//! Where a recording's own voice is: the spans of speech on the Mic
//! stream, in source time, for "Trim dead ends".
//!
//! Only the stream with the Mic role counts. "Discord" (other people) and the
//! game or music streams never decide where speech starts or ends.
//!
//! Sources, best first:
//! 1. the cached transcript: each word is a span (words ignore breaths,
//!    clicks and keyboard noise);
//! 2. the cached Mic silence ranges: the complement is sound, and sound
//!    shorter than `min_speech` (a cough, a mic bump) is dropped.
//!
//! Missing silence is computed on demand through the job queue
//! ([`ensure`]); the transcript is never started here (it is slow and
//! optional).

use serde::Serialize;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Asset, AssetId, AudioRole, Project};
use vodsmith_core::time::{Ns, Range};

use crate::cache::CacheDb;
use crate::ingest;
use crate::jobs::{JobQueue, JobState};
use crate::proxy::{audio_path, proxy_dir};
use crate::settings::AnalysisSettings;
use crate::silence::{SilenceJob, SilenceResult};
use crate::transcript::{self, Word};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechSource {
    Transcript,
    Silence,
}

impl SpeechSource {
    pub fn word(self) -> &'static str {
        match self {
            SpeechSource::Transcript => "transcript",
            SpeechSource::Silence => "mic silence",
        }
    }
}

/// Speech of one recording's Mic stream.
#[derive(Clone, Debug, PartialEq)]
pub struct AssetSpeech {
    pub asset: AssetId,
    pub stream: u32,
    pub source: SpeechSource,
    /// Ascending, source time.
    pub spans: Vec<Range>,
}

impl AssetSpeech {
    /// Start of the first speech.
    pub fn first(&self) -> Option<Ns> {
        self.spans.first().map(|r| r.start)
    }

    /// End of the last speech.
    pub fn last(&self) -> Option<Ns> {
        self.spans.last().map(|r| r.end)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SpeechError {
    #[error("{0}: no audio stream has the Mic role")]
    NoMic(String),
    #[error("{0}: no speech found on the Mic stream")]
    NoSpeech(String),
    #[error("{0}: the Mic stream is not analyzed yet")]
    NotAnalyzed(String),
    #[error("{0}")]
    Failed(String),
}

/// The Mic-role audio stream of `asset` (its index, which names the proxy
/// WAV).
pub fn mic_stream(asset: &Asset) -> Option<u32> {
    asset
        .audio
        .iter()
        .find(|a| a.role == AudioRole::Mic)
        .map(|a| a.index)
}

fn name(asset: &Asset) -> String {
    asset.path.file_name().map_or_else(
        || asset.id.to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Words that are not speech: whisper's `[BLANK_AUDIO]`, `(music)`,
/// `*clicking*` and bare punctuation.
fn is_speech_word(w: &Word) -> bool {
    let t = w.text.trim();
    t.chars().any(char::is_alphanumeric)
        && !(t.starts_with('[')
            || t.starts_with('(')
            || t.starts_with('*')
            || t.starts_with('\u{266a}'))
}

/// One span per transcript word.
pub fn spans_from_words<'a>(words: impl Iterator<Item = &'a Word>) -> Vec<Range> {
    let mut v: Vec<Range> = words
        .filter(|w| is_speech_word(w))
        .map(|w| Range::new(Ns(w.start), Ns(w.end.max(w.start))))
        .collect();
    v.sort_by_key(|r| r.start);
    v
}

/// The sound between silent ranges, over `[0, duration)`, without bursts
/// shorter than `min_speech`.
pub fn spans_from_silence(silence: &[Range], duration: Ns, min_speech: Ns) -> Vec<Range> {
    let mut out = Vec::new();
    let mut at = Ns::ZERO;
    let mut sound = |from: Ns, to: Ns| {
        if to.0 - from.0 >= min_speech.0.max(1) {
            out.push(Range::new(from, to));
        }
    };
    for s in silence {
        sound(at, s.start.min(duration));
        at = at.max(s.end);
    }
    sound(at, duration);
    out
}

/// Speech from what is already cached. `NotAnalyzed` when there is neither a
/// transcript nor Mic silence.
pub fn cached(
    db: &CacheDb,
    asset: &Asset,
    settings: &AnalysisSettings,
) -> Result<AssetSpeech, SpeechError> {
    let who = name(asset);
    let stream = mic_stream(asset).ok_or_else(|| SpeechError::NoMic(who.clone()))?;
    let (source, spans) =
        if let Some(t) = transcript::load_any(db, &asset.cache_key, &settings.whisper_model) {
            (SpeechSource::Transcript, spans_from_words(t.words()))
        } else {
            let params = settings.mic_params();
            let sil = SilenceResult::load(db, &asset.cache_key, stream, &params)
                .map_err(|e| SpeechError::Failed(format!("{who}: {e}")))?
                .ok_or_else(|| SpeechError::NotAnalyzed(who.clone()))?;
            (
                SpeechSource::Silence,
                spans_from_silence(
                    &sil.ranges,
                    asset.duration,
                    Ns::from_secs_f64(settings.min_speech_secs),
                ),
            )
        };
    if spans.is_empty() {
        return Err(SpeechError::NoSpeech(who));
    }
    Ok(AssetSpeech {
        asset: asset.id,
        stream,
        source,
        spans,
    })
}

/// [`cached`], computing the Mic silence through the job queue when it is
/// missing (and the audio proxy first, when that is missing too).
pub async fn ensure(
    queue: &JobQueue,
    db: &CacheDb,
    paths: &ProjectPaths,
    asset: &Asset,
    settings: &AnalysisSettings,
) -> Result<AssetSpeech, SpeechError> {
    match cached(db, asset, settings) {
        Err(SpeechError::NotAnalyzed(who)) => {
            let stream = mic_stream(asset).ok_or_else(|| SpeechError::NoMic(who.clone()))?;
            let wav = audio_path(&proxy_dir(paths, &asset.cache_key), stream);
            if !wav.is_file() {
                if !asset.path.is_file() {
                    return Err(SpeechError::Failed(format!(
                        "{who}: the original is offline, so the Mic audio cannot be analyzed"
                    )));
                }
                ingest::ensure_audio(queue, db, paths, &asset.cache_key, &asset.path)
                    .await
                    .map_err(|e| SpeechError::Failed(format!("{who}: {e}")))?;
            }
            let id = queue.submit(SilenceJob::new(
                paths,
                db.clone(),
                &asset.cache_key,
                stream,
                settings.mic_params(),
            ));
            match queue.wait(id).await.map(|s| s.state) {
                Some(JobState::Done | JobState::Skipped) => {}
                Some(JobState::Failed(m)) => {
                    return Err(SpeechError::Failed(format!("{who}: silence: {m}")));
                }
                _ => return Err(SpeechError::Failed(format!("{who}: silence: cancelled"))),
            }
            cached(db, asset, settings)
        }
        other => other,
    }
}

/// What [`for_timeline`] found.
#[derive(Debug, Default)]
pub struct TimelineSpeech {
    pub assets: Vec<AssetSpeech>,
    /// Recordings on the timeline that gave no speech, with the reason.
    pub problems: Vec<SpeechError>,
}

/// Speech of every recording that has media on the timeline.
pub async fn for_timeline(
    queue: &JobQueue,
    db: &CacheDb,
    paths: &ProjectPaths,
    project: &Project,
    settings: &AnalysisSettings,
) -> TimelineSpeech {
    let mut out = TimelineSpeech::default();
    for a in &project.assets {
        if !project
            .clips
            .iter()
            .any(|c| !c.is_title() && c.asset == a.id)
        {
            continue;
        }
        match ensure(queue, db, paths, a, settings).await {
            Ok(s) => out.assets.push(s),
            Err(e) => out.problems.push(e),
        }
    }
    out
}

/// Like [`for_timeline`] but only from the cache; nothing is computed.
pub fn cached_for_timeline(
    db: &CacheDb,
    project: &Project,
    settings: &AnalysisSettings,
) -> TimelineSpeech {
    let mut out = TimelineSpeech::default();
    for a in &project.assets {
        if !project
            .clips
            .iter()
            .any(|c| !c.is_title() && c.asset == a.id)
        {
            continue;
        }
        match cached(db, a, settings) {
            Ok(s) => out.assets.push(s),
            Err(e) => out.problems.push(e),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::{Artifact, ArtifactKind};
    use crate::transcript::{Segment, Transcript};
    use vodsmith_core::model::AudioStreamInfo;

    fn secs(v: f64) -> Ns {
        Ns::from_secs_f64(v)
    }

    fn rng(a: f64, b: f64) -> Range {
        Range::new(secs(a), secs(b))
    }

    fn asset(roles: &[AudioRole]) -> Asset {
        Asset {
            id: AssetId(1),
            path: "/media/x.mkv".into(),
            cache_key: "k".into(),
            duration: secs(100.0),
            video: None,
            audio: roles
                .iter()
                .enumerate()
                .map(|(i, r)| AudioStreamInfo {
                    index: i as u32,
                    title: None,
                    channels: 2,
                    sample_rate: 48_000,
                    role: *r,
                })
                .collect(),
            recorded_at: None,
            content_key: None,
            size: None,
            recorded_start: None,
        }
    }

    #[test]
    fn silence_complement_ignores_short_bursts() {
        // Silent 0-10 (a 0.2 s cough at 4 s is inside a silence that was
        // split by it), speech 10-20, silence 20-30, burst 0.3 s, silence.
        let sil = [
            rng(0.0, 4.0),
            rng(4.2, 10.0),
            rng(20.0, 30.0),
            rng(30.3, 90.0),
        ];
        let v = spans_from_silence(&sil, secs(100.0), secs(0.4));
        assert_eq!(v, vec![rng(10.0, 20.0), rng(90.0, 100.0)]);
    }

    #[test]
    fn no_silence_means_all_sound_and_all_silence_means_none() {
        assert_eq!(
            spans_from_silence(&[], secs(5.0), secs(0.4)),
            vec![rng(0.0, 5.0)]
        );
        assert!(spans_from_silence(&[rng(0.0, 5.0)], secs(5.0), secs(0.4)).is_empty());
    }

    fn word(t: &str, a: f64, b: f64) -> Word {
        Word {
            start: secs(a).0,
            end: secs(b).0,
            text: t.into(),
            prob: 0.9,
        }
    }

    #[test]
    fn words_skip_non_speech_tokens() {
        let w = [
            word("[BLANK_AUDIO]", 0.0, 3.0),
            word("Hello", 3.0, 3.4),
            word("(music)", 4.0, 5.0),
            word("world.", 6.0, 6.5),
            word("--", 7.0, 7.1),
        ];
        let v = spans_from_words(w.iter());
        assert_eq!(v, vec![rng(3.0, 3.4), rng(6.0, 6.5)]);
    }

    #[test]
    fn transcript_wins_over_silence_and_needs_a_mic() {
        let db = CacheDb::open_in_memory().unwrap();
        let settings = AnalysisSettings::default();
        let a = asset(&[AudioRole::Mix, AudioRole::Mic, AudioRole::Other]);
        assert_eq!(mic_stream(&a), Some(1));
        // Nothing cached yet.
        assert!(matches!(
            cached(&db, &a, &settings),
            Err(SpeechError::NotAnalyzed(_))
        ));
        // Silence only: speech between 12 s and 80 s.
        let sil = SilenceResult {
            window: Ns(50_000_000),
            ranges: vec![rng(0.0, 12.0), rng(80.0, 100.0)],
            rms_db: vec![],
        };
        db.put_artifact(&Artifact::ready(
            "k",
            ArtifactKind::Silence,
            &settings.mic_params().hash(1),
            None,
            Some(sil.encode()),
        ))
        .unwrap();
        let s = cached(&db, &a, &settings).unwrap();
        assert_eq!(s.source, SpeechSource::Silence);
        assert_eq!((s.first(), s.last()), (Some(secs(12.0)), Some(secs(80.0))));
        // A transcript takes over.
        let t = Transcript {
            model: settings.whisper_model.clone(),
            language: "en".into(),
            segments: vec![Segment {
                start: secs(15.0).0,
                end: secs(70.0).0,
                text: "a b".into(),
                words: vec![word("a", 15.0, 15.3), word("b", 69.5, 70.0)],
            }],
        };
        db.put_artifact(&Artifact::ready(
            "k",
            ArtifactKind::Transcript,
            &transcript::transcript_params_hash(&settings.whisper_model, "en"),
            None,
            Some(t.to_json().unwrap()),
        ))
        .unwrap();
        let s = cached(&db, &a, &settings).unwrap();
        assert_eq!(s.source, SpeechSource::Transcript);
        assert_eq!((s.first(), s.last()), (Some(secs(15.0)), Some(secs(70.0))));
        // No Mic role: Discord / game streams are never used.
        let none = asset(&[AudioRole::Mix, AudioRole::Game, AudioRole::Other]);
        assert!(matches!(
            cached(&db, &none, &settings),
            Err(SpeechError::NoMic(_))
        ));
    }

    #[test]
    fn silent_mic_is_no_speech() {
        let db = CacheDb::open_in_memory().unwrap();
        let settings = AnalysisSettings::default();
        let a = asset(&[AudioRole::Mic]);
        let sil = SilenceResult {
            window: Ns(50_000_000),
            ranges: vec![rng(0.0, 100.0)],
            rms_db: vec![],
        };
        db.put_artifact(&Artifact::ready(
            "k",
            ArtifactKind::Silence,
            &settings.mic_params().hash(0),
            None,
            Some(sil.encode()),
        ))
        .unwrap();
        assert!(matches!(
            cached(&db, &a, &settings),
            Err(SpeechError::NoSpeech(_))
        ));
    }
}
