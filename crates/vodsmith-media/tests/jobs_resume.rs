//! Job resume end to end on a real recording: the app stops while the video proxy
//! is queued; reopening runs only that job (the audio proxy and the waveforms
//! are cached and not redone).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use vodsmith_core::model::{AudioRole, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::time::FrameRate;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::ingest::{self, IngestOptions};
use vodsmith_media::jobs::{
    Job, JobCtx, JobError, JobKind, JobQueue, JobState, Resource, read_saved,
};
use vodsmith_media::jobspec::attach_project_store;
use vodsmith_media::proxy::{audio_path, proxy_dir, video_path};
use vodsmith_media::require_fixtures;

/// Holds the single GPU slot until released, so the video job stays queued
/// (and is "mid-processing" for the test).
struct GpuBlocker(Arc<AtomicBool>);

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
        while !self.0.load(Ordering::SeqCst) {
            if ctx.is_cancelled() {
                return Err(JobError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}

fn queue(s: &ProjectSession, db: &CacheDb) -> JobQueue {
    let q = JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
    let project = s.snapshot();
    attach_project_store(
        &q,
        s.paths(),
        db,
        Arc::new(move |key: &str| project.assets.iter().find(|a| a.cache_key == key).cloned()),
    );
    q
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopped_during_the_video_proxy_resumes_only_that_job() {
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
    let db = CacheDb::open(s.paths()).unwrap();
    let jobs_file = s.paths().jobs_file();

    // First run: the audio proxy and the waveforms finish, the video job waits.
    {
        let q = queue(&s, &db);
        let release = Arc::new(AtomicBool::new(false));
        q.submit(GpuBlocker(release));
        let derived = ingest::spawn_derived(&q, &tokio::runtime::Handle::current(), &db, &s, &it);
        derived.audio.await.unwrap().expect("audio is built");
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !q
            .statuses()
            .iter()
            .filter(|s| s.kind == JobKind::Waveform)
            .all(|s| s.state.is_finished())
            || q.statuses().iter().all(|s| s.kind != JobKind::Waveform)
        {
            assert!(std::time::Instant::now() < deadline, "waveforms never ran");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Quit now.
        q.shutdown();
        assert!(q.wait_idle(Duration::from_secs(5)));
    }
    let saved = read_saved(&jobs_file).unwrap();
    assert_eq!(saved.len(), 1, "{saved:?}");
    assert_eq!(saved[0].spec.kind, JobKind::Proxy);
    assert!(!video_path(&proxy_dir(s.paths(), &it.key)).exists());
    let wav = audio_path(&proxy_dir(s.paths(), &it.key), 0);
    let wav_mtime = std::fs::metadata(&wav).unwrap().modified().unwrap();

    // A queue that does not resume (the CLI) keeps the saved job in the file.
    drop(queue(&s, &db));
    assert_eq!(read_saved(&jobs_file).unwrap().len(), 1);

    // Reopen: the video proxy restarts on its own.
    let q = queue(&s, &db);
    assert_eq!(q.resume(), 1);
    let id = q.statuses()[0].id;
    assert_eq!(q.wait(id).await.unwrap().state, JobState::Done);
    let kinds: Vec<_> = q.statuses().iter().map(|s| s.kind).collect();
    assert_eq!(kinds, [JobKind::Proxy], "nothing else was redone");
    assert!(video_path(&proxy_dir(s.paths(), &it.key)).is_file());
    assert_eq!(
        std::fs::metadata(&wav).unwrap().modified().unwrap(),
        wav_mtime,
        "the audio proxy was not rebuilt"
    );
    assert!(read_saved(&jobs_file).unwrap().is_empty());
}
