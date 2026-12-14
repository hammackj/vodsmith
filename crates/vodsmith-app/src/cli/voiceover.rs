//! `vodsmith voiceover`: the game's own voice-over (quest dialogue, NPCs
//! talking) in the Game stream while the mic is quiet. `find` transcribes the
//! Game streams with whisper (its own transcript, apart from the mic's),
//! `list` shows the voice-over on the timeline with its words, and `boost`
//! raises the Game track over it (a `Boost` effect that follows the cuts).

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde::Serialize;
use vodsmith_core::ducking::BoostParams;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Asset, AudioRole, EffectOwner, EffectParams, Project, TrackKind};
use vodsmith_core::time::{Ns, Range};
use vodsmith_media::cache::CacheDb;
use vodsmith_media::settings::AnalysisSettings;
use vodsmith_media::transcribing;
use vodsmith_media::voiceover::{self, AssetVoiceOver, TimelineVoiceOver, VoiceOverParams};

use super::{CodedError, Common, WriteOpts, bad_request, execute, print_json, project};
use crate::rough;

#[derive(Subcommand)]
pub enum VoiceOverCmd {
    /// Transcribe the Game-role audio of recordings (default: all) to find
    /// the game's voice-over, then list it. Cached: a second run is quick.
    Find {
        /// Recordings: asset ids (`a1`) or paths. Default: all.
        assets: Vec<String>,
        /// Whisper model. Default: the Analysis setting.
        #[arg(long)]
        model: Option<String>,
        /// Transcribe again even when it is cached.
        #[arg(long)]
        force: bool,
    },
    /// The voice-over on the timeline, with what is said (cached only).
    List,
    /// Raise the Game track while the game speaks and the mic is quiet: a
    /// "Boost the voice-over" effect on it (or a new amount for the one it
    /// has), following the voice-over found by `find` (one undo step).
    Boost {
        /// How far up, 0 to 12 dB.
        #[arg(long, default_value_t = BoostParams::DEFAULT.amount_db)]
        db: f64,
        /// The track (name or id). Default: the Game-role audio track.
        #[arg(long)]
        track: Option<String>,
        /// The voice-over first: boost every line, also where the mic talks
        /// over it, and duck the Mic-role track under it (what the rough
        /// cut's "voice-over first" does).
        #[arg(long)]
        first: bool,
        #[command(flatten)]
        write: WriteOpts,
    },
}

#[derive(Serialize)]
struct Line {
    start: String,
    end: String,
    start_ns: i64,
    end_ns: i64,
    text: String,
}

/// One stretch of voice-over as the timeline shows it.
fn lines(project: &Project, found: &TimelineVoiceOver) -> Vec<Line> {
    let mut out: Vec<(Range, String)> = Vec::new();
    for v in &found.assets {
        out.extend(on_timeline(project, v));
    }
    out.sort_by_key(|(r, _)| r.start);
    out.into_iter()
        .map(|(r, text)| Line {
            start: r.start.to_clock(),
            end: r.end.to_clock(),
            start_ns: r.start.0,
            end_ns: r.end.0,
            text,
        })
        .collect()
}

fn on_timeline(project: &Project, v: &AssetVoiceOver) -> Vec<(Range, String)> {
    let mut out = Vec::new();
    for c in project
        .clips
        .iter()
        .filter(|c| !c.is_title() && c.asset == v.asset && c.stream_index == Some(v.stream))
    {
        let window = c.source_range().range;
        for span in &v.spans {
            let Some(vis) = span.intersect(window).filter(|r| !r.is_empty()) else {
                continue;
            };
            let words: Vec<&str> = v
                .transcript
                .words()
                .filter(|w| w.start < vis.end.0 && w.end > vis.start.0)
                .map(|w| w.text.trim())
                .collect();
            out.push((c.source_span_to_timeline(vis), words.join(" ")));
        }
    }
    out
}

fn found(db: &CacheDb, project: &Project, settings: &AnalysisSettings) -> TimelineVoiceOver {
    voiceover::cached_for_timeline(db, project, settings, &VoiceOverParams::default())
}

