//! Transcription job: mic-role proxy WAV -> 16 kHz mono -> whisper
//! -> [`Transcript`] stored as JSON in the cache.
//!
//! Compiled with the `whisper` feature. whisper.cpp slides its own 30 s
//! windows over the whole buffer; progress comes from its progress callback
//! and cancellation from its abort callback, which it polls inside the
//! encoder and decoder loops (well under the 250 ms the queue asks for).

use std::path::{Path, PathBuf};
use std::sync::Once;

use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters};

use crate::cache::{Artifact, ArtifactKind, CacheDb};
use crate::error::{MediaError, Result};
use crate::jobs::{AssetKey, Job, JobCtx, JobError, JobKind, Resource};
use crate::models;
use crate::resample;
use crate::transcript::{RawSegment, RawToken, Transcript, build_segments};

/// Share of the progress bar spent reading and resampling the WAV.
const READ_SHARE: f32 = 0.03;

pub use crate::transcript::transcript_params_hash;

#[derive(Clone, Debug)]
pub struct TranscribeOptions {
    pub model: String,
    /// ISO code (`en`) or `auto`.
    pub language: String,
    /// CPU threads for the parts whisper.cpp keeps on the CPU. `None` = half
    /// the logical cores, at most 16.
    pub threads: Option<i32>,
    pub use_gpu: bool,
}

impl Default for TranscribeOptions {
    fn default() -> Self {
        TranscribeOptions {
            model: models::DEFAULT_MODEL.to_string(),
            language: "en".to_string(),
            threads: None,
            use_gpu: true,
        }
    }
}

fn default_threads() -> i32 {
    let n = std::thread::available_parallelism().map_or(4, |n| n.get());
    (n / 2).clamp(1, 16) as i32
}

fn w(e: whisper_rs::WhisperError) -> MediaError {
    MediaError::Invalid(format!("whisper: {e}"))
}

