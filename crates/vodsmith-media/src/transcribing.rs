//! Running transcription for whole recordings: model choice, asset selection
//! and a sequential batch that reports words, duration and speed per asset.
//! Shared by the editor, the HTTP API (`POST /v1/transcribe`) and the
//! `vodsmith transcribe` command. Always compiled; the whisper work itself is
//! behind the `whisper` feature, so without it [`submit`] says so.

use std::time::Instant;

use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Asset, AudioRole, Project};

use crate::cache::CacheDb;
use crate::error::{MediaError, Result};
use crate::jobs::{JobId, JobQueue, JobState};
use crate::models;
use crate::proxy;
use crate::settings::AnalysisSettings;
use crate::transcript;

/// Whether this build can run transcription.
pub const BUILT_IN: bool = cfg!(feature = "whisper");

/// Shown when transcription is asked for without the feature compiled in.
pub const NOT_BUILT_IN: &str =
    "transcription not built in; rebuild with --features transcribe or transcribe-cuda";

/// The model to use: `explicit` (`--model`), else `VODSMITH_TRANSCRIBE_MODEL`,
/// else the project's analysis setting (default `medium.en`). It must be
/// installed.
pub fn pick_model(paths: &ProjectPaths, explicit: Option<&str>) -> Result<String> {
    let model = match explicit {
        Some(m) => m.to_string(),
        None => match std::env::var("VODSMITH_TRANSCRIBE_MODEL") {
            Ok(m) => m,
            Err(_) => AnalysisSettings::load(paths)?.whisper_model,
        },
    };
    if models::installed_path(&model)?.is_none() {
        return Err(MediaError::Invalid(format!(
            "whisper model '{model}' is not installed; run `vodsmith models download {model}`"
        )));
    }
    Ok(model)
}

/// Index of the first Mic-role audio stream of `asset`.
pub fn mic_stream(asset: &Asset) -> Option<u32> {
    asset
        .audio
        .iter()
        .position(|s| s.role == AudioRole::Mic)
        .map(|i| i as u32)
}

/// The mic stream's proxy WAV, if the asset has a mic stream.
pub fn mic_wav(paths: &ProjectPaths, asset: &Asset) -> Option<std::path::PathBuf> {
    mic_stream(asset).map(|s| proxy::audio_path(&proxy::proxy_dir(paths, &asset.cache_key), s))
}

/// Picks assets by id (`a1`) or by path / file name. Empty = all recordings.
pub fn select_assets<'a>(
    project: &'a Project,
    selectors: &[String],
) -> std::result::Result<Vec<&'a Asset>, String> {
    if selectors.is_empty() {
        return Ok(project.assets.iter().collect());
    }
    let mut out: Vec<&Asset> = Vec::new();
    for s in selectors {
        let canon = std::fs::canonicalize(s).ok();
        let mut hits: Vec<&Asset> = project
            .assets
            .iter()
            .filter(|a| a.id.to_string() == *s)
            .collect();
        if hits.is_empty() {
            hits = project
                .assets
                .iter()
                .filter(|a| {
                    a.path == std::path::Path::new(s) || canon.as_deref() == Some(a.path.as_path())
                })
                .collect();
        }
        if hits.is_empty() {
            hits = project
                .assets
                .iter()
                .filter(|a| a.path.file_name().is_some_and(|n| n == s.as_str()))
                .collect();
        }
        match hits.as_slice() {
            [] => {
                return Err(format!(
                    "no recording matches '{s}' (use an asset id or path)"
                ));
            }
            [one] => {
                if !out.iter().any(|a| a.id == one.id) {
                    out.push(one);
                }
            }
            _ => {
                return Err(format!(
                    "'{s}' matches several recordings; use the asset id"
                ));
            }
        }
    }
    Ok(out)
}

/// Queues the transcript job for the asset's mic stream. `Ok(None)`: no mic
/// stream. With `force` it runs even when that model's transcript is cached.
#[cfg(feature = "whisper")]
pub fn submit(
    queue: &JobQueue,
    db: &CacheDb,
    paths: &ProjectPaths,
    asset: &Asset,
    model: &str,
    force: bool,
) -> Result<Option<JobId>> {
    use crate::transcribe::{TranscribeJob, TranscribeOptions};
    let Some(wav) = mic_wav(paths, asset) else {
        return Ok(None);
    };
    if !wav.exists() {
        return Err(MediaError::Invalid(
            "the proxy audio is not built yet".into(),
        ));
    }
    let opts = TranscribeOptions {
        model: model.to_string(),
        language: "en".into(),
        ..Default::default()
    };
    let job = TranscribeJob::new(asset.cache_key.clone(), wav, opts, db.clone());
    Ok(Some(if force {
        queue.submit_forced(job)
    } else {
        queue.submit(job)
    }))
}

