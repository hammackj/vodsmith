//! Derived media: the editing copies (audio WAVs, video proxy, waveforms) of
//! recordings on the timeline. Queues their jobs after [`super::place`],
//! finds files whose copies are missing and waits for the audio of one.
//! Edit planning in the parent module does not depend on any of this.

use std::path::{Path, PathBuf};

use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Project, TrackKind};
use vodsmith_core::session::ProjectSession;

use super::{Ingested, StreamsAdded};
use crate::cache::{ArtifactKind, CacheDb};
use crate::jobs::{JobId, JobKind, JobQueue, JobState};
use crate::probe::ProbeResult;
use crate::proxy::{AudioProxyJob, ProxyJob};
use crate::waveform::WaveformJob;

/// Why derived jobs did not all finish.
#[derive(Debug, Clone, Default)]
pub struct DerivedReport {
    /// The audio proxy job (WAVs); waveforms depend on it alone.
    pub audio: Option<JobId>,
    /// The video proxy job.
    pub proxy: Option<JobId>,
    pub waveforms: Vec<JobId>,
    /// Failed or cancelled jobs, as text.
    pub failures: Vec<String>,
}

/// Queues the audio and video proxy jobs for `ingested` side by side and, as
/// soon as the audio job is done (not waiting for the video), one waveform job
/// per used audio stream. Returns a handle that resolves when all of them have
/// finished; watch [`JobQueue::subscribe`] for progress (jobs of this asset
/// have `asset == ingested.key`). See [`spawn_derived`] to also learn when the
/// audio is ready.
pub fn spawn_derived_jobs(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
    ingested: &Ingested,
) -> tokio::task::JoinHandle<DerivedReport> {
    spawn_derived(queue, handle, db, session, ingested).all
}

/// Like [`spawn_derived_jobs`] with `rebuild`: build the video proxy again in
/// the project's `proxy_codec` even when one exists (`vodsmith proxies
/// --rebuild`). Without it an existing proxy, MJPEG or not, is kept.
pub fn spawn_derived_jobs_rebuild(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
    ingested: &Ingested,
    rebuild: bool,
) -> tokio::task::JoinHandle<DerivedReport> {
    spawn_jobs(
        queue,
        handle,
        db,
        session,
        JobSource {
            key: ingested.key.clone(),
            src: ingested.path.clone(),
            streams: ingested.waveform_streams.clone(),
            probe: Some(ingested.probe.clone()),
        },
        rebuild,
    )
    .all
}

/// The jobs [`spawn_derived`] started.
pub struct Derived {
    /// Resolves with `Ok` once the audio proxy exists (jobs that need only
    /// the WAVs, like transcription, can start then), or why it will not.
    pub audio: tokio::sync::oneshot::Receiver<Result<(), String>>,
    /// Resolves when every job has finished.
    pub all: tokio::task::JoinHandle<DerivedReport>,
}

/// Like [`spawn_derived_jobs`], also reporting when the audio is ready.
pub fn spawn_derived(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
    ingested: &Ingested,
) -> Derived {
    spawn_jobs(
        queue,
        handle,
        db,
        session,
        JobSource {
            key: ingested.key.clone(),
            src: ingested.path.clone(),
            streams: ingested.waveform_streams.clone(),
            probe: Some(ingested.probe.clone()),
        },
        false,
    )
}

/// Like [`spawn_derived_jobs`] for streams added to a recording already in the
/// project (the proxy and the waveforms that exist are skipped, so only the
/// missing ones are built).
pub fn spawn_stream_jobs(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
    added: &StreamsAdded,
) -> tokio::task::JoinHandle<DerivedReport> {
    spawn_jobs(
        queue,
        handle,
        db,
        session,
        JobSource {
            key: added.key.clone(),
            src: added.path.clone(),
            streams: added.streams.clone(),
            probe: None,
        },
        false,
    )
    .all
}

/// A file on the timeline whose editing copies are missing although its
/// original is there: the audio WAVs its audio clips play (preview and
/// render take audio only from them, decision 0003) or its video proxy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MissingMedia {
    pub key: String,
    pub path: PathBuf,
    /// The audio streams its clips use.
    pub streams: Vec<u32>,
    /// Whether an audio WAV is missing (not only the video proxy).
    pub audio: bool,
}

