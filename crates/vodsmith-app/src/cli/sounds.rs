//! `vodsmith sounds`: sound cues such as the level-up ding (see
//! `vodsmith_media::sounds`). Learn one from the timeline, list and tune
//! them, and find them in a project's recordings.

use anyhow::{Context, Result, anyhow};
use clap::Subcommand;
use serde_json::json;
use vodsmith_core::model::AudioRole;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::jobs::JobQueue;
use vodsmith_media::proxy::{audio_path, proxy_dir};
use vodsmith_media::sounds::{self, Sounds};

use super::{Common, bad_request, print_json, project, time_arg};
use crate::rough;

#[derive(Subcommand)]
pub enum SoundsCmd {
    /// The learned sounds.
    List,
    /// Learn a sound from the project (-p) near timeline time --at (it is
    /// learned from where it starts, within a second of --at):
    /// `vodsmith sounds learn ding --at 52:54 --label "Ding!"`. Learning an
    /// id again replaces its clip.
    Learn {
        id: String,
        #[arg(long)]
        at: String,
        /// How much of it to keep, 0.2 to 5 s.
        #[arg(long, default_value = "1.5s")]
        length: String,
        /// Shown on the timeline (default: the id; kept when relearning).
        #[arg(long)]
        label: Option<String>,
        /// The audio it is in: game, mic, music, other.
        #[arg(long, default_value = "game", value_parser = parse_role)]
        role: AudioRole,
        /// Learn from --at exactly, instead of where the sound near it
        /// starts.
        #[arg(long)]
        exact: bool,
    },
    /// Change a sound's label, threshold (0 to 1) or what the rough cut
    /// keeps around it (seconds before and after it starts).
    Edit {
        id: String,
        #[arg(long)]
        label: Option<String>,
        #[arg(long)]
        threshold: Option<f32>,
        #[arg(long)]
        before: Option<f64>,
        #[arg(long)]
        after: Option<f64>,
    },
    /// Forget a sound.
    Remove { id: String },
    /// Find the sounds in the project's (-p) recordings now and list them in
    /// timeline time (cached; the rough cut and the editor use the result).
    Find,
}

fn parse_role(s: &str) -> std::result::Result<AudioRole, String> {
    match s {
        "game" => Ok(AudioRole::Game),
        "mic" => Ok(AudioRole::Mic),
        "music" => Ok(AudioRole::Music),
        "other" => Ok(AudioRole::Other),
        _ => Err(format!("{s:?}: game, mic, music or other")),
    }
}

fn role_word(r: AudioRole) -> &'static str {
    match r {
        AudioRole::Game => "game",
        AudioRole::Mic => "mic",
        AudioRole::Music => "music",
        AudioRole::Other => "other",
        AudioRole::Mix => "mix",
        AudioRole::Unused => "unused",
    }
}

fn load() -> Result<Sounds> {
    let path = Sounds::default_path().ok_or_else(|| anyhow!("no config folder"))?;
    Ok(Sounds::load(&path)?)
}

fn show_cue(c: &sounds::SoundCue) {
    println!(
        "{:<12} {:<10} {} audio, threshold {:.2}, keeps {:.1} s before and {:.1} s after{}",
        c.id,
        c.label,
        role_word(c.role),
        c.threshold,
        c.keep_before,
        c.keep_after,
        if c.learned_from.is_empty() {
            String::new()
        } else {
            format!("  (from {})", c.learned_from)
        }
    );
}

