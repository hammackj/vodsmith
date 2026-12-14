//! Background job queue: progress, cancellation, priority,
//! caching and persistence.
//!
//! Job bodies are blocking (GStreamer, whisper) and run on the caller's tokio
//! runtime via `spawn_blocking`. The queue itself is plain synchronous state
//! behind a mutex, so `submit`/`cancel` can be called from any thread.
//!
//! **Job authors:** `run` must check [`JobCtx::is_cancelled`] at least every
//! 250 ms and return [`JobError::Cancelled`] promptly when it is set; the
//! queue only sets a flag, it cannot interrupt blocking code.
//!
//! **Persistence:** a job that returns [`Job::params`] is resumable.
//! With a store attached ([`JobQueue::attach_store`]) the queue keeps the
//! unfinished resumable jobs in `.vodsmith/jobs.json` (atomic writes): added on
//! submit, removed when the job finishes or is cancelled, kept with its error
//! when it fails. [`JobQueue::resume`] re-submits them through a
//! [`JobFactory`] on the next open. Outputs of jobs are SQLite rows or are
//! renamed into place, so a crash never leaves a half-written result that
//! the cache skip would trust.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::watch;

use vodsmith_core::time::unix_secs_i64 as now_secs;

use crate::cache::{ArtifactKind, CacheDb};
use crate::error::MediaError;

pub type AssetKey = String;

/// Declaration order is priority order: the audio proxy first (it
/// gates waveforms and transcripts and takes seconds), then the video proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    Audio,
    Proxy,
    Waveform,
    Transcript,
    /// The transcript of the Game stream (the game's voice-over).
    VoiceOver,
    Silence,
    /// Sound cues (dings) in one audio stream.
    Sounds,
    Events,
    Scene,
    Activity,
    DeadAir,
    /// Render a short; `asset` is `short:<id>`.
    Short,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Resource {
    Cpu,
    Gpu,
    Io,
}

#[derive(Debug, thiserror::Error)]
pub enum JobError {
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Failed(String),
}

impl From<MediaError> for JobError {
    fn from(e: MediaError) -> Self {
        match e {
            MediaError::Cancelled => JobError::Cancelled,
            other => JobError::Failed(other.to_string()),
        }
    }
}

pub trait Job: Send {
    fn kind(&self) -> JobKind;
    fn asset(&self) -> AssetKey;
    fn resource(&self) -> Resource;
    /// The artifact this job produces, `(kind, params_hash)`. When a ready
    /// artifact with the same key and params hash is already in the cache the
    /// job is skipped unless submitted with `force`.
    fn artifact(&self) -> Option<(ArtifactKind, String)> {
        None
    }
    /// Whether the cached artifact is out of date although it is ready (the
    /// job then runs anyway). Asked only when one is cached.
    fn cached_is_stale(&self) -> bool {
        false
    }
    /// What a [`JobFactory`] needs besides `(kind, asset)` to rebuild this job
    /// after a restart. `None` (the default): not resumable, never saved.
    fn params(&self) -> Option<serde_json::Value> {
        None
    }
    fn run(&mut self, ctx: &JobCtx) -> Result<(), JobError>;
}

/// A saved job: enough to rebuild it from the project.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobSpec {
    pub kind: JobKind,
    pub asset: AssetKey,
    #[serde(default)]
    pub params: serde_json::Value,
}

/// Rebuilds a [`Job`] from its saved spec. `Err` is shown as the job's error.
pub trait JobFactory: Send + Sync {
    fn build(&self, spec: &JobSpec) -> Result<Box<dyn Job>, String>;
}

pub type JobId = u64;

#[derive(Clone, Debug, PartialEq)]
pub enum JobState {
    Queued,
    Running,
    Done,
    /// The artifact was already cached.
    Skipped,
    Failed(String),
    Cancelled,
}

