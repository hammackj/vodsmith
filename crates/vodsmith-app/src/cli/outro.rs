//! `vodsmith outro list|new|link|unlink|members|status|render`:
//! the library's outros and their monthly refresh
//! from the command line, so the agent can do it end to end. Each outro is a
//! folder `<library>/outros/<id>/` with its own project; the commands name
//! it by id (`-p` names another outro project instead).

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result};
use clap::Subcommand;
use serde::Serialize;
use vodsmith_api::credit_roll::CreditRollParams;
use vodsmith_media::outro;
use vodsmith_media::outros::{Outro, OutroList};
use vodsmith_media::series::SeriesList;

use super::{Common, WriteOpts, bad_request, live, print_json, project};

#[derive(Subcommand)]
pub enum OutroCmd {
    /// The library's outros: id, name, links, current render.
    List,
    /// Make an outro (`<library>/outros/<id>`, 4K60): footage track, the
    /// credit roll, "Thank You / For Watching!" and the music track at
    /// -26 dB. Prints its project's path.
    New {
        /// Lowercase letters, digits, `_` and `-`.
        id: String,
        /// Its name on the library page.
        #[arg(long)]
        name: String,
        /// Link it to every series of this game (repeatable).
        #[arg(long = "game", value_name = "GAME")]
        games: Vec<String>,
        /// Link it to this series (repeatable).
        #[arg(long = "series", value_name = "ID")]
        series: Vec<String>,
        /// YouTube's "Your members" export for the credit roll (kept in the
        /// outro's `members/`). Without it the roll is left out.
        #[arg(long, value_name = "FILE")]
        csv: Option<PathBuf>,
    },
    /// Link an outro to a game's series or to one series.
    Link {
        id: String,
        #[command(flatten)]
        to: LinkTo,
    },
    /// Remove a link.
    Unlink {
        id: String,
        #[command(flatten)]
        to: LinkTo,
    },
    /// Refresh an outro's credit roll from YouTube's "Your members" CSV
    /// export. Only the roll changes; one undo step.
    Members {
        id: String,
        csv: PathBuf,
        #[command(flatten)]
        write: WriteOpts,
    },
    /// Members per tier, the roll's height and speed, seconds per name.
    Status { id: String },
    /// Render an outro (x264 CRF 15 at its size) to its
    /// `renders/outro-<date>.mp4` and make that its current `outro.mp4`,
    /// which the series linked to it use.
    Render {
        id: String,
        /// Also copy the render into this folder (e.g. the masters folder).
        #[arg(long, value_name = "DIR")]
        copy_to: Option<PathBuf>,
    },
}

#[derive(clap::Args)]
#[group(required = true, multiple = true)]
pub struct LinkTo {
    /// Every series of this game.
    #[arg(long)]
    game: Option<String>,
    /// This series.
    #[arg(long)]
    series: Option<String>,
}

