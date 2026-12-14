//! `vodsmith roles`: show, or change, what each audio track of a recording is.
//!
//! The work is the API's `POST /v1/track_roles`, so it is the same with the
//! editor open (the change shows up live, as one undo step) and without (the
//! command opens the project itself). Tracks are numbered from 1, as the
//! editor shows them.

use anyhow::Result;
use clap::Args;
use serde::Serialize;
use vodsmith_api::{AuthorParam, RoleName, RoleSetting, TrackRolesParams, TrackRolesResult};

use super::{Common, WriteOpts, live, print_json, report_written};

#[derive(Args)]
pub struct RolesArgs {
    /// The recording: asset id (`a1`), path or file name. Default: all of
    /// them (required with --set when the project has several).
    pub asset: Option<String>,
    /// Give audio track N a role: `3=mic`. Roles: mix, mic, game, music,
    /// other, unused. Repeat for several tracks; the others are unchanged.
    #[arg(long = "set", value_name = "TRACK=ROLE", value_parser = parse_setting)]
    pub set: Vec<RoleSetting>,
    /// Also make these roles the default for recordings with the same audio
    /// layout.
    #[arg(long, requires = "set")]
    pub remember: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

fn parse_setting(s: &str) -> Result<RoleSetting, String> {
    let (track, role) = s
        .split_once('=')
        .ok_or_else(|| format!("expected TRACK=ROLE, e.g. 3=mic, got {s:?}"))?;
    let track: u32 = track
        .trim()
        .parse()
        .ok()
        .filter(|t| *t >= 1)
        .ok_or_else(|| format!("track {track:?} must be a number from 1"))?;
    let role = match role.trim().to_lowercase().as_str() {
        "mix" => RoleName::Mix,
        "mic" => RoleName::Mic,
        "game" => RoleName::Game,
        "music" => RoleName::Music,
        "other" => RoleName::Other,
        "unused" => RoleName::Unused,
        other => {
            return Err(format!(
                "unknown role {other:?} (expected one of: mix, mic, game, music, other, unused)"
            ));
        }
    };
    Ok(RoleSetting { track, role })
}

#[derive(Serialize)]
struct Out<'a> {
    revision: u64,
    #[serde(flatten)]
    result: &'a TrackRolesResult,
}

fn role_text(r: RoleName) -> &'static str {
    match r {
        RoleName::Mix => "mix",
        RoleName::Mic => "mic",
        RoleName::Game => "game",
        RoleName::Music => "music",
        RoleName::Other => "other",
        RoleName::Unused => "unused",
    }
}

pub fn run(args: RolesArgs, common: &Common) -> Result<()> {
    let changing = !args.set.is_empty();
    let api = if changing {
        live::Api::connect_writable(common)?
    } else {
        live::Api::connect(common)?
    };
    let params = TrackRolesParams {
        asset: args.asset,
        set: args.set,
        remember: args.remember,
        author: Some(if args.write.agent {
            AuthorParam::Agent
        } else {
            AuthorParam::User
        }),
        expected_revision: args.write.expected_revision,
    };
    let (revision, out): (u64, TrackRolesResult) =
        api.post_typed("/v1/track_roles", &params, true)?;
    if common.json {
        return print_json(&Out {
            revision,
            result: &out,
        });
    }
    for a in &out.assets {
        println!("{}  {}", a.asset, a.path);
        for t in &a.tracks {
            println!(
                "  track {}: {}  {}",
                t.track,
                role_text(t.role),
                t.title.as_deref().unwrap_or("(untitled)")
            );
        }
    }
    for w in &out.warnings {
        eprintln!("warning: {w}");
    }
    if out.remembered {
        println!("saved as the default for recordings with this audio layout");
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
