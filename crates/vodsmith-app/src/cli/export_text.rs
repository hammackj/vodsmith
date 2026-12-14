//! `vodsmith export-text`: the chapters and description files without a render.

use std::path::PathBuf;

use anyhow::Result;
use clap::Args;
use serde::Serialize;
use vodsmith_core::io::ProjectPaths;

use super::{Common, parse_range_opts, print_json, snapshot};
use crate::export;
use crate::text_outputs;

#[derive(Args)]
pub struct ExportTextArgs {
    /// Folder to write into (default: the project's export folder,
    /// `.vodsmith/exports/<name>/`).
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Only chapters from this timeline time on; times are then relative to
    /// it, like `vodsmith render --from`.
    #[arg(long)]
    pub from: Option<String>,
    /// Only chapters before this timeline time (past the end is cut to the
    /// end, with a warning).
    #[arg(long)]
    pub to: Option<String>,
}

#[derive(Serialize)]
struct ExportTextOut {
    chapters: Option<String>,
    chapter_count: usize,
    description: Option<String>,
    /// The copy in the project folder.
    project_description: Option<String>,
    warnings: Vec<String>,
}

pub fn run(args: ExportTextArgs, common: &Common) -> Result<()> {
    // Works while the editor has the project open (read through its API).
    let view = snapshot(common)?;
    let p = &view.project;
    let range = parse_range_opts(p, args.from.as_deref(), args.to.as_deref(), true)?;
    let dir = args.out.clone().unwrap_or_else(|| {
        let paths = ProjectPaths::new(&view.path);
        text_outputs::dir_of(&export::default_output(&paths, &p.metadata)).to_path_buf()
    });
    let defaults = vodsmith_media::library::description_defaults(
        std::path::Path::new(&view.path),
        &p.metadata,
    );
    let done = text_outputs::write(p, &dir, range, &defaults)?;
    let project_copy =
        text_outputs::write_project_copy(p, std::path::Path::new(&view.path), &defaults)?;
    let show = |p: &Option<PathBuf>| p.as_ref().map(|p| p.display().to_string());
    if common.json {
        return print_json(&ExportTextOut {
            chapters: show(&done.chapters),
            chapter_count: done.chapter_count,
            description: show(&done.description),
            project_description: show(&project_copy),
            warnings: done.warnings,
        });
    }
    println!("{}", done.summary());
    if let Some(c) = &project_copy {
        println!("copy in the project: {}", c.display());
    }
    for w in &done.warnings {
        eprintln!("warning: chapters: {w}");
    }
    Ok(())
}
