//! `vodsmith transition ...` and `vodsmith fade`. The
//! commands are built by `vodsmith_api::transitions`, the same code the HTTP
//! endpoints and MCP tools use, so both modes (running editor, direct file)
//! give the same results and errors.

use anyhow::Result;
use clap::{Args, Subcommand, ValueEnum};
use vodsmith_api::transitions::{
    build_add_transition, build_remove_transition, build_set_clip_fades, build_set_transition,
};
use vodsmith_core::model::{ClipId, Project, TrackId, TransitionId, TransitionKind};
use vodsmith_core::time::Ns;

use super::output::{TransitionOut, transition_out};
use super::{Common, WriteOpts, bad_request, execute, print_json, snapshot, time_arg};

#[derive(Clone, Copy, ValueEnum)]
#[value(rename_all = "snake_case")]
pub enum KindArg {
    /// Cross-dissolve (needs source handles on both sides of the cut).
    Dissolve,
    /// Fade out to black, then up from black (needs no handles).
    #[value(alias = "dip_to_black")]
    Dip,
}

impl From<KindArg> for TransitionKind {
    fn from(k: KindArg) -> TransitionKind {
        match k {
            KindArg::Dissolve => TransitionKind::Dissolve,
            KindArg::Dip => TransitionKind::DipToBlack,
        }
    }
}

#[derive(Args)]
pub struct Opts {
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Subcommand)]
pub enum TransitionCmd {
    /// Add a transition at the cut nearest --at (within one frame) between
    /// two adjacent clips of a video track.
    Add {
        /// The cut's time: `1:02:03.5`, `90s` or `5400f`.
        #[arg(long)]
        at: String,
        /// Video track (default: the first video track).
        #[arg(long)]
        track: Option<TrackId>,
        /// dissolve (default) or dip (dip to black).
        #[arg(long, value_enum, default_value = "dissolve")]
        kind: KindArg,
        /// Length centred on the cut (default 1s).
        #[arg(long)]
        duration: Option<String>,
        #[command(flatten)]
        o: Opts,
    },
    /// List the transitions.
    List,
    /// Change a transition's kind and/or duration.
    Set {
        id: TransitionId,
        #[arg(long, value_enum)]
        kind: Option<KindArg>,
        #[arg(long)]
        duration: Option<String>,
        #[command(flatten)]
        o: Opts,
    },
    /// Remove a transition.
    Remove {
        id: TransitionId,
        #[command(flatten)]
        o: Opts,
    },
}

#[derive(Args)]
pub struct FadeArgs {
    /// A video or overlay clip (`c12`).
    pub clip: ClipId,
    /// Fade in from black (transparent on overlay tracks); `0s` removes it.
    #[arg(long = "in")]
    pub fade_in: Option<String>,
    /// Fade out to black; `0s` removes it.
    #[arg(long = "out")]
    pub fade_out: Option<String>,
    /// Leave the linked audio alone (it fades with the video by default).
    #[arg(long)]
    pub video_only: bool,
    #[command(flatten)]
    pub o: Opts,
}

fn api_err(e: vodsmith_api::ApiError) -> anyhow::Error {
    bad_request(e.to_string())
}

pub fn run(cmd: TransitionCmd, common: &Common) -> Result<()> {
    match cmd {
        TransitionCmd::Add {
            at,
            track,
            kind,
            duration,
            o,
        } => execute(common, &o.write, |p| {
            let duration = duration.map(|d| time_arg(p, &d)).transpose()?;
            build_add_transition(p, track, time_arg(p, &at)?, kind.into(), duration)
                .map_err(api_err)
        }),
        TransitionCmd::List => list(common),
        TransitionCmd::Set {
            id,
            kind,
            duration,
            o,
        } => execute(common, &o.write, |p| {
            let duration = duration.map(|d| time_arg(p, &d)).transpose()?;
            build_set_transition(p, id, kind.map(Into::into), duration).map_err(api_err)
        }),
        TransitionCmd::Remove { id, o } => execute(common, &o.write, |p| {
            build_remove_transition(p, id).map_err(api_err)
        }),
    }
}

pub fn fade(args: FadeArgs, common: &Common) -> Result<()> {
    let FadeArgs {
        clip,
        fade_in,
        fade_out,
        video_only,
        o,
    } = args;
    execute(common, &o.write, |p| {
        build_set_clip_fades(
            p,
            clip,
            fade_in.map(|d| time_arg(p, &d)).transpose()?,
            fade_out.map(|d| time_arg(p, &d)).transpose()?,
            video_only,
        )
        .map_err(api_err)
    })
}

fn list(common: &Common) -> Result<()> {
    let v = snapshot(common)?;
    let p: &Project = &v.project;
    let out: Vec<TransitionOut> = p.transitions.iter().map(|t| transition_out(p, t)).collect();
    if common.json {
        return print_json(&out);
    }
    if out.is_empty() {
        println!("(no transitions)");
    }
    for t in &out {
        println!("{}", transition_line(t));
    }
    Ok(())
}

/// One line for `transition list` and `timeline`.
pub fn transition_line(t: &TransitionOut) -> String {
    format!(
        "{:<5} {} at {}  {} -> {}  {} ({})  handles {} / {}",
        t.id,
        t.track,
        t.at,
        t.left,
        t.right,
        t.kind,
        t.duration,
        Ns(t.left_handle_ns).to_clock(),
        Ns(t.right_handle_ns).to_clock()
    )
}
