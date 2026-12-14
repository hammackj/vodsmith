//! What an export does around the render: the Export
//! dialog, the render queue and `vodsmith render` all go through here, so a
//! video gets the same companions however it was rendered.
//!
//! [`begin`] checks the request and the media, starts the render and builds
//! the captions; [`Begun::finish`] waits for it and, if it worked, moves the
//! series counter on and writes the captions, chapters and description
//! beside the video (a failed or cancelled render leaves the previous ones).
//! A whole outro also becomes the outro's current render, the file its videos
//! use.
//! Problems with a companion are warnings, never a reason to fail the export.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Instant;

use anyhow::Result;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::Project;
use vodsmith_core::time::Range;
use vodsmith_engine::{EngineError, RenderJob, RenderResult};

use crate::export::{self, CaptionsOut, ExportRequest, PendingCaptions};
use crate::text_outputs::{self, TextOutputs};

/// A render that was started, with what was written before it.
pub struct Begun {
    pub job: RenderJob,
    pub out: PathBuf,
    pub started: Instant,
    /// Whether loudness normalisation runs (the remux step takes longer).
    pub normalize: bool,
    /// Built at the start, written beside the video when it succeeds.
    captions: Option<PendingCaptions>,
    /// The project's metadata warnings and anything not written.
    pub warnings: Vec<String>,
    project: Arc<Project>,
    project_dir: PathBuf,
    range: Option<Range>,
    /// Remembered when it works (queue it again the same way).
    request: crate::render_queue::QueuedRequest,
}

impl Begun {
    /// This render as the agent's `render_status` shows it.
    pub fn status(
        &self,
        kind: &str,
        entry: Option<String>,
        label: String,
    ) -> vodsmith_media::render_status::ActiveRender {
        let p = self.job.progress();
        let stage = match p.stage {
            vodsmith_engine::RenderStage::Preparing => "loading media",
            vodsmith_engine::RenderStage::WaitingForGpu => "waiting for the GPU encoder",
            vodsmith_engine::RenderStage::Encoding => "encoding",
            vodsmith_engine::RenderStage::Remuxing if self.normalize => "normalizing, writing AAC",
            vodsmith_engine::RenderStage::Remuxing => "writing AAC",
            vodsmith_engine::RenderStage::Done => "finishing",
        };
        let now = vodsmith_media::render_status::now();
        vodsmith_media::render_status::ActiveRender {
            kind: kind.into(),
            entry,
            label,
            out: self.out.clone(),
            stage: stage.into(),
            fraction: p.fraction(),
            started: now.saturating_sub(self.started.elapsed().as_secs()),
        }
    }
}

/// How a render ended.
pub struct Finished {
    pub result: std::result::Result<RenderResult, EngineError>,
    /// The chapters and description, when the render succeeded and they were
    /// written.
    pub text: Option<TextOutputs>,
    /// Everything said along the way (metadata, captions, chapters).
    pub warnings: Vec<String>,
    pub captions: Option<CaptionsOut>,
    pub out: PathBuf,
    pub started: Instant,
    /// Copying a whole outro's render over its `outro.mp4` (off the caller's
    /// thread: the editor calls [`Begun::finish`] from the UI). The result is
    /// that file.
    pub outro: Option<JoinHandle<Result<PathBuf, String>>>,
}

/// Checks `req` against `project` (a snapshot: later edits do not reach the
/// render), starts the render and builds the captions.
pub fn begin(project: Arc<Project>, paths: &ProjectPaths, req: &ExportRequest) -> Result<Begun> {
    let mut warnings: Vec<String> = export::metadata_warnings(&project)
        .into_iter()
        .map(|w| format!("metadata: {w}"))
        .collect();
    let job = export::start(project.clone(), paths, req)?;
    // The video's Nox card moves to Processing.
    vodsmith_api::hooks::stage(paths.root(), vodsmith_api::hooks::Stage::Processing);
    let captions = match export::prepare_captions(&project, paths, req) {
        Ok(c) => c,
        Err(e) => {
            warnings.push(format!("captions not written: {e:#}"));
            None
        }
    };
    Ok(Begun {
        job,
        out: req.out.clone(),
        started: Instant::now(),
        normalize: req.loudness.is_some(),
        captions,
        warnings,
        project,
        project_dir: paths.root().to_path_buf(),
        range: req.range,
        request: crate::render_queue::QueuedRequest::from_request(req, false),
    })
}

