//! Rendering an outro project to its current `outro.mp4`: what the
//! outro page's Render…, `vodsmith outro render` and the agent's
//! `render_outro` do. The 4K CRF preset at the project's size,
//! into the outro's `renders/`, then made the current render.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};
use vodsmith_core::io::ProjectPaths;
use vodsmith_engine::{EncoderPolicy, RenderJob};
use vodsmith_media::outro;

use crate::export::{self, ExportRequest};

/// The preset outros render with.
pub const PRESET: &str = "2160p60-h264-crf15";

/// A started outro render.
pub struct Started {
    pub job: RenderJob,
    /// The dated render (`renders/outro-<date>.mp4`).
    pub out: PathBuf,
    project_dir: PathBuf,
}

/// Checks the outro project in `project_dir` (its audio must have editing
/// copies, or the music renders silent) and starts the render.
pub fn start(project_dir: &Path) -> Result<Started> {
    let session = vodsmith_core::session::ProjectSession::open_read_only(project_dir)
        .with_context(|| format!("cannot read {}", project_dir.display()))?;
    let paths = ProjectPaths::new(project_dir);
    if !outro::is_outro_project(paths.root()) {
        bail!(
            "{} is not an outro project (make one with `vodsmith outro new`)",
            paths.root().display()
        );
    }
    let silent: Vec<String> = vodsmith_media::ingest::missing_media(session.project(), &paths)
        .into_iter()
        .filter(|m| m.audio)
        .map(|m| m.path.display().to_string())
        .collect();
    if !silent.is_empty() {
        bail!(
            "the audio of {} is not prepared yet (no editing copy): open the outro in the \
             editor, or run `vodsmith proxies -p {}`, then render",
            silent.join(", "),
            paths.root().display()
        );
    }
    let project = std::sync::Arc::new(session.project().clone());
    let mut preset = export::all_from_config()
        .into_iter()
        .find(|p| p.name == PRESET)
        .context("the 4K CRF preset is missing")?;
    preset.width = project.settings.width;
    preset.height = project.settings.height;
    let out = outro::render_path(paths.root());
    let req = ExportRequest {
        preset,
        out: out.clone(),
        range: None,
        loudness: None,
        policy: EncoderPolicy::Auto,
        captions: false,
    };
    let job = export::start(project, &paths, &req)?;
    Ok(Started {
        job,
        out,
        project_dir: project_dir.to_path_buf(),
    })
}

impl Started {
    /// Waits for the render and makes it the outro's current render (and
    /// copies it to `copy_to`). Returns the current file.
    pub fn finish(self, copy_to: Option<&Path>) -> Result<PathBuf> {
        self.job.wait().context("the outro render failed")?;
        outro::use_as_current(&self.project_dir, &self.out, copy_to)
            .map_err(|e| anyhow::anyhow!(e.to_string()))
    }
}

/// The agent's `render_outro`: renders and waits, reporting
/// progress.
pub fn api_hook() -> vodsmith_api::OutroRenderHook {
    std::sync::Arc::new(
        |project_dir: &Path, progress: &dyn Fn(f32), stop: &AtomicBool| {
            let started = start(project_dir).map_err(|e| format!("{e:#}"))?;
            while !started.job.is_finished() {
                if stop.load(Ordering::Relaxed) {
                    // The partial file is removed; the current outro stays.
                    started.job.cancel();
                }
                progress(started.job.progress().fraction() as f32);
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            started.finish(None).map_err(|e| format!("{e:#}"))
        },
    )
}
