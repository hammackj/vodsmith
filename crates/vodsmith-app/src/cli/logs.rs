//! `vodsmith logs`: find and attach the game log of a recording.
//!
//! - `logs find [--game eq|eql] [--asset A..] [--character C] [--dir D]` lists,
//!   per recording, the `eqlog_*.txt` files whose lines fall inside the
//!   recording's wall-clock window.
//! - `logs attach <file>` attaches a given log; `logs attach --auto` attaches
//!   the single log that covers each recording (an error listing the
//!   candidates when there are several, `--character` picks one) and parses
//!   its events.
//! - `logs folder` shows or sets the folder per game.
//!
//! The game comes from `--game` for now. Log
//! folders are only ever read.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde::Serialize;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Asset, AssetId, Project};
use vodsmith_core::time::Ns;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::eqlogs::{character_from_log_path, detect_parser_id};
use vodsmith_media::jobs::JobQueue;
use vodsmith_media::logevents::{EventsJob, events_params_hash, load_events};
use vodsmith_media::logfind::{
    LogCandidate, LogFolders, LogGame, asset_window, find_for_asset, find_logs,
};

use super::{CodedError, Common, WriteOpts, bad_request, execute, live, print_json, project};
use crate::rough;

#[derive(Subcommand)]
pub enum LogsCmd {
    /// List the game logs whose lines cover each recording.
    Find(FindArgs),
    /// Attach a game log to recordings (a file, or `--auto` to find it).
    Attach(AttachArgs),
    /// Show or set where each game writes its logs.
    Folder(FolderArgs),
}

#[derive(Args)]
pub struct FindArgs {
    /// Game to search: `eq` or `eql` (default: both).
    #[arg(long)]
    pub game: Option<LogGame>,
    /// Recordings to look at: asset ids (default: all).
    #[arg(long, value_delimiter = ',')]
    pub asset: Vec<String>,
    /// Only logs of this character.
    #[arg(long)]
    pub character: Option<String>,
    /// Search this folder instead of the game's log folder.
    #[arg(long)]
    pub dir: Option<PathBuf>,
}

#[derive(Args)]
pub struct AttachArgs {
    /// The log file to attach (omit with `--auto`).
    #[arg(required_unless_present = "auto", conflicts_with = "auto")]
    pub file: Option<PathBuf>,
    /// Find the log by the recordings' wall-clock time.
    #[arg(long)]
    pub auto: bool,
    /// Game of the log: `eq` or `eql` (default for a file: from its path;
    /// for `--auto`: both).
    #[arg(long)]
    pub game: Option<LogGame>,
    /// Recordings to attach to: asset ids (default: all).
    #[arg(long, value_delimiter = ',')]
    pub asset: Vec<String>,
    /// Pick this character's log when several cover a recording.
    #[arg(long)]
    pub character: Option<String>,
    /// Search this folder instead of the game's log folder (`--auto`).
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Clock skew in seconds: recording time = log time + offset.
    #[arg(long, default_value_t = 0.0, allow_hyphen_values = true)]
    pub offset: f64,
    /// Do not parse the log's events after attaching.
    #[arg(long)]
    pub no_parse: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Args)]
pub struct FolderArgs {
    /// The game whose folder to show or set (default: show both).
    pub game: Option<LogGame>,
    /// Use this folder for the game.
    #[arg(long, requires = "game", conflicts_with = "reset")]
    pub set: Option<PathBuf>,
    /// Go back to the default folder.
    #[arg(long, requires = "game")]
    pub reset: bool,
}

pub fn run(cmd: LogsCmd, common: &Common) -> Result<()> {
    match cmd {
        LogsCmd::Find(a) => find(a, common),
        LogsCmd::Attach(a) => attach(a, common),
        LogsCmd::Folder(a) => folder(a, common),
    }
}

// ----------------------------------------------------------------- helpers

/// `YYYY-MM-DD HH:MM:SS` of a log time (local wall clock).
fn fmt_local(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

fn resolve_assets<'a>(p: &'a Project, args: &[String]) -> Result<Vec<&'a Asset>> {
    if args.is_empty() {
        let with_video: Vec<&Asset> = p.assets.iter().filter(|a| a.video.is_some()).collect();
        return Ok(if with_video.is_empty() {
            p.assets.iter().collect()
        } else {
            with_video
        });
    }
    args.iter()
        .map(|arg| {
            arg.parse::<AssetId>()
                .ok()
                .and_then(|id| p.asset(id))
                .ok_or_else(|| {
                    CodedError::new(
                        "not_found",
                        format!("{arg}: not an asset id in this project"),
                    )
                    .into()
                })
        })
        .collect()
}

