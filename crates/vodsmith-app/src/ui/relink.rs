//! Offline media: the top-bar banner's state, the Relink dialog and
//! the background search.
//!
//! The state of each recording is a stat-only check (`vodsmith_media::relink`)
//! made when a project opens, when the project changes and when the window
//! regains focus. Playback and editing keep working from proxies; only the
//! jobs that read the original refuse (they share
//! `relink::require_originals`). The search runs on a worker thread because it
//! hashes candidates; the result is applied on the UI thread as one user edit
//! (`Batch` of `RelinkAsset`, one undo step).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use egui::{Align2, RichText, Vec2};
use vodsmith_core::model::{AssetId, Project};
use vodsmith_media::relink::{
    AssetMedia, MediaState, RelinkPlan, RelinkRequest, configured_dirs, media_status, plan_request,
};

use super::session::OpenProject;
use super::{theme, widgets};

/// What a frame of the Relink UI asks the app to do.
#[derive(Default)]
pub struct Output {
    pub toasts: Vec<(String, bool)>,
    /// A relink was applied (the app marks the project saved and repaints).
    pub edited: bool,
}

/// The message of the banner, e.g. `3 recordings are offline`.
pub fn banner_text(n: usize) -> String {
    if n == 1 {
        "1 recording is offline".to_string()
    } else {
        format!("{n} recordings are offline")
    }
}

type Done = Result<RelinkPlan, String>;

pub struct RelinkUi {
    /// Assets that are not online, from the last check.
    offline: Vec<AssetMedia>,
    checked_revision: Option<u64>,
    /// Check again on the next frame (focus regained, project opened).
    stale: bool,
    pub(super) dialog_open: bool,
    /// Folders to search besides the located one: `None` is the user setting
    /// (`media_search_dirs`); tests inject temp folders.
    pub(super) search_dirs: Option<Vec<PathBuf>>,
    /// What the last search found and turned down, shown in the dialog.
    report: Vec<String>,
    busy: bool,
    done_tx: Sender<Done>,
    done_rx: Receiver<Done>,
    pick_tx: Sender<(AssetId, PathBuf)>,
    pick_rx: Receiver<(AssetId, PathBuf)>,
    locating: bool,
}

impl Default for RelinkUi {
    fn default() -> Self {
        let (done_tx, done_rx) = mpsc::channel();
        let (pick_tx, pick_rx) = mpsc::channel();
        RelinkUi {
            offline: Vec::new(),
            checked_revision: None,
            stale: true,
            dialog_open: false,
            search_dirs: None,
            report: Vec::new(),
            busy: false,
            done_tx,
            done_rx,
            pick_tx,
            pick_rx,
            locating: false,
        }
    }
}

impl RelinkUi {
    /// A different project is open (or none): forget everything.
    pub fn reset(&mut self) {
        self.offline.clear();
        self.checked_revision = None;
        self.stale = true;
        self.dialog_open = false;
        self.report.clear();
    }

    /// Recordings that are not online.
    pub fn offline_count(&self) -> usize {
        self.offline.len()
    }

    pub fn offline_ids(&self) -> HashSet<AssetId> {
        self.offline.iter().map(|m| m.asset).collect()
    }

    pub fn open_dialog(&mut self) {
        self.dialog_open = true;
    }

    fn refresh(&mut self, open: &OpenProject) {
        let project = open.doc.snapshot();
        self.offline = media_status(project, open.doc.paths())
            .into_iter()
            .filter(|m| !m.state.is_online())
            .collect();
        self.checked_revision = Some(project.revision);
        self.stale = false;
        if self.offline.is_empty() {
            self.dialog_open = false;
        }
    }

    /// Starts a relink on a worker: `asset` + `path` (the located file, whose
    /// folder is searched for the others) or, with neither, the configured
    /// folders for every offline recording.
    pub(super) fn request(
        &mut self,
        project: &Project,
        asset: Option<AssetId>,
        path: Option<PathBuf>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.report.clear();
        let req = RelinkRequest {
            asset,
            path: path.clone(),
            search: path.into_iter().collect(),
            force: false,
        };
        let dirs = self.search_dirs.clone().unwrap_or_else(configured_dirs);
        let (project, tx) = (project.clone(), self.done_tx.clone());
        std::thread::spawn(move || {
            let r = plan_request(&project, &req, &dirs).map_err(|e| e.to_string());
            let _ = tx.send(r);
        });
    }

