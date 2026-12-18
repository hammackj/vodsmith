//! `vodsmith queue add|list|remove|run`: the render
//! queue from the command line. `add` takes `vodsmith render`'s options and
//! queues the project as it is saved; `run` renders the queue without the
//! editor, one entry at a time, and refuses while the editor is rendering it
//! (the queue's runner lock). An entry with "Upload when done" goes up to
//! YouTube after it rendered (private, no publish time) while the next one
//! renders; `run` waits for the uploads before it ends, and for one today's
//! quota cannot take, until the quota has reset.

use std::thread::JoinHandle;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde::Serialize;
use vodsmith_core::time::unix_secs_i64 as unix_now;
use vodsmith_media::series::SeriesList;

use super::render::{RenderArgs, request_for, watch_with};
use super::{Common, bad_request, print_json, project};
use crate::render_queue::{self, Entry, Queue, QueuedRequest, State, Step};

#[derive(Subcommand)]
pub enum QueueCmd {
    /// Queue the project (`-p`, else the current folder) with the same
    /// options as `vodsmith render`. It renders as saved now; later edits are
    /// not in it. The same project queued again replaces its entry.
    Add(AddArgs),
    /// The queued renders, in order, with their state.
    List,
    /// Take an entry out of the queue.
    Remove { id: String },
    /// Change an entry's place in the order: `--to 1` is the top, `--next`
    /// renders it before the other waiting ones.
    Move {
        id: String,
        #[arg(long, conflicts_with = "next", required_unless_present = "next")]
        to: Option<usize>,
        #[arg(long)]
        next: bool,
    },
    /// Render every waiting entry, one after another.
    Run,
    /// Upload an entry to YouTube once it rendered well: private, with its
    /// thumbnail and metadata, and no publish time. `--off` turns it off.
    Upload {
        id: String,
        #[arg(long)]
        off: bool,
    },
}

#[derive(Args)]
pub struct AddArgs {
    #[command(flatten)]
    render: RenderArgs,
    /// Also write the 12 thumbnail candidates.
    #[arg(long)]
    thumbnails: bool,
    /// Upload it to YouTube when it rendered (private, with its thumbnail
    /// and metadata, no publish time).
    #[arg(long)]
    upload: bool,
}

