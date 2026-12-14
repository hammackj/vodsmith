//! `vodsmith add`: ingest recordings (probe, place, proxies, waveforms).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Args;
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use vodsmith_api::recordings::{
    AddRecordingsParams, AddRecordingsResult, AddedFile, RecordingSpec,
};
use vodsmith_core::model::{AudioRole, Author};
use vodsmith_core::time::Ns;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::ingest::{self, IngestOptions, Ingested, kind_label};
use vodsmith_media::jobs::{JobQueue, JobState};
use vodsmith_media::roles::RoleDefaults;

use super::output::{AddOut, AddedFileOut};
use super::{Common, WriteOpts, live, print_json, project};

/// The parsed `--roles` list.
#[derive(Clone)]
pub struct Roles(Vec<AudioRole>);

fn parse_roles(s: &str) -> Result<Roles, String> {
    vodsmith_media::roles::parse_role_list(s.split(',')).map(Roles)
}

/// `--only-roles`: like `--roles`, but `unused` makes no sense (it never
/// selects a stream).
fn parse_only_roles(s: &str) -> Result<Roles, String> {
    let roles = parse_roles(s)?;
    if roles.0.contains(&AudioRole::Unused) {
        return Err(
            "`unused` cannot be used in --only-roles (it lists the roles to place; \
             use --roles to mark streams unused)"
                .into(),
        );
    }
    Ok(roles)
}

