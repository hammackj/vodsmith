//! `vodsmith speed`: play clips, a stretch of the timeline or dead-air
//! suggestions at a constant speed.
//!
//! The work is the API's `POST /v1/set_speed`, so it is the same with the
//! editor open (the change shows up live, as one undo step) and without.

use anyhow::Result;
use clap::{Args, ValueEnum};
use serde::Serialize;
use vodsmith_api::{AuthorParam, SetSpeedParams, SetSpeedResult, SpeedAudioParam};

use super::{Common, WriteOpts, live, print_json, report_written};

#[derive(Clone, Copy, ValueEnum)]
pub enum AudioArg {
    /// Silent above 2x, pitch-corrected up to 2x.
    Auto,
    /// Keep the audio, pitch-corrected (up to 10x).
    Keep,
    /// Silent.
    Mute,
}

#[derive(Args)]
pub struct SpeedArgs {
    /// The speed: `4x`, `2`, `0.5x`, `1/2` (0.25x to 16x), or `normal`.
    pub speed: String,
    /// Clips to change (`c12 c13`); their linked clips change with them and
    /// the clips after move up. Or use --start/--end, or --cut.
    pub clips: Vec<String>,
    /// Start of a timeline range to play at that speed (`1:02:03.5`, `90s`).
    /// The clips are split at the edges of the range. Needs --end.
    #[arg(long, value_name = "TIME", requires = "end", conflicts_with_all = ["clips", "cut"])]
    pub start: Option<String>,
    /// End of the range.
    #[arg(long, value_name = "TIME", requires = "start")]
    pub end: Option<String>,
    /// Pending suggested cuts (`x3`), such as dead air: play what they cover
    /// at that speed instead of cutting it (the suggestions are then marked
    /// rejected).
    #[arg(long, value_name = "CUT", num_args = 1.., conflicts_with = "clips")]
    pub cut: Vec<String>,
    /// What a sped-up clip does with its audio.
    #[arg(long, value_enum, default_value = "auto")]
    pub audio: AudioArg,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Serialize)]
struct Out<'a> {
    revision: u64,
    #[serde(flatten)]
    result: &'a SetSpeedResult,
}

pub fn run(args: SpeedArgs, common: &Common) -> Result<()> {
    let api = live::Api::connect_writable(common)?;
    let params = SetSpeedParams {
        speed: args.speed,
        clips: args.clips,
        start: args.start,
        end: args.end,
        cuts: args.cut,
        audio: Some(match args.audio {
            AudioArg::Auto => SpeedAudioParam::Auto,
            AudioArg::Keep => SpeedAudioParam::Keep,
            AudioArg::Mute => SpeedAudioParam::Mute,
        }),
        author: Some(if args.write.agent {
            AuthorParam::Agent
        } else {
            AuthorParam::User
        }),
        expected_revision: args.write.expected_revision,
    };
    let (revision, out): (u64, SetSpeedResult) = api.post_typed("/v1/set_speed", &params, true)?;
    if common.json {
        return print_json(&Out {
            revision,
            result: &out,
        });
    }
    for c in &out.changes {
        println!("{c}");
    }
    println!(
        "timeline {:.3} s -> {:.3} s",
        out.duration_before_ns as f64 / 1e9,
        out.duration_after_ns as f64 / 1e9
    );
    match out.edit {
        Some(edit) => {
            let w: live::Written = serde_json::from_value(edit)?;
            report_written(revision, &w, false)?;
        }
        None => println!("revision {revision}"),
    }
    Ok(())
}