#[derive(Serialize)]
struct AddOut {
    id: String,
    label: String,
    output: String,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct RunOut {
    rendered: Vec<String>,
    failed: Vec<(String, String)>,
    /// Entry id and video address of each upload that went up.
    uploaded: Vec<(String, String)>,
    /// Entry id and why, of each upload that did not.
    upload_failed: Vec<(String, String)>,
}

pub fn run(cmd: QueueCmd, common: &Common) -> Result<()> {
    match cmd {
        QueueCmd::Add(a) => add(a, common),
        QueueCmd::List => list(common),
        QueueCmd::Remove { id } => {
            queue()?
                .remove(&id)
                .map_err(|e| bad_request(format!("{e:#}")))?;
            if common.json {
                return print_json(&serde_json::json!({ "removed": id }));
            }
            println!("removed {id}");
            Ok(())
        }
        QueueCmd::Move { id, to, next } => {
            let mut q = queue()?;
            match to {
                Some(n) => q.move_to(&id, n.saturating_sub(1)),
                None if next => q.render_next(&id),
                None => Ok(()),
            }
            .map_err(|e| bad_request(format!("{e:#}")))?;
            list(common)
        }
        QueueCmd::Run => run_queue(common),
        QueueCmd::Upload { id, off } => {
            queue()?
                .set_upload(&id, !off)
                .map_err(|e| bad_request(format!("{e:#}")))?;
            list(common)
        }
    }
}

fn queue() -> Result<Queue> {
    Queue::load_default()
}

fn add(a: AddArgs, common: &Common) -> Result<()> {
    let session = project::open_read(common.project.as_deref())?;
    let p = session.snapshot();
    let paths = session.paths().clone();
    let (req, warnings) = request_for(&a.render, &p, &paths)?;
    let series_name = p.metadata.series.as_deref().and_then(|id| {
        let list = SeriesList::load_default().ok()?;
        list.get(id).map(|s| s.name.clone())
    });
    let label = render_queue::label_of(&p, paths.root(), series_name.as_deref());
    let mut q = queue()?;
    let id = q.add(
        &p,
        paths.root(),
        label.clone(),
        QueuedRequest::from_request(&req, a.thumbnails),
    )?;
    if a.upload {
        q.set_upload(&id, true)?;
    }
    let out = AddOut {
        id,
        label,
        output: req.out.display().to_string(),
        warnings,
    };
    if common.json {
        return print_json(&out);
    }
    for w in &out.warnings {
        eprintln!("warning: {w}");
    }
    println!("queued {} as {} -> {}", out.label, out.id, out.output);
    Ok(())
}

fn state_text(e: &Entry) -> String {
    match &e.state {
        State::Waiting => "waiting".into(),
        State::Rendering => "rendering".into(),
        State::Done { seconds } => format!("done ({seconds:.0} s)"),
        State::Failed { reason } => format!("failed: {reason}"),
        State::Cancelled => "cancelled".into(),
    }
}

fn list(common: &Common) -> Result<()> {
    let q = queue()?;
    if common.json {
        return print_json(&q.entries);
    }
    if q.entries.is_empty() {
        println!("the render queue is empty");
    }
    for e in &q.entries {
        println!(
            "{}\t{}\t{}\t{}{}\t{}",
            e.id,
            e.label,
            e.request.preset.name,
            state_text(e),
            if e.upload { ", uploads when done" } else { "" },
            e.request.out.display()
        );
    }
    Ok(())
}

fn run_queue(common: &Common) -> Result<()> {
    let mut q = queue()?;
    let _lock = q
        .take_runner_lock()
        .map_err(|e| bad_request(format!("{e:#}")))?;
    q.reset_interrupted()?;
    let mut out = RunOut {
        rendered: Vec::new(),
        failed: Vec::new(),
        uploaded: Vec::new(),
        upload_failed: Vec::new(),
    };
    let uploads = Uploads::start(common.json);
    while let Some(id) = q.next_waiting().map(|e| e.id.clone()) {
        // Gone or started elsewhere meanwhile: the next one.
        let Some(e) = q.claim(&id)? else { continue };
        if !common.json {
            println!("{} -> {}", e.label, e.request.out.display());
        }
        let (step, begun) = match Step::begin(&mut q, e.clone()) {
            Ok(x) => x,
            Err(reason) => {
                eprintln!("{}: {reason}", e.label);
                out.failed.push((e.id.clone(), reason));
                continue;
            }
        };
        for w in &begun.warnings {
            eprintln!("warning: {w}");
        }
        let thumbs = step.thumbnails();
        watch_with(&begun.job, common.json, &mut || {
            vodsmith_media::render_status::publish(vec![begun.status(
                "queue",
                Some(e.id.clone()),
                e.label.clone(),
            )]);
        });
        vodsmith_media::render_status::publish(Vec::new());
        let mut f = begun.finish();
        if let Some(Err(err)) = f.wait_outro() {
            eprintln!("warning: outro not updated: {err}");
        }
        match thumbs.map(JoinHandle::join) {
            Some(Ok(Err(err))) => eprintln!("warning: thumbnails: {err}"),
            Some(Err(_)) => eprintln!("warning: thumbnails: stopped"),
            _ => {}
        }
        let summary = f.summary();
        let ended = render_queue::end_step(&mut q, &e.id, State::of(&f.result))?;
        match ended.state {
            State::Done { .. } => {
                if !common.json {
                    println!("  {summary}");
                }
                out.rendered.push(e.id.clone());
                if ended.upload {
                    uploads.add(e.id.clone(), e.label.clone(), e.project_dir.clone());
                }
            }
            State::Failed { reason } => {
                eprintln!("{}: {reason}", e.label);
                out.failed.push((e.id.clone(), reason));
            }
            _ => {
                eprintln!("{}: cancelled", e.label);
                out.failed.push((e.id.clone(), "cancelled".into()));
            }
        }
    }
    (out.uploaded, out.upload_failed) = uploads.wait();
    if common.json {
        return print_json(&out);
    }
    println!(
        "render queue done: {} rendered, {} failed",
        out.rendered.len(),
        out.failed.len()
    );
    if !out.uploaded.is_empty() || !out.upload_failed.is_empty() {
        println!(
            "uploads: {} uploaded, {} not",
            out.uploaded.len(),
            out.upload_failed.len()
        );
    }
    Ok(())
}

/// The uploads of `run`, one at a time on a worker, beside the renders.
struct Uploads {
    tx: std::sync::mpsc::Sender<(String, String, std::path::PathBuf)>,
    worker: std::thread::JoinHandle<UploadTally>,
}

type UploadTally = (Vec<(String, String)>, Vec<(String, String)>);

impl Uploads {
    fn start(json: bool) -> Uploads {
        let (tx, rx) = std::sync::mpsc::channel::<(String, String, std::path::PathBuf)>();
        let worker = std::thread::spawn(move || {
            let mut tally: UploadTally = (Vec::new(), Vec::new());
            for (id, label, dir) in rx {
                if !json {
                    println!("{label}: uploading to YouTube");
                }
                let mut result = upload_one(&dir);
                // Today's quota cannot take it: wait for the reset and try
                // again (the queue run stays until it is up).
                while let Err((e, true)) = &result {
                    let h = vodsmith_api::youtube::held::Held::new(
                        dir.clone(),
                        label.clone(),
                        true,
                        unix_now(),
                    );
                    eprintln!(
                        "{label}: {e}; waiting until {} to upload it",
                        h.until_local()
                    );
                    while unix_now() < h.until {
                        let left = (h.until - unix_now()).clamp(1, 60) as u64;
                        std::thread::sleep(std::time::Duration::from_secs(left));
                    }
                    if !json {
                        println!("{label}: uploading to YouTube");
                    }
                    result = upload_one(&dir);
                }
                match result.map_err(|(e, _)| e) {
                    Ok(done) => {
                        if !json {
                            println!("{label}: uploaded {} (private, no publish time)", done.url);
                            for w in &done.warnings {
                                println!("  warning: {w}");
                            }
                        }
                        tally.0.push((id, done.url));
                    }
                    Err(e) => {
                        eprintln!("{label}: not uploaded: {e}");
                        tally.1.push((id, e));
                    }
                }
            }
            tally
        });
        Uploads { tx, worker }
    }

    fn add(&self, id: String, label: String, dir: std::path::PathBuf) {
        let _ = self.tx.send((id, label, dir));
    }

    /// Waits for the uploads still going.
    fn wait(self) -> UploadTally {
        drop(self.tx);
        self.worker.join().unwrap_or_default()
    }
}

/// Uploads the project in `dir` without a publish time; then its Nox card.
/// The error says whether it was the quota (then it can go up after the
/// reset).
fn upload_one(
    dir: &std::path::Path,
) -> Result<vodsmith_api::youtube::upload::Uploaded, (String, bool)> {
    use vodsmith_api::youtube::upload::{Uploader, upload_unscheduled};
    let err = |e: vodsmith_api::youtube::YtError| (e.to_string(), e.is_quota());
    let up = Uploader::for_project(dir).map_err(err)?;
    let done = upload_unscheduled(
        &up,
        dir,
        &std::sync::atomic::AtomicBool::new(false),
        &mut |_, _| {},
    )
    .map_err(err)?;
    super::youtube::after_upload(dir, &done);
    Ok(done)
}
