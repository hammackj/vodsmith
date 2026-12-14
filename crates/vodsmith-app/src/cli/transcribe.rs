//! `vodsmith transcribe`: whisper transcript of the Mic-role stream of
//! recordings, stored in the analysis cache for `transcript`, `find`
//! and `roughcut`.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Args;
use serde::Serialize;
use vodsmith_core::model::Asset;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::ingest;
use vodsmith_media::jobs::{JobKind, JobQueue, JobState};
use vodsmith_media::transcribing::{self, AssetReport, Outcome};

use super::{CodedError, Common, live, print_json, project};
use vodsmith_api::recordings::{TranscribeParams, TranscribeResult};

#[derive(Args)]
pub struct TranscribeArgs {
    /// Recordings to transcribe: asset ids (`a1`) or paths. Default: all.
    pub assets: Vec<String>,
    /// Whisper model (see `vodsmith models list`). Default: the Analysis
    /// setting, or $VODSMITH_TRANSCRIBE_MODEL.
    #[arg(long)]
    pub model: Option<String>,
    /// Transcribe again even if the recording already has a transcript from
    /// this model.
    #[arg(long)]
    pub force: bool,
    /// Queue the jobs on the running editor and return (needs the editor).
    #[arg(long)]
    pub no_wait: bool,
}

#[derive(Serialize)]
struct Out<'a> {
    model: &'a str,
    assets: &'a [AssetReport],
    proxy_failures: &'a [String],
}

fn name_of(r: &AssetReport) -> String {
    let file = std::path::Path::new(&r.path)
        .file_name()
        .map_or_else(|| r.path.clone(), |n| n.to_string_lossy().into_owned());
    format!("{} {file}", r.asset)
}

/// Prints the summary and fails when any recording failed.
fn report(res: &TranscribeResult, common: &Common) -> Result<()> {
    if common.json {
        print_json(&Out {
            model: &res.model,
            assets: &res.assets,
            proxy_failures: &res.proxy_failures,
        })?;
    } else {
        for r in &res.assets {
            let name = name_of(r);
            match r.outcome {
                Outcome::Done => println!(
                    "{name}: {} words, {} segments, {:.1} s of audio, model {}, took {:.1} s ({:.1}x realtime)",
                    r.words,
                    r.segments,
                    r.audio_seconds,
                    r.model,
                    r.elapsed_seconds,
                    r.realtime_factor.unwrap_or(0.0)
                ),
                Outcome::Cached => println!(
                    "{name}: already transcribed with {} ({} words); use --force to redo",
                    r.model, r.words
                ),
                Outcome::Queued => println!(
                    "{name}: queued with {} (progress is in the editor's jobs panel)",
                    r.model
                ),
                Outcome::NoMic => println!("{name}: skipped, no Mic-role audio stream"),
                Outcome::Failed => {}
            }
        }
    }
    let mut failed = 0;
    for f in &res.proxy_failures {
        eprintln!("error: {f}");
    }
    for r in res.assets.iter().filter(|r| r.outcome == Outcome::Failed) {
        failed += 1;
        eprintln!(
            "error: {}: {}",
            name_of(r),
            r.message.as_deref().unwrap_or("failed")
        );
    }
    if failed > 0 {
        bail!("{failed} recording(s) failed to transcribe");
    }
    Ok(())
}

pub fn run(args: TranscribeArgs, common: &Common) -> Result<()> {
    if !transcribing::BUILT_IN {
        return Err(CodedError::new("bad_request", transcribing::NOT_BUILT_IN).into());
    }
    if let Some(api) = live::Api::running(common)? {
        if !common.json && !args.no_wait {
            eprintln!("transcribing in the editor (progress is in its jobs panel)");
        }
        let params = TranscribeParams {
            assets: args.assets,
            model: args.model,
            force: args.force,
            wait: !args.no_wait,
        };
        let (_, res): (u64, TranscribeResult) =
            api.post_typed("/v1/transcribe", &params, !args.no_wait)?;
        return report(&res, common);
    }
    if args.no_wait {
        return Err(super::bad_request(
            "--no-wait needs the project open in the editor (its job queue runs the transcription)",
        ));
    }
    run_local(args, common)
}

/// No editor: build missing proxy audio, then run the jobs in this process.
fn run_local(args: TranscribeArgs, common: &Common) -> Result<()> {
    let session = project::open_read(common.project.as_deref())?;
    let paths = session.paths().clone();
    let project = session.project();
    if project.assets.is_empty() {
        bail!("the project has no recordings; add some with `vodsmith add` first");
    }
    let wanted: Vec<Asset> = transcribing::select_assets(project, &args.assets)
        .map_err(super::bad_request)?
        .into_iter()
        .cloned()
        .collect();
    let model = transcribing::pick_model(&paths, args.model.as_deref()).map_err(|e| match e {
        vodsmith_media::MediaError::Invalid(m) => {
            anyhow::Error::new(CodedError::new("not_found", m))
        }
        other => super::bad_request(other.to_string()),
    })?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the job runtime")?;
    let db = CacheDb::open(&paths)?;
    let queue = super::jobs::persistent_queue(&rt, &db, &session);

    // The proxy audio first; only that half, not the video proxy.
    let mut proxy_failures = Vec::new();
    let missing: Vec<_> = wanted
        .iter()
        .filter(|a| transcribing::mic_wav(&paths, a).is_some_and(|w| !w.exists()))
        .collect();
    if !missing.is_empty() && !common.json {
        eprintln!("building the proxy audio first");
    }
    // The audio proxy is built from the original.
    if let Err(e) =
        vodsmith_media::relink::require_originals(missing.iter().copied(), "build the proxy audio")
    {
        proxy_failures.push(e.to_string());
    }
    for a in missing.into_iter().filter(|a| a.path.is_file()) {
        if let Err(e) = rt.block_on(ingest::ensure_audio(
            &queue,
            &db,
            &paths,
            &a.cache_key,
            &a.path,
        )) {
            proxy_failures.push(format!("{}: {e}", a.path.display()));
        }
    }
    let names: HashMap<String, String> = wanted
        .iter()
        .map(|a| {
            (
                a.cache_key.clone(),
                a.path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        })
        .collect();
    let task = {
        let (queue, db, paths, model, force) =
            (queue.clone(), db.clone(), paths, model.clone(), args.force);
        rt.spawn(async move {
            transcribing::run_batch(&queue, &db, &paths, &wanted, &model, force, true).await
        })
    };
    let mut last: HashMap<u64, u32> = HashMap::new();
    let assets = rt.block_on(async {
        while !task.is_finished() {
            if !common.json {
                print_progress(&queue, &names, &mut last);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        task.await
    })?;
    if !common.json {
        print_progress(&queue, &names, &mut last);
    }
    report(
        &TranscribeResult {
            model,
            assets,
            proxy_failures,
        },
        common,
    )
}

/// One stderr line per 5 % step of each running transcript job.
fn print_progress(queue: &JobQueue, names: &HashMap<String, String>, last: &mut HashMap<u64, u32>) {
    for st in queue.statuses() {
        if st.kind != JobKind::Transcript || !matches!(st.state, JobState::Running) {
            continue;
        }
        let pct = (st.progress * 100.0) as u32;
        let step = pct / 5 * 5;
        if last.get(&st.id).is_none_or(|p| step > *p) {
            last.insert(st.id, step);
            eprintln!(
                "{}: {} {pct}%",
                names.get(&st.asset).map_or("", String::as_str),
                if st.message.is_empty() {
                    "transcribing"
                } else {
                    &st.message
                }
            );
        }
    }
}