fn show(project: &Project, f: &TimelineVoiceOver, common: &Common) -> Result<()> {
    let lines = lines(project, f);
    let missing: Vec<String> = f
        .missing
        .iter()
        .filter_map(|id| project.asset(*id))
        .map(|a| a.path.display().to_string())
        .collect();
    if common.json {
        return print_json(&serde_json::json!({
            "voice_over": lines,
            "not_transcribed": missing,
            "problems": f.problems,
        }));
    }
    for m in &missing {
        eprintln!("not transcribed yet: {m} (run `vodsmith voiceover find`)");
    }
    for p in &f.problems {
        eprintln!("warning: {p}");
    }
    if lines.is_empty() {
        println!("No voice-over found.");
        return Ok(());
    }
    let total: i64 = lines.iter().map(|l| l.end_ns - l.start_ns).sum();
    for l in &lines {
        println!("{:>12} - {:<12} {}", l.start, l.end, l.text);
    }
    println!(
        "{} stretch(es) of voice-over, {:.0} s",
        lines.len(),
        Ns(total).as_secs_f64()
    );
    Ok(())
}

pub fn run(cmd: VoiceOverCmd, common: &Common) -> Result<()> {
    match cmd {
        VoiceOverCmd::Find {
            assets,
            model,
            force,
        } => find(&assets, model.as_deref(), force, common),
        VoiceOverCmd::List => {
            let session = project::open_read(common.project.as_deref())?;
            let db = CacheDb::open(session.paths())?;
            let settings = AnalysisSettings::load(session.paths()).unwrap_or_default();
            let f = found(&db, session.project(), &settings);
            show(session.project(), &f, common)
        }
        VoiceOverCmd::Boost {
            db,
            track,
            first,
            write,
        } => boost(db, track.as_deref(), first, &write, common),
    }
}

fn find(selectors: &[String], model: Option<&str>, force: bool, common: &Common) -> Result<()> {
    if !transcribing::BUILT_IN {
        return Err(CodedError::new("bad_request", transcribing::NOT_BUILT_IN).into());
    }
    let session = project::open_read(common.project.as_deref())?;
    let paths = session.paths().clone();
    let project = session.project();
    let wanted: Vec<Asset> = transcribing::select_assets(project, selectors)
        .map_err(bad_request)?
        .into_iter()
        .filter(|a| voiceover::game_stream(a).is_some())
        .cloned()
        .collect();
    if wanted.is_empty() {
        bail!("no recording has a Game-role audio stream (see `vodsmith roles`)");
    }
    let model = transcribing::pick_model(&paths, model).map_err(|e| bad_request(e.to_string()))?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the job runtime")?;
    let db = CacheDb::open(&paths)?;
    let queue = super::jobs::persistent_queue(&rt, &db, &session);
    let mut warnings = Vec::new();
    let mut jobs = Vec::new();
    for a in &wanted {
        let name = a
            .path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if voiceover::game_wav(&paths, a).is_some_and(|w| !w.is_file()) {
            if !a.path.is_file() {
                warnings.push(format!("{name}: the original is offline; skipped"));
                continue;
            }
            if !common.json {
                eprintln!("{name}: building the proxy audio first");
            }
            if let Err(e) = rt.block_on(vodsmith_media::ingest::ensure_audio(
                &queue,
                &db,
                &paths,
                &a.cache_key,
                &a.path,
            )) {
                warnings.push(format!("{name}: {e}"));
                continue;
            }
        }
        match voiceover::submit(&queue, &db, &paths, a, &model, force) {
            Ok(Some(id)) => jobs.push((id, format!("{name} (game audio)"))),
            Ok(None) => {}
            Err(e) => warnings.push(format!("{name}: {e}")),
        }
    }
    rt.block_on(rough::wait_all(
        &queue,
        jobs,
        &mut warnings,
        |n, total, what| {
            if !common.json {
                eprintln!("transcribing {}/{total}: {what}", n + 1);
            }
        },
        |_, _| {},
    ));
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    let settings = AnalysisSettings::load(&paths).unwrap_or_default();
    let f = found(&db, project, &settings);
    show(project, &f, common)
}

/// The Game-role audio track, or the one `--track` names.
fn game_track(p: &Project, name: Option<&str>) -> Result<vodsmith_core::model::TrackId> {
    let audio = p.tracks.iter().filter(|t| t.kind == TrackKind::Audio);
    let hit = match name {
        Some(n) => audio
            .clone()
            .find(|t| t.id.to_string() == n || t.name.eq_ignore_ascii_case(n)),
        None => audio.clone().find(|t| t.role == Some(AudioRole::Game)),
    };
    hit.map(|t| t.id).ok_or_else(|| {
        bad_request(match name {
            Some(n) => format!("no audio track {n:?}"),
            None => "no audio track has the Game role; name one with --track".into(),
        })
    })
}