/// The files of `project` whose editing copies are missing (see
/// [`MissingMedia`]). Offline files are left out: they are relinked first.
pub fn missing_media(project: &Project, paths: &ProjectPaths) -> Vec<MissingMedia> {
    let mut out = Vec::new();
    for a in &project.assets {
        let clips: Vec<_> = project
            .clips
            .iter()
            .filter(|c| c.asset == a.id && !c.is_title())
            .collect();
        if clips.is_empty() || !a.path.is_file() {
            continue;
        }
        let streams = audio_streams(project, &clips);
        let dir = crate::proxy::proxy_dir(paths, &a.cache_key);
        let audio = streams
            .iter()
            .any(|n| !dir.join(format!("audio_{n}.wav")).is_file());
        let video = a.video.is_some() && vodsmith_core::io::find_video_proxy(&dir).is_none();
        if audio || video {
            out.push(MissingMedia {
                key: a.cache_key.clone(),
                path: a.path.clone(),
                streams,
                audio,
            });
        }
    }
    out
}

/// The audio streams `clips` (of one recording) play.
fn audio_streams(project: &Project, clips: &[&vodsmith_core::model::Clip]) -> Vec<u32> {
    let mut streams: Vec<u32> = clips
        .iter()
        .filter(|c| {
            project
                .track(c.track)
                .is_some_and(|t| t.kind == TrackKind::Audio)
        })
        .filter_map(|c| c.stream_index)
        .collect();
    streams.sort_unstable();
    streams.dedup();
    streams
}

/// The files of `project` whose audio WAVs are all in place but a waveform
/// of one of them is missing or stops short of its WAV
/// ([`crate::waveform::is_short`]). [`spawn_missing`] queues their waveforms
/// again (the proxy jobs are skipped: they are cached). Offline files are
/// left out, as in [`missing_media`].
pub fn waveform_gaps(project: &Project, paths: &ProjectPaths, db: &CacheDb) -> Vec<MissingMedia> {
    let mut out = Vec::new();
    for a in &project.assets {
        let clips: Vec<_> = project
            .clips
            .iter()
            .filter(|c| c.asset == a.id && !c.is_title())
            .collect();
        if clips.is_empty() || !a.path.is_file() {
            continue;
        }
        let streams = audio_streams(project, &clips);
        let dir = crate::proxy::proxy_dir(paths, &a.cache_key);
        let gap = streams.iter().any(|&n| {
            let wav = crate::proxy::audio_path(&dir, n);
            wav.is_file()
                && (!db.has_ready(
                    &a.cache_key,
                    ArtifactKind::Waveform,
                    &crate::waveform::waveform_params_hash(n, crate::waveform::LEVELS[0]),
                ) || crate::waveform::is_short(db, &a.cache_key, n, &wav))
        });
        if gap {
            out.push(MissingMedia {
                key: a.cache_key.clone(),
                path: a.path.clone(),
                streams,
                audio: false,
            });
        }
    }
    out
}

/// Queues the proxy and waveform jobs of every file [`missing_media`] finds
/// that has no job queued or running yet (a project edited outside the
/// editor, e.g. an outro's footage and music placed from its page). Returns
/// how many files got jobs.
pub fn spawn_missing(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
) -> usize {
    spawn_missing_tasks(queue, handle, db, session).len()
}

/// [`spawn_missing`], returning each file's task. The jobs are submitted
/// from those tasks, the waveforms only after the audio copy is done, so a
/// caller that waits for the work must wait for the tasks, not only for the
/// jobs queued so far.
pub fn spawn_missing_tasks(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
) -> Vec<tokio::task::JoinHandle<DerivedReport>> {
    let busy: Vec<String> = queue
        .statuses()
        .into_iter()
        .filter(|s| matches!(s.state, JobState::Queued | JobState::Running))
        .map(|s| s.asset)
        .collect();
    let mut tasks = Vec::new();
    let mut todo = missing_media(session.project(), session.paths());
    for g in waveform_gaps(session.project(), session.paths(), db) {
        if !todo.iter().any(|m| m.key == g.key) {
            todo.push(g);
        }
    }
    for m in todo {
        if busy.contains(&m.key) {
            continue;
        }
        tasks.push(
            spawn_jobs(
                queue,
                handle,
                db,
                session,
                JobSource {
                    key: m.key,
                    src: m.path,
                    streams: m.streams,
                    probe: None,
                },
                false,
            )
            .all,
        );
    }
    tasks
}

