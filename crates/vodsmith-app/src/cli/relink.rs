//! Offline media: `vodsmith media status`, `vodsmith media folders`
//! and `vodsmith relink`.
//!
//! The checks and the search are `vodsmith_media::relink`. `relink` plans from
//! the project (the running editor's, through its API, or the file's), then
//! runs one `Batch` of `RelinkAsset` as the user (or `--agent`): one undo step.

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Subcommand};
use serde::Serialize;
use vodsmith_core::model::Author;
use vodsmith_media::relink::{
    MediaFolders, MediaState, RelinkPlan, RelinkRequest, configured_dirs, plan_request,
};

use super::{Common, WriteOpts, bad_request, live, print_json, project};

#[derive(Subcommand)]
pub enum MediaCmd {
    /// Which recordings are online, offline (original missing, proxies
    /// present) or missing.
    Status,
    /// Show or set the folders searched for moved recordings (the
    /// `media_search_dirs` user setting; default: the XDG Videos folder, if
    /// there is one).
    Folders(FoldersArgs),
}

#[derive(Args)]
pub struct FoldersArgs {
    /// Replace the list with these folders (repeatable).
    #[arg(long = "set", value_name = "DIR")]
    pub set: Vec<PathBuf>,
    /// Search no folders at all (not even the default).
    #[arg(long, conflicts_with = "set")]
    pub none: bool,
    /// Forget the setting: back to the default.
    #[arg(long, conflicts_with_all = ["set", "none"])]
    pub reset: bool,
}