fn games(game: Option<LogGame>) -> Vec<LogGame> {
    game.map_or_else(|| LogGame::ALL.to_vec(), |g| vec![g])
}

#[derive(Serialize, Clone)]
struct Found {
    game: LogGame,
    #[serde(flatten)]
    log: LogCandidate,
}

#[derive(Serialize)]
struct AssetFound {
    asset: String,
    path: PathBuf,
    /// Where the start time came from, and the window as local wall-clock time.
    anchor: Option<String>,
    window_start: Option<String>,
    window_end: Option<String>,
    matches: Vec<Found>,
}

/// Candidates for one asset over the requested games (or one folder).
fn candidates(
    folders: &LogFolders,
    games: &[LogGame],
    dir: Option<&Path>,
    asset: &Asset,
    character: Option<&str>,
    notes: &mut Vec<String>,
) -> Result<Vec<Found>> {
    if let Some(d) = dir {
        // A folder given by hand: the game is the one asked for, else the
        // path's own (EverQuest Legends folders say so).
        let Some((_, from, to)) = asset_window(asset) else {
            return Ok(Vec::new());
        };
        let mut v = find_logs(d, from, to)?;
        if let Some(ch) = character {
            v.retain(|c| {
                c.character
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(ch))
            });
        }
        return Ok(v
            .into_iter()
            .map(|log| Found {
                game: match games {
                    [one] => *one,
                    _ => LogGame::parse(detect_parser_id(&log.path)).unwrap_or(LogGame::Eq),
                },
                log,
            })
            .collect());
    }
    let mut out = Vec::new();
    for &game in games {
        match find_for_asset(folders, game, asset, character)? {
            Some(v) => out.extend(v.into_iter().map(|log| Found { game, log })),
            None => {
                let note = format!(
                    "no log folder for {0} (set one with `vodsmith logs folder {0} --set DIR`)",
                    game.id()
                );
                if !notes.contains(&note) {
                    notes.push(note);
                }
            }
        }
    }
    Ok(out)
}

fn describe(f: &Found) -> String {
    format!(
        "{} {} ({}, {} to {})",
        f.game.id(),
        f.log.path.display(),
        f.log.character.as_deref().unwrap_or("unknown character"),
        fmt_local(f.log.first.0),
        fmt_local(f.log.last.0)
    )
}

// -------------------------------------------------------------------- find

#[derive(Serialize)]
struct FindOut {
    assets: Vec<AssetFound>,
    notes: Vec<String>,
}

fn find(args: FindArgs, common: &Common) -> Result<()> {
    let session = project::open_read(common.project.as_deref())?;
    let p = session.project();
    let assets = resolve_assets(p, &args.asset)?;
    let folders = LogFolders::load_default()?;
    let (mut notes, mut out) = (Vec::new(), Vec::new());
    for a in assets {
        let window = asset_window(a);
        let matches = candidates(
            &folders,
            &games(args.game),
            args.dir.as_deref(),
            a,
            args.character.as_deref(),
            &mut notes,
        )?;
        out.push(AssetFound {
            asset: a.id.to_string(),
            path: a.path.clone(),
            anchor: window.map(|(an, _, _)| format!("{:?}", an.source)),
            window_start: window.map(|(_, f, _)| fmt_local(f.0)),
            window_end: window.map(|(_, _, t)| fmt_local(t.0)),
            matches,
        });
    }
    if common.json {
        return print_json(&FindOut { assets: out, notes });
    }
    for a in &out {
        let name = a
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        match (&a.window_start, &a.window_end) {
            (Some(s), Some(e)) => println!("{} {name}: {s} to {e}", a.asset),
            _ => println!("{} {name}: cannot tell when it was recorded", a.asset),
        }
        if a.matches.is_empty() {
            println!("  no log covers it");
        }
        for m in &a.matches {
            println!("  {}", describe(m));
        }
    }
    for n in &notes {
        eprintln!("note: {n}");
    }
    Ok(())
}

// ------------------------------------------------------------------ attach