/// Makes sure the audio proxy of one recording exists, building only that half
/// (no video). `Err` says why it could not be built.
pub async fn ensure_audio(
    queue: &JobQueue,
    db: &CacheDb,
    paths: &ProjectPaths,
    key: &str,
    src: &Path,
) -> Result<(), String> {
    let id = queue.submit(AudioProxyJob {
        src: src.to_owned(),
        key: key.to_owned(),
        paths: paths.clone(),
        db: db.clone(),
        source_size: None,
    });
    let state = queue.wait(id).await.map(|s| s.state);
    match state {
        Some(JobState::Done | JobState::Skipped) => Ok(()),
        other => Err(format!("audio: {}", describe_state(other.as_ref()))),
    }
}

/// The recording [`spawn_jobs`] builds editing copies of: its cache key,
/// its file, the audio streams that get waveforms and, for a new
/// recording, its probe (cached alongside).
struct JobSource {
    key: String,
    src: PathBuf,
    streams: Vec<u32>,
    probe: Option<ProbeResult>,
}

fn spawn_jobs(
    queue: &JobQueue,
    handle: &tokio::runtime::Handle,
    db: &CacheDb,
    session: &ProjectSession,
    source: JobSource,
    rebuild: bool,
) -> Derived {
    let JobSource {
        key,
        src,
        streams,
        probe,
    } = source;
    let codec = session.project().settings.proxy_codec;
    let queue = queue.clone();
    let db = db.clone();
    let paths = session.paths().clone();
    let (audio_tx, audio_rx) = tokio::sync::oneshot::channel();
    let all = handle.spawn(async move {
        let mut report = DerivedReport::default();
        if let Some(probe) = &probe
            && let Err(e) = db.put_asset(&key, &src, probe)
        {
            tracing::debug!("could not cache probe data: {e}");
        }
        let source_size = probe
            .as_ref()
            .and_then(|p| p.video.as_ref())
            .map(|v| (v.width, v.height));
        // Both halves are queued at once: the audio job takes a CPU slot, the
        // video job the GPU slot.
        let audio = queue.submit(AudioProxyJob {
            src: src.clone(),
            key: key.clone(),
            paths: paths.clone(),
            db: db.clone(),
            source_size,
        });
        let video = queue.submit(ProxyJob {
            src,
            key: key.clone(),
            paths: paths.clone(),
            db: db.clone(),
            source_size,
            codec,
            rebuild,
        });
        report.audio = Some(audio);
        report.proxy = Some(video);

        let audio_state = queue.wait(audio).await.map(|s| s.state);
        let audio_ok = matches!(audio_state, Some(JobState::Done | JobState::Skipped));
        if audio_ok {
            let _ = audio_tx.send(Ok(()));
            let ids: Vec<JobId> = streams
                .iter()
                .map(|s| queue.submit(WaveformJob::new(&paths, db.clone(), &key, *s)))
                .collect();
            report.waveforms = ids.clone();
            for (id, stream) in ids.iter().zip(&streams) {
                let state = queue.wait(*id).await.map(|s| s.state);
                if !matches!(state, Some(JobState::Done | JobState::Skipped)) {
                    report.failures.push(format!(
                        "waveform (stream {stream}): {}",
                        describe_state(state.as_ref())
                    ));
                }
            }
        } else {
            let why = format!("audio: {}", describe_state(audio_state.as_ref()));
            let _ = audio_tx.send(Err(why.clone()));
            report.failures.push(why);
        }
        let video_state = queue.wait(video).await.map(|s| s.state);
        if !matches!(video_state, Some(JobState::Done | JobState::Skipped)) {
            report.failures.push(format!(
                "video proxy: {}",
                describe_state(video_state.as_ref())
            ));
        }
        report
    });
    Derived {
        audio: audio_rx,
        all,
    }
}

fn describe_state(s: Option<&JobState>) -> String {
    match s {
        Some(JobState::Failed(m)) => format!("failed: {m}"),
        Some(JobState::Cancelled) => "cancelled".into(),
        Some(other) => format!("{other:?}"),
        None => "status lost".into(),
    }
}

/// Human label for a job kind in progress displays.
pub fn kind_label(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Audio => "audio",
        JobKind::Proxy => "video proxy",
        JobKind::Waveform => "waveform",
        JobKind::Transcript => "transcript",
        JobKind::VoiceOver => "voice-over",
        JobKind::Silence => "silence",
        JobKind::Events => "events",
        JobKind::Scene => "scenes",
        JobKind::Activity => "activity",
        JobKind::DeadAir => "dead air",
        JobKind::Sounds => "sounds",
        JobKind::Short => "short",
    }
}