#[derive(Args)]
pub struct RelinkArgs {
    /// Recording to relink (`a1`); give it with PATH. Without both, every
    /// offline recording is searched for.
    #[arg(requires = "path")]
    pub asset: Option<String>,
    /// The file the recording now lives at.
    pub path: Option<PathBuf>,
    /// Search this folder (or the folder of this file) first for the other
    /// offline recordings (repeatable); the media folders follow. With ASSET
    /// and PATH, only the named recording is relinked unless this is given.
    #[arg(long = "search", value_name = "DIR")]
    pub search: Vec<PathBuf>,
    /// Show what would be relinked and change nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Accept a file whose content key differs, or that cannot be verified.
    #[arg(long)]
    pub force: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

pub fn run_media(cmd: MediaCmd, common: &Common) -> Result<()> {
    match cmd {
        MediaCmd::Status => status(common),
        MediaCmd::Folders(a) => folders(a, common),
    }
}

fn status(common: &Common) -> Result<()> {
    let api = live::Api::connect(common)?;
    let (_, st) = api.get::<vodsmith_api::MediaStatus>("/v1/media/status", &())?;
    if common.json {
        return print_json(&st);
    }
    if st.assets.is_empty() {
        println!("no recordings in the project");
        return Ok(());
    }
    for a in &st.assets {
        let note = match a.state {
            MediaState::Online => "",
            MediaState::Offline => " (plays from proxies)",
            MediaState::Missing => " (no proxies either)",
        };
        println!(
            "{}  {:<7} {}{note}",
            a.asset,
            a.state.label(),
            a.path.display()
        );
    }
    if st.offline > 0 {
        println!(
            "{} recording(s) not online; `vodsmith relink` searches for them",
            st.offline
        );
    }
    Ok(())
}

#[derive(Serialize)]
struct FoldersOut {
    /// What is searched.
    dirs: Vec<String>,
    /// True when the user set them; false for the default.
    configured: bool,
}

fn folders(a: FoldersArgs, common: &Common) -> Result<()> {
    let path = MediaFolders::default_path()
        .ok_or_else(|| anyhow::anyhow!("no user config folder to keep the setting in"))?;
    let mut f = MediaFolders::load(&path)?;
    if a.reset || a.none || !a.set.is_empty() {
        f.media_search_dirs = if a.reset {
            None
        } else if a.none {
            Some(Vec::new())
        } else {
            Some(a.set)
        };
        f.save(&path)?;
    }
    let out = FoldersOut {
        dirs: f.dirs().iter().map(|d| d.display().to_string()).collect(),
        configured: f.media_search_dirs.is_some(),
    };
    if common.json {
        return print_json(&out);
    }
    if out.dirs.is_empty() {
        println!("no media folders are searched");
    }
    for d in &out.dirs {
        println!("{d}");
    }
    if !out.configured && !out.dirs.is_empty() {
        println!("(default; set with `vodsmith media folders --set DIR`)");
    }
    Ok(())
}

#[derive(Serialize)]
struct RelinkOut {
    applied: bool,
    dry_run: bool,
    #[serde(flatten)]
    plan: RelinkPlan,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<String>,
}

pub fn run(args: RelinkArgs, common: &Common) -> Result<()> {
    let req = RelinkRequest {
        asset: args
            .asset
            .as_deref()
            .map(|a| {
                a.parse()
                    .map_err(|e| bad_request(format!("asset {a:?}: {e}")))
            })
            .transpose()?,
        path: args.path.clone(),
        search: args.search.clone(),
        force: args.force,
    };
    let configured = configured_dirs();
    let author = if args.write.agent {
        Author::Agent
    } else {
        Author::User
    };
    let plan_for = |p: &vodsmith_core::model::Project| {
        plan_request(p, &req, &configured).map_err(|e| bad_request(e.to_string()))
    };
    let mut out;
    if let Some(api) = live::Api::running(common)? {
        let plan = plan_for(&api.project()?.project)?;
        out = RelinkOut {
            applied: false,
            dry_run: args.dry_run,
            revision: None,
            summary: None,
            plan,
        };
        if !args.dry_run
            && let Some(cmd) = out.plan.command()
        {
            let (rev, w) =
                api.edit_forced(cmd, author, args.write.expected_revision, args.force)?;
            out.applied = true;
            out.revision = Some(rev);
            out.summary = Some(w.summary);
        }
    } else {
        let mut s = project::open(common.project.as_deref())?;
        let plan = plan_for(s.project())?;
        out = RelinkOut {
            applied: false,
            dry_run: args.dry_run,
            revision: None,
            summary: None,
            plan,
        };
        if !args.dry_run
            && let Some(cmd) = out.plan.command()
        {
            let o = s.execute(cmd, author, None, args.write.expected_revision)?;
            out.applied = true;
            out.revision = Some(o.revision);
            out.summary = Some(o.summary);
        }
    }
    let nothing_found = out.plan.matches.is_empty()
        && (!out.plan.refused.is_empty() || !out.plan.unmatched.is_empty());
    if nothing_found && !args.dry_run {
        // Everything asked for was refused or not found: a failure for
        // scripts, with the reasons in the one error.
        let mut msg = String::from("no recording was relinked");
        for r in &out.plan.refused {
            msg += &format!(
                "\n  refused {}: {}: {}",
                r.asset,
                r.path.display(),
                r.reason
            );
        }
        for a in &out.plan.unmatched {
            msg += &format!("\n  not found: {a}");
        }
        msg += "\n(use --force only if you are sure it is the same recording)";
        return Err(bad_request(msg));
    }
    if common.json {
        print_json(&out)?;
    } else {
        print_plan(&out);
    }
    Ok(())
}

fn print_plan(o: &RelinkOut) {
    let verb = if o.applied {
        "relinked"
    } else if o.dry_run {
        "would relink"
    } else {
        "nothing to relink"
    };
    for m in &o.plan.matches {
        println!(
            "{verb} {}: {} -> {} ({})",
            m.asset,
            m.old_path.display(),
            m.new_path.display(),
            m.by
        );
    }
    for r in &o.plan.refused {
        println!("refused {}: {}: {}", r.asset, r.path.display(), r.reason);
    }
    for a in &o.plan.unmatched {
        println!("not found: {a}");
    }
    if let Some(rev) = o.revision {
        println!("revision {rev}");
    }
}
