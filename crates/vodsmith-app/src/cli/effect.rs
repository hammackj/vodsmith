//! `vodsmith effect ...`: list the kinds and the effects,
//! add, edit, key, remove and move effects on clips and tracks.
//!
//! The commands are built by `vodsmith_api::effects`, the same code the HTTP
//! endpoints and MCP tools use, so both modes (running editor, direct file)
//! give the same results and errors. The kinds come from the core registry:
//! a new kind is reachable here without a change to this file.

use std::cell::Cell;
use std::collections::BTreeMap;

use anyhow::Result;
use clap::{ArgGroup, Subcommand};
use serde::Serialize;
use vodsmith_api::effects::{
    KeySpec, build_add_effect, build_edit_effect, build_move_effect, build_remove_effect,
    build_set_effect_keys, effect_id, kind_outs, list_effects, owner_of,
};
use vodsmith_api::{EffectKindsResult, EffectView, EffectsList, EffectsQuery};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, EffectId, Project};
use vodsmith_core::time::Ns;

use super::{
    Common, WriteOpts, bad_request, execute, live, print_json, print_write, project, time_arg,
};

const KEY_HELP: &str = "A keyframe `PARAM@TIME=VALUE`, e.g. `gain@2.5s=0.5`. Repeat for \
more keys; for each parameter named, the keys replace its old ones (linear between keys, \
held before the first and after the last). TIME is a clock (`1:02.5`), `2.5s`, `90f` or \
plain seconds (`2.5`). For a clip effect TIME is relative to the start of the clip; for \
a track effect it is timeline time.";

