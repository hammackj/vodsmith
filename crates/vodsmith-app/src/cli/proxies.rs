//! `vodsmith proxies`: build the proxy and waveforms of recordings already in
//! the project (what `add` does, without placing anything on the timeline).

use anyhow::{Result, bail};
use clap::Args;
use serde::Serialize;
use vodsmith_core::model::AudioRole;
use vodsmith_core::time::Ns;
use vodsmith_media::ingest::{self, Ingested};

use super::{Common, live, print_json, project};
use vodsmith_api::recordings::{ProxiesParams, ProxiesResult};

#[derive(Args)]
pub struct ProxiesArgs {
    /// Build the video proxies again in the project's proxy codec (see
    /// `vodsmith settings --proxy-codec`), replacing existing ones; old MJPEG
    /// proxies are otherwise kept as they are. Each old proxy is deleted once
    /// its replacement is in place (never for offline recordings), and the
    /// space freed is printed.
    #[arg(long)]
    pub rebuild: bool,
}

#[derive(Serialize)]
struct ProxiesOut {
    assets: usize,
    failures: Vec<String>,
    /// Disk freed by replacing old MJPEG proxies (`--rebuild`).
    freed_bytes: u64,
}

fn print_freed(freed: u64) {
    if freed > 0 {
        println!(
            "freed {} by replacing old proxies",
            vodsmith_media::upgrade::format_bytes(freed)
        );
    }
}

/// With the editor open the app builds what is missing on its own job queue
/// (shown in its jobs panel), so two processes never build the same proxy.
fn run_live(api: live::Api, common: &Common, rebuild: bool) -> Result<()> {
    if !common.json {
        eprintln!("waiting for proxies and waveforms (progress is in the editor's jobs panel)");
    }
    let (_, res): (u64, ProxiesResult) = api.post_typed(
        "/v1/proxies",
        &ProxiesParams {
            wait: true,
            rebuild,
        },
        true,
    )?;
    if common.json {
        print_json(&ProxiesOut {
            assets: res.assets,
            failures: res.failures.clone(),
            freed_bytes: res.freed_bytes,
        })?;
    } else {
        println!(
            "proxies and waveforms are ready for {} recording(s)",
            res.assets
        );
        print_freed(res.freed_bytes);
    }
    if !res.failures.is_empty() {
        for f in &res.failures {
            eprintln!("error: {f}");
        }
        bail!("{} proxy job(s) failed", res.failures.len());
    }
    Ok(())
}

/// Proxy/waveform job targets for recordings already in the project, and the
/// ones that could not be probed.
pub(super) fn local_targets<'a>(
    session: &vodsmith_core::session::ProjectSession,
    assets: impl Iterator<Item = &'a vodsmith_core::model::Asset>,
) -> (Vec<Ingested>, Vec<String>) {
    let mut targets = Vec::new();
    let mut failures = Vec::new();
    let assets: Vec<_> = assets.collect();
    // Building a proxy reads the original: refuse the offline ones once,
    // naming their files, and carry on with the rest.
    if let Err(e) =
        vodsmith_media::relink::require_originals(assets.iter().copied(), "rebuild proxies")
    {
        failures.push(e.to_string());
    }
    for a in assets.into_iter().filter(|a| a.path.is_file()) {
        match ingest::prepare(&a.path) {
            Ok(prepared) => targets.push(Ingested {
                asset: a.id,
                asset_added: false,
                key: a.cache_key.clone(),
                path: a.path.clone(),
                roles: a.audio.iter().map(|s| s.role).collect(),
                probe: prepared.probe,
                link_group: None,
                clips: Vec::new(),
                start: Ns::ZERO,
                duration: a.duration,
                waveform_streams: a
                    .audio
                    .iter()
                    .filter(|s| s.role != AudioRole::Unused)
                    .map(|s| s.index)
                    .collect(),
                skipped: Vec::new(),
                notes: Vec::new(),
                revision: session.revision(),
            }),
            Err(e) => failures.push(format!("{}: {e}", a.path.display())),
        }
    }
    (targets, failures)
}

pub fn run(args: ProxiesArgs, common: &Common) -> Result<()> {
    if let Some(api) = live::Api::running(common)? {
        return run_live(api, common, args.rebuild);
    }
    let session = project::open_read(common.project.as_deref())?;
    let (targets, mut failures) = local_targets(&session, session.project().assets.iter());
    if session.project().assets.is_empty() {
        bail!("the project has no recordings; add some with `vodsmith add` first");
    }
    let before = vodsmith_media::upgrade::scan(session.project(), session.paths());
    failures.extend(super::add::run_jobs(
        &session,
        &targets,
        common.json,
        args.rebuild,
    )?);
    let freed_bytes = if args.rebuild {
        vodsmith_media::upgrade::freed_since(&before)
    } else {
        0
    };
    if common.json {
        print_json(&ProxiesOut {
            assets: targets.len(),
            failures: failures.clone(),
            freed_bytes,
        })?;
    } else {
        println!(
            "proxies and waveforms are ready for {} recording(s)",
            targets.len()
        );
        print_freed(freed_bytes);
    }
    if !failures.is_empty() {
        for f in &failures {
            eprintln!("error: {f}");
        }
        bail!("{} proxy job(s) failed", failures.len());
    }
    Ok(())
}