/// Runs whisper over 16 kHz mono samples. Returns raw segments with times in
/// centiseconds from sample 0. `progress` gets 0..1; `cancel` is polled by
/// whisper while it runs.
///
/// Only the stretches with sound are transcribed ([`sound_spans`]), each in
/// its own whisper run. Over one long run, a long silent stretch (a mic that
/// dropped out for minutes) puts whisper into writing "you" for every 30 s
/// window, and it keeps doing so after the speech comes back, for the rest of
/// the recording.
pub fn transcribe_samples(
    model_path: &Path,
    opts: &TranscribeOptions,
    samples: &[f32],
    cancel: impl Fn() -> bool + 'static,
    progress: impl Fn(f32) + 'static,
) -> Result<Vec<RawSegment>> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    static HOOKS: Once = Once::new();
    HOOKS.call_once(whisper_rs::install_logging_hooks);

    let mut cp = WhisperContextParameters::default();
    cp.use_gpu(opts.use_gpu);
    let ctx = WhisperContext::new_with_params(model_path, cp).map_err(w)?;
    let mut state = ctx.create_state().map_err(w)?;

    let spans = sound_spans(samples);
    let total: usize = spans.iter().map(|(a, b)| b - a).sum::<usize>().max(1);
    let progress: Arc<dyn Fn(f32)> = Arc::new(progress);
    let cancel: Arc<dyn Fn() -> bool> = Arc::new(cancel);
    let flag = Arc::new(AtomicBool::new(false));
    let eot = ctx.token_eot();
    let mut out = Vec::new();
    let mut done = 0usize;

    for &(a, b) in &spans {
        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        p.set_language(Some(opts.language.as_str()));
        p.set_n_threads(opts.threads.unwrap_or_else(default_threads));
        p.set_token_timestamps(true);
        // No `[BLANK_AUDIO]` and the like over silence (the rough cut and the
        // captions want speech only).
        p.set_suppress_nst(true);
        // Each 30 s window is decoded on its own, not prompted with the text
        // before it, so one bad window does not carry on into the next.
        p.set_no_context(true);
        p.set_print_special(false);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_timestamps(false);
        let (prog, start, share) = (
            progress.clone(),
            done as f32 / total as f32,
            (b - a) as f32 / total as f32,
        );
        p.set_progress_callback_safe(move |pct: i32| prog(start + share * pct as f32 / 100.0));
        let (seen, cancel) = (flag.clone(), cancel.clone());
        // whisper-rs 0.16.0 bug: `set_abort_callback_safe` stores a boxed
        // `dyn FnMut` but its trampoline reads the pointer as the concrete
        // closure type, which segfaults. Naming the boxed type as `F` makes
        // both sides agree (the progress callback does this correctly already).
        let abort: Box<dyn FnMut() -> bool> = Box::new(move || {
            let c = cancel();
            if c {
                seen.store(true, Ordering::Relaxed);
            }
            c
        });
        p.set_abort_callback_safe(abort);

        let res = state.full(p, &samples[a..b]);
        if flag.load(Ordering::Relaxed) {
            return Err(MediaError::Cancelled);
        }
        res.map_err(w)?;

        // Whisper's times are from the span's first sample.
        let off = (a / SAMPLES_PER_CS) as i64;
        for seg in state.as_iter() {
            let mut tokens = Vec::new();
            for i in 0..seg.n_tokens() {
                let Some(tok) = seg.get_token(i) else {
                    continue;
                };
                let d = tok.token_data();
                if d.id >= eot {
                    continue; // special: timestamp, language, [_BEG_], ...
                }
                tokens.push(RawToken {
                    text: tok.to_str_lossy().map_err(w)?.into_owned(),
                    t0_cs: d.t0 + off,
                    t1_cs: d.t1 + off,
                    prob: tok.token_probability(),
                });
            }
            out.push(RawSegment {
                t0_cs: seg.start_timestamp() + off,
                t1_cs: seg.end_timestamp() + off,
                text: seg.to_str_lossy().map_err(w)?.into_owned(),
                tokens,
            });
        }
        done += b - a;
    }
    progress(1.0);
    out.retain(|s| !is_silent(samples, s.t0_cs, s.t1_cs));
    Ok(out)
}

/// 16 kHz samples per centisecond (whisper's time unit).
const SAMPLES_PER_CS: usize = 160;

/// The sample ranges worth transcribing: 0.5 s blocks whose peak reaches
/// [`SILENT_PEAK`], joined across gaps shorter than 3 s (pauses between
/// sentences) and padded by 0.5 s each side. A silent recording gives none.
fn sound_spans(samples: &[f32]) -> Vec<(usize, usize)> {
    const BLOCK: usize = 8_000; // 0.5 s
    const JOIN: usize = 6; // blocks: a gap under 3 s is a pause, not silence
    let loud: Vec<bool> = samples
        .chunks(BLOCK)
        .map(|c| c.iter().any(|x| x.abs() >= SILENT_PEAK))
        .collect();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (i, _) in loud.iter().enumerate().filter(|(_, l)| **l) {
        match spans.last_mut() {
            Some((_, end)) if i - *end < JOIN => *end = i + 1,
            _ => spans.push((i, i + 1)),
        }
    }
    spans
        .into_iter()
        .map(|(a, b)| {
            let a = (a * BLOCK).saturating_sub(BLOCK);
            let b = ((b + 1) * BLOCK).min(samples.len());
            // Start on a centisecond so the time offset is exact.
            (a - a % SAMPLES_PER_CS, b)
        })
        .collect()
}

/// Peak below which a segment's audio counts as silence (about -50 dBFS).
/// whisper writes text over silence ("you", "Thank you."), which would read
/// as speech to the rough cut and the captions.
const SILENT_PEAK: f32 = 0.003;

