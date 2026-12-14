//! Preparing a project nobody has open: its editing copies,
//! waveforms and the rest of the derived jobs, then the transcript of every
//! recording with a Mic track, run in the background by
//! whoever set it up (the agent's MCP process, `vodsmith jobs resume`), so a
//! new episode is ready by the time the user opens it.
//!
//! The work is the editor's own: the jobs saved in `.vodsmith/jobs.json`
//! are resumed and anything still missing is queued
//! ([`ingest::spawn_missing`]), on a queue that saves to the same file, so
//! whatever is left when this stops resumes in the next one.
//!
//! **One builder at a time:** a project being prepared has a claim file,
//! `.vodsmith/prepare.claim`, holding the preparing process's pid. The editor
//! opening a claimed project does not start the same jobs; it waits for the
//! claim to go (see [`claimed_by_other`]) and then resumes, when the cache
//! skip finishes the done work at once. A claim whose process is gone counts
//! as free. A project open in the editor (its lock) is never prepared here:
//! the editor does it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use vodsmith_core::io::ProjectPaths;
use vodsmith_core::session::ProjectSession;

use crate::cache::CacheDb;
use crate::error::{MediaError, Result};
use crate::jobs::{JobQueue, JobState};

const CLAIM_FILE: &str = "prepare.claim";

fn claim_path(paths: &ProjectPaths) -> PathBuf {
    paths.state_dir().join(CLAIM_FILE)
}

fn pid_alive(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

/// The pid of another live process preparing the project, if any.
pub fn claimed_by_other(paths: &ProjectPaths) -> Option<u32> {
    let pid: u32 = std::fs::read_to_string(claim_path(paths))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    (pid != std::process::id() && pid_alive(pid)).then_some(pid)
}

/// This process's claim on a project; removed on drop.
#[derive(Debug)]
pub struct Claim {
    path: PathBuf,
}

impl Claim {
    /// Claims the project, unless another live process has.
    pub fn take(paths: &ProjectPaths) -> Result<Option<Claim>> {
        if claimed_by_other(paths).is_some() {
            return Ok(None);
        }
        let path = claim_path(paths);
        crate::library::write_atomic(&path, std::process::id().to_string().as_bytes())?;
        // Two takers at once: the last write wins; the loser sees it.
        if claimed_by_other(paths).is_some() {
            return Ok(None);
        }
        Ok(Some(Claim { path }))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let ours = std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            == Some(std::process::id());
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// How preparing a project went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Every job finished (or there was nothing to do).
    Ready { jobs: usize },
    /// Some jobs failed; they stay in `jobs.json` for a retry.
    Failed { jobs: usize, errors: Vec<String> },
    /// Not prepared here, and why (open in the editor, claimed elsewhere).
    Skipped(String),
    /// Stopped by the caller; the rest resumes next time.
    Stopped,
}

/// Progress while a project is prepared: jobs finished, of how many, and
/// what runs now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub fraction: f32,
    pub current: String,
}

/// Prepares the project in `dir` on `handle` and waits for it, calling
/// `progress` about twice a second. `stop` ends it early (the jobs are
/// cancelled and stay saved). Blocking: call it off the async runtime.
pub fn prepare(
    dir: &Path,
    handle: &tokio::runtime::Handle,
    stop: &AtomicBool,
    progress: &dyn Fn(&Progress),
) -> Result<Outcome> {
    let paths = ProjectPaths::new(dir);
    if vodsmith_core::lock::read_live_lock(&paths).is_some() {
        return Ok(Outcome::Skipped(
            "it is open in the editor, which prepares it".into(),
        ));
    }
    let Some(_claim) = Claim::take(&paths)? else {
        return Ok(Outcome::Skipped(
            "another VODsmith process is preparing it".into(),
        ));
    };
    let session =
        ProjectSession::open_read_only(dir).map_err(|e| MediaError::Invalid(e.to_string()))?;
    let db = CacheDb::open(&paths)?;
    let queue = JobQueue::new(handle.clone(), Some(db.clone()));
    let project = Arc::new(session.project().clone());
    let snapshot = project.clone();
    let mut transcripts_queued = false;
    crate::jobspec::attach_project_store(
        &queue,
        &paths,
        &db,
        Arc::new(move |key: &str| project.assets.iter().find(|a| a.cache_key == key).cloned()),
    );
    queue.resume();
    let tasks = crate::ingest::spawn_missing_tasks(&queue, handle, &db, &session);
    drop(session);
    loop {
        // The missing files' jobs are queued by these tasks, some only after
        // others finish: until they are all done, more may come.
        let submitting = tasks.iter().any(|t| !t.is_finished());
        let statuses = queue.statuses();
        let total = statuses.len();
        let done = statuses.iter().filter(|s| s.state.is_finished()).count();
        let running: Vec<_> = statuses
            .iter()
            .filter(|s| matches!(s.state, JobState::Running))
            .collect();
        let fraction = if total == 0 {
            1.0
        } else {
            (done as f32 + running.iter().map(|s| s.progress).sum::<f32>()) / total as f32
        };
        progress(&Progress {
            done,
            total,
            fraction,
            current: running
                .first()
                .map(|s| format!("{:?} {}", s.kind, s.message).trim().to_string())
                .unwrap_or_default(),
        });
        if done == total && !submitting && !transcripts_queued {
            // The proxy audio is there now: transcribe what has none yet.
            transcripts_queued = true;
            match crate::transcribing::submit_missing(&queue, &db, &paths, &snapshot, &[]) {
                Ok(keys) if !keys.is_empty() => {
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }
                Ok(_) => {}
                Err(why) => tracing::info!("prepare {}: no transcripts: {why}", dir.display()),
            }
        }
        if done == total && !submitting {
            let errors: Vec<String> = statuses
                .iter()
                .filter_map(|s| match &s.state {
                    JobState::Failed(m) => Some(format!("{:?} {}: {m}", s.kind, s.asset)),
                    _ => None,
                })
                .collect();
            return Ok(if errors.is_empty() {
                Outcome::Ready { jobs: total }
            } else {
                Outcome::Failed {
                    jobs: total,
                    errors,
                }
            });
        }
        if stop.load(Ordering::Relaxed) {
            for t in &tasks {
                t.abort();
            }
            queue.shutdown();
            // The claim goes when this returns: let the running job stop
            // first, so nobody starts it again while it still writes.
            queue.wait_idle(Duration::from_secs(10));
            return Ok(Outcome::Stopped);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claim_keeps_others_out_until_it_goes() {
        let t = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(t.path());
        assert_eq!(claimed_by_other(&paths), None);
        let claim = Claim::take(&paths).unwrap().expect("free");
        // Our own claim is not "another's".
        assert_eq!(claimed_by_other(&paths), None);
        drop(claim);
        assert!(!claim_path(&paths).exists());

        // A live other process (pid 1) holds it; a dead one does not.
        std::fs::write(claim_path(&paths), "1").unwrap();
        assert_eq!(claimed_by_other(&paths), Some(1));
        assert!(Claim::take(&paths).unwrap().is_none());
        std::fs::write(claim_path(&paths), (u32::MAX - 1).to_string()).unwrap();
        assert_eq!(claimed_by_other(&paths), None);
        assert!(Claim::take(&paths).unwrap().is_some());
    }
}
