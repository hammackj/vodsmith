//! The old-proxy notice: an episode whose recordings still have the
//! MJPEG `video.mov` proxies of older versions offers to rebuild them as small
//! H.264 ones. The scan is stat-only and repeated about once a second; "Not
//! now" is kept in the episode's `.vodsmith/ui-state.json`, not the project.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use vodsmith_media::jobs::JobKind;
use vodsmith_media::upgrade::{self, UiState, UpgradeScan};

use super::session::OpenProject;
use super::{theme, widgets};

const RESCAN: Duration = Duration::from_secs(1);

#[derive(Clone, Copy)]
enum Action {
    Rebuild,
    NotNow,
}

#[derive(Default)]
pub struct ProxyUpgrade {
    /// The project directory the state below belongs to.
    root: Option<PathBuf>,
    scan: UpgradeScan,
    state: UiState,
    last_scan: Option<Instant>,
    /// A rebuild job for one of the old proxies is queued or running.
    busy: bool,
    pending: Option<Action>,
}

impl ProxyUpgrade {
    /// Forget everything (no project open).
    pub fn reset(&mut self) {
        *self = ProxyUpgrade::default();
    }

    /// Per frame: apply a pressed button, rescan now and then.
    pub fn update(&mut self, open: &OpenProject) {
        let paths = open.doc.paths();
        if self.root.as_deref() != Some(paths.root()) {
            self.reset();
            self.root = Some(paths.root().to_owned());
            self.state = UiState::load(paths);
        }
        let project = open.doc.snapshot().clone();
        match self.pending.take() {
            Some(Action::Rebuild) => {
                let ids = upgrade::queue_rebuild(&open.jobs, &open.db, paths, &project, &self.scan);
                tracing::info!("queued {} proxy rebuild job(s)", ids.len());
                self.last_scan = None;
            }
            Some(Action::NotNow) => {
                self.state.proxy_upgrade_dismissed = true;
                // Re-read first: the timeline keeps its own keys in this file.
                let mut fresh = UiState::load(paths);
                fresh.proxy_upgrade_dismissed = true;
                if let Err(e) = fresh.save(paths) {
                    tracing::warn!("could not save the editor state: {e}");
                }
            }
            None => {}
        }
        if self.last_scan.is_none_or(|t| t.elapsed() >= RESCAN) {
            self.last_scan = Some(Instant::now());
            self.scan = upgrade::scan(&project, paths);
        }
        let unfinished = open.jobs.statuses();
        self.busy = self.scan.upgradable.iter().any(|l| {
            unfinished
                .iter()
                .any(|s| s.kind == JobKind::Proxy && s.asset == l.key && !s.state.is_finished())
        });
    }

    /// Whether the notice is showing.
    pub fn visible(&self) -> bool {
        !self.state.proxy_upgrade_dismissed && !self.scan.is_empty() && !self.busy
    }

    /// Draws the notice (nothing when there is none).
    pub fn show(&mut self, ui: &mut Ui) {
        if !self.visible() {
            return;
        }
        egui::Frame::group(ui.style())
            .fill(theme::SURFACE_2)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(upgrade::notice_text(&self.scan));
                if !self.scan.offline.is_empty() {
                    ui.label(
                        RichText::new(format!(
                            "Skipped, original offline (old proxy kept): {}",
                            self.scan.offline_names().join(", ")
                        ))
                        .color(theme::TEXT_MUTED)
                        .size(theme::LABEL_PX),
                    );
                }
                ui.horizontal(|ui| {
                    if widgets::primary_button(ui, "Rebuild", theme::BUTTON_H).clicked() {
                        self.pending = Some(Action::Rebuild);
                    }
                    if widgets::button(ui, "Not now").clicked() {
                        self.pending = Some(Action::NotNow);
                    }
                });
            });
        ui.add_space(theme::SP_8);
    }
}
