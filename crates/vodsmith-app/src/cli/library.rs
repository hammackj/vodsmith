//! `vodsmith library [--set DIR] [--exports DIR | --exports-in-project]
//! [--preset NAME] [--json]`: show or set the folder that holds the series
//! library, the folder exports go to and the default
//! export preset. The settings live in the user
//! config (`$VODSMITH_CONFIG_DIR/settings.json`), not in any project.

use std::path::PathBuf;

use anyhow::Result;
use clap::Args;
use serde::Serialize;
use vodsmith_media::library;
use vodsmith_media::series::SeriesList;

use super::{Common, print_json};

#[derive(Args)]
pub struct LibraryArgs {
    /// Use this folder as the library from now on. The folder is not
    /// created or moved; series folders already in it are used as they are.
    #[arg(long, value_name = "DIR")]
    pub set: Option<PathBuf>,
    /// Export to this folder from now on, a subfolder per video
    /// (`DIR/nome-07/nome-07.mp4`, with its captions, chapters,
    /// thumbnails and shorts). Created by the first export.
    #[arg(long, value_name = "DIR", conflicts_with = "exports_in_project")]
    pub exports: Option<PathBuf>,
    /// Export into each project's `.vodsmith/exports` again (the default).
    #[arg(long)]
    pub exports_in_project: bool,
    /// The export preset new exports start from (Export dialog, render
    /// queue, `vodsmith render`); an empty value goes back to the first.
    #[arg(long, value_name = "NAME")]
    pub preset: Option<String>,
}

#[derive(Serialize)]
struct LibraryOut {
    library_dir: String,
    exists: bool,
    series: usize,
    /// `null`: each project's `.vodsmith/exports`.
    exports_dir: Option<String>,
    /// The preset new exports start from.
    default_preset: String,
}

pub fn run(args: LibraryArgs, common: &Common) -> Result<()> {
    if let Some(dir) = &args.set {
        library::set_library_root(dir).map_err(|e| match e {
            vodsmith_media::MediaError::Invalid(m) => super::bad_request(m),
            e => e.into(),
        })?;
    }
    if args.exports.is_some() || args.exports_in_project {
        library::set_exports_root(args.exports.as_deref()).map_err(|e| match e {
            vodsmith_media::MediaError::Invalid(m) => super::bad_request(m),
            e => e.into(),
        })?;
    }
    if let Some(name) = args.preset.as_deref().map(str::trim) {
        if !name.is_empty()
            && !crate::export::all_from_config()
                .iter()
                .any(|p| p.name == name)
        {
            let names: Vec<String> = crate::export::all_from_config()
                .into_iter()
                .map(|p| p.name)
                .collect();
            return Err(super::bad_request(format!(
                "unknown preset `{name}`; available: {}",
                names.join(", ")
            )));
        }
        library::set_default_preset(Some(name))?;
    }
    let list = SeriesList::load_default()?;
    let root = list.root().map(PathBuf::from).unwrap_or_default();
    let out = LibraryOut {
        exists: root.is_dir(),
        library_dir: root.display().to_string(),
        series: list.series.len(),
        exports_dir: library::exports_root().map(|d| d.display().to_string()),
        default_preset: crate::export::default_preset().name,
    };
    if common.json {
        return print_json(&out);
    }
    println!("{}", out.library_dir);
    if !out.exists {
        println!("(the folder does not exist yet; adding a series creates it)");
    } else {
        println!("{} series", out.series);
    }
    match &out.exports_dir {
        Some(d) => println!("exports go to {d}"),
        None => println!("exports go into each project's .vodsmith/exports"),
    }
    println!("default export preset {}", out.default_preset);
    Ok(())
}
