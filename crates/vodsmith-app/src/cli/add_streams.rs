//! `vodsmith add-streams`: place the audio streams of recordings already on
//! the timeline that have no clip yet (projects made before every stream was
//! placed by default, or with `--only-roles`).

use anyhow::{Context, Result, bail};
use clap::Args;
use serde::Serialize;
use vodsmith_core::model::{AssetId, Author};
use vodsmith_core::time::Ns;
use vodsmith_media::ingest::{self, Ingested};

use super::{Common, WriteOpts, live, print_json, project};
use vodsmith_api::recordings::{AddStreamsParams, AddStreamsResult};

#[derive(Args)]
pub struct AddStreamsArgs {
    /// Recordings to complete: asset ids (`a1`) or the file paths they were
    /// added from. Default: every recording in the project.
    pub assets: Vec<String>,
    /// Do not build missing proxies and waveforms.
    #[arg(long)]
    pub no_wait: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Serialize)]
struct StreamsOut {
    revision: u64,
    assets: Vec<AssetOut>,
    job_failures: Vec<String>,
}

#[derive(Serialize)]
struct AssetOut {
    asset: String,
    path: String,
    /// Clips added (one per missing stream per place the recording is on
    /// the timeline).
    clips: Vec<String>,
    streams: Vec<u32>,
    new_tracks: Vec<String>,
    notes: Vec<String>,
    /// Why nothing was added, when that is so.
    message: Option<String>,
}

/// `name.mkv: added 2 clips for streams 0,1 (new tracks: Game)`.
fn added_line(
    path: &std::path::Path,
    clips: usize,
    streams: &[u32],
    new_tracks: &[String],
) -> String {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    format!(
        "{name}: added {clips} {} for {} {}{}",
        if clips == 1 { "clip" } else { "clips" },
        if streams.len() == 1 {
            "stream"
        } else {
            "streams"
        },
        streams
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(","),
        if new_tracks.is_empty() {
            String::new()
        } else {
            format!(" (new tracks: {})", new_tracks.join(", "))
        }
    )
}

fn resolve(project: &vodsmith_core::model::Project, args: &[String]) -> Result<Vec<AssetId>> {
    if args.is_empty() {
        return Ok(project.assets.iter().map(|a| a.id).collect());
    }
    let mut out = Vec::new();
    for arg in args {
        let by_id = arg
            .parse::<AssetId>()
            .ok()
            .filter(|id| project.asset(*id).is_some());
        let found = by_id.or_else(|| {
            let canon = std::fs::canonicalize(arg).ok();
            project
                .assets
                .iter()
                .find(|a| {
                    a.path == std::path::Path::new(arg)
                        || canon.as_deref() == Some(a.path.as_path())
                })
                .map(|a| a.id)
        });
        match found {
            Some(id) => out.push(id),
            None => {
                return Err(super::CodedError::new(
                    "not_found",
                    format!("{arg}: not an asset id or a recording in this project"),
                )
                .into());
            }
        }
    }
    Ok(out)
}

/// With the editor open: the app places the clips and builds what is
/// missing on its own job queue.
fn run_live(api: live::Api, args: &AddStreamsArgs, author: Author, common: &Common) -> Result<()> {
    let ids = resolve(&api.project()?.project, &args.assets)?;
    if ids.is_empty() {
        bail!("the project has no recordings; add some with `vodsmith add` first");
    }
    let params = AddStreamsParams {
        assets: ids.iter().map(ToString::to_string).collect(),
        author: Some(author),
        expected_revision: args.write.expected_revision,
        derived: !args.no_wait,
        wait: !args.no_wait,
    };
    let (revision, res): (u64, AddStreamsResult) =
        api.post_typed("/v1/add_streams", &params, !args.no_wait)?;
    let failures = res.job_failures;
    if common.json {
        print_json(&StreamsOut {
            revision,
            assets: res
                .assets
                .into_iter()
                .map(|a| AssetOut {
                    asset: a.asset,
                    path: a.path,
                    clips: a.clips,
                    streams: a.streams,
                    new_tracks: a.new_tracks,
                    notes: a.notes,
                    message: a.message,
                })
                .collect(),
            job_failures: failures.clone(),
        })?;
    } else {
        for a in &res.assets {
            if let Some(msg) = &a.message {
                println!("{msg}");
                continue;
            }
            println!(
                "{}",
                added_line(
                    std::path::Path::new(&a.path),
                    a.clips.len(),
                    &a.streams,
                    &a.new_tracks
                )
            );
            for n in &a.notes {
                println!("  note: {n}");
            }
        }
        println!("revision {revision}");
    }
    if !failures.is_empty() {
        for f in &failures {
            eprintln!("error: {f}");
        }
        bail!(
            "{} background job(s) failed; the clips were still added",
            failures.len()
        );
    }
    Ok(())
}

