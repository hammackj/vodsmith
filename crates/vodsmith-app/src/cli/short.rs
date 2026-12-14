//! `vodsmith short ...`: list, add, edit, crop, remove and
//! render shorts, and the highlight suggestions the user accepts.
//!
//! Adding, editing, cropping and removing build their commands with
//! `vodsmith_api::shorts`, the same code the HTTP endpoints and MCP tools use,
//! so both modes (running editor, direct file) give the same results and
//! errors. `suggest`, `accept`, `reject` and `render` are the API's
//! `POST /v1/suggest_shorts`, `accept_short_suggestions`,
//! `reject_short_suggestions` and `render_short`.
//!
//! Suggestions live in the running editor's memory. Without one, `suggest`
//! still prints them (add the ones you like with `short add --from --to`).

use anyhow::{Result, bail};
use clap::{ArgGroup, Args, Subcommand};
use serde::Serialize;
use vodsmith_api::shorts::{
    CaptionsReq, RejectShortSuggestionsResult, RenderShortParams, RenderShortResult, ShortsList,
    SuggestShortsParams, SuggestShortsResult, build_add_short, build_edit_short,
    build_remove_short, build_set_crop_keys,
};
use vodsmith_api::{AuthorParam, ShortView, SuggestionView};
use vodsmith_core::model::ShortId;
use vodsmith_core::time::Ns;

use super::{Common, WriteOpts, bad_request, execute, live, print_json, report_written, time_arg};

#[derive(Args, Clone)]
pub struct CaptionOpts {
    /// Burn captions (from the mic transcript) into the render.
    #[arg(long, conflicts_with = "no_captions")]
    pub captions: bool,
    /// No captions.
    #[arg(long)]
    pub no_captions: bool,
    /// Caption lines shown at a time, 1 to 3 (default 2; implies --captions).
    #[arg(long)]
    pub caption_lines: Option<u8>,
    /// Caption characters per line, 8 to 60 (default 32; implies --captions).
    #[arg(long)]
    pub caption_chars: Option<u8>,
    /// Caption size in pixels of the 1080x1920 output, 16 to 200 (default 72;
    /// implies --captions).
    #[arg(long)]
    pub caption_size: Option<u32>,
    /// `lines` (default) or `words`: groups of 1 to 3 words with the spoken
    /// word highlighted (implies --captions).
    #[arg(long, value_parser = ["lines", "words"])]
    pub caption_style: Option<String>,
}

impl CaptionOpts {
    fn req(&self) -> CaptionsReq {
        CaptionsReq {
            style: self
                .caption_style
                .as_deref()
                .and_then(|s| vodsmith_api::shorts::parse_caption_style(s).ok()),
            on: if self.no_captions {
                Some(false)
            } else if self.captions {
                Some(true)
            } else {
                None
            },
            lines: self.caption_lines,
            chars: self.caption_chars,
            size: self.caption_size,
        }
    }
}