pub fn run(cmd: SoundsCmd, common: &Common) -> Result<()> {
    match cmd {
        SoundsCmd::List => {
            let s = load()?;
            if common.json {
                return print_json(&s.cues);
            }
            if s.cues.is_empty() {
                println!(
                    "No sounds yet; learn one with `vodsmith sounds learn ID -p DIR --at TIME`."
                );
            }
            for c in &s.cues {
                show_cue(c);
            }
            Ok(())
        }
        SoundsCmd::Learn {
            id,
            at,
            length,
            label,
            role,
            exact,
        } => {
            let session = project::open_read(common.project.as_deref())?;
            let p = session.project();
            let t = time_arg(p, &at)?;
            let len = time_arg(p, &length)?;
            let (asset_id, src) = p
                .timeline_to_source(t)
                .ok_or_else(|| bad_request(format!("nothing is on the timeline at {at}")))?;
            let asset = p.asset(asset_id).context("the recording is gone")?;
            let stream = asset
                .audio
                .iter()
                .find(|a| a.role == role)
                .map(|a| a.index)
                .ok_or_else(|| {
                    bad_request(format!(
                        "{} has no {} audio",
                        asset.path.display(),
                        role_word(role)
                    ))
                })?;
            let list = Sounds::default_path().ok_or_else(|| anyhow!("no config folder"))?;
            let (c, _) = rough::learn_sound(
                &list,
                session.paths(),
                asset,
                stream,
                src,
                &id,
                label.as_deref(),
                len,
                !exact,
            )
            .map_err(bad_request)?;
            if common.json {
                return print_json(&c);
            }
            print!("learned ");
            show_cue(&c);
            Ok(())
        }
        SoundsCmd::Edit {
            id,
            label,
            threshold,
            before,
            after,
        } => {
            let mut s = load()?;
            let c = s
                .get_mut(&id)
                .ok_or_else(|| bad_request(format!("no sound {id:?}")))?;
            if let Some(l) = label {
                c.label = l;
            }
            if let Some(t) = threshold {
                if !(0.05..=1.0).contains(&t) {
                    return Err(bad_request("--threshold is 0.05 to 1"));
                }
                c.threshold = t;
            }
            for (v, slot) in [(before, &mut c.keep_before), (after, &mut c.keep_after)] {
                if let Some(v) = v {
                    if !(0.0..=60.0).contains(&v) {
                        return Err(bad_request("--before and --after are 0 to 60 seconds"));
                    }
                    *slot = v;
                }
            }
            let c = c.clone();
            s.save()?;
            if common.json {
                return print_json(&c);
            }
            show_cue(&c);
            Ok(())
        }
        SoundsCmd::Remove { id } => {
            let mut s = load()?;
            if !s.remove(&id)? {
                return Err(bad_request(format!("no sound {id:?}")));
            }
            println!("removed {id}");
            Ok(())
        }
        SoundsCmd::Find => find(common),
    }
}

fn find(common: &Common) -> Result<()> {
    let session = project::open_read(common.project.as_deref())?;
    let p = session.project();
    let sounds = Sounds::load_default();
    if sounds.cues.is_empty() {
        return Err(bad_request(
            "no sounds yet; learn one with `vodsmith sounds learn ID -p DIR --at TIME`",
        ));
    }
    let db = CacheDb::open(session.paths())?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("cannot start the job runtime")?;
    let queue = JobQueue::new(rt.handle().clone(), Some(db.clone()));
    let mut jobs = Vec::new();
    let mut warnings = Vec::new();
    for a in &p.assets {
        let dir = proxy_dir(session.paths(), &a.cache_key);
        for (role, stream, clips) in rough::sound_clips(&sounds, a) {
            if !audio_path(&dir, stream).is_file() {
                warnings.push(format!("{}: no audio proxy yet; skipped", a.path.display()));
                continue;
            }
            let id = queue.submit(vodsmith_media::sounds::SoundsJob::new(
                session.paths(),
                db.clone(),
                &a.cache_key,
                stream,
                role,
                clips,
            ));
            jobs.push((id, format!("{} ({})", a.path.display(), role_word(role))));
        }
    }
    rt.block_on(rough::wait_all(
        &queue,
        jobs,
        &mut warnings,
        |_, _, _| {},
        |what, cached| {
            if !common.json && !cached {
                eprintln!("listened: {what}");
            }
        },
    ));
    let mut rows = Vec::new();
    for a in &p.assets {
        for (c, h) in rough::sound_hits(&db, &sounds, a) {
            for t in p.source_to_timeline(a.id, h.at) {
                rows.push((t, c.label.clone(), h.score, a.path.clone(), h.at));
            }
        }
    }
    rows.sort_by_key(|r| r.0);
    if common.json {
        let hits: Vec<_> = rows
            .iter()
            .map(|(t, label, score, path, src)| {
                json!({"t_ns": t.0, "t": t.to_clock(), "label": label,
                       "score": score, "recording": path, "source_ns": src.0})
            })
            .collect();
        return print_json(&json!({"hits": hits, "warnings": warnings}));
    }
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    if rows.is_empty() {
        println!("No sounds found.");
    }
    for (t, label, score, _, _) in &rows {
        println!(
            "{:>12}  {label}  ({:.0}% match)",
            t.to_clock(),
            score * 100.0
        );
    }
    Ok(())
}
