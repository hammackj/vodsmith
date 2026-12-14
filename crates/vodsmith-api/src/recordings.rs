//! Ingest over the API: what `vodsmith add`, `add-streams`
//! and `proxies` send to a running app. The app places the recordings on its
//! shared session (one undo step, announced to the editor like any other
//! change) and queues the proxy and waveform jobs on its own job queue, so the
//! editor's jobs panel shows them.
//!
//! The command line decides the audio roles (it owns the saved role
//! defaults); the app probes the files again and places them. A client may ask
//! to `wait` for the jobs to finish, which keeps the request open for as long
//! as they take.

use std::path::Path;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use serde::{Deserialize, Serialize};
use vodsmith_core::model::{AssetId, AudioRole, Author};
use vodsmith_core::session::SessionError;
use vodsmith_core::time::Ns;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::error::MediaError;
use vodsmith_media::ingest::{self, IngestError, IngestOptions, Ingested};
use vodsmith_media::jobs::JobQueue;
use vodsmith_media::transcribing::{self, AssetReport};

use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::write::handle;

fn yes() -> bool {
    true
}

fn ingest_err(e: IngestError) -> ApiError {
    match e {
        IngestError::Session(s) => ApiError::Session(s),
        IngestError::UnknownAsset(_) => ApiError::NotFound(e.to_string()),
        other => ApiError::BadRequest(other.to_string()),
    }
}

fn check_revision(have: u64, expected: Option<u64>) -> Result<(), ApiError> {
    match expected {
        Some(expected) if expected != have => Err(ApiError::Session(SessionError::Edit(
            vodsmith_core::edit::EditError::RevisionMismatch {
                expected,
                actual: have,
            },
        ))),
        _ => Ok(()),
    }
}

/// The queue and cache the jobs run on.
pub(crate) fn jobs(st: &AppState) -> Result<(JobQueue, CacheDb, tokio::runtime::Handle), ApiError> {
    let db = st
        .cache
        .clone()
        .ok_or_else(|| ApiError::Internal("the analysis cache is not available".into()))?;
    let handle = tokio::runtime::Handle::current();
    let queue = st
        .jobs
        .clone()
        .unwrap_or_else(|| JobQueue::new(handle.clone(), Some(db.clone())));
    Ok((queue, db, handle))
}

async fn finish(
    handles: Vec<tokio::task::JoinHandle<ingest::DerivedReport>>,
    wait: bool,
) -> Vec<String> {
    let mut failures = Vec::new();
    if wait {
        for h in handles {
            match h.await {
                Ok(report) => failures.extend(report.failures),
                Err(e) => failures.push(format!("job task crashed: {e}")),
            }
        }
    }
    failures
}

// ------------------------------------------------------------------ add

/// One file and the role of each of its audio streams, in order.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingSpec {
    /// An absolute path.
    pub path: String,
    pub roles: Vec<AudioRole>,
}

/// `POST /v1/add_recordings`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddRecordingsParams {
    pub files: Vec<RecordingSpec>,
    /// Place only streams with these roles.
    #[serde(default)]
    pub only_roles: Option<Vec<AudioRole>>,
    /// Default: the agent.
    #[serde(default)]
    pub author: Option<Author>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
    /// Queue the proxy and waveform jobs (default true).
    #[serde(default = "yes")]
    pub derived: bool,
    /// Hold the answer until those jobs are finished.
    #[serde(default)]
    pub wait: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddedFile {
    pub path: String,
    pub asset: String,
    pub asset_added: bool,
    pub cache_key: String,
    pub roles: Vec<AudioRole>,
    pub link_group: Option<String>,
    pub clips: Vec<String>,
    pub start_ns: i64,
    pub duration_ns: i64,
    pub skipped: Vec<String>,
    /// Informational notes (settings adopted, muted tracks, mismatches).
    #[serde(default)]
    pub notes: Vec<String>,
}