pub fn run(args: AddStreamsArgs, common: &Common) -> Result<()> {
    if let Some(api) = live::Api::running(common)? {
        let author = if args.write.agent {
            Author::Agent
        } else {
            Author::User
        };
        return run_live(api, &args, author, common);
    }
    let mut session = project::open(common.project.as_deref())?;
    super::check_expected_revision(&session, args.write.expected_revision)?;
    let author = if args.write.agent {
        Author::Agent
    } else {
        Author::User
    };
    let ids = resolve(session.project(), &args.assets)?;
    if ids.is_empty() {
        bail!("the project has no recordings; add some with `vodsmith add` first");
    }
    let mut outs = Vec::new();
    let mut targets = Vec::new();
    let results = ingest::add_missing_streams_multi(&mut session, &ids, author)
        .context("cannot add the audio streams")?;
    for (id, result) in results {
        match result {
            Ok(added) => {
                if !common.json {
                    println!(
                        "{}",
                        added_line(
                            &added.path,
                            added.clips.len(),
                            &added.streams,
                            &added.new_tracks
                        )
                    );
                    for n in &added.notes {
                        println!("  note: {n}");
                    }
                }
                if let Ok(prepared) = ingest::prepare(&added.path) {
                    targets.push(Ingested {
                        asset: added.asset,
                        asset_added: false,
                        key: added.key.clone(),
                        path: added.path.clone(),
                        roles: Vec::new(),
                        probe: prepared.probe,
                        link_group: None,
                        clips: Vec::new(),
                        start: Ns::ZERO,
                        duration: Ns::ZERO,
                        waveform_streams: added.streams.clone(),
                        skipped: Vec::new(),
                        notes: Vec::new(),
                        revision: added.revision,
                    });
                }
                outs.push(AssetOut {
                    asset: added.asset.to_string(),
                    path: added.path.display().to_string(),
                    clips: added.clips.iter().map(|c| c.to_string()).collect(),
                    streams: added.streams,
                    new_tracks: added.new_tracks,
                    notes: added.notes,
                    message: None,
                });
            }
            Err(msg) => {
                if !common.json {
                    println!("{msg}");
                }
                outs.push(AssetOut {
                    asset: id.to_string(),
                    path: session
                        .project()
                        .asset(id)
                        .map(|a| a.path.display().to_string())
                        .unwrap_or_default(),
                    clips: Vec::new(),
                    streams: Vec::new(),
                    new_tracks: Vec::new(),
                    notes: Vec::new(),
                    message: Some(msg),
                });
            }
        }
    }
    let mut failures = Vec::new();
    if !args.no_wait && !targets.is_empty() {
        failures = super::add::run_jobs(&session, &targets, common.json, false)?;
    }
    if common.json {
        print_json(&StreamsOut {
            revision: session.revision(),
            assets: outs,
            job_failures: failures.clone(),
        })?;
    } else {
        println!("revision {}", session.revision());
    }
    if !failures.is_empty() {
        for f in &failures {
            eprintln!("error: {f}");
        }
        bail!(
            "{} background job(s) failed; the clips were still added",
            failures.len()
        );
    }
    Ok(())
}