#[derive(Serialize)]
struct AttachOut {
    attached: Vec<AttachedLog>,
    skipped: Vec<String>,
    events: Vec<EventCounts>,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct AttachedLog {
    path: PathBuf,
    parser: String,
    character: Option<String>,
    assets: Vec<String>,
}

#[derive(Serialize)]
struct EventCounts {
    asset: String,
    total: usize,
    by_kind: std::collections::BTreeMap<String, usize>,
}

/// What to attach: a log, its parser and the assets it covers.
struct Plan {
    path: PathBuf,
    parser: String,
    character: Option<String>,
    assets: Vec<AssetId>,
}

fn plan_file(file: &Path, args: &AttachArgs, assets: &[&Asset]) -> Result<Vec<Plan>> {
    let path =
        std::fs::canonicalize(file).with_context(|| format!("cannot read {}", file.display()))?;
    let parser = args
        .game
        .map_or_else(|| detect_parser_id(&path), LogGame::id);
    Ok(vec![Plan {
        character: args
            .character
            .clone()
            .or_else(|| character_from_log_path(&path)),
        path,
        parser: parser.to_string(),
        assets: assets.iter().map(|a| a.id).collect(),
    }])
}

fn plan_auto(args: &AttachArgs, assets: &[&Asset], skipped: &mut Vec<String>) -> Result<Vec<Plan>> {
    let folders = LogFolders::load_default()?;
    let mut notes = Vec::new();
    let mut plans: Vec<Plan> = Vec::new();
    let mut ambiguous = Vec::new();
    for a in assets {
        let found = candidates(
            &folders,
            &games(args.game),
            args.dir.as_deref(),
            a,
            args.character.as_deref(),
            &mut notes,
        )?;
        let name = a
            .path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        match found.as_slice() {
            [] => skipped.push(format!("{} {name}: no log covers it", a.id)),
            [one] => match plans.iter_mut().find(|p| p.path == one.log.path) {
                Some(p) => p.assets.push(a.id),
                None => plans.push(Plan {
                    path: one.log.path.clone(),
                    parser: one.game.id().to_string(),
                    character: one.log.character.clone(),
                    assets: vec![a.id],
                }),
            },
            many => ambiguous.push(format!(
                "{} {name} is covered by {} logs:\n  {}",
                a.id,
                many.len(),
                many.iter().map(describe).collect::<Vec<_>>().join("\n  ")
            )),
        }
    }
    for n in &notes {
        eprintln!("note: {n}");
    }
    if !ambiguous.is_empty() {
        return Err(bad_request(format!(
            "{}\npick one with --character NAME, or attach a file: `vodsmith logs attach FILE`",
            ambiguous.join("\n")
        )));
    }
    if plans.is_empty() {
        return Err(CodedError::new(
            "not_found",
            format!(
                "no log covers any selected recording\n{}",
                skipped.join("\n")
            ),
        )
        .into());
    }
    Ok(plans)
}

fn attach(args: AttachArgs, common: &Common) -> Result<()> {
    if !args.offset.is_finite() || args.offset.abs() > 86_400.0 {
        return Err(bad_request("--offset must be within a day (in seconds)"));
    }
    let offset = Ns::from_secs_f64(args.offset);
    let (mut skipped, mut plans) = (Vec::new(), Vec::new());
    execute(common, &args.write, |p| {
        let assets = resolve_assets(p, &args.asset)?;
        plans = match &args.file {
            Some(f) => plan_file(f, &args, &assets)?,
            None => plan_auto(&args, &assets, &mut skipped)?,
        };
        // A log already attached to an asset is not attached again.
        for plan in &mut plans {
            plan.assets.retain(|id| {
                let dup = p
                    .logs
                    .iter()
                    .any(|l| l.path == plan.path && l.applies_to.contains(id));
                if dup {
                    skipped.push(format!("{id}: {} is already attached", plan.path.display()));
                }
                !dup
            });
        }
        plans.retain(|pl| !pl.assets.is_empty());
        if plans.is_empty() {
            return Err(CodedError::new("nothing_to_do", "the log is already attached").into());
        }
        let mut cmds: Vec<EditCommand> = plans
            .iter()
            .map(|pl| EditCommand::AttachLog {
                path: pl.path.clone(),
                parser_id: pl.parser.clone(),
                character: pl.character.clone(),
                offset,
                applies_to: pl.assets.clone(),
            })
            .collect();
        Ok(if cmds.len() == 1 {
            cmds.remove(0)
        } else {
            EditCommand::Batch { commands: cmds }
        })
    })?;

    let mut out = AttachOut {
        attached: plans
            .iter()
            .map(|p| AttachedLog {
                path: p.path.clone(),
                parser: p.parser.clone(),
                character: p.character.clone(),
                assets: p.assets.iter().map(ToString::to_string).collect(),
            })
            .collect(),
        skipped,
        events: Vec::new(),
        warnings: Vec::new(),
    };
    // With the editor open it parses the log itself (its jobs panel).
    if !args.no_parse && live::Api::running(common)?.is_none() {
        parse_events(&plans, common, &mut out)?;
    }
    if !common.json {
        for s in &out.skipped {
            println!("skipped: {s}");
        }
        for e in &out.events {
            let kinds: Vec<String> = e.by_kind.iter().map(|(k, n)| format!("{k} {n}")).collect();
            println!("{}: {} events ({})", e.asset, e.total, kinds.join(", "));
        }
        for w in &out.warnings {
            eprintln!("warning: {w}");
        }
    } else {
        // `execute` printed the edit's own JSON; this is the second document.
        print_json(&out)?;
    }
    Ok(())
}

/// Parses the attached logs into the analysis cache and counts the events.
fn parse_events(plans: &[Plan], common: &Common, out: &mut AttachOut) -> Result<()> {
    let session = project::open_read(common.project.as_deref())?;
    let db = CacheDb::open(session.paths())?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the job runtime")?;
    let queue = JobQueue::new(rt.handle().clone(), Some(db.clone()));
    let p = session.project();
    let mut jobs = Vec::new();
    for plan in plans {
        for id in &plan.assets {
            let Some(a) = p.asset(*id) else { continue };
            let Some(anchor) = vodsmith_media::logevents::anchor_for_asset(a) else {
                out.warnings
                    .push(format!("{id}: cannot tell when it was recorded"));
                continue;
            };
            let job = EventsJob::new(
                db.clone(),
                &a.cache_key,
                &plan.path,
                &plan.parser,
                anchor,
                a.duration,
            );
            jobs.push((queue.submit(job), format!("{id} events")));
        }
    }
    rt.block_on(rough::wait_all(
        &queue,
        jobs,
        &mut out.warnings,
        |_, _, _| {},
        |what, _| {
            if !common.json {
                eprintln!("parsed: {what}");
            }
        },
    ));
    for plan in plans {
        let Some(log) = p.logs.iter().find(|l| l.path == plan.path) else {
            continue;
        };
        for id in &plan.assets {
            let Some(a) = p.asset(*id) else { continue };
            let Some(anchor) = vodsmith_media::logevents::anchor_for_asset(a) else {
                continue;
            };
            let events = events_params_hash(&plan.parser, &plan.path, anchor)
                .and_then(|h| load_events(&db, &a.cache_key, &h, log.offset_ns, a.duration))?
                .unwrap_or_default();
            let mut by_kind = std::collections::BTreeMap::new();
            for e in &events {
                *by_kind.entry(kind_name(&e.kind)).or_insert(0) += 1;
            }
            out.events.push(EventCounts {
                asset: id.to_string(),
                total: events.len(),
                by_kind,
            });
        }
    }
    Ok(())
}

fn kind_name(k: &vodsmith_media::gamelog::GameEventKind) -> String {
    use vodsmith_media::gamelog::GameEventKind::*;
    match k {
        Fight => "fight".into(),
        Death => "death".into(),
        LevelUp => "level_up".into(),
        Loot => "loot".into(),
        Zone => "zone".into(),
        Custom(s) => s.clone(),
    }
}

// ------------------------------------------------------------------ folder

#[derive(Serialize)]
struct FolderOut {
    game: LogGame,
    configured: Option<PathBuf>,
    default: PathBuf,
    /// What a scan would use (none when neither exists).
    folder: Option<PathBuf>,
}

fn folder(args: FolderArgs, common: &Common) -> Result<()> {
    let mut folders = LogFolders::load_default()?;
    if args.set.is_some() || args.reset {
        let game = args.game.expect("clap: requires game");
        if let Some(dir) = &args.set
            && !dir.is_dir()
        {
            return Err(bad_request(format!("{} is not a folder", dir.display())));
        }
        let path = LogFolders::default_path()
            .ok_or_else(|| anyhow::anyhow!("no user config directory"))?;
        folders.set(game, args.set.clone());
        folders.save(&path)?;
    }
    let out: Vec<FolderOut> = games(args.game)
        .into_iter()
        .map(|game| FolderOut {
            game,
            configured: folders.configured(game).map(Path::to_path_buf),
            default: game.default_dir(),
            folder: folders.folder(game),
        })
        .collect();
    if common.json {
        return print_json(&out);
    }
    for o in &out {
        match &o.folder {
            Some(f) => println!(
                "{}: {}{}",
                o.game.id(),
                f.display(),
                if o.configured.is_some() {
                    ""
                } else {
                    " (default)"
                }
            ),
            None => println!(
                "{}: none (the default {} does not exist; set one with --set)",
                o.game.id(),
                o.default.display()
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_time_text() {
        assert_eq!(fmt_local(0), "1970-01-01 00:00:00");
        assert_eq!(
            fmt_local(20_749 * 86_400 + 11 * 3600 + 46 * 60 + 23),
            "2026-10-23 11:46:23"
        );
    }
}
