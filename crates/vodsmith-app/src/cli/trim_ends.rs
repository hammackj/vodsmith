//! `vodsmith trim-ends`: remove the dead air before the first and after the
//! last thing said.
//!
//! The work is the API's `POST /v1/trim_ends`, so it is the same with the
//! editor open (the edit shows up live) and without (the command opens the
//! project itself; missing Mic silence is computed through a job queue).

use anyhow::Result;
use clap::Args;
use serde::Serialize;
use vodsmith_api::AuthorParam;
use vodsmith_api::{SpanOut, TrimEndsParams, TrimEndsResult};

use super::{CodedError, Common, WriteOpts, live, print_json, report_written};

#[derive(Args)]
pub struct TrimEndsArgs {
    /// Silence kept before the first word: `0.5s`, `15f` (default: the
    /// project's analysis setting, 0.5 s).
    #[arg(long)]
    pub lead_in: Option<String>,
    /// Silence kept after the last word: `1s` (default: the analysis setting,
    /// 1 s).
    #[arg(long)]
    pub tail_out: Option<String>,
    /// Print the two ranges and the speech times found; change nothing.
    #[arg(long)]
    pub dry_run: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Serialize)]
struct Out<'a> {
    revision: u64,
    #[serde(flatten)]
    result: &'a TrimEndsResult,
}

fn span(label: &str, s: &SpanOut) -> String {
    format!("{label}  {} - {}  ({:.1} s)", s.start, s.end, s.seconds)
}

pub fn run(args: TrimEndsArgs, common: &Common) -> Result<()> {
    let api = if args.dry_run {
        live::Api::connect(common)?
    } else {
        live::Api::connect_writable(common)?
    };
    let params = TrimEndsParams {
        lead_in: args.lead_in,
        tail_out: args.tail_out,
        dry_run: args.dry_run,
        author: Some(if args.write.agent {
            AuthorParam::Agent
        } else {
            AuthorParam::User
        }),
        expected_revision: args.write.expected_revision,
    };
    let (revision, out): (u64, TrimEndsResult) = api.post_typed("/v1/trim_ends", &params, true)?;
    if out.nothing_to_do && !args.dry_run {
        return Err(CodedError::new("nothing_to_do", out.summary).into());
    }
    if common.json {
        return print_json(&Out {
            revision,
            result: &out,
        });
    }
    for w in &out.warnings {
        eprintln!("warning: {w}");
    }
    for s in &out.speech {
        println!(
            "{} (stream {}, from {}): speech {} - {}",
            s.asset,
            s.stream,
            s.source.word(),
            s.first,
            s.last
        );
    }
    println!(
        "first word at {}, last word ends at {} (timeline)",
        out.first_speech.start, out.last_speech.start
    );
    match &out.head {
        Some(h) => println!("{}", span("remove start", h)),
        None => println!("remove start  nothing (already within the lead-in)"),
    }
    match &out.tail {
        Some(t) => println!("{}", span("remove end  ", t)),
        None => println!("remove end    nothing (already within the tail-out)"),
    }
    println!("{}", out.summary);
    if let Some(edit) = out.edit {
        let w: live::Written = serde_json::from_value(edit)?;
        report_written(revision, &w, false)?;
    } else {
        println!("revision {revision}");
    }
    Ok(())
}
