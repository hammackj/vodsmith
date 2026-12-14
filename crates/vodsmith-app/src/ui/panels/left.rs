//! Left panel (260 px): tabs Media / Analysis / Assets / Logs.
//! Analysis has the analysis rows and the jobs list,
//! which were the bottom of the Media tab.

use egui::{Panel, Ui};
use vodsmith_core::model::Project;
use vodsmith_media::jobs::JobQueue;

use crate::ui::analysis::AnalysisUi;
use crate::ui::assets_tab::AssetsTab;
use crate::ui::logs::LogsState;
use crate::ui::media::MediaState;
use crate::ui::{theme, widgets};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Media,
    Analysis,
    Assets,
    Logs,
}

impl Tab {
    const ALL: [(Tab, &'static str); 4] = [
        (Tab::Media, "Media"),
        (Tab::Analysis, "Analysis"),
        (Tab::Assets, "Assets"),
        (Tab::Logs, "Logs"),
    ];
}

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    open: &mut bool,
    tab: &mut Tab,
    media: &mut MediaState,
    logs: &mut LogsState,
    analysis: &mut AnalysisUi,
    assets: &mut AssetsTab,
    project: Option<&Project>,
    jobs: Option<&JobQueue>,
) {
    Panel::left("left_panel")
        .default_size(theme::LEFT_W)
        .size_range(200.0..=480.0)
        .frame(widgets::panel_frame(theme::SURFACE))
        .show_collapsible(ui, open, |ui| {
            ui.horizontal(|ui| {
                for (t, name) in Tab::ALL {
                    ui.selectable_value(tab, t, name);
                }
            });
            ui.add_space(theme::SP_8);
            match tab {
                Tab::Media => media.panel(ui, project),
                Tab::Analysis => analysis.panel(ui, project, jobs),
                Tab::Logs => logs.panel(ui, project),
                Tab::Assets => assets.panel(ui),
            }
        });
}