impl JobState {
    pub fn is_finished(&self) -> bool {
        !matches!(self, JobState::Queued | JobState::Running)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct JobStatus {
    pub id: JobId,
    pub kind: JobKind,
    pub asset: AssetKey,
    pub resource: Resource,
    pub state: JobState,
    /// 0.0 ..= 1.0
    pub progress: f32,
    pub message: String,
    /// Runs started (counts runs a restart interrupted).
    pub attempts: u32,
    /// When the current run started.
    pub started: Option<Instant>,
    /// "Run next" was used: starts before other queued jobs.
    pub boosted: bool,
    /// Saved in `jobs.json` (can be retried and resumed).
    pub resumable: bool,
}

impl JobStatus {
    /// Time left, extrapolated from the progress so far. `None` until the
    /// job has run for a second and reported at least 2 %.
    pub fn eta(&self) -> Option<Duration> {
        if self.state != JobState::Running || self.progress < 0.02 || self.progress >= 1.0 {
            return None;
        }
        let elapsed = self.started?.elapsed();
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        let p = f64::from(self.progress);
        Some(elapsed.mul_f64((1.0 - p) / p))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub gpu: usize,
    pub cpu: usize,
    pub io: usize,
}

impl Default for Limits {
    /// Gpu = 1 (Q18), Cpu = 2, Io = 1.
    fn default() -> Self {
        Limits {
            gpu: 1,
            cpu: 2,
            io: 1,
        }
    }
}

impl Limits {
    fn get(&self, r: Resource) -> usize {
        match r {
            Resource::Gpu => self.gpu,
            Resource::Cpu => self.cpu,
            Resource::Io => self.io,
        }
    }
}

/// A job that was started this many times without finishing is not run again
/// by itself (it may be what crashes the app); the user retries it.
pub const MAX_ATTEMPTS: u32 = 3;

/// One entry of `jobs.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    pub spec: JobSpec,
    /// Unix seconds.
    pub requested_at: i64,
    #[serde(default)]
    pub attempts: u32,
    /// Run even if the result is cached (a forced re-run).
    #[serde(default)]
    pub force: bool,
    /// Set when the job failed; it then stays until retried or dismissed.
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct JobsFile {
    version: u32,
    jobs: Vec<JobRecord>,
}

/// Reads the saved jobs of a project; a missing file is an empty list.
pub fn read_saved(path: &Path) -> Result<Vec<JobRecord>, MediaError> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(MediaError::io(path, e)),
    };
    let file: JobsFile = serde_json::from_slice(&bytes)?;
    Ok(file.jobs)
}

/// Writes the saved jobs atomically (temp file, fsync, rename).
pub fn write_saved(path: &Path, jobs: &[JobRecord]) -> Result<(), MediaError> {
    let file = JobsFile {
        version: 1,
        jobs: jobs.to_vec(),
    };
    crate::library::write_atomic(path, &serde_json::to_vec_pretty(&file)?)
}

struct Pending {
    id: JobId,
    kind: JobKind,
    resource: Resource,
    job: Box<dyn Job>,
    cancel: Arc<AtomicBool>,
    boost: bool,
}

struct Record {
    id: JobId,
    rec: JobRecord,
}

struct Store {
    path: PathBuf,
    factory: Arc<dyn JobFactory>,
}

#[derive(Default)]
struct State {
    next_id: JobId,
    pending: Vec<Pending>, // submission order
    running: Vec<(JobId, Resource, Arc<AtomicBool>)>,
    statuses: Vec<JobStatus>,
    /// Every job's final status, sent when it finishes. Kept apart from
    /// `statuses` (the list the user clears) so a waiter never loses it.
    completions: HashMap<JobId, watch::Sender<Option<JobStatus>>>,
    records: Vec<Record>,
    /// Saved by an earlier run, not submitted (yet). Kept in the file so a
    /// queue that never calls `resume` (the CLI) does not erase them.
    inherited: Vec<JobRecord>,
    store: Option<Store>,
    /// No new job starts (running ones finish).
    paused: bool,
    /// The app is quitting: running jobs were told to stop but stay saved.
    shutdown: bool,
    /// `resume` is submitting; the file is written once at the end.
    persist_suspended: bool,
}

impl State {
    fn persist(&self) {
        let Some(store) = &self.store else { return };
        if self.persist_suspended {
            return;
        }
        let recs: Vec<JobRecord> = self
            .records
            .iter()
            .map(|r| r.rec.clone())
            .chain(self.inherited.iter().cloned())
            .collect();
        if let Err(e) = write_saved(&store.path, &recs) {
            tracing::warn!("could not save {}: {e}", store.path.display());
        }
    }

    /// Sends the finished row of job `id` to whoever waits for it.
    fn complete(&self, id: JobId) {
        let row = self.statuses.iter().find(|s| s.id == id);
        if let (Some(tx), Some(s)) = (self.completions.get(&id), row) {
            tx.send_replace(Some(s.clone()));
        }
    }

    /// The job is finished or no longer wanted: neither it nor an older saved
    /// copy of the same work stays in the file.
    fn drop_record(&mut self, id: JobId) {
        if let Some(i) = self.records.iter().position(|r| r.id == id) {
            let spec = self.records.remove(i).rec.spec;
            self.inherited.retain(|r| r.spec != spec);
        }
    }
}

struct Shared {
    state: Mutex<State>,
    tx: watch::Sender<Vec<JobStatus>>,
    limits: Limits,
    handle: Handle,
    db: Option<CacheDb>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, st: &State) {
        self.tx.send_replace(st.statuses.clone());
    }

    fn update(&self, id: JobId, f: impl FnOnce(&mut JobStatus)) {
        let mut st = self.lock();
        if let Some(s) = st.statuses.iter_mut().find(|s| s.id == id) {
            f(s);
        }
        self.publish(&st);
    }

    /// Records how job `id` ended: frees its slot, saves or drops its
    /// record and tells the observers.
    fn finish(&self, id: JobId, result: Result<(), JobError>) {
        let state = match result {
            Ok(()) => JobState::Done,
            Err(JobError::Cancelled) => JobState::Cancelled,
            Err(JobError::Failed(m)) => {
                tracing::warn!("job {id} failed: {m}");
                JobState::Failed(m)
            }
        };
        let mut st = self.lock();
        st.running.retain(|r| r.0 != id);
        let quitting = st.shutdown && state == JobState::Cancelled;
        match &state {
            JobState::Failed(m) => {
                if let Some(r) = st.records.iter_mut().find(|r| r.id == id) {
                    r.rec.error = Some(m.clone());
                }
            }
            // Stopped by quitting: stays saved, and does not count as an
            // attempt.
            _ if quitting => {
                if let Some(r) = st.records.iter_mut().find(|r| r.id == id) {
                    r.rec.attempts = r.rec.attempts.saturating_sub(1);
                }
            }
            _ => st.drop_record(id),
        }
        st.persist();
        if let Some(s) = st.statuses.iter_mut().find(|s| s.id == id) {
            if state == JobState::Done {
                s.progress = 1.0;
            }
            s.state = state;
        }
        st.complete(id);
        self.publish(&st);
    }

    /// Start every pending job that fits, best priority first.
    fn pump(self: &Arc<Self>) {
        let mut st = self.lock();
        while !st.paused {
            let used = |st: &State, r: Resource| st.running.iter().filter(|x| x.1 == r).count();
            let pick = st
                .pending
                .iter()
                .enumerate()
                .filter(|(_, p)| used(&st, p.resource) < self.limits.get(p.resource))
                .min_by_key(|(i, p)| (!p.boost, p.kind, *i))
                .map(|(i, _)| i);
            let Some(i) = pick else { break };
            let p = st.pending.remove(i);
            st.running.push((p.id, p.resource, p.cancel.clone()));
            let mut attempts = 0;
            if let Some(r) = st.records.iter_mut().find(|r| r.id == p.id) {
                r.rec.attempts += 1;
                attempts = r.rec.attempts;
            }
            if let Some(s) = st.statuses.iter_mut().find(|s| s.id == p.id) {
                s.state = JobState::Running;
                s.started = Some(Instant::now());
                s.attempts = attempts;
            }
            // Saved before the work starts, so a crash counts as an attempt.
            st.persist();
            let ctx = JobCtx {
                id: p.id,
                cancel: p.cancel,
                shared: self.clone(),
            };
            let mut job = p.job;
            let worker = self.handle.spawn_blocking(move || job.run(&ctx));
            // The worker is watched from outside: a job that panics, or whose
            // worker never ran, still finishes as failed and frees its slot.
            let shared = self.clone();
            let id = p.id;
            self.handle.spawn(async move {
                let result = worker.await.unwrap_or_else(|e| Err(worker_lost(e)));
                shared.finish(id, result);
                shared.pump();
            });
        }
        self.publish(&st);
    }
}

