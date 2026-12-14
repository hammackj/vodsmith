//! The proxy is two jobs: audio (WAVs, seconds) and video (MJPEG, minutes).
//! Waveforms and transcripts depend on the audio job alone, and every
//! partial-cache state is told apart: WAVs without video, video without WAVs,
//! and proxies made whole by the old single pass.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use vodsmith_core::model::{AudioRole, ProjectSettings, ProxyCodec};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::time::FrameRate;
use vodsmith_media::cache::{Artifact, ArtifactKind, CacheDb, asset_key};
use vodsmith_media::ingest::{self, IngestOptions};
use vodsmith_media::jobs::{Job, JobCtx, JobError, JobKind, JobQueue, JobState, Resource};
use vodsmith_media::proxy::{
    self, AudioProxyJob, Part, ProxyJob, audio_path, audio_ready, proxy_dir, video_path,
    video_ready,
};
use vodsmith_media::require_fixtures;

/// Holds the single GPU slot until released, so the video job stays queued.
struct GpuBlocker {
    release: Arc<AtomicBool>,
}

impl Job for GpuBlocker {
    fn kind(&self) -> JobKind {
        JobKind::Scene
    }
    fn asset(&self) -> String {
        "blocker".into()
    }
    fn resource(&self) -> Resource {
        Resource::Gpu
    }
    fn run(&mut self, ctx: &JobCtx) -> Result<(), JobError> {
        while !self.release.load(Ordering::SeqCst) {
            if ctx.is_cancelled() {
                return Err(JobError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}

struct Env {
    _dir: tempfile::TempDir,
    paths: vodsmith_core::io::ProjectPaths,
    db: CacheDb,
    src: std::path::PathBuf,
    key: String,
    size: Option<(u32, u32)>,
}

fn env(fx: &std::path::Path, file: &str) -> Env {
    let dir = tempfile::tempdir().unwrap();
    let s = ProjectSession::create(
        dir.path().join("p"),
        ProjectSettings::new(FrameRate::new(30, 1), 1280, 720),
    )
    .unwrap();
    let paths = s.paths().clone();
    let db = CacheDb::open(&paths).unwrap();
    let src = fx.join(file);
    let key = asset_key(&src).unwrap();
    let v = vodsmith_media::probe::probe(&src).unwrap().video.unwrap();
    Env {
        _dir: dir,
        paths,
        db,
        src,
        key,
        size: Some((v.width, v.height)),
    }
}

impl Env {
    fn audio_job(&self) -> AudioProxyJob {
        AudioProxyJob {
            src: self.src.clone(),
            key: self.key.clone(),
            paths: self.paths.clone(),
            db: self.db.clone(),
            source_size: self.size,
        }
    }
    fn video_job(&self) -> ProxyJob {
        ProxyJob {
            src: self.src.clone(),
            key: self.key.clone(),
            paths: self.paths.clone(),
            db: self.db.clone(),
            source_size: self.size,
            codec: ProxyCodec::default(),
            rebuild: false,
        }
    }
    fn dir(&self) -> std::path::PathBuf {
        proxy_dir(&self.paths, &self.key)
    }
    fn ready(&self) -> (bool, bool) {
        (
            audio_ready(&self.db, &self.paths, &self.key, self.size),
            video_ready(&self.db, &self.paths, &self.key, self.size),
        )
    }
}

fn mtime(p: &std::path::Path) -> SystemTime {
    std::fs::metadata(p).unwrap().modified().unwrap()
}

async fn run(q: &JobQueue, job: impl Job + 'static) -> JobState {
    let id = q.submit(job);
    q.wait(id).await.unwrap().state
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn audio_first_then_video_each_skipped_when_cached() {
    let fx = require_fixtures!();
    let e = env(&fx, "a.mov");
    let q = JobQueue::new(tokio::runtime::Handle::current(), Some(e.db.clone()));
    assert_eq!(e.ready(), (false, false));

    // Audio alone: WAVs for every stream, no video, no leftovers.
    assert_eq!(run(&q, e.audio_job()).await, JobState::Done);
    assert_eq!(e.ready(), (true, false), "WAVs without video");
    for n in 0..3 {
        assert!(audio_path(&e.dir(), n).is_file(), "audio_{n}");
    }
    assert!(!video_path(&e.dir()).exists());
    let names: Vec<_> = std::fs::read_dir(e.dir().parent().unwrap())
        .unwrap()
        .map(|d| d.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".locks")
        .collect();
    assert_eq!(
        names,
        std::slice::from_ref(&e.key),
        "no .partial directories: {names:?}"
    );
    assert_eq!(run(&q, e.audio_job()).await, JobState::Skipped);

    // The video job adds video.mov and leaves the WAVs alone.
    let wav_time = mtime(&audio_path(&e.dir(), 0));
    assert_eq!(run(&q, e.video_job()).await, JobState::Done);
    assert_eq!(e.ready(), (true, true));
    assert_eq!(mtime(&audio_path(&e.dir(), 0)), wav_time);
    assert_eq!(run(&q, e.video_job()).await, JobState::Skipped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn video_without_wavs_is_not_audio_ready_and_the_audio_job_fills_it_in() {
    let fx = require_fixtures!();
    let e = env(&fx, "a.mov");
    let q = JobQueue::new(tokio::runtime::Handle::current(), Some(e.db.clone()));
    // Only the video half exists (the audio job failed or was cancelled).
    assert_eq!(run(&q, e.video_job()).await, JobState::Done);
    assert_eq!(e.ready(), (false, true));
    assert!(!audio_path(&e.dir(), 0).exists());

    assert_eq!(run(&q, e.audio_job()).await, JobState::Done);
    assert_eq!(e.ready(), (true, true));
    assert!(video_path(&e.dir()).is_file(), "video untouched");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn proxy_from_the_single_pass_era_counts_as_complete() {
    let fx = require_fixtures!();
    let e = env(&fx, "a.mov");
    let q = JobQueue::new(tokio::runtime::Handle::current(), Some(e.db.clone()));
    // What the old job left: both halves in the directory and only the video
    // (`proxy-v1`) artifact in the cache.
    let report = proxy::generate_proxy_as(
        &e.src,
        &e.dir(),
        ProxyCodec::Mjpeg,
        false,
        &|| false,
        &|_| {},
    )
    .unwrap();
    assert_eq!(report.audio_streams, 3);
    e.db.put_artifact(&Artifact::ready(
        &e.key,
        ArtifactKind::Proxy,
        &proxy::video_params_hash(ProxyCodec::Mjpeg, e.size),
        Some(e.dir()),
        None,
    ))
    .unwrap();
    assert_eq!(e.ready(), (true, true));
    // The video job is skipped as before; the audio job only records itself
    // and does not decode again.
    assert_eq!(run(&q, e.video_job()).await, JobState::Skipped);
    let wav_time = mtime(&audio_path(&e.dir(), 1));
    assert_eq!(run(&q, e.audio_job()).await, JobState::Done);
    assert_eq!(mtime(&audio_path(&e.dir(), 1)), wav_time);
    assert!(e.db.has_ready(&e.key, ArtifactKind::Proxy, &proxy::audio_params_hash()));
    assert_eq!(run(&q, e.audio_job()).await, JobState::Skipped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ensure_audio_builds_only_the_audio() {
    let fx = require_fixtures!();
    let e = env(&fx, "b.mov");
    let q = JobQueue::new(tokio::runtime::Handle::current(), Some(e.db.clone()));
    ingest::ensure_audio(&q, &e.db, &e.paths, &e.key, &e.src)
        .await
        .unwrap();
    assert!(audio_path(&e.dir(), 0).is_file());
    assert!(!video_path(&e.dir()).exists());
    assert_eq!(e.ready(), (true, false));
    assert!(
        q.statuses().iter().all(|s| s.kind == JobKind::Audio),
        "no video job was queued"
    );
    // A missing source is an error, not a hang.
    let err = ingest::ensure_audio(
        &q,
        &e.db,
        &e.paths,
        "nokey",
        std::path::Path::new("/no/such.mkv"),
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("audio:"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn waveforms_and_the_audio_signal_do_not_wait_for_the_video() {
    let fx = require_fixtures!();
    let dir = tempfile::tempdir().unwrap();
    let mut s = ProjectSession::create(
        dir.path().join("p"),
        ProjectSettings::new(FrameRate::new(30, 1), 1280, 720),
    )
    .unwrap();
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    let mut roles = vec![AudioRole::Unused; a.probe.audio.len()];
    roles[0] = AudioRole::Game;
    roles[2] = AudioRole::Mic;
    let it = ingest::place(&mut s, &a, &roles, &IngestOptions::default()).unwrap();
    assert_eq!(it.waveform_streams.len(), 2);

    let db = CacheDb::open(s.paths()).unwrap();
    let q = JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
    // Occupy the one GPU slot: the video job cannot start.
    let release = Arc::new(AtomicBool::new(false));
    let blocker = q.submit(GpuBlocker {
        release: release.clone(),
    });

    let derived = ingest::spawn_derived(&q, &tokio::runtime::Handle::current(), &db, &s, &it);
    derived.audio.await.unwrap().expect("audio is built");
    assert!(audio_ready(
        &db,
        s.paths(),
        &it.key,
        a.probe.video.as_ref().map(|v| (v.width, v.height))
    ));
    // Waveform jobs run to completion while the video job is still queued.
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let st = q.statuses();
        let wf: Vec<_> = st.iter().filter(|s| s.kind == JobKind::Waveform).collect();
        if wf.len() == 2 && wf.iter().all(|s| s.state.is_finished()) {
            assert!(wf.iter().all(|s| s.state == JobState::Done));
            break;
        }
        assert!(std::time::Instant::now() < deadline, "waveforms never ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let video = q
        .statuses()
        .into_iter()
        .find(|s| s.kind == JobKind::Proxy)
        .expect("video job queued");
    assert_eq!(video.state, JobState::Queued, "video still waiting");
    assert!(!video_path(&proxy_dir(s.paths(), &it.key)).exists());

    release.store(true, Ordering::SeqCst);
    q.wait(blocker).await;
    let report = derived.all.await.unwrap();
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert!(video_path(&proxy_dir(s.paths(), &it.key)).is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failing_audio_job_stops_waveforms_and_reports() {
    let fx = require_fixtures!();
    let dir = tempfile::tempdir().unwrap();
    let mut s = ProjectSession::create(
        dir.path().join("p"),
        ProjectSettings::new(FrameRate::new(30, 1), 1280, 720),
    )
    .unwrap();
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    let mut roles = vec![AudioRole::Unused; a.probe.audio.len()];
    roles[0] = AudioRole::Game;
    let mut it = ingest::place(&mut s, &a, &roles, &IngestOptions::default()).unwrap();
    // The recording went away between adding and processing.
    it.path = dir.path().join("gone.mov");
    let db = CacheDb::open(s.paths()).unwrap();
    let q = JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
    let derived = ingest::spawn_derived(&q, &tokio::runtime::Handle::current(), &db, &s, &it);
    assert!(derived.audio.await.unwrap().is_err());
    let report = derived.all.await.unwrap();
    assert!(
        report.failures.iter().any(|f| f.starts_with("audio:")),
        "{:?}",
        report.failures
    );
    assert!(report.waveforms.is_empty());
    assert!(q.statuses().iter().all(|s| s.kind != JobKind::Waveform));
}

#[test]
fn parts_are_independent_and_atomic() {
    let fx = require_fixtures!();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("p");
    let size = proxy::VideoFormat::new(proxy::proxy_size(640, 360), ProxyCodec::H264);
    proxy::generate_part(
        &fx.join("a.mov"),
        &dir,
        Part::Audio,
        size,
        &|| false,
        &|_| {},
    )
    .unwrap();
    let before: Vec<_> = (0..3)
        .map(|n| std::fs::read(audio_path(&dir, n)).unwrap())
        .collect();
    assert!(!video_path(&dir).exists());
    // A cancelled video part changes nothing in the directory.
    let r = proxy::generate_part(
        &fx.join("a.mov"),
        &dir,
        Part::Video,
        size,
        &|| true,
        &|_| {},
    );
    assert!(r.is_err());
    assert!(!video_path(&dir).exists());
    assert!(!tmp.path().join("p.video.partial").exists());
    proxy::generate_part(
        &fx.join("a.mov"),
        &dir,
        Part::Video,
        size,
        &|| false,
        &|_| {},
    )
    .unwrap();
    assert!(video_path(&dir).is_file());
    // Audio extraction is the same bytes with or without the video half
    // around (sample accuracy is asserted in proxy.rs' own tests).
    let whole = tmp.path().join("whole");
    proxy::generate_proxy(&fx.join("a.mov"), &whole, &|| false, &|_| {}).unwrap();
    for (n, b) in before.iter().enumerate() {
        assert_eq!(&std::fs::read(audio_path(&whole, n as u32)).unwrap(), b);
    }
}
