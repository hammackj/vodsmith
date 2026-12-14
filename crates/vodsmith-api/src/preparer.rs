//! Background preparation in the MCP process: episodes the agent
//! sets up (or is asked to prepare) get their editing copies, waveforms and
//! the rest made one project at a time while the agent is connected, with no
//! episode open. See `vodsmith_media::prepare` for the claim that keeps the
//! editor from building the same copies at the same time; what is left when
//! the agent disconnects resumes in the editor.
//!
//! Once a project is ready, the step the app installs with
//! [`set_after_ready`] runs on it: the rough cut, so the episode opens with
//! its suggested cuts waiting for review.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use vodsmith_media::prepare::{self, Outcome, Progress};

/// What runs on a project once it is prepared: the folder in, a note (or
/// why it did nothing) out. The rough cut lives in the app, so the app
/// installs it.
pub type AfterReady = dyn Fn(&std::path::Path) -> Result<String, String> + Send + Sync;

static AFTER_READY: std::sync::OnceLock<Box<AfterReady>> = std::sync::OnceLock::new();

/// Installs the after-ready step for this process (once; later calls are
/// ignored).
pub fn set_after_ready(f: Box<AfterReady>) {
    let _ = AFTER_READY.set(f);
}

/// Where one project stands.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PrepState {
    Waiting,
    Running {
        done: usize,
        total: usize,
        percent: u32,
        #[serde(skip_serializing_if = "String::is_empty")]
        current: String,
    },
    Ready {
        jobs: usize,
    },
    Failed {
        errors: Vec<String>,
    },
    Skipped {
        reason: String,
    },
    Stopped,
}

#[derive(Clone, Debug, Serialize)]
pub struct PrepEntry {
    pub path: String,
    #[serde(flatten)]
    pub state: PrepState,
}

#[derive(Default)]
struct Inner {
    entries: Vec<PrepEntry>,
    queue: VecDeque<PathBuf>,
    working: bool,
    /// The project being prepared, and the flag that stops just it.
    current: Option<(PathBuf, Arc<AtomicBool>)>,
    /// Jobs started with [`Preparer::run_job`] that have not ended.
    jobs: usize,
}

/// The MCP process's preparer: a FIFO of project folders and one worker.
#[derive(Clone, Default)]
pub struct Preparer {
    inner: Arc<Mutex<Inner>>,
    stop: Arc<AtomicBool>,
}

impl Preparer {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn set(&self, dir: &std::path::Path, state: PrepState) {
        let path = dir.display().to_string();
        let mut g = self.lock();
        match g.entries.iter_mut().find(|e| e.path == path) {
            Some(e) => e.state = state,
            None => g.entries.push(PrepEntry { path, state }),
        }
    }

    /// Queues `dir` on `handle`'s runtime (see [`enqueue`](Self::enqueue)).
    pub fn enqueue_on(&self, handle: &tokio::runtime::Handle, dir: PathBuf) {
        let _g = handle.enter();
        self.enqueue(dir);
    }

    /// Takes `dir` out of the work (the editor opens it): out of
    /// the queue, or, when it is being prepared, stopped (its jobs stay
    /// saved) and waited for, up to 15 s, so the editor goes on from there.
    pub fn release(&self, dir: &std::path::Path) {
        let flag = {
            let mut g = self.lock();
            g.queue.retain(|d| d != dir);
            g.current
                .as_ref()
                .filter(|(d, _)| d == dir)
                .map(|(_, f)| f.clone())
        };
        let Some(flag) = flag else {
            if self.lock().entries.iter().any(|e| {
                e.path == dir.display().to_string() && matches!(e.state, PrepState::Waiting)
            }) {
                self.set(dir, PrepState::Stopped);
            }
            return;
        };
        flag.store(true, Ordering::Relaxed);
        let end = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while std::time::Instant::now() < end
            && self.lock().current.as_ref().is_some_and(|(d, _)| d == dir)
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    /// Queues `dir` (unless it is waiting or running already) and starts the
    /// worker on the current tokio runtime if it is idle.
    pub fn enqueue(&self, dir: PathBuf) {
        {
            let mut g = self.lock();
            let path = dir.display().to_string();
            let busy = g.entries.iter().any(|e| {
                e.path == path && matches!(e.state, PrepState::Waiting | PrepState::Running { .. })
            });
            if busy {
                return;
            }
            g.queue.push_back(dir.clone());
        }
        self.set(&dir, PrepState::Waiting);
        let start = {
            let mut g = self.lock();
            !std::mem::replace(&mut g.working, true)
        };
        if start {
            let me = self.clone();
            let handle = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || me.work(&handle));
        }
    }

