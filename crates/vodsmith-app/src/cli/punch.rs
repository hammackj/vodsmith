//! `vodsmith punch-in ...`: zoom a clip in for a few
//! seconds, and the punch-in suggestions the user accepts.
//!
//! `add` builds its `PunchIn` command with `vodsmith_core::zoom`, the code
//! the API's `punch_in` uses, so both modes (running editor, direct file) give
//! the same result. `suggest`, `accept` and `reject` are the API's
//! `POST /v1/suggest_punch_ins`, `accept_punch_in_suggestions` and
//! `reject_punch_in_suggestions`. Suggestions live in the running editor's
//! memory; without one, `suggest` still prints them (add the ones you like
//! with `punch-in add`). The zoom is an ordinary `zoom` effect: `vodsmith
//! effect` edits its keys (`zoom_scale`, `zoom_cx`, `zoom_cy`).

use anyhow::Result;
use clap::Subcommand;
use serde::{Deserialize, Serialize};
use vodsmith_api::{
    AcceptPunchInsParams, AuthorParam, PunchInSuggestionView, RejectPunchInsParams,
    SuggestPunchInsParams,
};
use vodsmith_core::model::ClipId;
use vodsmith_core::zoom::punch_in_command;

use super::{Common, WriteOpts, bad_request, execute, live, print_json, report_written, time_arg};

#[derive(Subcommand)]
pub enum PunchCmd {
    /// Zoom a clip in (default 1.3x for 3 s with a quarter-second ease in and
    /// out): `punch-in add 1:02:10 --cx 0.3 --cy 0.6`. One undo step.
    Add {
        /// Timeline time the zoom starts (`1:02:03.5`, `90s`, `5400f`).
        at: String,
        /// The clip (`c12`); default the video clip at that time.
        #[arg(long)]
        clip: Option<String>,
        /// The whole length with the eases (default 3s).
        #[arg(long)]
        duration: Option<String>,
        /// Zoom factor above 1, up to 4 (default 1.3).
        #[arg(long)]
        scale: Option<f64>,
        /// Where to look: fraction of the frame width, 0 left to 1 right.
        #[arg(long)]
        cx: Option<f64>,
        /// Where to look: fraction of the frame height, 0 top to 1 bottom.
        #[arg(long)]
        cy: Option<f64>,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Propose punch-ins at the peaks of the game log and the talk.
    Suggest {
        /// How many (default 6, at most 20).
        #[arg(long)]
        count: Option<usize>,
        /// How long each lasts (default 3s).
        #[arg(long)]
        duration: Option<String>,
    },
    /// Turn suggestions into punch-ins (needs the running editor).
    Accept {
        /// Suggestion ids (`z1 z2`).
        ids: Vec<String>,
        /// Every suggestion.
        #[arg(long)]
        all: bool,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Throw suggestions away (needs the running editor).
    Reject {
        ids: Vec<String>,
        #[arg(long)]
        all: bool,
    },
}

pub fn run(cmd: PunchCmd, common: &Common) -> Result<()> {
    match cmd {
        PunchCmd::Add {
            at,
            clip,
            duration,
            scale,
            cx,
            cy,
            o,
        } => execute(common, &o, |p| {
            let clip: Option<ClipId> = clip
                .as_deref()
                .map(|c| c.parse().map_err(|e| bad_request(format!("--clip: {e}"))))
                .transpose()?;
            let duration = duration.as_deref().map(|d| time_arg(p, d)).transpose()?;
            let centre = match (cx, cy) {
                (None, None) => None,
                (x, y) => Some((x.unwrap_or(0.5), y.unwrap_or(0.5))),
            };
            punch_in_command(p, clip, time_arg(p, &at)?, duration, scale, centre)
                .map_err(bad_request)
        }),
        PunchCmd::Suggest { count, duration } => suggest(common, count, duration),
        PunchCmd::Accept { ids, all, o } => accept(common, ids, all, &o),
        PunchCmd::Reject { ids, all } => reject(common, ids, all),
    }
}

fn line(s: &PunchInSuggestionView) -> String {
    format!(
        "{:<5} {} for {}  score {:.1}  {}{}{}",
        s.id,
        s.at,
        s.duration,
        s.score,
        s.reason,
        s.clip
            .as_deref()
            .map(|c| format!("  on {c}"))
            .unwrap_or_default(),
        if s.stale { "  [timeline changed]" } else { "" }
    )
}

#[derive(Deserialize, Serialize)]
struct SuggestAnswer {
    suggestions: Vec<PunchInSuggestionView>,
    warnings: Vec<String>,
}

fn suggest(common: &Common, count: Option<usize>, duration: Option<String>) -> Result<()> {
    let api = live::Api::connect(common)?;
    let params = SuggestPunchInsParams { count, duration };
    let (_, out): (u64, SuggestAnswer) = api.post_typed("/v1/suggest_punch_ins", &params, true)?;
    if common.json {
        return print_json(&out);
    }
    for w in &out.warnings {
        eprintln!("warning: {w}");
    }
    if out.suggestions.is_empty() {
        println!("(no suggestions)");
    }
    for s in &out.suggestions {
        println!("{}", line(s));
    }
    Ok(())
}

/// Suggestions are in the editor's memory: without one there is nothing to
/// accept or reject.
fn running_editor(common: &Common) -> Result<live::Api> {
    match live::Api::running(common)? {
        Some(api) => Ok(api),
        None => Err(bad_request(
            "suggestions are kept by the running editor; without it, add the one you want with \
             `vodsmith punch-in add <time>`",
        )),
    }
}

#[derive(Deserialize)]
struct AcceptAnswer {
    accepted: Vec<String>,
    edit: serde_json::Value,
}

fn accept(common: &Common, ids: Vec<String>, all: bool, w: &WriteOpts) -> Result<()> {
    let api = running_editor(common)?;
    let params = AcceptPunchInsParams {
        ids,
        all,
        author: Some(if w.agent {
            AuthorParam::Agent
        } else {
            AuthorParam::User
        }),
        expected_revision: w.expected_revision,
    };
    let (revision, out): (u64, AcceptAnswer) =
        api.post_typed("/v1/accept_punch_in_suggestions", &params, false)?;
    if !common.json {
        println!("accepted {}", out.accepted.join(", "));
    }
    let written: live::Written = serde_json::from_value(out.edit)?;
    report_written(revision, &written, common.json)
}

#[derive(Deserialize, Serialize)]
struct RejectAnswer {
    rejected: Vec<String>,
}

fn reject(common: &Common, ids: Vec<String>, all: bool) -> Result<()> {
    let api = running_editor(common)?;
    let params = RejectPunchInsParams { ids, all };
    let (_, out): (u64, RejectAnswer) =
        api.post_typed("/v1/reject_punch_in_suggestions", &params, false)?;
    if common.json {
        return print_json(&out);
    }
    println!("rejected {}", out.rejected.join(", "));
    Ok(())
}