#[derive(Subcommand)]
pub enum ShortCmd {
    /// List the shorts and any open highlight suggestions.
    List,
    /// Add a short from a timeline range.
    Add {
        /// Name (also the output file name). Default `Short <start>`.
        name: Option<String>,
        /// Start on the timeline: `1:02:03.5`, `90s`, `5400f`.
        #[arg(long)]
        from: String,
        /// End on the timeline.
        #[arg(long)]
        to: String,
        /// The longest allowed short (default 60s).
        #[arg(long)]
        max_len: Option<String>,
        #[command(flatten)]
        captions: CaptionOpts,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Change a short's name, range, captions or titles.
    Edit {
        id: ShortId,
        #[arg(long)]
        name: Option<String>,
        /// New start (the end stays unless --to is given).
        #[arg(long)]
        from: Option<String>,
        /// New end.
        #[arg(long)]
        to: Option<String>,
        /// The longest allowed short when the range changes (default 60s).
        #[arg(long)]
        max_len: Option<String>,
        #[command(flatten)]
        captions: CaptionOpts,
        /// Leave the episode's title clips out of the render.
        #[arg(long, conflicts_with = "show_titles")]
        hide_titles: bool,
        /// Put the episode's title clips back.
        #[arg(long)]
        show_titles: bool,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Set where the 9:16 crop window sits: keys replace the old ones.
    #[command(group(ArgGroup::new("what").required(true).args(["key", "clear"])))]
    Crop {
        id: ShortId,
        /// A crop key `AT=X`: time into the short and the window centre from
        /// 0.0 (left) to 1.0 (right), e.g. `0s=0.3`. Repeat for more keys.
        #[arg(long = "key", value_name = "AT=X")]
        key: Vec<String>,
        /// Centre the window (no keys).
        #[arg(long)]
        clear: bool,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Remove a short (rendered files stay).
    Remove {
        id: ShortId,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Render a short to a 1080x1920 MP4 and a cover JPG.
    Render {
        id: ShortId,
        /// Normalize the loudness to this many LUFS (e.g. -14).
        #[arg(long, allow_negative_numbers = true)]
        lufs: Option<f64>,
        /// With a running editor: queue the render in its Jobs panel and
        /// return at once instead of waiting for it.
        #[arg(long)]
        no_wait: bool,
    },
    /// Propose highlight ranges from game log events, transcript energy and
    /// video activity.
    Suggest {
        /// The longest a suggestion may be (default 60s).
        #[arg(long)]
        max_len: Option<String>,
        /// The length to aim for (default 30s).
        #[arg(long)]
        target: Option<String>,
        /// How many to propose at most (default 10, up to 40).
        #[arg(long)]
        count: Option<usize>,
        /// How much must happen in a window, 0.5 to 20 (default 3); lower
        /// finds more, weaker candidates.
        #[arg(long)]
        min_score: Option<f32>,
    },
    /// Turn suggestions into shorts (needs the running editor that holds them).
    #[command(group(ArgGroup::new("which").required(true).args(["ids", "all"])))]
    Accept {
        /// Suggestion ids, like `g1`.
        ids: Vec<String>,
        #[arg(long)]
        all: bool,
        /// Name of the new short (with one suggestion).
        #[arg(long)]
        name: Option<String>,
        /// Burn captions into the new shorts.
        #[arg(long)]
        captions: bool,
        #[command(flatten)]
        o: WriteOpts,
    },
    /// Throw suggestions away (needs the running editor that holds them).
    #[command(group(ArgGroup::new("which").required(true).args(["ids", "all"])))]
    Reject {
        ids: Vec<String>,
        #[arg(long)]
        all: bool,
    },
}

fn api_err(e: vodsmith_api::ApiError) -> anyhow::Error {
    bad_request(e.to_string())
}

fn parse_key(p: &vodsmith_core::model::Project, s: &str) -> Result<(Ns, f64)> {
    let (at, x) = s
        .split_once('=')
        .ok_or_else(|| bad_request(format!("--key expects AT=X, e.g. 0s=0.3, got {s:?}")))?;
    let x: f64 = x
        .trim()
        .parse()
        .map_err(|_| bad_request(format!("--key {s:?}: {x:?} is not a number")))?;
    Ok((time_arg(p, at.trim())?, x))
}

pub fn run(cmd: ShortCmd, common: &Common) -> Result<()> {
    match cmd {
        ShortCmd::List => list(common),
        ShortCmd::Add {
            name,
            from,
            to,
            max_len,
            captions,
            o,
        } => execute(common, &o, |p| {
            let max_len = max_len.as_deref().map(|m| time_arg(p, m)).transpose()?;
            build_add_short(
                name,
                time_arg(p, &from)?,
                time_arg(p, &to)?,
                &captions.req(),
                max_len,
            )
            .map_err(api_err)
        }),
        ShortCmd::Edit {
            id,
            name,
            from,
            to,
            max_len,
            captions,
            hide_titles,
            show_titles,
            o,
        } => execute(common, &o, |p| {
            let t = |v: &Option<String>| v.as_deref().map(|s| time_arg(p, s)).transpose();
            let hide = match (hide_titles, show_titles) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            };
            build_edit_short(
                p,
                id,
                name,
                t(&from)?,
                t(&to)?,
                &captions.req(),
                hide,
                t(&max_len)?,
            )
            .map_err(api_err)
        }),
        ShortCmd::Crop { id, key, clear, o } => execute(common, &o, |p| {
            if clear && !key.is_empty() {
                return Err(bad_request("give --key or --clear, not both"));
            }
            let keys = key
                .iter()
                .map(|k| parse_key(p, k))
                .collect::<Result<Vec<_>>>()?;
            build_set_crop_keys(p, id, keys).map_err(api_err)
        }),
        ShortCmd::Remove { id, o } => {
            execute(common, &o, |p| build_remove_short(p, id).map_err(api_err))
        }
        ShortCmd::Render { id, lufs, no_wait } => render(common, id, lufs, no_wait),
        ShortCmd::Suggest {
            max_len,
            target,
            count,
            min_score,
        } => suggest(common, max_len, target, count, min_score),
        ShortCmd::Accept {
            ids,
            all,
            name,
            captions,
            o,
        } => accept(common, ids, all, name, captions, &o),
        ShortCmd::Reject { ids, all } => reject(common, ids, all),
    }
}

// ----------------------------------------------------------------- output

/// Seconds with one decimal for the text output.
fn secs(ns: i64) -> String {
    format!("{:.1} s", ns as f64 / 1e9)
}

/// One line for `short list`.
pub fn short_line(s: &ShortView) -> String {
    let captions = match &s.captions {
        Some(c) => format!(
            "captions {}x{} {}px ({})",
            c.lines, c.chars, c.size, c.style
        ),
        None => "no captions".to_string(),
    };
    let crop = match s.crop.len() {
        0 => "centred".to_string(),
        1 => "1 crop key".to_string(),
        n => format!("{n} crop keys"),
    };
    format!(
        "{:<5} {:?}  {} -> {} ({})  {captions}, {crop}{}",
        s.id,
        s.name,
        s.start,
        s.end,
        secs(s.duration_ns),
        if s.hide_titles { ", titles hidden" } else { "" }
    )
}

/// One line for a suggestion.
pub fn suggestion_line(s: &SuggestionView) -> String {
    format!(
        "{:<5} {} -> {} ({})  score {:.1}  {}{}",
        s.id,
        s.start,
        s.end,
        secs(s.duration_ns),
        s.score,
        s.reason,
        if s.stale { "  [timeline changed]" } else { "" }
    )
}

fn list(common: &Common) -> Result<()> {
    let api = live::Api::connect(common)?;
    let (_, out): (u64, ShortsList) = api.get("/v1/shorts", &())?;
    if common.json {
        return print_json(&out);
    }
    if out.shorts.is_empty() {
        println!("(no shorts)");
    }
    for s in &out.shorts {
        println!("{}", short_line(s));
    }
    if !out.suggestions.is_empty() {
        println!("suggestions:");
        for s in &out.suggestions {
            println!("  {}", suggestion_line(s));
        }
    }
    Ok(())
}

fn suggest(
    common: &Common,
    max_len: Option<String>,
    target: Option<String>,
    count: Option<usize>,
    min_score: Option<f32>,
) -> Result<()> {
    let api = live::Api::connect(common)?;
    let params = SuggestShortsParams {
        max_len,
        target,
        count,
        min_score,
    };
    let (_, out): (u64, SuggestShortsResult) =
        api.post_typed("/v1/suggest_shorts", &params, true)?;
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
        println!("{}", suggestion_line(s));
    }
    Ok(())
}

#[derive(Serialize)]
struct AcceptOut<'a> {
    revision: u64,
    accepted: &'a [String],
    shorts: &'a [String],
}

/// Suggestions are in the editor's memory: without one there is nothing to
/// accept or reject.
fn running_editor(common: &Common) -> Result<live::Api> {
    match live::Api::running(common)? {
        Some(api) => Ok(api),
        None => Err(bad_request(
            "suggestions are kept by the running editor; without it, add the range you want with \
             `vodsmith short add --from .. --to ..`",
        )),
    }
}

fn accept(
    common: &Common,
    ids: Vec<String>,
    all: bool,
    name: Option<String>,
    captions: bool,
    w: &WriteOpts,
) -> Result<()> {
    let api = running_editor(common)?;
    let params = vodsmith_api::shorts::AcceptShortSuggestionsParams {
        ids,
        all,
        name,
        captions,
        author: Some(if w.agent {
            AuthorParam::Agent
        } else {
            AuthorParam::User
        }),
        expected_revision: w.expected_revision,
    };
    let (revision, out): (u64, AcceptAnswer) =
        api.post_typed("/v1/accept_short_suggestions", &params, false)?;
    if common.json {
        return print_json(&AcceptOut {
            revision,
            accepted: &out.accepted,
            shorts: &out.shorts,
        });
    }
    println!(
        "accepted {} as {}",
        out.accepted.join(", "),
        out.shorts.join(", ")
    );
    let written: live::Written = serde_json::from_value(out.edit)?;
    report_written(revision, &written, false)
}

/// What the API answers to an accept (the result type only serializes).
#[derive(serde::Deserialize)]
struct AcceptAnswer {
    accepted: Vec<String>,
    shorts: Vec<String>,
    edit: serde_json::Value,
}

fn reject(common: &Common, ids: Vec<String>, all: bool) -> Result<()> {
    let api = running_editor(common)?;
    let params = vodsmith_api::shorts::RejectShortSuggestionsParams { ids, all };
    let (_, out): (u64, RejectShortSuggestionsResult) =
        api.post_typed("/v1/reject_short_suggestions", &params, false)?;
    if common.json {
        return print_json(&out);
    }
    println!("rejected {}", out.rejected.join(", "));
    Ok(())
}

fn render(common: &Common, id: ShortId, lufs: Option<f64>, no_wait: bool) -> Result<()> {
    let api = live::Api::connect_for_shorts(common)?;
    let params = RenderShortParams {
        id: id.to_string(),
        lufs,
        wait: Some(!no_wait),
    };
    let (_, out): (u64, RenderShortResult) = api.post_typed("/v1/render_short", &params, true)?;
    if common.json {
        print_json(&out)?;
    } else {
        match out.state.as_str() {
            "done" => println!("rendered {}\ncover    {}", out.video, out.cover),
            "queued" | "running" => println!(
                "rendering {} in the editor (job {}); it writes {}",
                out.short,
                out.job.map_or_else(|| "?".to_string(), |j| j.to_string()),
                out.video
            ),
            other => println!("{other}"),
        }
    }
    if matches!(out.state.as_str(), "failed" | "cancelled") {
        bail!(
            "rendering {} {}: {}",
            out.short,
            out.state,
            out.error.as_deref().unwrap_or("no reason given")
        );
    }
    Ok(())
}