#[derive(Serialize)]
struct NewOut {
    id: String,
    project: String,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct ListItem {
    #[serde(flatten)]
    outro: Outro,
    dir: String,
    current: Option<String>,
}

#[derive(Serialize)]
struct RenderOut {
    output: String,
    outro: String,
    copied_to: Option<String>,
}

pub fn run(cmd: OutroCmd, common: &Common) -> Result<()> {
    match cmd {
        OutroCmd::List => list(common),
        OutroCmd::New {
            id,
            name,
            games,
            series,
            csv,
        } => new(
            Outro {
                id,
                name,
                games,
                series,
                ..Default::default()
            },
            csv,
            common,
        ),
        OutroCmd::Link { id, to } => link(&id, &to, true, common),
        OutroCmd::Unlink { id, to } => link(&id, &to, false, common),
        OutroCmd::Members { id, csv, write } => members(csv, &write, &with_outro(common, &id)?),
        OutroCmd::Status { id } => status(&with_outro(common, &id)?),
        OutroCmd::Render { id, copy_to } => render(copy_to, &with_outro(common, &id)?),
    }
}

/// The library's outros.
fn outros() -> Result<OutroList> {
    let list = SeriesList::load_default().context("cannot read the series library")?;
    let root = list
        .root()
        .ok_or_else(|| bad_request("there is no series library folder (see `vodsmith library`)"))?;
    OutroList::load_from(root).map_err(|e| bad_request(e.to_string()))
}

/// `common` with the outro `id`'s project when `-p` is not given.
fn with_outro(common: &Common, id: &str) -> Result<Common> {
    let mut c = common.clone();
    if c.project.is_none() {
        let list = outros()?;
        if list.get(id).is_none() {
            return Err(bad_request(format!(
                "there is no outro {id:?} (see `vodsmith outro list`)"
            )));
        }
        c.project = Some(outro::project_of(&list.dir_of(id)));
    }
    Ok(c)
}

fn list(common: &Common) -> Result<()> {
    let list = outros()?;
    let items: Vec<ListItem> = list
        .outros
        .iter()
        .map(|o| ListItem {
            outro: o.clone(),
            dir: list.dir_of(&o.id).display().to_string(),
            current: list.current(&o.id).map(|p| p.display().to_string()),
        })
        .collect();
    if common.json {
        return print_json(&items);
    }
    if items.is_empty() {
        println!("no outros (make one with `vodsmith outro new`)");
    }
    for i in &items {
        let mut links: Vec<String> = i.outro.games.iter().map(|g| format!("game {g}")).collect();
        links.extend(i.outro.series.iter().map(|s| format!("series {s}")));
        let links = if links.is_empty() {
            "not linked".to_string()
        } else {
            links.join(", ")
        };
        let current = if i.current.is_some() {
            "rendered"
        } else {
            "not rendered"
        };
        println!("{}\t{}\t{links}\t{current}", i.outro.id, i.outro.name);
    }
    Ok(())
}

fn new(record: Outro, csv: Option<PathBuf>, common: &Common) -> Result<()> {
    let mut list = outros()?;
    let id = record.id.clone();
    list.add(record).map_err(|e| bad_request(e.to_string()))?;
    let dir = outro::project_of(&list.dir_of(&id));
    let made = outro::create(&dir, csv.as_deref(), &|_| {}, &AtomicBool::new(false));
    let (paths, warnings) = match made {
        Ok(m) => m,
        Err(e) => {
            // No half-made outro: its folder goes to the trash.
            if let Err(r) = list.remove(&id) {
                tracing::warn!("cannot put the half-made outro away: {r}");
            }
            return Err(bad_request(e.to_string()));
        }
    };
    let out = NewOut {
        id,
        project: paths.root().display().to_string(),
        warnings,
    };
    if common.json {
        return print_json(&out);
    }
    println!("{}", out.project);
    for w in &out.warnings {
        eprintln!("note: {w}");
    }
    Ok(())
}

fn link(id: &str, to: &LinkTo, on: bool, common: &Common) -> Result<()> {
    let mut list = outros()?;
    if on
        && let Some(s) = &to.series
        && SeriesList::load_default()
            .ok()
            .is_none_or(|l| l.get(s).is_none())
    {
        return Err(bad_request(format!("there is no series {s:?}")));
    }
    list.edit(id, |o| {
        let set = |v: &mut Vec<String>, x: &Option<String>| {
            if let Some(x) = x {
                v.retain(|y| y != x);
                if on {
                    v.push(x.clone());
                }
            }
        };
        set(&mut o.games, &to.game);
        set(&mut o.series, &to.series);
    })
    .map_err(|e| bad_request(e.to_string()))?;
    let o = list.get(id).expect("edited").clone();
    if common.json {
        return print_json(&o);
    }
    println!(
        "{}: games [{}], series [{}]",
        o.id,
        o.games.join(", "),
        o.series.join(", ")
    );
    Ok(())
}

fn print_report(r: &serde_json::Value) {
    let tiers: Vec<String> = r["tiers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| format!("{} {}", t[1], t[0].as_str().unwrap_or("")))
        .collect();
    println!(
        "{} members ({}); roll {:.0} px, {:.1} px/s, {:.1} s per name",
        r["members"],
        tiers.join(", "),
        r["height_px"].as_f64().unwrap_or(0.0),
        r["px_per_s"].as_f64().unwrap_or(0.0),
        r["name_secs"].as_f64().unwrap_or(0.0)
    );
    for w in r["warnings"].as_array().into_iter().flatten() {
        eprintln!("warning: {}", w.as_str().unwrap_or(""));
    }
}

fn members(csv: PathBuf, w: &WriteOpts, common: &Common) -> Result<()> {
    let csv =
        std::fs::canonicalize(&csv).map_err(|e| bad_request(format!("{}: {e}", csv.display())))?;
    let api = live::Api::connect_writable(common)?;
    let params = CreditRollParams {
        csv: csv.to_string_lossy().into_owned(),
        author: Some(if w.agent {
            vodsmith_api::AuthorParam::Agent
        } else {
            vodsmith_api::AuthorParam::User
        }),
        expected_revision: w.expected_revision,
    };
    let (revision, out): (u64, serde_json::Value) =
        api.post_typed("/v1/credit_roll", &params, true)?;
    if common.json {
        return print_json(&serde_json::json!({ "revision": revision, "data": out }));
    }
    print_report(&out["report"]);
    println!("revision {revision}");
    Ok(())
}

fn status(common: &Common) -> Result<()> {
    let api = live::Api::connect_writable(common)?;
    let (_, out): (u64, serde_json::Value) = api.get("/v1/credit_roll", &())?;
    if common.json {
        return print_json(&out);
    }
    match out.get("roll").filter(|r| !r.is_null()) {
        Some(r) => print_report(r),
        None => println!("no credit roll in this project"),
    }
    Ok(())
}

fn render(copy_to: Option<PathBuf>, common: &Common) -> Result<()> {
    let dir = project::find_dir(common.project.as_deref())?;
    let started = crate::outro_render::start(&dir).map_err(|e| bad_request(format!("{e:#}")))?;
    let out_path = started.out.clone();
    super::render::watch(&started.job, common.json);
    let shared = started.finish(copy_to.as_deref())?;
    let out = RenderOut {
        output: out_path.display().to_string(),
        outro: shared.display().to_string(),
        copied_to: copy_to.map(|d| d.display().to_string()),
    };
    if common.json {
        return print_json(&out);
    }
    println!("rendered {}", out.output);
    println!("{} is now this outro's current render", out.outro);
    if let Some(d) = &out.copied_to {
        println!("copied to {d}");
    }
    Ok(())
}
