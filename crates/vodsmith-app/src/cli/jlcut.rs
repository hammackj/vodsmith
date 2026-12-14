//! `vodsmith audio-cut`: J and L cuts.
//!
//! The work is the API's `POST /v1/set_audio_cut`, so it is the same with the
//! editor open (the change shows up live, as one undo step) and without.

use anyhow::Result;
use clap::Args;
use serde::Serialize;
use vodsmith_api::{AuthorParam, SetAudioCutParams, SetAudioCutResult};

use super::{Common, WriteOpts, live, print_json, report_written};

#[derive(Args)]
pub struct AudioCutArgs {
    /// The clips to cut (`c12 c13`): a video clip stands for its linked
    /// audio clips, an audio clip for itself.
    #[arg(required = true)]
    pub clips: Vec<String>,
    /// Start the audio this long before the video (a J cut): `1s`, `12f`.
    /// `0` takes it back to the video's start; negative starts it later.
    #[arg(long, value_name = "TIME", allow_hyphen_values = true)]
    pub lead: Option<String>,
    /// End the audio this long after the video (an L cut), same forms.
    #[arg(long, value_name = "TIME", allow_hyphen_values = true)]
    pub tail: Option<String>,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Serialize)]
struct Out<'a> {
    revision: u64,
    #[serde(flatten)]
    result: &'a SetAudioCutResult,
}

pub fn run(args: AudioCutArgs, common: &Common) -> Result<()> {
    let api = live::Api::connect_writable(common)?;
    let params = SetAudioCutParams {
        clips: args.clips,
        lead: args.lead,
        tail: args.tail,
        author: Some(if args.write.agent {
            AuthorParam::Agent
        } else {
            AuthorParam::User
        }),
        expected_revision: args.write.expected_revision,
    };
    let (revision, out): (u64, SetAudioCutResult) =
        api.post_typed("/v1/set_audio_cut", &params, true)?;
    if common.json {
        return print_json(&Out {
            revision,
            result: &out,
        });
    }
    for c in &out.clips {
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