impl From<&Ingested> for AddedFile {
    fn from(it: &Ingested) -> Self {
        AddedFile {
            path: it.path.display().to_string(),
            asset: it.asset.to_string(),
            asset_added: it.asset_added,
            cache_key: it.key.clone(),
            roles: it.roles.clone(),
            link_group: it.link_group.map(|l| l.to_string()),
            clips: it.clips.iter().map(|c| c.to_string()).collect(),
            start_ns: it.start.0,
            duration_ns: it.duration.0,
            skipped: it.skipped.clone(),
            notes: it.notes.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddRecordingsResult {
    pub files: Vec<AddedFile>,
    /// Whether proxy/waveform jobs were queued on the app.
    pub jobs_queued: bool,
    pub job_failures: Vec<String>,
}

pub(crate) async fn add_recordings_op(
    st: AppState,
    q: AddRecordingsParams,
) -> OpResult<AddRecordingsResult> {
    if q.files.is_empty() {
        return Err(ApiError::BadRequest("`files` must not be empty".into()));
    }
    let author = q.author.unwrap_or(Author::Agent);
    let shared = st.shared.clone();
    let (expected, only_roles, specs) = (q.expected_revision, q.only_roles.clone(), q.files);
    let placed = tokio::task::spawn_blocking(move || {
        let mut files = Vec::new();
        for f in &specs {
            let prepared = ingest::prepare(Path::new(&f.path)).map_err(ingest_err)?;
            let roles = ingest::check_roles(&prepared, &f.roles).map_err(ingest_err)?;
            files.push((prepared, roles));
        }
        let opts = IngestOptions { only_roles, author };
        shared.write(author, |s| {
            check_revision(s.revision(), expected)?;
            ingest::place_all(s, &files, &opts).map_err(ingest_err)
        })
    })
    .await
    .map_err(|e| ApiError::Internal(format!("add task failed: {e}")))??;

    let mut handles = Vec::new();
    if q.derived {
        let (queue, db, rt) = jobs(&st)?;
        for it in &placed {
            handles.push(
                st.shared
                    .read(|s| ingest::spawn_derived_jobs(&queue, &rt, &db, s, it)),
            );
        }
    }
    let job_failures = finish(handles, q.wait).await;
    let revision = placed.iter().map(|i| i.revision).max().unwrap_or(0);
    Ok(Reply {
        revision,
        data: AddRecordingsResult {
            files: placed.iter().map(AddedFile::from).collect(),
            jobs_queued: q.derived,
            job_failures,
        },
    })
}

// ----------------------------------------------------------- add_streams

/// `POST /v1/add_streams`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddStreamsParams {
    /// Asset ids (`a1`).
    pub assets: Vec<String>,
    #[serde(default)]
    pub author: Option<Author>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
    #[serde(default = "yes")]
    pub derived: bool,
    #[serde(default)]
    pub wait: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StreamsAddedOut {
    pub asset: String,
    pub path: String,
    pub clips: Vec<String>,
    pub streams: Vec<u32>,
    pub new_tracks: Vec<String>,
    pub notes: Vec<String>,
    /// Why nothing was added, when that is so.
    pub message: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddStreamsResult {
    pub assets: Vec<StreamsAddedOut>,
    pub job_failures: Vec<String>,
}

pub(crate) async fn add_streams_op(
    st: AppState,
    q: AddStreamsParams,
) -> OpResult<AddStreamsResult> {
    let ids: Vec<AssetId> = q
        .assets
        .iter()
        .map(|a| {
            a.parse::<AssetId>()
                .map_err(|e| ApiError::BadRequest(format!("`assets`: {a}: {e}")))
        })
        .collect::<Result<_, _>>()?;
    if ids.is_empty() {
        return Err(ApiError::BadRequest("`assets` must not be empty".into()));
    }
    let author = q.author.unwrap_or(Author::Agent);
    let shared = st.shared.clone();
    let expected = q.expected_revision;
    let done = tokio::task::spawn_blocking(move || {
        check_revision(shared.revision(), expected)?;
        let results = shared
            .write(author, |s| {
                ingest::add_missing_streams_multi(s, &ids, author)
            })
            .map_err(ingest_err)?;
        let mut out = Vec::new();
        for (id, r) in results {
            match r {
                Ok(added) => out.push(Ok(added)),
                Err(msg) => {
                    let path = shared.read(|s| {
                        s.project()
                            .asset(id)
                            .map(|a| a.path.clone())
                            .unwrap_or_default()
                    });
                    out.push(Err((id, path, msg)));
                }
            }
        }
        Ok::<_, ApiError>(out)
    })
    .await
    .map_err(|e| ApiError::Internal(format!("add-streams task failed: {e}")))??;

    let mut handles = Vec::new();
    let mut assets = Vec::new();
    let mut revision = st.shared.revision();
    let queue = if q.derived && done.iter().any(Result::is_ok) {
        Some(jobs(&st)?)
    } else {
        None
    };
    for item in done {
        match item {
            Ok(added) => {
                if let Some((queue, db, rt)) = &queue {
                    handles.push(
                        st.shared
                            .read(|s| ingest::spawn_stream_jobs(queue, rt, db, s, &added)),
                    );
                }
                revision = revision.max(added.revision);
                assets.push(StreamsAddedOut {
                    asset: added.asset.to_string(),
                    path: added.path.display().to_string(),
                    clips: added.clips.iter().map(|c| c.to_string()).collect(),
                    streams: added.streams,
                    new_tracks: added.new_tracks,
                    notes: added.notes,
                    message: None,
                });
            }
            Err((id, path, msg)) => assets.push(StreamsAddedOut {
                asset: id.to_string(),
                path: path.display().to_string(),
                clips: Vec::new(),
                streams: Vec::new(),
                new_tracks: Vec::new(),
                notes: Vec::new(),
                message: Some(msg),
            }),
        }
    }
    let job_failures = finish(handles, q.wait).await;
    Ok(Reply {
        revision,
        data: AddStreamsResult {
            assets,
            job_failures,
        },
    })
}

// --------------------------------------------------------------- proxies

/// `POST /v1/proxies`: (re)queue the proxy and waveform jobs of every
/// recording in the project; what is already cached is skipped.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxiesParams {
    #[serde(default)]
    pub wait: bool,
    /// Build the video proxies again in the project's `proxy_codec` even
    /// where one exists (old MJPEG proxies are not rebuilt otherwise).
    #[serde(default)]
    pub rebuild: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProxiesResult {
    pub assets: usize,
    pub failures: Vec<String>,
    /// Disk freed by replacing old MJPEG proxies (a rebuild that waited).
    #[serde(default)]
    pub freed_bytes: u64,
}

/// Probes `wanted` again and turns them into proxy/waveform job targets.
async fn proxy_targets(
    wanted: Vec<vodsmith_core::model::Asset>,
    revision: u64,
) -> Result<(Vec<Ingested>, Vec<String>), ApiError> {
    tokio::task::spawn_blocking(move || {
        let mut targets = Vec::new();
        let mut failures = Vec::new();
        if let Err(e) = vodsmith_media::relink::require_originals(&wanted, "rebuild proxies") {
            failures.push(e.to_string());
        }
        for a in wanted.into_iter().filter(|a| a.path.is_file()) {
            match ingest::prepare(&a.path) {
                Ok(prepared) => targets.push(Ingested {
                    asset: a.id,
                    asset_added: false,
                    key: a.cache_key.clone(),
                    path: a.path.clone(),
                    roles: a.audio.iter().map(|s| s.role).collect(),
                    probe: prepared.probe,
                    link_group: None,
                    clips: Vec::new(),
                    start: Ns::ZERO,
                    duration: a.duration,
                    waveform_streams: a
                        .audio
                        .iter()
                        .filter(|s| s.role != AudioRole::Unused)
                        .map(|s| s.index)
                        .collect(),
                    skipped: Vec::new(),
                    notes: Vec::new(),
                    revision,
                }),
                Err(e) => failures.push(format!("{}: {e}", a.path.display())),
            }
        }
        (targets, failures)
    })
    .await
    .map_err(|e| ApiError::Internal(format!("proxies task failed: {e}")))
}

pub(crate) async fn proxies_op(st: AppState, q: ProxiesParams) -> OpResult<ProxiesResult> {
    let snapshot = st.shared.snapshot();
    if snapshot.assets.is_empty() {
        return Err(ApiError::BadRequest(
            "the project has no recordings; add some first".into(),
        ));
    }
    let revision = snapshot.revision;
    let (targets, mut failures) = proxy_targets(snapshot.assets.clone(), revision).await?;

    let (queue, db, rt) = jobs(&st)?;
    let before = st
        .shared
        .read(|s| vodsmith_media::upgrade::scan(s.project(), s.paths()));
    let handles = targets
        .iter()
        .map(|it| {
            st.shared
                .read(|s| ingest::spawn_derived_jobs_rebuild(&queue, &rt, &db, s, it, q.rebuild))
        })
        .collect();
    failures.extend(finish(handles, q.wait).await);
    let freed_bytes = if q.rebuild && q.wait {
        vodsmith_media::upgrade::freed_since(&before)
    } else {
        0
    };
    Ok(Reply {
        revision,
        data: ProxiesResult {
            assets: targets.len(),
            failures,
            freed_bytes,
        },
    })
}

// ------------------------------------------------------------ transcribe

/// `POST /v1/transcribe`: transcribe the Mic-role stream of the given
/// recordings (all when empty) on the app's job queue, building the proxy
/// audio first if it is missing. The editor's transcript panel picks the
/// result up from the cache.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscribeParams {
    /// Asset ids (`a1`) or recording paths.
    #[serde(default)]
    pub assets: Vec<String>,
    /// Default: the Analysis setting / `VODSMITH_TRANSCRIBE_MODEL` of the app.
    #[serde(default)]
    pub model: Option<String>,
    /// Transcribe again even when that model's transcript is cached.
    #[serde(default)]
    pub force: bool,
    /// Hold the answer until the jobs are finished.
    #[serde(default)]
    pub wait: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TranscribeResult {
    pub model: String,
    pub assets: Vec<AssetReport>,
    /// Proxy audio that could not be built.
    pub proxy_failures: Vec<String>,
}

async fn transcribe_assets(
    st: &AppState,
    assets: Vec<vodsmith_core::model::Asset>,
    model: &str,
    force: bool,
    wait: bool,
    _revision: u64,
) -> Result<(Vec<AssetReport>, Vec<String>), ApiError> {
    let paths = st.shared.read(|s| s.paths().clone());
    let (queue, db, _rt) = jobs(st)?;
    // Only the audio half is needed: the video proxy is not waited for.
    let missing: Vec<_> = assets
        .iter()
        .filter(|a| transcribing::mic_wav(&paths, a).is_some_and(|w| !w.exists()))
        .cloned()
        .collect();
    let mut proxy_failures = Vec::new();
    // The audio proxy is built from the original.
    if let Err(e) = vodsmith_media::relink::require_originals(&missing, "build the proxy audio") {
        proxy_failures.push(e.to_string());
    }
    for a in missing.iter().filter(|a| a.path.is_file()) {
        if let Err(e) = ingest::ensure_audio(&queue, &db, &paths, &a.cache_key, &a.path).await {
            proxy_failures.push(format!("{}: {e}", a.path.display()));
        }
    }
    let reports = transcribing::run_batch(&queue, &db, &paths, &assets, model, force, wait).await;
    Ok((reports, proxy_failures))
}

pub(crate) async fn transcribe_op(st: AppState, q: TranscribeParams) -> OpResult<TranscribeResult> {
    if !transcribing::BUILT_IN {
        return Err(ApiError::BadRequest(transcribing::NOT_BUILT_IN.into()));
    }
    let snapshot = st.shared.snapshot();
    if snapshot.assets.is_empty() {
        return Err(ApiError::BadRequest(
            "the project has no recordings; add some first".into(),
        ));
    }
    let revision = snapshot.revision;
    let wanted: Vec<_> = transcribing::select_assets(&snapshot, &q.assets)
        .map_err(ApiError::BadRequest)?
        .into_iter()
        .cloned()
        .collect();
    let paths = st.shared.read(|s| s.paths().clone());
    let model = transcribing::pick_model(&paths, q.model.as_deref()).map_err(|e| match e {
        MediaError::Invalid(m) => ApiError::NotFound(m),
        other => ApiError::BadRequest(other.to_string()),
    })?;
    if q.wait {
        let (assets, proxy_failures) =
            transcribe_assets(&st, wanted, &model, q.force, true, revision).await?;
        return Ok(Reply {
            revision,
            data: TranscribeResult {
                model,
                assets,
                proxy_failures,
            },
        });
    }
    // Not waiting: the app does it in the background (progress in its jobs
    // panel); the answer lists what was accepted.
    let assets = wanted
        .iter()
        .map(|a| AssetReport {
            asset: a.id.to_string(),
            path: a.path.display().to_string(),
            outcome: if transcribing::mic_wav(&paths, a).is_some() {
                transcribing::Outcome::Queued
            } else {
                transcribing::Outcome::NoMic
            },
            model: model.clone(),
            message: None,
            words: 0,
            segments: 0,
            audio_seconds: a.duration.0 as f64 / 1e9,
            elapsed_seconds: 0.0,
            realtime_factor: None,
        })
        .collect();
    let (st2, m2, force) = (st.clone(), model.clone(), q.force);
    tokio::spawn(async move {
        match transcribe_assets(&st2, wanted, &m2, force, true, revision).await {
            Ok((reports, proxy_failures)) => {
                for f in proxy_failures {
                    tracing::warn!("transcribe: {f}");
                }
                for r in reports {
                    if let Some(m) = r.message {
                        tracing::warn!("transcribe {}: {m}", r.path);
                    }
                }
            }
            Err(e) => tracing::warn!("transcribe: {e}"),
        }
    });
    Ok(Reply {
        revision,
        data: TranscribeResult {
            model,
            assets,
            proxy_failures: Vec::new(),
        },
    })
}

pub(crate) async fn add_recordings(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, add_recordings_op).await
}

pub(crate) async fn add_streams(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, add_streams_op).await
}

pub(crate) async fn proxies(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, proxies_op).await
}

pub(crate) async fn transcribe(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, transcribe_op).await
}