#[cfg(not(feature = "whisper"))]
pub fn submit(
    _: &JobQueue,
    _: &CacheDb,
    _: &ProjectPaths,
    _: &Asset,
    _: &str,
    _: bool,
) -> Result<Option<JobId>> {
    Err(MediaError::Invalid(NOT_BUILT_IN.into()))
}

/// Queues a transcript (the Analysis model) for every recording of `project`
/// that has a Mic stream, its proxy audio built and no transcript yet, and
/// none queued or running: what preparing a project (and opening it in the
/// editor) does after the editing copies, so the transcript is there with
/// them. `skip` leaves recordings out (the editor's ones it already tried).
/// Returns the cache keys queued, or why nothing could be (not built in, no
/// model installed).
pub fn submit_missing(
    queue: &JobQueue,
    db: &CacheDb,
    paths: &ProjectPaths,
    project: &Project,
    skip: &[String],
) -> std::result::Result<Vec<String>, String> {
    if !BUILT_IN {
        return Err(NOT_BUILT_IN.into());
    }
    let busy: Vec<String> = queue
        .statuses()
        .into_iter()
        .filter(|s| s.kind == crate::jobs::JobKind::Transcript && !s.state.is_finished())
        .map(|s| s.asset)
        .collect();
    let wanted: Vec<&Asset> = project
        .assets
        .iter()
        .filter(|a| !skip.contains(&a.cache_key) && !busy.contains(&a.cache_key))
        .filter(|a| mic_wav(paths, a).is_some_and(|w| w.exists()))
        .filter(|a| {
            !matches!(
                db.latest_artifact(&a.cache_key, crate::cache::ArtifactKind::Transcript),
                Ok(Some(_))
            )
        })
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let model = pick_model(paths, None).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for a in wanted {
        match submit(queue, db, paths, a, &model, false) {
            Ok(Some(_)) => out.push(a.cache_key.clone()),
            Ok(None) => {}
            Err(e) => tracing::warn!("transcribe {}: {e}", a.path.display()),
        }
    }
    Ok(out)
}

/// How one recording's transcription ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Done,
    /// Already transcribed with that model.
    Cached,
    /// Queued on the app, not waited for.
    Queued,
    NoMic,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssetReport {
    pub asset: String,
    pub path: String,
    pub outcome: Outcome,
    pub model: String,
    pub message: Option<String>,
    pub words: usize,
    pub segments: usize,
    /// Length of the recording (the mic track covers all of it).
    pub audio_seconds: f64,
    /// Wall time of the transcription job; 0 when cached.
    pub elapsed_seconds: f64,
    /// Audio seconds per wall second (39 = 39x faster than realtime).
    pub realtime_factor: Option<f64>,
}

fn base_report(asset: &Asset, model: &str) -> AssetReport {
    AssetReport {
        asset: asset.id.to_string(),
        path: asset.path.display().to_string(),
        outcome: Outcome::Failed,
        model: model.to_string(),
        message: None,
        words: 0,
        segments: 0,
        audio_seconds: asset.duration.0 as f64 / 1e9,
        elapsed_seconds: 0.0,
        realtime_factor: None,
    }
}

/// Transcribes `assets` one after another on `queue` (their proxy audio must
/// exist). With `wait` false the jobs are only queued.
pub async fn run_batch(
    queue: &JobQueue,
    db: &CacheDb,
    paths: &ProjectPaths,
    assets: &[Asset],
    model: &str,
    force: bool,
    wait: bool,
) -> Vec<AssetReport> {
    let mut out = Vec::new();
    for asset in assets {
        let mut r = base_report(asset, model);
        let started = Instant::now();
        match submit(queue, db, paths, asset, model, force) {
            Err(e) => r.message = Some(e.to_string()),
            Ok(None) => {
                r.outcome = Outcome::NoMic;
                r.message = Some("no Mic-role audio stream".into());
            }
            Ok(Some(_)) if !wait => r.outcome = Outcome::Queued,
            Ok(Some(id)) => {
                let state = queue.wait(id).await.map(|s| s.state);
                r.elapsed_seconds = started.elapsed().as_secs_f64();
                match state {
                    Some(JobState::Done) => r.outcome = Outcome::Done,
                    Some(JobState::Skipped) => {
                        r.outcome = Outcome::Cached;
                        r.elapsed_seconds = 0.0;
                    }
                    Some(JobState::Failed(m)) => r.message = Some(m),
                    Some(JobState::Cancelled) => r.message = Some("cancelled".into()),
                    other => r.message = Some(format!("job ended in state {other:?}")),
                }
                if matches!(r.outcome, Outcome::Done | Outcome::Cached) {
                    if let Ok(Some(t)) = transcript::load_cached(db, &asset.cache_key, model, "en")
                    {
                        r.words = t.words().count();
                        r.segments = t.segments.len();
                    }
                    if r.outcome == Outcome::Done && r.elapsed_seconds > 0.0 {
                        r.realtime_factor = Some(r.audio_seconds / r.elapsed_seconds);
                    }
                }
            }
        }
        out.push(r);
    }
    out
}
