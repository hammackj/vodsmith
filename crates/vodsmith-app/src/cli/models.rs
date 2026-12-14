//! `vodsmith models`: list and download the whisper models (decision 0004).

use anyhow::{Context, Result, anyhow};
use clap::Subcommand;
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use serde::Serialize;
use vodsmith_media::models;

use super::{Common, print_json};

#[derive(Subcommand)]
pub enum ModelsCmd {
    /// List the known models and whether they are installed.
    List,
    /// Download a model (resumable, SHA-256 verified) into the models
    /// directory (`$VODSMITH_MODELS_DIR`, else `~/.local/share/vodsmith/models`).
    Download {
        /// `tiny.en`, `small.en`, `medium.en` (default model) or `large-v3-turbo`.
        name: String,
    },
}

#[derive(Serialize)]
struct ModelOut {
    name: &'static str,
    size_bytes: u64,
    installed: bool,
    path: Option<String>,
    default: bool,
}

pub fn run(cmd: ModelsCmd, common: &Common) -> Result<()> {
    match cmd {
        ModelsCmd::List => list(common),
        ModelsCmd::Download { name } => download(&name, common),
    }
}

fn list(common: &Common) -> Result<()> {
    let rows: Vec<ModelOut> = models::MODELS
        .iter()
        .map(|m| {
            let path = models::installed_path(m.name).ok().flatten();
            ModelOut {
                name: m.name,
                size_bytes: m.size,
                installed: path.is_some(),
                path: path.map(|p| p.display().to_string()),
                default: m.name == models::DEFAULT_MODEL,
            }
        })
        .collect();
    if common.json {
        return print_json(&rows);
    }
    for r in &rows {
        println!(
            "{:<16} {:>7.0} MB  {}{}",
            r.name,
            r.size_bytes as f64 / 1e6,
            if r.installed {
                "installed"
            } else {
                "not installed"
            },
            if r.default { "  (default)" } else { "" }
        );
    }
    Ok(())
}

fn download(name: &str, common: &Common) -> Result<()> {
    let dir = models::models_dir().ok_or_else(|| anyhow!("cannot find the models directory"))?;
    let bar = ProgressBar::new(1000).with_style(
        ProgressStyle::with_template("{prefix:<16} {bar:30} {percent:>3}%")
            .expect("valid template")
            .progress_chars("=> "),
    );
    bar.set_prefix(name.to_string());
    if common.json {
        bar.set_draw_target(ProgressDrawTarget::hidden());
    }
    let path = models::download(name, &dir, &|| false, &|f| {
        bar.set_position((f * 1000.0) as u64);
    })
    .with_context(|| format!("cannot download model '{name}'"))?;
    bar.finish_and_clear();
    if common.json {
        return print_json(&serde_json::json!({ "name": name, "path": path }));
    }
    println!("{name}: {}", path.display());
    Ok(())
}
