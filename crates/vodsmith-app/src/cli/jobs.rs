//! `vodsmith jobs`: the background job queue.
//!
//! With the editor open the list, cancel and retry go through its API (its
//! live queue). Without it they work on the saved list in
//! `.vodsmith/jobs.json`. `vodsmith jobs resume` runs the saved jobs here, in
//! the foreground, when no editor has the project open.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use vodsmith_api::{JobChange, JobIdParams, JobsView};
use vodsmith_media::cache::CacheDb;
use vodsmith_media::jobs::{JobQueue, JobState};

use super::{Common, live, print_json, project};

#[derive(Args)]
pub struct JobsArgs {
    #[command(subcommand)]
    pub cmd: Option<JobsCmd>,
}

#[derive(Subcommand)]
pub enum JobsCmd {
    /// List the jobs (the default).
    List,
    /// Cancel a job; it is not run again when the project is reopened.
    Cancel {
        /// Job id from `vodsmith jobs`.
        id: u64,
    },
    /// Run a failed job again.
    Retry {
        /// Job id from `vodsmith jobs`.
        id: u64,
    },
    /// Run the saved jobs now, here, and wait for them (the editor does this
    /// by itself when it opens the project).
    Resume,
}

pub fn run(args: JobsArgs, common: &Common) -> Result<()> {
    match args.cmd.unwrap_or(JobsCmd::List) {
        JobsCmd::List => list(common),
        JobsCmd::Cancel { id } => change(common, "/v1/jobs/cancel", id, "cancelled"),
        JobsCmd::Retry { id } => change(common, "/v1/jobs/retry", id, "retried"),
        JobsCmd::Resume => resume(common),
    }
}

fn list(common: &Common) -> Result<()> {
    let api = live::Api::connect(common)?;
    let (_, view) = api.get::<JobsView>("/v1/jobs", &())?;
    if common.json {
        return print_json(&view);
    }
    print_view(&view);
    Ok(())
}

fn print_view(view: &JobsView) {
    if view.jobs.is_empty() {
        println!("no jobs");
        return;
    }
    if view.source == "saved" {
        println!("saved jobs (they run when the project is opened in the editor):");
    } else if view.paused {
        println!("queue paused");
    }
    for j in &view.jobs {
        let mut line = format!("{:>4}  {:<10} {:<9} {}", j.id, j.kind, j.state, j.recording);
        if j.state == "running" {
            line.push_str(&format!("  {:.0}%", j.progress * 100.0));
            if let Some(eta) = j.eta_seconds {
                line.push_str(&format!("  ~{eta:.0}s left"));
            }
        }
        if j.next {
            line.push_str("  (next)");
        }
        println!("{line}");
        if let Some(e) = &j.error {
            println!("      {e}");
        }
    }
}

fn change(common: &Common, path: &str, id: u64, verb: &str) -> Result<()> {
    let api = live::Api::connect(common)?;
    let (_, done): (u64, JobChange) = api.post_typed(path, &JobIdParams { id }, false)?;
    if common.json {
        return print_json(&done);
    }
    match done.new_id {
        Some(n) => println!("job {id} {verb}; now job {n}"),
        None => println!("job {id} {verb}"),
    }
    Ok(())
}

fn resume(common: &Common) -> Result<()> {
    if live::Api::running(common)?.is_some() {
        bail!(
            "the project is open in the editor, which resumes its jobs by itself; \
             see `vodsmith jobs`"
        );
    }
    let session = project::open_read(common.project.as_deref())?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the job runtime")?;
    let db = CacheDb::open(session.paths())?;
    let queue = persistent_queue(&rt, &db, &session);
    let n = queue.resume();
    if !common.json {
        eprintln!("resuming {n} saved job(s)");
    }
    rt.block_on(async {
        loop {
            if queue.statuses().iter().all(|s| s.state.is_finished()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });
    let statuses = queue.statuses();
    let failed: Vec<_> = statuses
        .iter()
        .filter_map(|s| match &s.state {
            JobState::Failed(m) => Some(format!("{:?} {}: {m}", s.kind, s.asset)),
            _ => None,
        })
        .collect();
    if common.json {
        #[derive(serde::Serialize)]
        struct Out {
            resumed: usize,
            failed: Vec<String>,
        }
        print_json(&Out {
            resumed: n,
            failed: failed.clone(),
        })?;
    } else {
        println!("{} job(s) finished", statuses.len() - failed.len());
    }
    for f in &failed {
        eprintln!("error: {f}");
    }
    if !failed.is_empty() {
        bail!("{} job(s) failed", failed.len());
    }
    Ok(())
}

/// A queue that saves its resumable jobs in the project's `jobs.json`, for
/// commands that run jobs themselves. It does not resume what an earlier run
/// left (`vodsmith jobs resume` does); that stays in the file.
pub(super) fn persistent_queue(
    rt: &tokio::runtime::Runtime,
    db: &CacheDb,
    session: &vodsmith_core::session::ProjectSession,
) -> JobQueue {
    let queue = JobQueue::new(rt.handle().clone(), Some(db.clone()));
    let project = session.snapshot();
    vodsmith_media::jobspec::attach_project_store(
        &queue,
        session.paths(),
        db,
        Arc::new(move |key: &str| project.assets.iter().find(|a| a.cache_key == key).cloned()),
    );
    queue
}