    fn work(&self, handle: &tokio::runtime::Handle) {
        loop {
            let next = {
                let mut g = self.lock();
                let next = g.queue.pop_front();
                if next.is_none() {
                    g.working = false;
                }
                next
            };
            let Some(dir) = next else { return };
            if self.stop.load(Ordering::Relaxed) {
                self.set(&dir, PrepState::Stopped);
                continue;
            }
            let flag = Arc::new(AtomicBool::new(false));
            self.lock().current = Some((dir.clone(), flag.clone()));
            let report = |p: &Progress| {
                self.set(
                    &dir,
                    PrepState::Running {
                        done: p.done,
                        total: p.total,
                        percent: (p.fraction * 100.0).round().clamp(0.0, 100.0) as u32,
                        current: p.current.clone(),
                    },
                )
            };
            // Stopped for everything (the process ends) or just for this
            // project (the editor opens it).
            let both = AtomicBool::new(false);
            let done = AtomicBool::new(false);
            let state = std::thread::scope(|sc| {
                sc.spawn(|| {
                    while !done.load(Ordering::Relaxed) {
                        if self.stop.load(Ordering::Relaxed) || flag.load(Ordering::Relaxed) {
                            both.store(true, Ordering::Relaxed);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                });
                let r = prepare::prepare(&dir, handle, &both, &report);
                done.store(true, Ordering::Relaxed);
                r
            });
            self.lock().current = None;
            if let (Ok(Outcome::Ready { jobs }), Some(after)) = (&state, AFTER_READY.get()) {
                self.set(
                    &dir,
                    PrepState::Running {
                        done: *jobs,
                        total: *jobs,
                        percent: 100,
                        current: "rough cut".into(),
                    },
                );
                match after(&dir) {
                    Ok(note) => tracing::info!("prepared {}: {note}", dir.display()),
                    Err(why) => tracing::warn!("prepared {}: {why}", dir.display()),
                }
            }
            let state = match state {
                Ok(Outcome::Ready { jobs }) => PrepState::Ready { jobs },
                Ok(Outcome::Failed { errors, .. }) => PrepState::Failed { errors },
                Ok(Outcome::Skipped(reason)) => PrepState::Skipped { reason },
                Ok(Outcome::Stopped) => PrepState::Stopped,
                Err(e) => PrepState::Failed {
                    errors: vec![e.to_string()],
                },
            };
            self.set(&dir, state);
        }
    }

    /// Runs `job` on `dir` on its own thread (an outro render), shown as
    /// that folder's entry: refused while the entry is running, so the same
    /// job never runs twice at once. `job` gets a progress callback (0..1)
    /// and the preparer's stop flag, which it must watch and give up on;
    /// [`stop`](Self::stop) waits for it like for the preparation.
    pub(crate) fn run_job<F>(
        &self,
        dir: &std::path::Path,
        current: &str,
        job: F,
    ) -> Result<(), String>
    where
        F: FnOnce(&dyn Fn(f32), &AtomicBool) -> Result<usize, String> + Send + 'static,
    {
        let running = |percent: u32| PrepState::Running {
            done: 0,
            total: 1,
            percent,
            current: current.to_string(),
        };
        {
            let mut g = self.lock();
            let path = dir.display().to_string();
            if g.entries
                .iter()
                .any(|e| e.path == path && matches!(e.state, PrepState::Running { .. }))
            {
                return Err(format!("{} is already running", dir.display()));
            }
            if self.stop.load(Ordering::Relaxed) {
                return Err("the agent is shutting down".into());
            }
            g.jobs += 1;
        }
        self.set(dir, running(0));
        let me = self.clone();
        let dir = dir.to_path_buf();
        let current = current.to_string();
        std::thread::spawn(move || {
            let progress = |f: f32| {
                me.set(
                    &dir,
                    PrepState::Running {
                        done: 0,
                        total: 1,
                        percent: (f * 100.0).round().clamp(0.0, 100.0) as u32,
                        current: current.clone(),
                    },
                )
            };
            let state = match job(&progress, &me.stop) {
                _ if me.stop.load(Ordering::Relaxed) => PrepState::Stopped,
                Ok(jobs) => PrepState::Ready { jobs },
                Err(e) => PrepState::Failed { errors: vec![e] },
            };
            me.set(&dir, state);
            me.lock().jobs -= 1;
        });
        Ok(())
    }

    /// Every project asked for this session, in the order asked.
    pub fn entries(&self) -> Vec<PrepEntry> {
        self.lock().entries.clone()
    }

    /// The work for the agent file: what the editor's Tasks
    /// window shows.
    pub fn agent_work(&self) -> Vec<crate::live::AgentWork> {
        self.entries()
            .into_iter()
            .map(|e| {
                let (state, percent, detail) = match e.state {
                    PrepState::Waiting => ("waiting", None, None),
                    PrepState::Running {
                        percent, current, ..
                    } => (
                        "running",
                        Some(percent),
                        Some(current).filter(|c| !c.is_empty()),
                    ),
                    PrepState::Ready { .. } => ("ready", None, None),
                    PrepState::Failed { errors } => ("failed", None, Some(errors.join("; "))),
                    PrepState::Skipped { reason } => ("skipped", None, Some(reason)),
                    PrepState::Stopped => ("stopped", None, None),
                };
                crate::live::AgentWork {
                    path: e.path.into(),
                    state: state.into(),
                    percent,
                    detail,
                }
            })
            .collect()
    }

    /// Stops the work in progress (it stays saved and resumes elsewhere)
    /// and the jobs of [`run_job`](Self::run_job), and waits up to `limit`
    /// for them to let go of their projects.
    pub fn stop(&self, limit: std::time::Duration) {
        self.stop.store(true, Ordering::Relaxed);
        let end = std::time::Instant::now() + limit;
        while {
            let g = self.lock();
            g.working || g.jobs > 0
        } && std::time::Instant::now() < end
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

static GLOBAL: std::sync::OnceLock<Preparer> = std::sync::OnceLock::new();

/// This process's preparer: the editor hands it the episodes it
/// leaves with jobs unfinished.
pub fn global() -> &'static Preparer {
    GLOBAL.get_or_init(Preparer::default)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for(p: &Preparer, dir: &std::path::Path, f: impl Fn(&PrepState) -> bool) -> PrepState {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let e = p
                .entries()
                .into_iter()
                .find(|e| e.path == dir.display().to_string())
                .map(|e| e.state);
            if let Some(s) = e.filter(|s| f(s)) {
                return s;
            }
            assert!(Instant::now() < end, "timed out");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_job_is_refused_while_the_same_one_runs() {
        let p = Preparer::default();
        let dir = std::path::Path::new("/nowhere/outro");
        let (go, wait) = std::sync::mpsc::channel::<()>();
        p.run_job(dir, "rendering", move |progress, _| {
            progress(0.5);
            wait.recv().ok();
            Ok(1)
        })
        .unwrap();
        let second = p.run_job(dir, "rendering", |_, _| Ok(1));
        assert!(
            second.is_err(),
            "a second job on the same folder is refused"
        );
        // Another folder is fine.
        let other = std::path::Path::new("/nowhere/other");
        p.run_job(other, "rendering", |_, _| Ok(2)).unwrap();
        wait_for(&p, other, |s| matches!(s, PrepState::Ready { jobs: 2 }));
        go.send(()).unwrap();
        wait_for(&p, dir, |s| matches!(s, PrepState::Ready { .. }));
        // Once it ended it can run again.
        p.run_job(dir, "rendering", |_, _| Ok(1)).unwrap();
        wait_for(&p, dir, |s| matches!(s, PrepState::Ready { .. }));
    }

    #[test]
    fn stop_stops_a_job_and_waits_for_it() {
        let p = Preparer::default();
        let dir = std::path::Path::new("/nowhere/outro");
        p.run_job(dir, "rendering", |_, stop| {
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err("cancelled".into())
        })
        .unwrap();
        p.stop(Duration::from_secs(10));
        assert_eq!(p.lock().jobs, 0, "stop waited for the job");
        assert!(matches!(wait_for(&p, dir, |_| true), PrepState::Stopped));
        assert!(p.run_job(dir, "rendering", |_, _| Ok(1)).is_err());
    }
}