/// Whether the 16 kHz samples from `t0_cs` to `t1_cs` (centiseconds) are all
/// below [`SILENT_PEAK`]. An empty or out-of-range span is not silent, so a
/// segment is never dropped on bad times.
fn is_silent(samples: &[f32], t0_cs: i64, t1_cs: i64) -> bool {
    let at = |cs: i64| {
        (cs.max(0) as usize)
            .saturating_mul(SAMPLES_PER_CS)
            .min(samples.len())
    };
    let (a, b) = (at(t0_cs), at(t1_cs));
    if b <= a {
        return false;
    }
    samples[a..b].iter().all(|x| x.abs() < SILENT_PEAK)
}

/// Reads `wav` (a proxy `audio_<n>.wav`) and transcribes it. Word times are in
/// source time: `source_offset_ns` is the source time of the WAV's first
/// sample (0 for proxies made from the whole file).
pub fn transcribe_wav(
    wav: &Path,
    model_path: &Path,
    opts: &TranscribeOptions,
    source_offset_ns: i64,
    ctx: &JobCtx,
) -> Result<Transcript> {
    ctx.progress(0.0, "reading audio");
    let samples = resample::read_16k_mono(wav, &|| ctx.is_cancelled(), &|f| {
        ctx.progress(f * READ_SHARE, "reading audio")
    })?;
    if ctx.is_cancelled() {
        return Err(MediaError::Cancelled);
    }
    let (c1, c2) = (ctx.clone(), ctx.clone());
    let raw = transcribe_samples(
        model_path,
        opts,
        &samples,
        move || c1.is_cancelled(),
        move |f| c2.progress(READ_SHARE + f * (1.0 - READ_SHARE), "transcribing"),
    )?;
    Ok(Transcript {
        model: opts.model.clone(),
        language: opts.language.clone(),
        segments: build_segments(&raw, source_offset_ns),
    })
}

/// The index of the first audio stream whose role is `Mic`; the proxy WAV is
/// `proxy::audio_path(dir, index)`.
pub fn mic_stream(roles: &[vodsmith_core::model::AudioRole]) -> Option<u32> {
    roles
        .iter()
        .position(|r| *r == vodsmith_core::model::AudioRole::Mic)
        .map(|i| i as u32)
}

pub struct TranscribeJob {
    pub key: AssetKey,
    /// The mic stream's proxy WAV (the game stream's, for a voice-over).
    pub wav: PathBuf,
    /// Transcribes the game's voice-over (the Game stream) into its own
    /// artifact (`ArtifactKind::VoiceOver`) instead of the mic's transcript.
    pub voice_over: bool,
    pub opts: TranscribeOptions,
    /// Overrides the model lookup in `models::models_dir()`.
    pub model_path: Option<PathBuf>,
    pub source_offset_ns: i64,
    pub db: CacheDb,
}

impl TranscribeJob {
    pub fn new(key: AssetKey, wav: PathBuf, opts: TranscribeOptions, db: CacheDb) -> Self {
        TranscribeJob {
            key,
            wav,
            voice_over: false,
            opts,
            model_path: None,
            source_offset_ns: 0,
            db,
        }
    }

    /// A job that transcribes the game's voice-over from the Game stream's
    /// proxy WAV `wav`.
    pub fn voice_over(key: AssetKey, wav: PathBuf, opts: TranscribeOptions, db: CacheDb) -> Self {
        TranscribeJob {
            voice_over: true,
            ..TranscribeJob::new(key, wav, opts, db)
        }
    }

    fn artifact_kind(&self) -> ArtifactKind {
        if self.voice_over {
            ArtifactKind::VoiceOver
        } else {
            ArtifactKind::Transcript
        }
    }

    fn resolve_model(&self) -> std::result::Result<PathBuf, JobError> {
        if let Some(p) = &self.model_path {
            return Ok(p.clone());
        }
        models::installed_path(&self.opts.model)?.ok_or_else(|| {
            JobError::Failed(format!(
                "whisper model '{0}' is not installed; run `vodsmith models download {0}`",
                self.opts.model
            ))
        })
    }
}

