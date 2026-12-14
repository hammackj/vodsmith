//! Quit or close with jobs running.
//!
//! Closing the window, Ctrl+Q, Restart (after an update) and leaving the
//! open episode all go through
//! `VodsmithApp::request_close`. Nothing running: it happens at once. Jobs or
//! an export running: this dialog lists them (the jobs panel's rows) and
//! asks. Unfinished jobs are saved for the next start, so "Quit, resume later" loses
//! nothing but a render in progress.

use egui::{RichText, Ui};
use vodsmith_core::model::Project;
use vodsmith_media::jobs::JobQueue;

use super::app::Leave;
use super::export::BarState;
use super::jobs_panel::{self, Mode};
use super::{theme, widgets};

/// What is being closed.
pub(super) enum CloseReason {
    /// The whole app: window close button, Ctrl+Q.
    Quit,
    /// The whole app, then start the updated AppImage (the update notice's
    /// Restart): the same path as Quit.
    Restart,
    /// The open episode (back to the library, or on to another episode).
    Leave(Leave),
}

impl CloseReason {
    fn verb(&self) -> &'static str {
        match self {
            CloseReason::Quit => "Quit",
            CloseReason::Restart => "Restart",
            CloseReason::Leave(_) => "Close",
        }
    }
}

struct Pending {
    reason: CloseReason,
    /// "Wait" was chosen: closes itself when the queue empties.
    waiting: bool,
}

/// What the dialog decided this frame.
pub(super) enum Decision {
    /// Stay in the editor.
    Cancel,
    /// Go ahead (jobs stop and stay saved; a render is lost).
    Proceed(CloseReason),
}

#[derive(Default)]
pub(super) struct CloseUi {
    pending: Option<Pending>,
    /// The window may close now; set when nothing is running or the user
    /// confirmed. Until then a window close request is cancelled.
    pub allow_quit: bool,
    ctx: Option<egui::Context>,
}

impl CloseUi {
    pub fn is_open(&self) -> bool {
        self.pending.is_some()
    }

    pub fn is_waiting(&self) -> bool {
        self.pending.as_ref().is_some_and(|p| p.waiting)
    }

    pub fn cancel(&mut self) {
        self.pending = None;
    }

    pub fn begin(&mut self, reason: CloseReason) {
        self.pending = Some(Pending {
            reason,
            waiting: false,
        });
    }

    pub fn set_ctx(&mut self, ctx: &egui::Context) {
        self.ctx = Some(ctx.clone());
    }

    pub fn ctx(&self) -> Option<&egui::Context> {
        self.ctx.as_ref()
    }

    /// Draws the dialog. `unfinished`: queued and running jobs; `render`: the
    /// export in progress.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        project: &Project,
        jobs: &JobQueue,
        render: Option<&BarState>,
    ) -> Option<Decision> {
        let pending = self.pending.as_mut()?;
        let unfinished = jobs
            .statuses()
            .iter()
            .filter(|s| !s.state.is_finished())
            .count();
        // Waiting ends by itself.
        if pending.waiting && unfinished == 0 && render.is_none() {
            return self.take(Decision::Proceed);
        }
        let verb = pending.reason.verb();
        let mut quit = false;
        let mut wait = false;
        let mut cancel = false;
        let waiting = pending.waiting;
        let modal = egui::Modal::new(egui::Id::NULL.with("close_dialog")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(
                RichText::new("Jobs are still running")
                    .text_style(theme::heading_style())
                    .color(theme::TEXT),
            );
            ui.add_space(theme::SP_4);
            let n = unfinished;
            let what = match (n, render.is_some()) {
                (0, _) => "An export is in progress.".to_string(),
                (1, _) => "1 background job is not finished.".to_string(),
                _ => format!("{n} background jobs are not finished."),
            };
            ui.label(RichText::new(what).color(theme::TEXT_MUTED));
            if render.is_some() {
                ui.add_space(theme::SP_4);
                ui.label(
                    RichText::new(format!(
                        "The export is not saved: {} loses it.",
                        verb.to_lowercase()
                    ))
                    .color(theme::EV_DEATH),
                );
            }
            ui.add_space(theme::SP_8);
            jobs_panel::list(ui, project, jobs, render, Mode::Unfinished);
            ui.add_space(theme::SP_8);
            if waiting {
                ui.label(
                    RichText::new(format!(
                        "Waiting for the jobs to finish; {} then.",
                        verb.to_lowercase()
                    ))
                    .color(theme::ACCENT),
                );
                ui.add_space(theme::SP_6);
            }
            ui.horizontal(|ui| {
                let label = format!("{verb}, resume later");
                let q = widgets::primary_button(ui, &label, theme::BUTTON_H_PRIMARY);
                if !waiting {
                    q.request_focus();
                }
                quit = q.clicked();
                if !waiting {
                    wait = widgets::button(ui, "Wait").clicked();
                }
                cancel = widgets::button(ui, "Cancel").clicked();
            });
            hint(ui);
        });
        if modal.should_close() {
            cancel = true;
        }
        if cancel {
            return self.take(|_| Decision::Cancel);
        }
        if quit {
            return self.take(Decision::Proceed);
        }
        if wait {
            // A paused queue would never finish.
            jobs.set_paused(false);
            if let Some(p) = self.pending.as_mut() {
                p.waiting = true;
            }
        }
        None
    }

    fn take(&mut self, f: impl FnOnce(CloseReason) -> Decision) -> Option<Decision> {
        self.pending.take().map(|p| f(p.reason))
    }
}

fn hint(ui: &mut Ui) {
    ui.add_space(theme::SP_6);
    ui.label(
        RichText::new("Saved jobs start again the next time the project opens.")
            .color(theme::TEXT_MUTED)
            .size(theme::LABEL_PX),
    );
}
