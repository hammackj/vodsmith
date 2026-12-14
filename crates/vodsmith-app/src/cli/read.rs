//! Read subcommands mirroring the agent's read tools: `transcript`,
//! `events`, `cuts` and `find`. They run the API's read operations, against the
//! running app if there is one, otherwise in process on the project file, so
//! the output is the same either way. `--json` prints the API's page as is.

use anyhow::Result;
use clap::Args;
use serde::Serialize;
use vodsmith_api::dto::{
    EventSummary, FindHit, HitKind, Page, SuggestedCutSummary, TranscriptLine,
};

use super::live::Api;
use super::{Common, print_json};

/// Paging options shared by the list commands.
#[derive(Args, Serialize, Default)]
pub struct PageArgs {
    /// Page size (default 100; a page also stops at about 8 KB).
    #[arg(long)]
    pub limit: Option<usize>,
    /// `next_cursor` from the previous page.
    #[arg(long)]
    pub cursor: Option<String>,
}

#[derive(Args, Serialize)]
pub struct TranscriptArgs {
    /// Start of the window: `1:02:03.5`, `90s` or `5400f`.
    #[arg(long)]
    pub start: Option<String>,
    /// End of the window.
    #[arg(long)]
    pub end: Option<String>,
    #[command(flatten)]
    #[serde(flatten)]
    pub page: PageArgs,
}

#[derive(Args, Serialize)]
pub struct EventsArgs {
    /// Event kind: fight, death, level_up, loot, zone or a custom kind.
    #[arg(long)]
    pub kind: Option<String>,
    #[arg(long)]
    pub start: Option<String>,
    #[arg(long)]
    pub end: Option<String>,
    #[command(flatten)]
    #[serde(flatten)]
    pub page: PageArgs,
}

#[derive(Args, Serialize)]
pub struct CutsArgs {
    /// `pending`, `accepted` or `rejected` (default: all).
    #[arg(long)]
    pub status: Option<String>,
    /// Only cuts with at least this confidence (0 to 1).
    #[arg(long, value_parser = parse_confidence)]
    pub min_confidence: Option<f32>,
    #[command(flatten)]
    #[serde(flatten)]
    pub page: PageArgs,
}

/// `--min-confidence`: a finite number from 0 to 1 (NaN would otherwise be
/// dropped on its way to the API and mean "no filter").
fn parse_confidence(s: &str) -> Result<f32, String> {
    match s.parse::<f32>() {
        Ok(v) if v.is_finite() && (0.0..=1.0).contains(&v) => Ok(v),
        _ => Err(format!("`{s}` is not a number between 0 and 1")),
    }
}

#[derive(Args)]
pub struct FindArgs {
    /// Text to look for (case-insensitive).
    pub query: String,
    #[command(flatten)]
    pub page: PageArgs,
}

#[derive(Serialize)]
struct FindParams<'a> {
    query: &'a str,
    #[serde(flatten)]
    page: &'a PageArgs,
}

/// Re-phrases an API validation message with the CLI's flag names
/// (`` `status` `` becomes `--status`). `start_given`: whether `--start` was
/// passed, so a lone `--end` that is too early does not blame it.
fn flags<T>(r: Result<T>, start_given: bool) -> Result<T> {
    r.map_err(|e| {
        let Some(c) = e.downcast_ref::<super::CodedError>() else {
            return e;
        };
        if c.code != "bad_request" {
            return e;
        }
        let mut m = c.message.clone();
        if m == "`end` must be after `start`" && !start_given {
            m = "--end must be after the start of the timeline (0:00)".to_string();
        }
        m = m.replace(
            "`query` must not be empty",
            "the search text must not be empty",
        );
        for (api, flag) in [
            ("`start`", "--start"),
            ("`end`", "--end"),
            ("`status`", "--status"),
            ("`limit`", "--limit"),
            ("`cursor`", "--cursor"),
            ("`kind`", "--kind"),
            ("`track`", "--track"),
            ("`min_confidence`", "--min-confidence"),
        ] {
            m = m.replace(api, flag);
        }
        anyhow::Error::new(super::CodedError::new("bad_request", m))
    })
}

fn warn<T>(p: &Page<T>) {
    for w in &p.warnings {
        eprintln!("warning: {w}");
    }
}

fn footer<T>(p: &Page<T>) {
    println!("{} of {} shown", p.items.len(), p.total);
    if let Some(c) = &p.next_cursor {
        println!("more: --cursor {c}");
    }
}

pub fn transcript(args: TranscriptArgs, common: &Common) -> Result<()> {
    let api = Api::connect(common)?;
    let (_, page): (_, Page<TranscriptLine>) =
        flags(api.get("/v1/transcript", &args), args.start.is_some())?;
    warn(&page);
    if common.json {
        return print_json(&page);
    }
    for l in &page.items {
        println!(
            "{}  {}{}",
            l.t,
            l.text,
            if l.partial { " (partial)" } else { "" }
        );
    }
    footer(&page);
    Ok(())
}

pub fn events(args: EventsArgs, common: &Common) -> Result<()> {
    let api = Api::connect(common)?;
    let (_, page): (_, Page<EventSummary>) =
        flags(api.get("/v1/events", &args), args.start.is_some())?;
    warn(&page);
    if common.json {
        return print_json(&page);
    }
    for e in &page.items {
        println!("{}  {:<9} {}", e.t, e.kind, e.label);
    }
    footer(&page);
    Ok(())
}

pub fn cuts(args: CutsArgs, common: &Common) -> Result<()> {
    let api = Api::connect(common)?;
    let (_, page): (_, Page<SuggestedCutSummary>) =
        flags(api.get("/v1/suggested_cuts", &args), true)?;
    warn(&page);
    if common.json {
        return print_json(&page);
    }
    for c in &page.items {
        let at = c
            .ranges
            .iter()
            .map(|r| format!("{} - {}", r.t, r.end))
            .collect::<Vec<_>>()
            .join(", ");
        let at = if c.stale { "stale".to_string() } else { at };
        println!(
            "{:<5} {:<8} {:<6} conf {:.2}  {}  {}",
            c.id,
            format!("{:?}", c.status).to_lowercase(),
            format!("{:?}", c.author).to_lowercase(),
            c.confidence,
            at,
            c.reason
        );
    }
    footer(&page);
    Ok(())
}

pub fn find(args: FindArgs, common: &Common) -> Result<()> {
    let api = Api::connect(common)?;
    let params = FindParams {
        query: &args.query,
        page: &args.page,
    };
    let (_, page): (_, Page<FindHit>) = flags(api.get("/v1/find", &params), true)?;
    warn(&page);
    if common.json {
        return print_json(&page);
    }
    for h in &page.items {
        let kind = match h.kind {
            HitKind::Transcript => "transcript".to_string(),
            HitKind::Event => h.event_kind.clone().unwrap_or_else(|| "event".into()),
        };
        println!("{}  {:<10} {}", h.t, kind, h.text);
    }
    footer(&page);
    Ok(())
}