#[derive(Subcommand)]
pub enum EffectCmd {
    /// List the effect kinds and their parameters (names, limits).
    Kinds,
    /// List the effects, or only those of one clip or track.
    List {
        /// Only the effects of this clip (`c12`).
        #[arg(long, conflicts_with = "track")]
        clip: Option<String>,
        /// Only the effects of this track (`t3`).
        #[arg(long)]
        track: Option<String>,
    },
    /// Add an effect to a clip or a track (see `effect kinds`).
    #[command(group(ArgGroup::new("owner").required(true).args(["clip", "track"])))]
    Add {
        /// The kind, e.g. `gain`.
        kind: String,
        /// Put it on this clip (`c12`).
        #[arg(long)]
        clip: Option<String>,
        /// Or on this track (`t3`): it applies to everything on it.
        #[arg(long)]
        track: Option<String>,
        /// Set a parameter: `NAME=VALUE`, e.g. `gain=0.5`. Repeatable.
        #[arg(long = "set", value_name = "NAME=VALUE", allow_hyphen_values = true)]
        set: Vec<String>,
        /// Or the kind's whole parameters as JSON, e.g.
        /// '{"kind":"gain","gain":0.5}' (--set is applied on top).
        #[arg(long, value_name = "JSON")]
        params: Option<String>,
        /// Position among the owner's effects (0 is applied first). Default last.
        #[arg(long)]
        index: Option<usize>,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Switch an effect on or off, or change its static parameters.
    Edit {
        /// The effect (`e6`).
        id: String,
        /// Turn it on.
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Turn it off (it keeps its settings).
        #[arg(long)]
        disable: bool,
        /// Set a parameter: `NAME=VALUE`, e.g. `gain=0.5`. Repeatable.
        #[arg(long = "set", value_name = "NAME=VALUE", allow_hyphen_values = true)]
        set: Vec<String>,
        /// The whole parameters as JSON (--set is applied on top).
        #[arg(long, value_name = "JSON")]
        params: Option<String>,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Animate parameters with keyframes (or remove them with --clear).
    #[command(group(ArgGroup::new("what").required(true).args(["key", "clear"]).multiple(true)))]
    Keys {
        /// The effect (`e6`).
        id: String,
        #[arg(long = "key", value_name = "PARAM@TIME=VALUE", help = KEY_HELP, allow_hyphen_values = true)]
        key: Vec<String>,
        /// Remove all keys of this parameter (it goes back to its static
        /// value). Repeatable.
        #[arg(long, value_name = "PARAM")]
        clear: Vec<String>,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Remove an effect.
    Remove {
        id: String,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Move an effect to a position among its owner's effects.
    Move {
        id: String,
        /// The new position; 0 is applied first.
        index: usize,
        #[command(flatten)]
        o: WriteOpts,
    },
}

fn api_err(e: vodsmith_api::ApiError) -> anyhow::Error {
    bad_request(e.to_string())
}

fn id_arg(text: &str) -> Result<EffectId> {
    effect_id(text).map_err(api_err)
}

/// `NAME=VALUE` pairs to a map.
fn parse_sets(sets: &[String]) -> Result<BTreeMap<String, f64>> {
    let mut out = BTreeMap::new();
    for s in sets {
        let (name, value) = s.split_once('=').ok_or_else(|| {
            bad_request(format!(
                "--set expects NAME=VALUE, e.g. gain=0.5, got {s:?}"
            ))
        })?;
        let value: f64 = value
            .trim()
            .parse()
            .map_err(|_| bad_request(format!("--set {s:?}: {value:?} is not a number")))?;
        out.insert(name.trim().to_ascii_lowercase(), value);
    }
    Ok(out)
}

fn parse_json(text: &Option<String>) -> Result<Option<serde_json::Value>> {
    text.as_deref()
        .map(|t| {
            serde_json::from_str(t)
                .map_err(|e| bad_request(format!("--params is not valid JSON: {e}")))
        })
        .transpose()
}

/// A key time: plain seconds (`2.5`) or anything `parse_time` takes.
fn key_time(p: &Project, text: &str) -> Result<Ns> {
    let t = text.trim();
    if let Ok(secs) = t.parse::<f64>() {
        if !secs.is_finite() {
            return Err(bad_request(format!("key time {t:?} is not a time")));
        }
        return Ok(Ns((secs * 1e9).round() as i64));
    }
    time_arg(p, t).map_err(|e| bad_request(format!("key time {t:?}: {e}")))
}

/// `PARAM@TIME=VALUE`.
fn parse_key(p: &Project, s: &str) -> Result<KeySpec> {
    let usage = || {
        bad_request(format!(
            "--key expects PARAM@TIME=VALUE, e.g. gain@2.5s=0.5, got {s:?}"
        ))
    };
    let (left, value) = s.rsplit_once('=').ok_or_else(usage)?;
    let (param, at) = left.split_once('@').ok_or_else(usage)?;
    let value: f64 = value
        .trim()
        .parse()
        .map_err(|_| bad_request(format!("--key {s:?}: {value:?} is not a number")))?;
    Ok(KeySpec {
        param: param.trim().to_ascii_lowercase(),
        at: key_time(p, at)?,
        value,
    })
}

pub fn run(cmd: EffectCmd, common: &Common) -> Result<()> {
    match cmd {
        EffectCmd::Kinds => kinds(common),
        EffectCmd::List { clip, track } => list(common, clip, track),
        EffectCmd::Add {
            kind,
            clip,
            track,
            set,
            params,
            index,
            o,
        } => add(common, &o, &kind, clip, track, &set, &params, index),
        EffectCmd::Edit {
            id,
            enable,
            disable,
            set,
            params,
            o,
        } => execute(common, &o, |p| {
            let enabled = if enable {
                Some(true)
            } else if disable {
                Some(false)
            } else {
                None
            };
            build_edit_effect(
                p,
                id_arg(&id)?,
                enabled,
                &parse_sets(&set)?,
                parse_json(&params)?.as_ref(),
            )
            .map_err(api_err)
        }),
        EffectCmd::Keys { id, key, clear, o } => execute(common, &o, |p| {
            let keys = key
                .iter()
                .map(|k| parse_key(p, k))
                .collect::<Result<Vec<_>>>()?;
            let clear: Vec<String> = clear
                .iter()
                .map(|c| c.trim().to_ascii_lowercase())
                .collect();
            build_set_effect_keys(p, id_arg(&id)?, keys, &clear).map_err(api_err)
        }),
        EffectCmd::Remove { id, o } => execute(common, &o, |p| {
            build_remove_effect(p, id_arg(&id)?).map_err(api_err)
        }),
        EffectCmd::Move { id, index, o } => execute(common, &o, |p| {
            build_move_effect(p, id_arg(&id)?, index).map_err(api_err)
        }),
    }
}

/// `effect add`: like `execute`, but the answer names the new effect's id
/// (`Add gain effect to c10 (e6)`).
#[allow(clippy::too_many_arguments)]
fn add(
    common: &Common,
    o: &WriteOpts,
    kind: &str,
    clip: Option<String>,
    track: Option<String>,
    set: &[String],
    params: &Option<String>,
    index: Option<usize>,
) -> Result<()> {
    let author = if o.agent { Author::Agent } else { Author::User };
    let new_id = Cell::new(0u64);
    let build = |p: &Project| -> Result<EditCommand> {
        let owner = owner_of(p, clip.as_deref(), track.as_deref()).map_err(api_err)?;
        let cmd = build_add_effect(
            p,
            owner,
            kind,
            &parse_sets(set)?,
            parse_json(params)?.as_ref(),
            index,
        )
        .map_err(api_err)?;
        new_id.set(p.next_id);
        Ok(cmd)
    };
    let (revision, summary, notes, diff_summary, diff) =
        if let Some(api) = live::Api::running(common)? {
            let cmd = build(&api.project()?.project)?;
            let (revision, w) = api.edit(cmd, author, o.expected_revision)?;
            (revision, w.summary, w.notes, w.diff_summary, w.diff)
        } else {
            let mut s = project::open(common.project.as_deref())?;
            let cmd = build(s.project())?;
            let out = s.execute(cmd, author, None, o.expected_revision)?;
            (
                out.revision,
                out.summary.clone(),
                out.notes.clone(),
                out.diff.summary(),
                serde_json::to_value(&out.diff)?,
            )
        };
    let summary = format!("{summary} ({})", EffectId(new_id.get()));
    print_write(revision, &summary, &notes, &diff_summary, diff, common.json)
}

// ----------------------------------------------------------------- output

fn kinds(common: &Common) -> Result<()> {
    // The registry needs no project, so this is the same with or without an
    // editor (and is what `GET /v1/effect_kinds` answers).
    let out = EffectKindsResult { kinds: kind_outs() };
    if common.json {
        return print_json(&out);
    }
    for k in &out.kinds {
        println!("{}", k.schema);
    }
    Ok(())
}

#[derive(Serialize)]
struct ListOut<'a> {
    revision: u64,
    #[serde(flatten)]
    result: &'a EffectsList,
}

/// One line for `effect list`.
pub fn effect_line(e: &EffectView) -> String {
    let state = if e.enabled { "on" } else { "off" };
    let mut params = String::new();
    if let Some(m) = e.params.as_object() {
        for (k, v) in m.iter().filter(|(k, _)| k.as_str() != "kind") {
            params.push_str(&format!(" {k}={v}"));
        }
    }
    let keys: Vec<String> = e
        .keys
        .iter()
        .map(|k| format!("{} {} keys", k.param, k.keys.len()))
        .collect();
    let keys = if keys.is_empty() {
        String::new()
    } else {
        format!("  [{}]", keys.join(", "))
    };
    format!(
        "{:<5} {:<5} #{} {:<10} {state}{params}{keys}",
        e.id, e.owner, e.index, e.kind
    )
}

fn list(common: &Common, clip: Option<String>, track: Option<String>) -> Result<()> {
    let q = EffectsQuery { clip, track };
    let (revision, out): (u64, EffectsList) = match live::Api::running(common)? {
        Some(api) => api.get("/v1/effects", &q)?,
        None => {
            let s = project::open(common.project.as_deref())?;
            let out = list_effects(s.project(), &q).map_err(api_err)?;
            (s.revision(), out)
        }
    };
    if common.json {
        return print_json(&ListOut {
            revision,
            result: &out,
        });
    }
    if out.effects.is_empty() {
        println!("no effects");
    }
    for e in &out.effects {
        println!("{}", effect_line(e));
    }
    Ok(())
}