fn boost(
    amount: f64,
    track: Option<&str>,
    first: bool,
    w: &WriteOpts,
    common: &Common,
) -> Result<()> {
    let params = BoostParams {
        amount_db: amount,
        ..BoostParams::DEFAULT
    };
    params.validate().map_err(bad_request)?;
    let session = project::open_read(common.project.as_deref())?;
    let db = CacheDb::open(session.paths())?;
    let settings = AnalysisSettings::load(session.paths()).unwrap_or_default();
    let f = found(&db, session.project(), &settings);
    if f.assets.is_empty() {
        return Err(bad_request(
            "no voice-over transcript yet; run `vodsmith voiceover find` first",
        ));
    }
    for m in f
        .missing
        .iter()
        .filter_map(|id| session.project().asset(*id))
    {
        eprintln!(
            "warning: not transcribed yet: {} (its voice-over is not boosted)",
            m.path.display()
        );
    }
    execute(common, w, |p| {
        let track = game_track(p, track)?;
        if first {
            let mut cmds = rough::voice_over_first(p, &f);
            // The amount (and a named track) on top of what it does.
            let boost = p
                .effects_of(EffectOwner::Track(track))
                .into_iter()
                .find(|e| matches!(e.params, EffectParams::Boost(_)))
                .map(|e| e.id);
            for c in &mut cmds {
                if let EditCommand::AddEffect {
                    owner,
                    params: EffectParams::Boost(b),
                    ..
                } = c
                {
                    *owner = EffectOwner::Track(track);
                    b.amount_db = params.amount_db;
                }
                if let EditCommand::EditEffect {
                    params: Some(EffectParams::Boost(b)),
                    ..
                } = c
                {
                    b.amount_db = params.amount_db;
                }
            }
            if let Some(id) = boost
                && !cmds
                    .iter()
                    .any(|c| matches!(c, EditCommand::EditEffect { .. }))
                && let Some(e) = p.effects.iter().find(|e| e.id == id)
                && let EffectParams::Boost(cur) = e.params
                && cur.amount_db != params.amount_db
            {
                cmds.push(EditCommand::EditEffect {
                    id,
                    enabled: None,
                    params: Some(EffectParams::Boost(BoostParams {
                        amount_db: params.amount_db,
                        ..cur
                    })),
                });
            }
            return match cmds.len() {
                0 => Err(bad_request("the voice-over is already first")),
                1 => Ok(cmds.pop().unwrap()),
                _ => Ok(EditCommand::Batch { commands: cmds }),
            };
        }
        let mut cmds: Vec<EditCommand> = f
            .assets
            .iter()
            .filter(|v| {
                p.voice_over
                    .iter()
                    .find(|h| h.asset == v.asset && h.stream == v.stream)
                    .map_or(!v.spans.is_empty(), |h| h.spans != v.spans)
            })
            .map(|v| EditCommand::SetVoiceOver {
                asset: v.asset,
                stream: v.stream,
                spans: v.spans.clone(),
                full: v.full.clone(),
            })
            .collect();
        let existing = p
            .effects_of(EffectOwner::Track(track))
            .into_iter()
            .find(|e| matches!(e.params, EffectParams::Boost(_)));
        match existing {
            Some(e) => {
                let EffectParams::Boost(cur) = e.params else {
                    unreachable!()
                };
                if cur.amount_db != params.amount_db {
                    cmds.push(EditCommand::EditEffect {
                        id: e.id,
                        enabled: None,
                        params: Some(EffectParams::Boost(BoostParams {
                            amount_db: params.amount_db,
                            ..cur
                        })),
                    });
                }
            }
            None => cmds.push(EditCommand::AddEffect {
                owner: EffectOwner::Track(track),
                params: EffectParams::Boost(params),
                index: None,
            }),
        }
        match cmds.len() {
            0 => Err(bad_request("the boost is already like that")),
            1 => Ok(cmds.pop().unwrap()),
            _ => Ok(EditCommand::Batch { commands: cmds }),
        }
    })
}