impl Job for TranscribeJob {
    fn kind(&self) -> JobKind {
        if self.voice_over {
            JobKind::VoiceOver
        } else {
            JobKind::Transcript
        }
    }
    fn asset(&self) -> AssetKey {
        self.key.clone()
    }
    fn resource(&self) -> Resource {
        Resource::Gpu
    }
    fn artifact(&self) -> Option<(ArtifactKind, String)> {
        Some((
            self.artifact_kind(),
            transcript_params_hash(&self.opts.model, &self.opts.language),
        ))
    }
    fn params(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({
            "model": self.opts.model,
            "language": self.opts.language,
        }))
    }
    fn run(&mut self, ctx: &JobCtx) -> std::result::Result<(), JobError> {
        let model = self.resolve_model()?;
        let t = transcribe_wav(&self.wav, &model, &self.opts, self.source_offset_ns, ctx)?;
        tracing::info!(
            "transcribed {}{}: {} segments, {} words",
            self.key,
            if self.voice_over { " (voice-over)" } else { "" },
            t.segments.len(),
            t.words().count()
        );
        // Note the stream, so a later change of the mic role shows
        // the transcript as out of date.
        let mut json = t.to_json()?;
        if !self.voice_over
            && let Some(stream) = crate::roles::stream_of_wav(&self.wav)
        {
            json = crate::roles::stamp_mic(json, stream);
        }
        self.db.put_artifact(&Artifact::ready(
            &self.key,
            self.artifact_kind(),
            &transcript_params_hash(&self.opts.model, &self.opts.language),
            None,
            Some(json),
        ))?;
        Ok(())
    }
}

