//! Edit > Text and outro > "Credit roll from members…":
//! pick YouTube's "Your members" export, keep a copy in the series,
//! build the roll and draw its frames in the background, then put it on the
//! timeline. The work is `vodsmith_media::outro::members_command`, shared
//! with the CLI and the agent.
//!
//! With a credit roll already in the episode only that roll changes (its
//! window, length and look stay): the footage, music and every other edit
//! are left alone, and the change is one undo step. Without one, a roll of
//! `outro::SECS` is added at the playhead on a free overlay track.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};

use egui::{Context, vec2};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::Project;
use vodsmith_core::time::Ns;
use vodsmith_media::outro::{self, RollReport};

use super::widgets;

struct Job {
    rx: Receiver<Result<(EditCommand, RollReport), String>>,
    /// Frames drawn so far, in thousandths.
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
}

/// What the build produced for the app.
pub struct Outcome {
    pub command: Option<EditCommand>,
    /// `(text, is_error)`
    pub toasts: Vec<(String, bool)>,
}

#[derive(Default)]
pub struct CreditRoll {
    picker: Option<Receiver<Option<PathBuf>>>,
    job: Option<Job>,
    /// Kept between the pick and the build.
    pending: Option<Pending>,
}

/// Everything the build needs, taken when the action is chosen.
struct Pending {
    project: Project,
    paths: ProjectPaths,
    keep_dir: Option<PathBuf>,
    playhead: Ns,
}

impl CreditRoll {
    pub fn busy(&self) -> bool {
        self.picker.is_some() || self.job.is_some()
    }

    /// Asks for the export (a file dialog on a worker thread).
    pub fn start(
        &mut self,
        ctx: &Context,
        project: &Project,
        paths: &ProjectPaths,
        keep_dir: Option<PathBuf>,
        playhead: Ns,
    ) {
        if self.busy() {
            return;
        }
        self.prepare(project, paths, keep_dir, playhead);
        let (tx, rx) = channel();
        self.picker = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Choose the \"Your members\" export")
                .add_filter("CSV", &["csv"])
                .pick_file();
            let _ = tx.send(picked);
            ctx.request_repaint();
        });
    }

    /// Takes what the build needs from the episode now (the dialog may stay
    /// open while it changes).
    pub fn prepare(
        &mut self,
        project: &Project,
        paths: &ProjectPaths,
        keep_dir: Option<PathBuf>,
        playhead: Ns,
    ) {
        self.pending = Some(Pending {
            project: project.clone(),
            paths: paths.clone(),
            keep_dir,
            playhead,
        });
    }

    /// Builds from `csv` (the file dialog's answer, or a test's file).
    pub fn build(&mut self, ctx: &Context, csv: PathBuf) {
        let Some(p) = self.pending.take() else {
            return;
        };
        let (tx, rx) = channel();
        let progress = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (prog, stop, ctx2) = (progress.clone(), cancel.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = outro::members_command(
                &p.project,
                &p.paths,
                p.keep_dir.as_deref(),
                &csv,
                p.playhead,
                &|f| prog.store((f * 1000.0) as u32, Ordering::Relaxed),
                &stop,
            )
            .map_err(|e| e.to_string());
            let _ = tx.send(result);
            ctx2.request_repaint();
        });
        self.job = Some(Job {
            rx,
            progress,
            cancel,
        });
    }

    /// Per frame: the file dialog's answer, the progress window, and the
    /// finished build.
    pub fn update(&mut self, ctx: &Context) -> Option<Outcome> {
        if let Some(rx) = &self.picker
            && let Ok(picked) = rx.try_recv()
        {
            self.picker = None;
            match picked {
                Some(csv) => self.build(ctx, csv),
                None => self.pending = None,
            }
        }
        let job = self.job.as_ref()?;
        let finished = match job.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Some(Err("the credit roll build stopped unexpectedly".into()))
            }
        };
        let Some(result) = finished else {
            let frac = job.progress.load(Ordering::Relaxed) as f32 / 1000.0;
            let mut cancel = false;
            egui::Window::new("Credit roll")
                .id(egui::Id::NULL.with("credit_roll_progress"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.label("Drawing the credit roll\u{2026}");
                    ui.add(egui::ProgressBar::new(frac).show_percentage());
                    cancel = widgets::button(ui, "Cancel").clicked();
                });
            if cancel {
                job.cancel.store(true, Ordering::Relaxed);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return None;
        };
        self.job = None;
        let mut toasts = Vec::new();
        match result {
            Ok((command, report)) => {
                toasts.extend(
                    report
                        .warnings
                        .iter()
                        .map(|w| (format!("Credit roll: {w}"), true)),
                );
                let tiers: Vec<String> = report
                    .tiers
                    .iter()
                    .map(|(t, n)| format!("{n} {t}"))
                    .collect();
                toasts.push((
                    format!(
                        "Credit roll: {} members ({}), {:.1} s per name",
                        report.members,
                        tiers.join(", "),
                        report.name_secs
                    ),
                    false,
                ));
                Some(Outcome {
                    command: Some(command),
                    toasts,
                })
            }
            Err(e) => {
                let cancelled = e.contains("cancelled");
                toasts.push((
                    if cancelled {
                        "Credit roll cancelled".to_string()
                    } else {
                        format!("Credit roll: {e}")
                    },
                    !cancelled,
                ));
                Some(Outcome {
                    command: None,
                    toasts,
                })
            }
        }
    }
}