impl Begun {
    /// Waits for the render (at once when `job.is_finished()`), then, if it
    /// worked, moves the series counter on and writes the chapters and
    /// description beside the video.
    pub fn finish(self) -> Finished {
        let Begun {
            job,
            out,
            started,
            captions,
            mut warnings,
            project,
            project_dir,
            range,
            request,
            ..
        } = self;
        let result = job.wait();
        let mut text = None;
        let mut outro = None;
        let mut written_captions = None;
        if let Ok(r) = &result {
            if let Some(c) = captions {
                match c.write() {
                    Ok(c) => written_captions = Some(c),
                    Err(e) => warnings.push(format!("captions not saved: {e:#}")),
                }
            }
            if range.is_none() && vodsmith_media::outro::is_outro_project(&project_dir) {
                outro = Some(update_outro(project_dir.clone(), r.output.clone()));
            }
            export::record_episode_done(&project_dir, &project.metadata);
            crate::render_queue::record_export(&project, &project_dir, request);
            let defaults =
                vodsmith_media::library::description_defaults(&project_dir, &project.metadata);
            match text_outputs::write(&project, text_outputs::dir_of(&r.output), range, &defaults) {
                Ok(t) => {
                    warnings.extend(t.warnings.iter().map(|w| format!("chapters: {w}")));
                    text = Some(t);
                }
                Err(e) => warnings.push(format!("chapters and description not written: {e:#}")),
            }
            // A range exported into the project folder: its description.md
            // there is the range's (matching chapters.txt and the video), so
            // the whole video's copy must not replace it.
            if text_outputs::range_export_shares_project_copy(
                text_outputs::dir_of(&r.output),
                &project_dir,
                range,
            ) {
                warnings.push(
                    "chapters: the export is in the project folder, so its description.md \
                     describes the exported range, not the whole video"
                        .into(),
                );
            } else if let Err(e) =
                text_outputs::write_project_copy(&project, &project_dir, &defaults)
            {
                warnings.push(format!("description not copied into the project: {e:#}"));
            }
        }
        let finished = Finished {
            result,
            text,
            warnings,
            captions: written_captions,
            out,
            started,
            outro,
        };
        // An export comment on the video's Nox card.
        if finished.result.is_ok() {
            vodsmith_api::hooks::exported(&project_dir, || finished.nox_comment());
        }
        finished
    }
}

/// Makes `rendered` the current render of the outro project in
/// `project_dir`, as the outro page's Render… does, and says so on the
/// desktop when that fails (the editor has no toast for it by then).
fn update_outro(project_dir: PathBuf, rendered: PathBuf) -> JoinHandle<Result<PathBuf, String>> {
    std::thread::spawn(move || {
        let result = vodsmith_media::outro::use_as_current(&project_dir, &rendered, None)
            .map_err(|e| e.to_string());
        if let Err(e) = &result {
            tracing::warn!("outro not updated: {e}");
            export::notify("Outro not updated", e);
        }
        result
    })
}

impl Finished {
    /// The one line a finished export is reported with: where, how long,
    /// how fast, the encoder, the loudness and what was written beside it.
    pub fn summary(&self) -> String {
        let r = match &self.result {
            Ok(r) => r,
            Err(EngineError::Cancelled) => return "Export cancelled".into(),
            Err(e) => return format!("Export failed: {e}"),
        };
        let mut text = format!(
            "Exported {} in {:.0} s ({:.1}x real time, {})",
            self.out.display(),
            self.started.elapsed().as_secs_f64(),
            r.realtime_factor,
            r.encoder
        );
        if let Some(l) = &r.loudness {
            text.push_str(&format!(
                "; loudness {:.1} LUFS, gain {:+.1} dB{}",
                l.measured_lufs,
                l.gain_db,
                if l.limiter_used { " + limiter" } else { "" }
            ));
            if let (Some(lufs), Some(tp)) = (l.output_lufs, l.output_true_peak_db) {
                text.push_str(&format!(" -> {lufs:.1} LUFS, {tp:.1} dBTP"));
            }
        }
        if let Some(n) = &r.loudness_note {
            text.push_str(&format!("; {n}"));
        }
        if let Some(c) = &self.captions {
            text.push_str(&format!(
                "; captions {} ({} lines)",
                c.path.display(),
                c.count
            ));
        }
        if let Some(t) = &self.text {
            text.push_str(&format!("; {}", t.summary()));
        }
        if self.outro.is_some() {
            text.push_str("; it is now the outro the videos use");
        }
        text
    }

    /// Waits for the outro update, if there is one: its `outro.mp4`, or why
    /// it was not replaced.
    pub fn wait_outro(&mut self) -> Option<Result<PathBuf, String>> {
        let h = self.outro.take()?;
        Some(
            h.join()
                .unwrap_or_else(|_| Err("the outro update panicked".into())),
        )
    }

    /// The comment an export leaves on the video's Nox card: what was made,
    /// and the description and chapters ready to paste into YouTube.
    pub fn nox_comment(&self) -> String {
        let mut text = format!("**Exported** {}", self.summary());
        if let Ok(r) = &self.result {
            let desc = text_outputs::dir_of(&r.output).join("description.md");
            if let Ok(d) = std::fs::read_to_string(&desc)
                && !d.trim().is_empty()
            {
                text.push_str("\n\n**Description and chapters**\n\n");
                text.push_str(d.trim());
            }
        }
        text
    }

    /// The desktop notification for it (none for a cancelled render).
    pub fn notify(&self) {
        match &self.result {
            Ok(_) => export::notify("Export finished", &self.out.display().to_string()),
            Err(EngineError::Cancelled) => {}
            Err(e) => export::notify("Export failed", &e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_or_cancelled_render_says_so() {
        let f = |result| Finished {
            result,
            text: None,
            warnings: Vec::new(),
            captions: None,
            out: PathBuf::from("/x/a.mp4"),
            started: Instant::now(),
            outro: None,
        };
        assert_eq!(f(Err(EngineError::Cancelled)).summary(), "Export cancelled");
        assert!(
            f(Err(EngineError::Render("boom".into())))
                .summary()
                .starts_with("Export failed: ")
        );
    }
}
