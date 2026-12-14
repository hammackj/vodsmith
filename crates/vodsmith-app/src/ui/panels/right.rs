//! Right panel (340 px): agent rough-cut card above the transcript.

use egui::{Panel, Ui};
use vodsmith_core::model::Project;

use crate::ui::agent::AgentUi;
use crate::ui::analysis::AnalysisUi;
use crate::ui::cuts::CutsState;
use crate::ui::timeline::Selection;
use crate::ui::transcript::TranscriptState;
use crate::ui::{theme, widgets};

#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    open: &mut bool,
    transcript: &mut TranscriptState,
    cuts: &mut CutsState,
    agent: &mut AgentUi,
    analysis: &AnalysisUi,
    project: Option<&Project>,
    selection: &mut Selection,
) {
    Panel::right("right_panel")
        .default_size(theme::RIGHT_W)
        .size_range(260.0..=560.0)
        .frame(widgets::panel_frame(theme::SURFACE))
        .show_collapsible(ui, open, |ui| {
            // The agent cards scroll within part of the panel so the
            // transcript below always keeps room.
            egui::ScrollArea::vertical()
                .id_salt("right_agent_cards")
                .max_height(ui.available_height() * 0.7)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    agent.show(ui, project, selection);
                    ui.add_space(theme::SP_8);
                    cuts.show(ui, project, selection);
                });
            ui.add_space(theme::SP_16);
            transcript.show(ui, analysis.view());
        });
}