/// Loads a cached transcript, if present.
pub fn cached_transcript(
    db: &CacheDb,
    key: &str,
    opts: &TranscribeOptions,
) -> Result<Option<Transcript>> {
    crate::transcript::load_cached(db, key, &opts.model, &opts.language)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::jobs::{JobQueue, JobState};
    use crate::wav;

    /// `tiny.en` from the models dir, or `None` (test skips).
    fn tiny() -> Option<PathBuf> {
        let p = models::installed_path("tiny.en").ok().flatten();
        if p.is_none() {
            eprintln!("skipping: run `vodsmith models download tiny.en`");
        }
        p
    }

    fn opts() -> TranscribeOptions {
        TranscribeOptions {
            model: "tiny.en".into(),
            ..Default::default()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn job_transcribes_and_second_submit_is_a_cache_hit() {
        let Some(model) = tiny() else { return };
        let tmp = tempfile::tempdir().unwrap();
        let wavp = tmp.path().join("audio_3.wav");
        // 4 s of low noise-free tone, 48 kHz stereo S24LE like a proxy.
        wav::write_pcm(&wavp, 2, 48_000, 24, 4 * 48_000, |n| {
            ((n as f64 * 0.05).sin() * 1000.0) as i32
        })
        .unwrap();
        let db = CacheDb::open_in_memory().unwrap();
        let q = JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
        let mk = || {
            let mut j = TranscribeJob::new("k".into(), wavp.clone(), opts(), db.clone());
            j.model_path = Some(model.clone());
            j
        };
        let id = q.submit(mk());
        assert_eq!(q.wait(id).await.unwrap().state, JobState::Done);
        let t = cached_transcript(&db, "k", &opts()).unwrap().unwrap();
        assert_eq!(t.model, "tiny.en");
        let id = q.submit(mk());
        assert_eq!(q.wait(id).await.unwrap().state, JobState::Skipped);
    }

    #[test]
    fn cancel_before_start_is_cancelled() {
        let Some(model) = tiny() else { return };
        let samples = vec![0.0f32; 16_000 * 5];
        let r = transcribe_samples(&model, &opts(), &samples, || true, |_| {});
        assert!(matches!(r, Err(MediaError::Cancelled)), "{r:?}");
    }

    #[test]
    fn missing_model_is_a_clear_job_error() {
        let db = CacheDb::open_in_memory().unwrap();
        let mut j = TranscribeJob::new("k".into(), "/no/such.wav".into(), opts(), db);
        j.model_path = None;
        // Only checkable when the model really is absent.
        if models::installed_path("tiny.en").unwrap().is_none() {
            let e = j.resolve_model().unwrap_err();
            assert!(e.to_string().contains("vodsmith models download"));
        }
    }

    /// Manual: `VODSMITH_TEST_WAV=<proxy audio_N.wav> VODSMITH_TEST_MODEL=<name>
    /// cargo test --features whisper -- --ignored --nocapture real_speech`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore]
    async fn real_speech() {
        let wavp = PathBuf::from(std::env::var_os("VODSMITH_TEST_WAV").expect("VODSMITH_TEST_WAV"));
        let name = std::env::var("VODSMITH_TEST_MODEL").unwrap_or_else(|_| "tiny.en".into());
        let db = CacheDb::open_in_memory().unwrap();
        let q = JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
        let o = TranscribeOptions {
            model: name,
            ..Default::default()
        };
        let t0 = std::time::Instant::now();
        let id = q.submit(TranscribeJob::new("k".into(), wavp, o.clone(), db.clone()));
        if let Ok(s) = std::env::var("VODSMITH_TEST_CANCEL_AFTER") {
            tokio::time::sleep(std::time::Duration::from_secs(s.parse().unwrap())).await;
            q.cancel(id);
        }
        let st = q.wait(id).await.unwrap();
        eprintln!("state {:?} in {:.1}s", st.state, t0.elapsed().as_secs_f64());
        if let Some(t) = cached_transcript(&db, "k", &o).unwrap() {
            let words = t.words().count();
            eprintln!("{} segments, {words} words", t.segments.len());
            eprintln!("{}", t.text().chars().take(400).collect::<String>());
        }
    }

    #[test]
    fn mic_stream_picks_first_mic() {
        use vodsmith_core::model::AudioRole::*;
        assert_eq!(mic_stream(&[Mix, Music, Game, Mic, Other]), Some(3));
        assert_eq!(mic_stream(&[Mix, Game]), None);
    }

    #[test]
    fn only_the_stretches_with_sound_are_transcribed() {
        const S: usize = 16_000; // one second
        let mut s = vec![0.0f32; 120 * S];
        let mut tone = |from: f32, to: f32| {
            for x in &mut s[(from * S as f32) as usize..(to * S as f32) as usize] {
                *x = 0.1;
            }
        };
        tone(2.0, 10.0); // speech
        tone(11.0, 12.0); // after a 1 s pause: the same span
        tone(100.0, 105.0); // after a long silence: its own span
        let spans = sound_spans(&s);
        assert_eq!(spans.len(), 2, "{spans:?}");
        assert_eq!(spans[0], (S * 3 / 2, S * 25 / 2));
        assert_eq!(spans[1], (S * 199 / 2, S * 211 / 2));
        for (a, _) in &spans {
            assert_eq!(a % SAMPLES_PER_CS, 0);
        }
        assert!(sound_spans(&vec![0.0; 10 * S]).is_empty());
        // Sound to the very end is not padded past it.
        let loud = vec![0.1f32; 3 * S + 5];
        assert_eq!(sound_spans(&loud), vec![(0, 3 * S + 5)]);
    }

    #[test]
    fn text_over_silence_is_found_and_speech_is_kept() {
        // 3 s at 16 kHz: silence, then a tone from 1.5 s on.
        let mut s = vec![0.0f32; 48_000];
        for (i, x) in s.iter_mut().enumerate().skip(24_000) {
            *x = 0.2 * (i as f32 * 0.05).sin();
        }
        assert!(is_silent(&s, 0, 100), "the first second is silent");
        assert!(!is_silent(&s, 100, 200), "half of it is the tone");
        assert!(!is_silent(&s, 200, 300));
        // Bad or empty spans never drop a segment.
        assert!(!is_silent(&s, 120, 120));
        assert!(!is_silent(&s, 400, 500));
        assert!(!is_silent(&s, 250, 100));
    }
}
