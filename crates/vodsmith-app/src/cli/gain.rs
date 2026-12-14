//! `vodsmith gain`: list the gain presets, or apply one to clips or a track.
//!
//! The work is the API's `POST /v1/gain_preset`, so it is the same with the
//! editor open (the change shows up live, as one undo step) and without.

use anyhow::Result;
use clap::Args;
use serde::Serialize;
use vodsmith_api::{AuthorParam, GainPresetParams, GainPresetResult};

use super::{Common, WriteOpts, live, print_json, report_written};

#[derive(Args)]
pub struct GainArgs {
    /// Audio clips to apply the preset to (`c12 c13`). Or use --track.
    pub clips: Vec<String>,
    /// The preset to apply: `"Lower music"` (-45 %, x0.55) or `"Voice
    /// boost"` (+1 dB), or one of your own. Without it the presets are listed.
    #[arg(long, value_name = "NAME")]
    pub preset: Option<String>,
    /// Apply it to this audio track (`t3` or its name, e.g. `Music`).
    #[arg(long, value_name = "TRACK", conflicts_with = "clips")]
    pub track: Option<String>,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Serialize)]
struct Out<'a> {
    revision: u64,
    #[serde(flatten)]
    result: &'a GainPresetResult,
}

pub fn run(args: GainArgs, common: &Common) -> Result<()> {
    let changing = args.preset.is_some();
    let api = if changing {
        live::Api::connect_writable(common)?
    } else {
        live::Api::connect(common)?
    };
    let params = GainPresetParams {
        preset: args.preset,
        clips: args.clips,
        track: args.track,
        author: Some(if args.write.agent {
            AuthorParam::Agent
        } else {
            AuthorParam::User
        }),
        expected_revision: args.write.expected_revision,
    };
    let (revision, out): (u64, GainPresetResult) =
        api.post_typed("/v1/gain_preset", &params, true)?;
    if common.json {
        return print_json(&Out {
            revision,
            result: &out,
        });
    }
    if !out.applied {
        for p in &out.presets {
            println!("{:<16} {}", p.name, p.text);
        }
        return Ok(());
    }
    for c in &out.changes {
        println!("{c}");
    }
    match out.edit {
        Some(edit) => {
            let w: live::Written = serde_json::from_value(edit)?;
            report_written(revision, &w, false)?;
        }
        None => println!("revision {revision}"),
    }
    Ok(())
}
