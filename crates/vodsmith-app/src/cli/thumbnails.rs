//! `vodsmith thumbnails`: up to 12 PNG thumbnail candidates from the original
//! recordings.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Args;
use serde::Serialize;
use vodsmith_media::activity::{ActivityJob, ActivityParams, ActivityResult};
use vodsmith_media::cache::CacheDb;
use vodsmith_media::jobs::JobQueue;
use vodsmith_media::proxy::{proxy_dir, video_path};
use vodsmith_media::thumbs::MAX_CANDIDATES;

use super::{Common, print_json, project};
use crate::export;

#[derive(Args)]
pub struct ThumbnailArgs {
    /// Output directory; default `.vodsmith/exports/<project>/thumbnails`.
    #[arg(short, long)]
    pub out: Option<PathBuf>,
    /// Most candidates to write.
    #[arg(short = 'n', long, default_value_t = MAX_CANDIDATES, value_parser = parse_count)]
    pub count: usize,
    /// Do not run the activity analysis that finds peak frames.
    #[arg(long)]
    pub no_analyze: bool,
}

fn parse_count(s: &str) -> Result<usize, String> {
    match s.trim().parse::<usize>() {
        Ok(0) => Err("must be at least 1".to_string()),
        Ok(n) => Ok(n),
        Err(e) if *e.kind() == std::num::IntErrorKind::PosOverflow => {
            Err(format!("{s:?} is too large"))
        }
        Err(_) => Err(format!("{s:?} is not a whole number")),
    }
}

#[derive(Serialize)]
struct ThumbOut {
    path: String,
    source: String,
    at_ns: i64,
    kind: &'static str,
    label: String,
}

pub fn run(args: ThumbnailArgs, common: &Common) -> Result<()> {
    let session = project::open_read(common.project.as_deref())?;
    let p = session.snapshot();
    let paths = session.paths().clone();
    let dir = args
        .out
        .unwrap_or_else(|| export::thumbnails_dir(&export::default_output(&paths, &p.metadata)));
    let dir = std::path::absolute(&dir).unwrap_or(dir);
    if dir.exists() && !dir.is_dir() {
        return Err(super::CodedError::new(
            "bad_request",
            format!(
                "cannot write thumbnails to {}: it exists and is not a directory",
                dir.display()
            ),
        )
        .into());
    }
    let mut analysis_warnings = Vec::new();
    if !args.no_analyze {
        analyze_activity(&session, &p, common.json, &mut analysis_warnings)?;
    }
    let (files, mut warnings) = export::generate_thumbnails_with_warnings(
        &p, &paths, &dir, args.count,
    )
    .map_err(|e| match e.downcast_ref::<vodsmith_media::MediaError>() {
        // The io error already names the path: say it once.
        Some(vodsmith_media::MediaError::Io { path, source }) if path == &dir => {
            anyhow::anyhow!("cannot write thumbnails to {}: {source}", dir.display())
        }
        _ => e.context(format!("cannot write thumbnails to {}", dir.display())),
    })?;
    warnings.splice(0..0, analysis_warnings);
    let out: Vec<ThumbOut> = files
        .iter()
        .map(|f| ThumbOut {
            path: f.path.display().to_string(),
            source: p
                .asset(f.asset)
                .map(|a| a.path.display().to_string())
                .unwrap_or_default(),
            at_ns: f.at.0,
            kind: match f.kind {
                vodsmith_media::thumbs::CandidateKind::Marker => "marker",
                vodsmith_media::thumbs::CandidateKind::Peak => "peak",
                vodsmith_media::thumbs::CandidateKind::Edge => "edge",
            },
            label: f.label.clone(),
        })
        .collect();
    // No activity peaks (the first and last frame are always found):
    // say why.
    let hint: Option<String> = if !out.iter().any(|t| t.kind == "peak") {
        let missing = p
            .assets
            .iter()
            .filter(|a| {
                a.video.is_some() && !video_path(&proxy_dir(&paths, &a.cache_key)).is_file()
            })
            .count();
        Some(
            if p.clips.is_empty() {
                "the timeline has no recordings; add some with `vodsmith add`"
            } else if args.no_analyze {
                "--no-analyze skipped the activity analysis, so only markers named \"thumb\" \
                 count; drop --no-analyze to look for activity peaks"
            } else if missing > 0 {
                "candidates come from markers named \"thumb\" and from activity peaks; \
                 some recordings have no proxy yet, so their activity could not be analyzed: \
                 run `vodsmith proxies`, then try again"
            } else {
                "candidates come from markers named \"thumb\" and from activity peaks; \
                 add a thumbnail marker (`vodsmith marker add <time> <name> --thumbnail`) or check \
                 that the recordings have video"
            }
            .to_string(),
        )
    } else {
        None
    };
    if common.json {
        return print_json(
            &serde_json::json!({ "thumbnails": out, "warnings": warnings, "hint": hint }),
        );
    }
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    println!(
        "{} thumbnail {} in {}",
        out.len(),
        if out.len() == 1 {
            "candidate"
        } else {
            "candidates"
        },
        dir.display()
    );
    if let Some(hint) = &hint {
        println!("hint: {hint}");
    }
    for (f, o) in files.iter().zip(&out) {
        println!(
            "  {}  (source {}, {}, sharpness {:.0})",
            o.path,
            f.at.to_clock(),
            o.label,
            f.sharpness
        );
    }
    Ok(())
}

/// Runs the activity analysis for every recording that has none cached yet
/// (peak frames need it), the same job `vodsmith roughcut` runs. A recording
/// without a proxy is skipped with a warning.
fn analyze_activity(
    session: &vodsmith_core::session::ProjectSession,
    p: &vodsmith_core::model::Project,
    json: bool,
    out_warnings: &mut Vec<String>,
) -> Result<()> {
    let db = CacheDb::open(session.paths()).context("cannot open the analysis cache")?;
    let params = ActivityParams::default();
    let mut todo = Vec::new();
    for a in p.assets.iter().filter(|a| a.video.is_some()) {
        if ActivityResult::load(&db, &a.cache_key, &params)?.is_some() {
            continue;
        }
        if !video_path(&proxy_dir(session.paths(), &a.cache_key)).is_file() {
            out_warnings.push(format!(
                "{}: no proxy yet, so no activity analysis; run `vodsmith proxies` first",
                a.path.display()
            ));
            continue;
        }
        todo.push(a);
    }
    if todo.is_empty() {
        return Ok(());
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the job runtime")?;
    let queue = JobQueue::new(rt.handle().clone(), Some(db.clone()));
    let jobs: Vec<_> = todo
        .iter()
        .map(|a| {
            let id = queue.submit(ActivityJob::new(
                session.paths(),
                db.clone(),
                &a.cache_key,
                params,
            ));
            (id, format!("{} activity", a.path.display()))
        })
        .collect();
    let mut warnings = Vec::new();
    rt.block_on(crate::rough::wait_all(
        &queue,
        jobs,
        &mut warnings,
        |_, _, _| {},
        |what, cached| {
            if !json && !cached {
                eprintln!("analyzed: {what}");
            }
        },
    ));
    out_warnings.extend(warnings);
    Ok(())
}