/// The failure of a job whose worker panicked or was cancelled before it
/// returned.
fn worker_lost(e: tokio::task::JoinError) -> JobError {
    if !e.is_panic() {
        return JobError::Failed("the job's worker was cancelled".into());
    }
    let payload = e.into_panic();
    let why = payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown cause".into());
    JobError::Failed(format!("the job crashed: {why}"))
}

/// Passed to [`Job::run`]. Cheap to clone, so a job can move a copy into a
/// `'static` callback (e.g. whisper's progress and abort hooks).
#[derive(Clone)]
pub struct JobCtx {
    id: JobId,
    cancel: Arc<AtomicBool>,
    shared: Arc<Shared>,
}

impl JobCtx {
    pub fn id(&self) -> JobId {
        self.id
    }

    pub fn progress(&self, fraction: f32, msg: &str) {
        let f = fraction.clamp(0.0, 1.0);
        self.shared.update(self.id, |s| {
            s.progress = f;
            s.message = msg.to_string();
        });
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

#[derive(Clone)]
pub struct JobQueue {
    shared: Arc<Shared>,
}

impl JobQueue {
    /// `handle` is the caller's tokio runtime; `db` enables skip-if-cached.
    pub fn new(handle: Handle, db: Option<CacheDb>) -> JobQueue {
        Self::with_limits(handle, db, Limits::default())
    }

    pub fn with_limits(handle: Handle, db: Option<CacheDb>, limits: Limits) -> JobQueue {
        let (tx, _) = watch::channel(Vec::new());
        JobQueue {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                tx,
                limits,
                handle,
                db,
            }),
        }
    }