#[derive(Args)]
pub struct AddArgs {
    #[arg(required = true)]
    pub files: Vec<PathBuf>,
    /// Do not build proxies and waveforms (nothing is queued).
    #[arg(long)]
    pub no_wait: bool,
    /// Role of each audio stream in order, e.g. `mix,mic,game`. Remembered for
    /// files with the same stream layout.
    #[arg(long, value_parser = parse_roles)]
    pub roles: Option<Roles>,
    /// Place only the streams with these roles, e.g. `mic,game` (the default
    /// places every stream whose role is not `unused`, each on its own track).
    #[arg(long, value_parser = parse_only_roles, conflicts_with = "all_audio")]
    pub only_roles: Option<Roles>,
    /// Accepted for old scripts and does nothing: every stream is placed by
    /// default now.
    #[arg(long, hide = true)]
    pub all_audio: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

fn role_name(r: AudioRole) -> String {
    format!("{r:?}").to_lowercase()
}

pub fn run(args: AddArgs, common: &Common) -> Result<()> {
    let explicit: Option<Vec<AudioRole>> = args.roles.as_ref().map(|v| v.0.clone());
    let author = if args.write.agent {
        Author::Agent
    } else {
        Author::User
    };
    let opts = IngestOptions {
        only_roles: args.only_roles.as_ref().map(|v| v.0.clone()),
        author,
    };
    // With the editor open the placement goes through its API; probing and
    // the choice of roles stay here (read-only, no lock needed).
    let app = live::Api::running(common)?;
    let mut session = match &app {
        Some(_) => None,
        None => {
            let s = project::open(common.project.as_deref())?;
            super::check_expected_revision(&s, args.write.expected_revision)?;
            Some(s)
        }
    };
    let mut defaults = RoleDefaults::load_default().context("cannot read the saved track roles")?;

    // Probe and check every file before anything is placed, so one bad file
    // leaves the project as it was.
    let mut files: Vec<(ingest::Prepared, Vec<AudioRole>)> = Vec::new();
    let mut sources: Vec<&'static str> = Vec::new();
    for file in &args.files {
        let prepared = ingest::prepare(file)?;
        let (roles, source) = match explicit.as_deref() {
            Some(r) => (ingest::check_roles(&prepared, r)?, "explicit"),
            None => {
                let (roles, remembered) = defaults.suggest_with_source(&prepared.probe);
                (
                    roles,
                    if remembered {
                        "remembered"
                    } else {
                        "heuristic"
                    },
                )
            }
        };
        sources.push(source);
        files.push((prepared, roles));
    }

    let mut ingested: Vec<Ingested> = Vec::new();
    let mut failures = Vec::new();
    let (mut placed, revision, fps) = match (&app, session.as_mut()) {
        (Some(api), _) => {
            let params = AddRecordingsParams {
                files: files
                    .iter()
                    .map(|(p, roles)| RecordingSpec {
                        path: p.path.display().to_string(),
                        roles: roles.clone(),
                    })
                    .collect(),
                only_roles: opts.only_roles.clone(),
                author: Some(author),
                expected_revision: args.write.expected_revision,
                derived: !args.no_wait,
                wait: !args.no_wait,
            };
            if !args.no_wait && !common.json {
                eprintln!(
                    "waiting for proxies and waveforms (progress is in the editor's jobs panel)"
                );
            }
            let (revision, res): (u64, AddRecordingsResult) =
                api.post_typed("/v1/add_recordings", &params, !args.no_wait)?;
            failures = res.job_failures;
            let fps = api.project()?.project.settings.fps;
            (res.files, revision, fps)
        }
        (None, Some(session)) => {
            ingested = ingest::place_all(session, &files, &opts).context("cannot add the files")?;
            (
                ingested.iter().map(AddedFile::from).collect(),
                session.revision(),
                session.project().settings.fps,
            )
        }
        (None, None) => unreachable!("a session is opened when there is no app"),
    };

    // Roles given on the command line are remembered only for recordings that
    // were newly placed; an existing asset keeps the roles it was added with.
    for ((it, (prepared, roles)), source) in placed.iter_mut().zip(&files).zip(&sources) {
        if explicit.is_none() {
            if *source == "remembered" && it.asset_added {
                it.notes.push(format!(
                    "using roles remembered for this stream layout: {} (pass --roles to override)",
                    it.roles
                        .iter()
                        .copied()
                        .map(role_name)
                        .collect::<Vec<_>>()
                        .join(",")
                ));
            }
            continue;
        }
        if it.asset_added {
            if let Err(e) = defaults.remember(&prepared.probe, roles) {
                eprintln!("warning: cannot remember the roles: {e}");
            }
        } else if roles != &it.roles {
            it.notes.push(
                "already in the project: --roles ignored, its existing roles are kept".to_string(),
            );
        }
    }
    if !common.json {
        for it in &placed {
            print_placed(it, fps);
        }
    }

    if let Some(session) = &session {
        if !args.no_wait {
            failures = run_jobs(session, &ingested, common.json, false)?;
        } else if !common.json {
            println!("--no-wait: proxies and waveforms were not built");
        }
    } else if args.no_wait && !common.json {
        println!("--no-wait: proxies and waveforms were not built");
    }

    if common.json {
        print_json(&AddOut {
            revision,
            files: placed
                .iter()
                .zip(&sources)
                .map(|(it, source)| AddedFileOut {
                    roles_source: if it.asset_added { source } else { "existing" },
                    path: it.path.clone(),
                    asset: it.asset.clone(),
                    asset_added: it.asset_added,
                    cache_key: it.cache_key.clone(),
                    roles: it.roles.iter().copied().map(role_name).collect(),
                    link_group: it.link_group.clone(),
                    clips: it.clips.clone(),
                    start_ns: it.start_ns,
                    duration_ns: it.duration_ns,
                    skipped: it.skipped.clone(),
                    notes: it.notes.clone(),
                })
                .collect(),
            jobs_run: !args.no_wait,
            job_failures: failures.clone(),
        })?;
    } else {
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

fn print_placed(it: &AddedFile, fps: vodsmith_core::time::FrameRate) {
    let roles: Vec<String> = it
        .roles
        .iter()
        .enumerate()
        .map(|(i, r)| format!("{i}={}", role_name(*r)))
        .collect();
    let name = std::path::Path::new(&it.path)
        .file_name()
        .map_or_else(|| it.path.clone(), |n| n.to_string_lossy().into_owned());
    println!("{name}: roles [{}]", roles.join(" "));
    println!(
        "  asset {}{} at {} for {}, clips {}{}",
        it.asset,
        if it.asset_added {
            ""
        } else {
            " (already in project)"
        },
        Ns(it.start_ns).to_timecode(fps),
        Ns(it.duration_ns).to_timecode(fps),
        it.clips.join(" "),
        it.link_group
            .as_ref()
            .map(|l| format!(" (link {l})"))
            .unwrap_or_default()
    );
    for s in it.skipped.iter().chain(&it.notes) {
        println!("  note: {s}");
    }
}

/// Queues proxy + waveform jobs for every file and shows progress on stderr.
/// Returns failure messages.
pub(super) fn run_jobs(
    session: &vodsmith_core::session::ProjectSession,
    placed: &[Ingested],
    json: bool,
    rebuild: bool,
) -> Result<Vec<String>> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the job runtime")?;
    let db = CacheDb::open(session.paths())?;
    let queue = super::jobs::persistent_queue(&rt, &db, session);
    let handles: Vec<_> = placed
        .iter()
        .map(|it| {
            ingest::spawn_derived_jobs_rebuild(&queue, rt.handle(), &db, session, it, rebuild)
        })
        .collect();

    let multi = MultiProgress::new();
    if json {
        multi.set_draw_target(indicatif::ProgressDrawTarget::hidden());
    }
    let style = ProgressStyle::with_template("{prefix:<22} {bar:30} {percent:>3}%  {msg}")
        .expect("valid template")
        .progress_chars("=> ");
    let mut bars: Vec<(u64, ProgressBar)> = Vec::new();
    let names: std::collections::HashMap<String, String> = placed
        .iter()
        .map(|it| {
            (
                it.key.clone(),
                it.path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        })
        .collect();

    let refresh = |queue: &JobQueue, bars: &mut Vec<(u64, ProgressBar)>| {
        for st in queue.statuses() {
            let bar = match bars.iter().find(|(id, _)| *id == st.id) {
                Some((_, b)) => b.clone(),
                None => {
                    let b = multi.add(ProgressBar::new(100).with_style(style.clone()));
                    b.set_prefix(format!(
                        "{} {}",
                        names.get(&st.asset).map_or("", String::as_str),
                        kind_label(st.kind)
                    ));
                    bars.push((st.id, b.clone()));
                    b
                }
            };
            bar.set_position((st.progress * 100.0) as u64);
            let msg = match &st.state {
                JobState::Queued => "queued".to_string(),
                JobState::Running => String::new(),
                JobState::Done => "done".to_string(),
                JobState::Skipped => "cached".to_string(),
                JobState::Failed(m) => format!("failed: {m}"),
                JobState::Cancelled => "cancelled".to_string(),
            };
            bar.set_message(msg);
            if st.state.is_finished() && !bar.is_finished() {
                bar.finish();
            }
        }
    };

    let mut failures = Vec::new();
    rt.block_on(async {
        let mut pending: Vec<_> = handles.into_iter().collect();
        while !pending.is_empty() {
            refresh(&queue, &mut bars);
            if let Some(i) = pending.iter().position(|h| h.is_finished()) {
                match pending.swap_remove(i).await {
                    Ok(report) => failures.extend(report.failures),
                    Err(e) => failures.push(format!("job task crashed: {e}")),
                }
                continue;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    refresh(&queue, &mut bars);
    Ok(failures)
}