    fn locate(&mut self, ctx: &egui::Context, asset: AssetId, name: String) {
        if self.locating {
            return;
        }
        self.locating = true;
        let (tx, ctx) = (self.pick_tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title(format!("Locate {name}"))
                .pick_file();
            if let Some(p) = picked {
                let _ = tx.send((asset, p));
            }
            ctx.request_repaint();
        });
    }

    /// One frame: checks, worker results, the dialog.
    pub fn update(&mut self, ctx: &egui::Context, open: Option<&mut OpenProject>) -> Output {
        let mut out = Output::default();
        let Some(open) = open else {
            return out;
        };
        if ctx.input(|i| {
            i.events
                .iter()
                .any(|e| matches!(e, egui::Event::WindowFocused(true)))
        }) {
            self.stale = true;
        }
        if self.stale || self.checked_revision != Some(open.doc.snapshot().revision) {
            self.refresh(open);
        }

        while let Ok((asset, path)) = self.pick_rx.try_recv() {
            self.locating = false;
            let project = open.doc.snapshot().clone();
            self.request(&project, Some(asset), Some(path));
        }
        while let Ok(done) = self.done_rx.try_recv() {
            self.busy = false;
            self.apply(open, done, &mut out);
        }
        if self.dialog_open {
            self.dialog(ctx, open.doc.snapshot().clone());
        }
        out
    }

    fn apply(&mut self, open: &mut OpenProject, done: Done, out: &mut Output) {
        let plan = match done {
            Ok(p) => p,
            Err(msg) => {
                self.report = vec![msg.clone()];
                out.toasts.push((msg, true));
                return;
            }
        };
        for r in &plan.refused {
            self.report
                .push(format!("Refused {}: {}", r.path.display(), r.reason));
        }
        let project = open.doc.snapshot().clone();
        for id in &plan.unmatched {
            let name = project
                .asset(*id)
                .and_then(|a| a.path.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| id.to_string());
            self.report.push(format!("Not found: {name}"));
        }
        let n = plan.matches.len();
        if let Some(cmd) = plan.command() {
            match open.edit(cmd) {
                Ok(_) => {
                    out.edited = true;
                    out.toasts.push((
                        if n == 1 {
                            "Relinked 1 recording".to_string()
                        } else {
                            format!("Relinked {n} recordings")
                        },
                        false,
                    ));
                    self.stale = true;
                }
                Err(e) => out.toasts.push((e.to_string(), true)),
            }
        } else if plan.refused.is_empty() && plan.unmatched.is_empty() {
            self.report.push("Nothing to relink".to_string());
        }
    }

    fn dialog(&mut self, ctx: &egui::Context, project: std::sync::Arc<Project>) {
        let mut open = true;
        let mut locate: Option<(AssetId, String)> = None;
        let mut search = false;
        let mut close = false;
        egui::Window::new("Relink media")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_min_width(480.0);
                ui.label(
                    RichText::new(
                        "These originals are not where the project expects them. Editing \
                         and playback use the proxies; render needs the originals.",
                    )
                    .color(theme::TEXT_MUTED),
                );
                ui.add_space(theme::SP_8);
                for m in &self.offline {
                    let name = m.path.file_name().map_or_else(
                        || m.path.display().to_string(),
                        |n| n.to_string_lossy().into(),
                    );
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(&name).color(theme::TEXT));
                            ui.label(
                                RichText::new(format!(
                                    "{} · {}",
                                    state_text(m.state),
                                    m.path.display()
                                ))
                                .size(theme::LABEL_PX)
                                .color(theme::TEXT_MUTED),
                            );
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let enabled = !self.busy && !self.locating;
                            if ui
                                .add_enabled_ui(enabled, |ui| widgets::button(ui, "Locate…"))
                                .inner
                                .on_hover_text(format!("Pick the file for {name}"))
                                .clicked()
                            {
                                locate = Some((m.asset, name.clone()));
                            }
                        });
                    });
                    ui.add_space(theme::SP_4);
                }
                ui.add_space(theme::SP_8);
                let dirs = self.search_dirs.clone().unwrap_or_else(configured_dirs);
                ui.label(
                    RichText::new(if dirs.is_empty() {
                        "No media folders are set (vodsmith media folders --set DIR).".to_string()
                    } else {
                        format!(
                            "Searches: {}",
                            dirs.iter()
                                .map(|d| d.display().to_string())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    })
                    .size(theme::LABEL_PX)
                    .color(theme::TEXT_MUTED),
                );
                for line in &self.report {
                    ui.label(RichText::new(line).color(theme::EV_LEVEL));
                }
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!self.busy, |ui| {
                        if widgets::primary_button(ui, "Search folders", theme::BUTTON_H_PRIMARY)
                            .clicked()
                        {
                            search = true;
                        }
                    });
                    if widgets::button(ui, "Close").clicked() {
                        close = true;
                    }
                    if self.busy {
                        ui.spinner();
                        ui.label(RichText::new("Searching…").color(theme::TEXT_MUTED));
                    }
                });
            });
        if let Some((asset, name)) = locate {
            self.locate(ctx, asset, name);
        }
        if search {
            self.request(&project, None, None);
        }
        if !open || close {
            self.dialog_open = false;
        }
    }
}

fn state_text(s: MediaState) -> &'static str {
    match s {
        MediaState::Online => "online",
        MediaState::Offline => "offline, plays from proxies",
        MediaState::Missing => "missing, no proxies either",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner_text_counts() {
        assert_eq!(banner_text(1), "1 recording is offline");
        assert_eq!(banner_text(3), "3 recordings are offline");
    }
}