    /// Saves resumable jobs to `path` (`.vodsmith/jobs.json`) from now on, and
    /// rebuilds them with `factory` on [`resume`](Self::resume) and
    /// [`retry`](Self::retry). What an earlier run saved is read now and kept
    /// in the file until it is resumed, or until the same work finishes.
    pub fn attach_store(&self, path: PathBuf, factory: Arc<dyn JobFactory>) {
        let inherited = match read_saved(&path) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("ignoring unreadable {}: {e}", path.display());
                let mut bad = path.clone().into_os_string();
                bad.push(".bad");
                let _ = std::fs::rename(&path, bad);
                Vec::new()
            }
        };
        let mut st = self.shared.lock();
        st.inherited = inherited;
        st.store = Some(Store { path, factory });
    }

    pub fn submit(&self, job: impl Job + 'static) -> JobId {
        self.submit_opts(Box::new(job), false, None)
    }

    /// Like `submit` but runs even if the artifact is already cached.
    pub fn submit_forced(&self, job: impl Job + 'static) -> JobId {
        self.submit_opts(Box::new(job), true, None)
    }

    /// `meta`: `(requested_at, attempts)` of a job being resumed.
    fn submit_opts(&self, job: Box<dyn Job>, force: bool, meta: Option<(i64, u32)>) -> JobId {
        let cached = !force
            && match (&self.shared.db, job.artifact()) {
                (Some(db), Some((kind, params))) => db.has_ready(&job.asset(), kind, &params),
                _ => false,
            }
            && !job.cached_is_stale();
        let id;
        {
            let mut st = self.shared.lock();
            st.next_id += 1;
            id = st.next_id;
            let spec = job.params().map(|params| JobSpec {
                kind: job.kind(),
                asset: job.asset(),
                params,
            });
            let attempts = meta.map_or(0, |m| m.1);
            st.statuses.push(JobStatus {
                id,
                kind: job.kind(),
                asset: job.asset(),
                resource: job.resource(),
                state: if cached {
                    JobState::Skipped
                } else {
                    JobState::Queued
                },
                progress: if cached { 1.0 } else { 0.0 },
                message: String::new(),
                attempts,
                started: None,
                boosted: false,
                resumable: spec.is_some() && !cached,
            });
            st.completions.insert(id, watch::channel(None).0);
            if cached {
                st.complete(id);
            } else {
                if let Some(spec) = spec {
                    st.inherited.retain(|r| r.spec != spec);
                    st.records.push(Record {
                        id,
                        rec: JobRecord {
                            spec,
                            requested_at: meta.map_or_else(now_secs, |m| m.0),
                            attempts,
                            force,
                            error: None,
                        },
                    });
                    st.persist();
                }
                st.pending.push(Pending {
                    id,
                    kind: job.kind(),
                    resource: job.resource(),
                    job,
                    cancel: Arc::new(AtomicBool::new(false)),
                    boost: false,
                });
            }
        }
        self.shared.pump();
        id
    }

    /// Re-submits the jobs saved in the store, best priority first. Results
    /// already cached finish at once (the cache skip). Failed records, and
    /// jobs interrupted [`MAX_ATTEMPTS`] times, come back as failed rows.
    /// Returns how many jobs were queued or skipped.
    pub fn resume(&self) -> usize {
        let (mut saved, factory) = {
            let mut st = self.shared.lock();
            let Some(store) = &st.store else { return 0 };
            let factory = store.factory.clone();
            (std::mem::take(&mut st.inherited), factory)
        };
        saved.sort_by_key(|r| (r.spec.kind, r.requested_at));
        self.shared.lock().persist_suspended = true;
        let mut n = 0;
        for rec in saved {
            if let Some(err) = rec.error.clone() {
                self.push_failed(rec, err);
            } else if rec.attempts >= MAX_ATTEMPTS {
                let why = format!(
                    "interrupted {} times (the app stopped while it ran); retry to run it again",
                    rec.attempts
                );
                self.push_failed(rec, why);
            } else {
                match factory.build(&rec.spec) {
                    Ok(job) => {
                        self.submit_opts(job, rec.force, Some((rec.requested_at, rec.attempts)));
                        n += 1;
                    }
                    Err(why) => self.push_failed(rec, why),
                }
            }
        }
        let mut st = self.shared.lock();
        st.persist_suspended = false;
        st.persist();
        n
    }

    /// A failed row for a saved record (kept in the file).
    fn push_failed(&self, mut rec: JobRecord, why: String) {
        rec.error = Some(why.clone());
        let mut st = self.shared.lock();
        st.next_id += 1;
        let id = st.next_id;
        st.statuses.push(JobStatus {
            id,
            kind: rec.spec.kind,
            asset: rec.spec.asset.clone(),
            resource: Resource::Cpu,
            state: JobState::Failed(why),
            progress: 0.0,
            message: String::new(),
            attempts: rec.attempts,
            started: None,
            boosted: false,
            resumable: true,
        });
        st.completions.insert(id, watch::channel(None).0);
        st.complete(id);
        st.records.push(Record { id, rec });
        st.persist();
        self.shared.publish(&st);
    }

    /// Runs a failed saved job again (attempts start over).
    pub fn retry(&self, id: JobId) -> Result<JobId, String> {
        let (rec, factory) = {
            let st = self.shared.lock();
            let failed = st
                .statuses
                .iter()
                .any(|s| s.id == id && matches!(s.state, JobState::Failed(_)));
            let rec = st
                .records
                .iter()
                .find(|r| r.id == id)
                .map(|r| r.rec.clone());
            match (failed, rec, &st.store) {
                (true, Some(rec), Some(s)) => (rec, s.factory.clone()),
                (false, ..) => return Err("only a failed job can be retried".into()),
                _ => return Err("this job cannot be retried".into()),
            }
        };
        let job = factory.build(&rec.spec)?;
        {
            let mut st = self.shared.lock();
            st.drop_record(id);
            st.statuses.retain(|s| s.id != id);
        }
        Ok(self.submit_opts(job, true, Some((rec.requested_at, 0))))
    }

    /// Removes a finished job from the list (and a failed one from the file).
    pub fn dismiss(&self, id: JobId) -> bool {
        let mut st = self.shared.lock();
        let before = st.statuses.len();
        st.statuses
            .retain(|s| !(s.id == id && s.state.is_finished()));
        let removed = st.statuses.len() != before;
        if removed {
            st.drop_record(id);
            st.persist();
            self.shared.publish(&st);
        }
        removed
    }

    /// Raises a queued job above the others ("Run next").
    pub fn run_next(&self, id: JobId) -> bool {
        let found = {
            let mut st = self.shared.lock();
            let found = st.pending.iter_mut().find(|p| p.id == id).map(|p| {
                p.boost = true;
            });
            if found.is_some()
                && let Some(s) = st.statuses.iter_mut().find(|s| s.id == id)
            {
                s.boosted = true;
            }
            found.is_some()
        };
        self.shared.pump();
        found
    }

    /// While paused no new job starts; running ones finish.
    pub fn set_paused(&self, paused: bool) {
        self.shared.lock().paused = paused;
        self.shared.pump();
    }

    pub fn is_paused(&self) -> bool {
        self.shared.lock().paused
    }

    /// Stops everything for quitting: running jobs are told to stop, queued
    /// ones never start, and all of them stay saved for the next open.
    pub fn shutdown(&self) {
        let mut st = self.shared.lock();
        st.shutdown = true;
        st.paused = true;
        for r in &st.running {
            r.2.store(true, Ordering::Relaxed);
        }
        let queued: Vec<JobId> = st.pending.drain(..).map(|p| p.id).collect();
        for s in st.statuses.iter_mut().filter(|s| queued.contains(&s.id)) {
            s.state = JobState::Cancelled;
        }
        for id in queued {
            st.complete(id);
        }
        self.shared.publish(&st);
    }

    /// Blocks until no job is running, or `timeout` passes. True when idle.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            if self.shared.lock().running.is_empty() {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Cancels a queued job immediately, or flags a running one. Returns false
    /// when the id is unknown or already finished. A cancelled job is not
    /// saved: it does not come back when the project is reopened.
    pub fn cancel(&self, id: JobId) -> bool {
        self.cancel_where(|s| s.id == id) > 0
    }

    /// Cancels every unfinished job of an asset; returns how many.
    pub fn cancel_asset(&self, key: &str) -> usize {
        self.cancel_where(|s| s.asset == key)
    }

    fn cancel_where(&self, pred: impl Fn(&JobStatus) -> bool) -> usize {
        let mut st = self.shared.lock();
        let ids: Vec<JobId> = st
            .statuses
            .iter()
            .filter(|s| !s.state.is_finished() && pred(s))
            .map(|s| s.id)
            .collect();
        for id in &ids {
            if let Some(i) = st.pending.iter().position(|p| p.id == *id) {
                st.pending.remove(i);
                st.drop_record(*id);
                if let Some(s) = st.statuses.iter_mut().find(|s| s.id == *id) {
                    s.state = JobState::Cancelled;
                }
                st.complete(*id);
            } else if let Some(r) = st.running.iter().find(|r| r.0 == *id) {
                r.2.store(true, Ordering::Relaxed);
            }
        }
        st.persist();
        self.shared.publish(&st);
        ids.len()
    }

    pub fn statuses(&self) -> Vec<JobStatus> {
        self.shared.lock().statuses.clone()
    }

    /// Status stream for the UI/API: the full list on every change.
    pub fn subscribe(&self) -> watch::Receiver<Vec<JobStatus>> {
        self.shared.tx.subscribe()
    }

    /// Drops finished jobs from the status list. Failed saved jobs stay until
    /// retried or [dismissed](Self::dismiss).
    pub fn clear_finished(&self) {
        let mut st = self.shared.lock();
        let keep: Vec<JobId> = st.records.iter().map(|r| r.id).collect();
        st.statuses.retain(|s| {
            !s.state.is_finished()
                || (keep.contains(&s.id) && matches!(s.state, JobState::Failed(_)))
        });
        self.shared.publish(&st);
    }

    /// Resolves when job `id` has finished, returning its final status;
    /// `None` for an id this queue never gave out. Clearing, dismissing or
    /// retrying the job's row does not lose it.
    pub async fn wait(&self, id: JobId) -> Option<JobStatus> {
        let mut rx = self.shared.lock().completions.get(&id)?.subscribe();
        let done = rx.wait_for(Option::is_some).await.ok()?;
        done.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::Artifact;
    use std::sync::atomic::AtomicUsize;
    use std::time::{Duration, Instant};

    struct Fake {
        kind: JobKind,
        asset: &'static str,
        res: Resource,
        log: Arc<Mutex<Vec<String>>>,
        sleep_ms: u64,
        concurrent: Option<Arc<(AtomicUsize, AtomicUsize)>>,
        gate: Option<Arc<AtomicBool>>,
        artifact: Option<(ArtifactKind, String)>,
    }

    impl Fake {
        fn new(kind: JobKind, asset: &'static str, log: &Arc<Mutex<Vec<String>>>) -> Fake {
            Fake {
                kind,
                asset,
                res: Resource::Cpu,
                log: log.clone(),
                sleep_ms: 0,
                concurrent: None,
                gate: None,
                artifact: None,
            }
        }
    }

    impl Job for Fake {
        fn kind(&self) -> JobKind {
            self.kind
        }
        fn asset(&self) -> AssetKey {
            self.asset.into()
        }
        fn resource(&self) -> Resource {
            self.res
        }
        fn artifact(&self) -> Option<(ArtifactKind, String)> {
            self.artifact.clone()
        }
        fn run(&mut self, ctx: &JobCtx) -> Result<(), JobError> {
            if let Some(c) = &self.concurrent {
                let now = c.0.fetch_add(1, Ordering::SeqCst) + 1;
                c.1.fetch_max(now, Ordering::SeqCst);
            }
            self.log.lock().unwrap().push(format!("{:?}", self.kind));
            // Wait for the gate (checking cancellation) then do the "work".
            let t = Instant::now();
            while let Some(g) = &self.gate {
                if g.load(Ordering::SeqCst) {
                    break;
                }
                if ctx.is_cancelled() {
                    return Err(JobError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            while t.elapsed() < Duration::from_millis(self.sleep_ms) {
                if ctx.is_cancelled() {
                    return Err(JobError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            if let Some(c) = &self.concurrent {
                c.0.fetch_sub(1, Ordering::SeqCst);
            }
            Ok(())
        }
    }

    fn log() -> Arc<Mutex<Vec<String>>> {
        Arc::default()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn priority_order() {
        let l = log();
        let q = JobQueue::with_limits(
            Handle::current(),
            None,
            Limits {
                cpu: 1,
                gpu: 1,
                io: 1,
            },
        );
        let gate = Arc::new(AtomicBool::new(false));
        let mut blocker = Fake::new(JobKind::Scene, "a", &l);
        blocker.gate = Some(gate.clone());
        let b = q.submit(blocker);
        // Submitted lowest priority first.
        let ids: Vec<_> = [
            JobKind::Scene,
            JobKind::Events,
            JobKind::Silence,
            JobKind::Transcript,
            JobKind::Waveform,
            JobKind::Proxy,
        ]
        .into_iter()
        .map(|k| q.submit(Fake::new(k, "a", &l)))
        .collect();
        gate.store(true, Ordering::SeqCst);
        q.wait(b).await;
        for id in ids {
            q.wait(id).await;
        }
        let got = l.lock().unwrap().clone();
        assert_eq!(
            got,
            [
                "Scene",
                "Proxy",
                "Waveform",
                "Transcript",
                "Silence",
                "Events",
                "Scene"
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn resource_limits() {
        let l = log();
        let q = JobQueue::new(Handle::current(), None);
        let mut waits = vec![];
        let mut counters = std::collections::HashMap::new();
        for (res, n) in [(Resource::Cpu, 6), (Resource::Gpu, 3), (Resource::Io, 3)] {
            let c = Arc::new((AtomicUsize::new(0), AtomicUsize::new(0)));
            counters.insert(format!("{res:?}"), c.clone());
            for _ in 0..n {
                let mut f = Fake::new(JobKind::Waveform, "a", &l);
                f.res = res;
                f.sleep_ms = 40;
                f.concurrent = Some(c.clone());
                waits.push(q.submit(f));
            }
        }
        for id in waits {
            q.wait(id).await;
        }
        let max = |k: &str| counters[k].1.load(Ordering::SeqCst);
        assert_eq!(max("Cpu"), 2);
        assert_eq!(max("Gpu"), 1);
        assert_eq!(max("Io"), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_running_and_queued() {
        let l = log();
        let q = JobQueue::with_limits(
            Handle::current(),
            None,
            Limits {
                cpu: 1,
                gpu: 1,
                io: 1,
            },
        );
        let mut run = Fake::new(JobKind::Proxy, "a", &l);
        run.sleep_ms = 60_000;
        let r = q.submit(run);
        let queued = q.submit(Fake::new(JobKind::Waveform, "a", &l));
        let other = q.submit(Fake::new(JobKind::Waveform, "b", &l));
        // Wait until it is running.
        let mut rx = q.subscribe();
        rx.wait_for(|v| v.iter().any(|s| s.id == r && s.state == JobState::Running))
            .await
            .unwrap();
        let t = Instant::now();
        assert_eq!(q.cancel_asset("a"), 2);
        let s = q.wait(r).await.unwrap();
        assert_eq!(s.state, JobState::Cancelled);
        assert!(t.elapsed() < Duration::from_secs(1));
        let st = q.statuses();
        assert_eq!(
            st.iter().find(|s| s.id == queued).unwrap().state,
            JobState::Cancelled
        );
        // The other asset's job still ran.
        assert_eq!(q.wait(other).await.unwrap().state, JobState::Done);
        assert_eq!(l.lock().unwrap().as_slice(), ["Proxy", "Waveform"]);
        assert!(!q.cancel(r), "finished job cannot be cancelled");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn skips_cached_unless_forced() {
        let l = log();
        let db = CacheDb::open_in_memory().unwrap();
        db.put_artifact(&Artifact::ready(
            "a",
            ArtifactKind::Waveform,
            "p1",
            None,
            None,
        ))
        .unwrap();
        let q = JobQueue::new(Handle::current(), Some(db));
        let mk = |p: &str| {
            let mut f = Fake::new(JobKind::Waveform, "a", &l);
            f.artifact = Some((ArtifactKind::Waveform, p.into()));
            f
        };
        let s = q.submit(mk("p1"));
        assert_eq!(q.wait(s).await.unwrap().state, JobState::Skipped);
        let d = q.submit(mk("p2")); // different params: runs
        assert_eq!(q.wait(d).await.unwrap().state, JobState::Done);
        let f = q.submit_forced(mk("p1"));
        assert_eq!(q.wait(f).await.unwrap().state, JobState::Done);
        assert_eq!(l.lock().unwrap().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn progress_and_failure_are_reported() {
        struct P;
        impl Job for P {
            fn kind(&self) -> JobKind {
                JobKind::Silence
            }
            fn asset(&self) -> AssetKey {
                "z".into()
            }
            fn resource(&self) -> Resource {
                Resource::Io
            }
            fn run(&mut self, ctx: &JobCtx) -> Result<(), JobError> {
                ctx.progress(0.5, "half");
                Err(JobError::Failed("boom".into()))
            }
        }
        let q = JobQueue::new(Handle::current(), None);
        let id = q.submit(P);
        let s = q.wait(id).await.unwrap();
        assert_eq!(s.state, JobState::Failed("boom".into()));
        assert_eq!(s.message, "half");
        q.clear_finished();
        assert!(q.statuses().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panicking_job_fails_and_frees_its_slot() {
        struct Panics;
        impl Job for Panics {
            fn kind(&self) -> JobKind {
                JobKind::Proxy
            }
            fn asset(&self) -> AssetKey {
                "a".into()
            }
            fn resource(&self) -> Resource {
                Resource::Io
            }
            fn run(&mut self, _: &JobCtx) -> Result<(), JobError> {
                panic!("worker blew up");
            }
        }
        let l = log();
        let q = JobQueue::with_limits(
            Handle::current(),
            None,
            Limits {
                cpu: 1,
                gpu: 1,
                io: 1,
            },
        );
        let bad = q.submit(Panics);
        let mut next = Fake::new(JobKind::Waveform, "b", &l);
        next.res = Resource::Io;
        let next = q.submit(next);
        let wait = |id| tokio::time::timeout(Duration::from_secs(5), q.wait(id));
        let s = wait(bad).await.expect("the panicked job never finished");
        let s = s.unwrap();
        assert!(
            matches!(&s.state, JobState::Failed(m) if m.contains("worker blew up")),
            "{s:?}"
        );
        let s = wait(next).await.expect("the next job never ran");
        assert_eq!(s.unwrap().state, JobState::Done);
        assert_eq!(l.lock().unwrap().as_slice(), ["Waveform"]);
        assert!(q.wait_idle(Duration::from_secs(1)));
    }
}

#[cfg(test)]
mod persist_tests {
    use super::*;

    /// A resumable job whose behaviour comes from its params.
    struct P {
        kind: JobKind,
        asset: String,
        mode: String,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Job for P {
        fn kind(&self) -> JobKind {
            self.kind
        }
        fn asset(&self) -> AssetKey {
            self.asset.clone()
        }
        fn resource(&self) -> Resource {
            Resource::Cpu
        }
        fn params(&self) -> Option<serde_json::Value> {
            Some(serde_json::json!({ "mode": self.mode }))
        }
        fn run(&mut self, ctx: &JobCtx) -> Result<(), JobError> {
            self.log
                .lock()
                .unwrap()
                .push(format!("{:?}:{}", self.kind, self.asset));
            match self.mode.as_str() {
                "fail" => Err(JobError::Failed("boom".into())),
                "block" => loop {
                    if ctx.is_cancelled() {
                        return Err(JobError::Cancelled);
                    }
                    std::thread::sleep(Duration::from_millis(5));
                },
                _ => Ok(()),
            }
        }
    }

    struct F {
        log: Arc<Mutex<Vec<String>>>,
        mode: Mutex<String>,
    }

    impl JobFactory for F {
        fn build(&self, spec: &JobSpec) -> Result<Box<dyn Job>, String> {
            if spec.asset == "gone" {
                return Err("the recording is no longer in the project".into());
            }
            Ok(Box::new(P {
                kind: spec.kind,
                asset: spec.asset.clone(),
                mode: self.mode.lock().unwrap().clone(),
                log: self.log.clone(),
            }))
        }
    }

    struct Rig {
        dir: tempfile::TempDir,
        factory: Arc<F>,
    }

    impl Rig {
        fn new(mode: &str) -> Rig {
            Rig {
                dir: tempfile::tempdir().unwrap(),
                factory: Arc::new(F {
                    log: Arc::default(),
                    mode: Mutex::new(mode.into()),
                }),
            }
        }
        fn file(&self) -> PathBuf {
            self.dir.path().join(".vodsmith").join("jobs.json")
        }
        fn queue(&self) -> JobQueue {
            let q = JobQueue::with_limits(
                Handle::current(),
                None,
                Limits {
                    cpu: 1,
                    gpu: 1,
                    io: 1,
                },
            );
            q.attach_store(self.file(), self.factory.clone());
            q
        }
        fn job(&self, kind: JobKind, asset: &str, mode: &str) -> P {
            P {
                kind,
                asset: asset.into(),
                mode: mode.into(),
                log: self.factory.log.clone(),
            }
        }
        fn saved(&self) -> Vec<JobRecord> {
            read_saved(&self.file()).unwrap()
        }
        fn ran(&self) -> Vec<String> {
            self.factory.log.lock().unwrap().clone()
        }
    }

    async fn state_of(q: &JobQueue, id: JobId) -> JobState {
        q.wait(id).await.unwrap().state
    }

    /// `wait` with a deadline, so a lost completion fails instead of hanging.
    async fn wait_within(q: &JobQueue, id: JobId) -> Option<JobStatus> {
        let w = q.wait(id);
        tokio::time::timeout(Duration::from_secs(5), w)
            .await
            .expect("the wait never finished")
    }

    /// Resolves once the list shows job `id` finished.
    async fn finished(q: &JobQueue, id: JobId) {
        q.subscribe()
            .wait_for(|v| v.iter().any(|s| s.id == id && s.state.is_finished()))
            .await
            .unwrap();
    }

    /// Waits for a job while its row is removed: the waiter is registered
    /// while the job is held queued, then the job finishes, then `remove`
    /// runs before the waiter looks again.
    async fn wait_across(
        q: &JobQueue,
        id: JobId,
        remove: impl FnOnce(&JobQueue),
    ) -> Option<JobStatus> {
        let mut w = Box::pin(q.wait(id));
        let early = tokio::time::timeout(Duration::from_millis(20), &mut w).await;
        assert!(early.is_err(), "finished while paused");
        q.set_paused(false);
        finished(q, id).await;
        remove(q);
        tokio::time::timeout(Duration::from_secs(5), w)
            .await
            .expect("the wait never finished")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn waiting_for_an_unknown_job_returns_none() {
        let q = Rig::new("ok").queue();
        assert!(wait_within(&q, 9999).await.is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clearing_finished_jobs_keeps_their_completion() {
        let rig = Rig::new("ok");
        let q = rig.queue();
        let before = q.submit(rig.job(JobKind::Silence, "a", "ok"));
        finished(&q, before).await;
        q.clear_finished();
        assert!(q.statuses().is_empty());
        assert_eq!(wait_within(&q, before).await.unwrap().state, JobState::Done);

        q.set_paused(true);
        let during = q.submit(rig.job(JobKind::Silence, "b", "ok"));
        let s = wait_across(&q, during, JobQueue::clear_finished).await;
        assert_eq!(s.unwrap().state, JobState::Done);
        assert!(q.statuses().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dismissing_a_job_keeps_its_completion() {
        let rig = Rig::new("ok");
        let q = rig.queue();
        let before = q.submit(rig.job(JobKind::Silence, "a", "fail"));
        finished(&q, before).await;
        assert!(q.dismiss(before));
        let s = wait_within(&q, before).await.unwrap();
        assert_eq!(s.state, JobState::Failed("boom".into()));

        q.set_paused(true);
        let during = q.submit(rig.job(JobKind::Silence, "b", "fail"));
        let s = wait_across(&q, during, |q| assert!(q.dismiss(during))).await;
        assert_eq!(s.unwrap().state, JobState::Failed("boom".into()));
        assert!(q.statuses().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retrying_a_job_keeps_the_failed_run_completion() {
        let rig = Rig::new("ok");
        let q = rig.queue();
        let before = q.submit(rig.job(JobKind::Silence, "a", "fail"));
        finished(&q, before).await;
        let again = q.retry(before).unwrap();
        let s = wait_within(&q, before).await.unwrap();
        assert_eq!(s.state, JobState::Failed("boom".into()));
        assert_eq!(wait_within(&q, again).await.unwrap().state, JobState::Done);

        q.set_paused(true);
        let during = q.submit(rig.job(JobKind::Silence, "b", "fail"));
        let retried = std::cell::Cell::new(None);
        let s = wait_across(&q, during, |q| retried.set(Some(q.retry(during).unwrap()))).await;
        assert_eq!(s.unwrap().state, JobState::Failed("boom".into()));
        let again = retried.get().unwrap();
        assert_eq!(wait_within(&q, again).await.unwrap().state, JobState::Done);
    }

    #[test]
    fn file_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("sub").join("jobs.json");
        assert!(read_saved(&p).unwrap().is_empty());
        let recs = vec![JobRecord {
            spec: JobSpec {
                kind: JobKind::Transcript,
                asset: "k".into(),
                params: serde_json::json!({ "model": "base.en" }),
            },
            requested_at: 42,
            attempts: 1,
            force: true,
            error: Some("x".into()),
        }];
        write_saved(&p, &recs).unwrap();
        assert_eq!(read_saved(&p).unwrap(), recs);
        assert!(!d.path().join("sub").join("jobs.json.tmp").exists());
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(text.contains("\"kind\": \"transcript\""), "{text}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saved_until_finished() {
        let rig = Rig::new("ok");
        let q = rig.queue();
        let blocker = q.submit(rig.job(JobKind::Proxy, "a", "block"));
        let queued = q.submit(rig.job(JobKind::Waveform, "a", "ok"));
        let kinds = |r: &Rig| r.saved().iter().map(|j| j.spec.kind).collect::<Vec<_>>();
        assert_eq!(kinds(&rig), [JobKind::Proxy, JobKind::Waveform]);
        assert_eq!(rig.saved()[0].attempts, 1, "started: counted");
        // Cancelling a queued job removes it at once.
        assert!(q.cancel(queued));
        assert_eq!(kinds(&rig), [JobKind::Proxy]);
        // So does cancelling the running one, once it stops.
        assert!(q.cancel(blocker));
        assert_eq!(state_of(&q, blocker).await, JobState::Cancelled);
        assert!(rig.saved().is_empty());
        // A finished job is removed.
        let ok = q.submit(rig.job(JobKind::Silence, "a", "ok"));
        assert_eq!(state_of(&q, ok).await, JobState::Done);
        assert!(rig.saved().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_is_kept_and_can_be_retried_or_dismissed() {
        let rig = Rig::new("ok");
        let q = rig.queue();
        let id = q.submit(rig.job(JobKind::Silence, "a", "fail"));
        assert_eq!(state_of(&q, id).await, JobState::Failed("boom".into()));
        assert_eq!(rig.saved()[0].error.as_deref(), Some("boom"));
        q.clear_finished();
        assert_eq!(q.statuses().len(), 1, "failed rows stay");

        let again = q.retry(id).unwrap();
        assert_eq!(state_of(&q, again).await, JobState::Done);
        assert!(rig.saved().is_empty());
        assert!(q.statuses().iter().all(|s| s.id != id));
        assert!(q.retry(again).is_err(), "only failed jobs retry");

        let f = q.submit(rig.job(JobKind::Silence, "b", "fail"));
        state_of(&q, f).await;
        assert!(q.dismiss(f));
        assert!(rig.saved().is_empty());
        assert!(q.statuses().iter().all(|s| s.id != f));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resume_runs_in_priority_order_and_keeps_failures() {
        let rig = Rig::new("ok");
        let rec = |kind, asset: &str, at, error: Option<&str>| JobRecord {
            spec: JobSpec {
                kind,
                asset: asset.into(),
                params: serde_json::Value::Null,
            },
            requested_at: at,
            attempts: 0,
            force: false,
            error: error.map(Into::into),
        };
        write_saved(
            &rig.file(),
            &[
                rec(JobKind::Events, "a", 1, None),
                rec(JobKind::Waveform, "b", 3, None),
                rec(JobKind::Proxy, "a", 9, None),
                rec(JobKind::Waveform, "a", 2, None),
                rec(JobKind::Silence, "gone", 4, None),
                rec(JobKind::Activity, "a", 5, Some("old error")),
            ],
        )
        .unwrap();
        let q = rig.queue();
        // Nothing may start before every job is queued: hold the queue.
        q.set_paused(true);
        assert_eq!(q.resume(), 4);
        q.set_paused(false);
        for s in q.statuses() {
            q.wait(s.id).await;
        }
        assert_eq!(
            rig.ran(),
            ["Proxy:a", "Waveform:a", "Waveform:b", "Events:a"]
        );
        let left = rig.saved();
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left.iter().any(|r| r.error.as_deref() == Some("old error")));
        assert!(left.iter().any(|r| {
            r.error
                .as_deref()
                .is_some_and(|e| e.contains("no longer in the project"))
        }));
        let failed = q
            .statuses()
            .into_iter()
            .filter(|s| matches!(s.state, JobState::Failed(_)))
            .count();
        assert_eq!(failed, 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_queue_mid_job_resumes_on_reopen() {
        let rig = Rig::new("ok");
        {
            let q = rig.queue();
            let run = q.submit(rig.job(JobKind::Proxy, "a", "block"));
            q.submit(rig.job(JobKind::Waveform, "a", "ok"));
            let mut rx = q.subscribe();
            rx.wait_for(|v| {
                v.iter()
                    .any(|s| s.id == run && s.state == JobState::Running)
            })
            .await
            .unwrap();
            // Quit: the running job is stopped, everything stays saved and
            // the interrupted run is not held against it.
            q.shutdown();
            assert!(q.wait_idle(Duration::from_secs(2)));
        }
        let left = rig.saved();
        assert_eq!(left.len(), 2, "{left:?}");
        assert!(left.iter().all(|r| r.attempts == 0 && r.error.is_none()));

        let q = rig.queue();
        assert_eq!(q.resume(), 2);
        for s in q.statuses() {
            assert_eq!(q.wait(s.id).await.unwrap().state, JobState::Done);
        }
        assert!(rig.saved().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_crash_counts_attempts_and_stops_after_three() {
        let rig = Rig::new("ok");
        let rec = |attempts| JobRecord {
            spec: JobSpec {
                kind: JobKind::Proxy,
                asset: "a".into(),
                params: serde_json::Value::Null,
            },
            requested_at: 1,
            attempts,
            force: false,
            error: None,
        };
        write_saved(&rig.file(), &[rec(MAX_ATTEMPTS)]).unwrap();
        let q = rig.queue();
        assert_eq!(q.resume(), 0);
        let s = q.statuses();
        assert!(matches!(&s[0].state, JobState::Failed(m) if m.contains("interrupted")));
        assert!(rig.ran().is_empty());

        // Under the limit it runs, and the attempt is saved before it does.
        write_saved(&rig.file(), &[rec(MAX_ATTEMPTS - 1)]).unwrap();
        let q = rig.queue();
        assert_eq!(q.resume(), 1);
        q.wait(q.statuses()[0].id).await;
        assert_eq!(rig.ran(), ["Proxy:a"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_and_run_next() {
        let rig = Rig::new("ok");
        let q = rig.queue();
        q.set_paused(true);
        let a = q.submit(rig.job(JobKind::Events, "a", "ok"));
        let b = q.submit(rig.job(JobKind::Silence, "a", "ok"));
        let c = q.submit(rig.job(JobKind::Scene, "a", "ok"));
        assert!(q.is_paused());
        assert!(q.statuses().iter().all(|s| s.state == JobState::Queued));
        assert!(q.run_next(c));
        assert!(!q.run_next(9999));
        q.set_paused(false);
        for id in [a, b, c] {
            q.wait(id).await;
        }
        assert_eq!(rig.ran(), ["Scene:a", "Silence:a", "Events:a"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn jobs_without_params_are_not_saved() {
        struct N;
        impl Job for N {
            fn kind(&self) -> JobKind {
                JobKind::DeadAir
            }
            fn asset(&self) -> AssetKey {
                "a".into()
            }
            fn resource(&self) -> Resource {
                Resource::Cpu
            }
            fn run(&mut self, ctx: &JobCtx) -> Result<(), JobError> {
                while !ctx.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(JobError::Cancelled)
            }
        }
        let rig = Rig::new("ok");
        let q = rig.queue();
        let id = q.submit(N);
        assert!(!q.statuses()[0].resumable);
        assert!(rig.saved().is_empty());
        q.cancel(id);
        q.wait(id).await;
    }
}
