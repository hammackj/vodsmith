//! The Effects section of the clip inspector: the list
//! of a clip's or track's effects with enable toggles, reorder and remove
//! buttons, an add row, and each kind's own controls.
//!
//! # Plugging in a kind
//! A kind implements [`EffectUi`] (its controls) and gets one arm in
//! [`ui_for`]. The list, the toggles, the add row and the command plumbing
//! are generic and never change.

pub mod boost;
mod censor;
pub mod colour;
pub mod duck;
mod gain;
pub mod voice;
mod zoom;

use egui::{RichText, Ui};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Effect, EffectKind, EffectOwner, Project};

use super::{theme, widgets};

/// The per-kind part of the inspector.
pub trait EffectUi {
    /// Draws the kind's controls for `effect` and returns the command for a
    /// finished edit (one edit, one undo step), if any.
    fn controls(&self, ui: &mut Ui, effect: &Effect) -> Option<EditCommand>;

    /// A one-line description for the list ("-6.0 dB", "3 keys").
    fn summary(&self, effect: &Effect) -> String;
}

/// The registry: one arm per kind.
pub fn ui_for(kind: EffectKind) -> &'static dyn EffectUi {
    match kind {
        EffectKind::Gain => &gain::GainUi,
        EffectKind::Duck => &duck::DuckUi,
        EffectKind::Boost => &boost::BoostUi,
        EffectKind::Censor => &censor::CensorUi,
        EffectKind::VoiceCleanup => &voice::VoiceCleanupUi,
        EffectKind::Zoom => &zoom::ZoomUi,
        EffectKind::Colour => &colour::ColourUi,
    }
}

/// The commands for the buttons of one row; pure, so tests can check them
/// without a frame.
pub fn move_command(project: &Project, effect: &Effect, up: bool) -> Option<EditCommand> {
    let mine = project.effects_of(effect.owner);
    let at = mine.iter().position(|e| e.id == effect.id)?;
    let to = if up { at.checked_sub(1)? } else { at + 1 };
    (to < mine.len()).then_some(EditCommand::MoveEffect {
        id: effect.id,
        index: to,
    })
}

/// Draws the section for `owner`; pushes the commands to run.
pub fn section(
    ui: &mut Ui,
    project: &Project,
    owner: EffectOwner,
    commands: &mut Vec<EditCommand>,
) {
    let track_kind = match owner {
        EffectOwner::Clip(c) => project
            .clip(c)
            .and_then(|c| project.track(c.track))
            .map(|t| t.kind),
        EffectOwner::Track(t) => project.track(t).map(|t| t.kind),
    };
    let Some(track_kind) = track_kind else {
        return;
    };
    ui.add_space(theme::SP_8);
    widgets::section_header(ui, "Effects");
    for effect in project.effects_of(owner) {
        let kind = effect.kind();
        ui.horizontal(|ui| {
            let mut on = effect.enabled;
            if ui.checkbox(&mut on, kind.info().label).changed() {
                commands.push(EditCommand::EditEffect {
                    id: effect.id,
                    enabled: Some(on),
                    params: None,
                });
            }
            ui.label(
                RichText::new(ui_for(kind).summary(effect))
                    .color(theme::TEXT_MUTED)
                    .size(theme::LABEL_PX),
            );
            if ui.small_button("Up").clicked() {
                commands.extend(move_command(project, effect, true));
            }
            if ui.small_button("Down").clicked() {
                commands.extend(move_command(project, effect, false));
            }
            if ui.small_button("Remove").clicked() {
                commands.push(EditCommand::RemoveEffect { id: effect.id });
            }
        });
        commands.extend(ui_for(kind).controls(ui, effect));
    }
    if track_kind != vodsmith_core::model::TrackKind::Audio {
        colour::paste_row(ui, project, owner, commands);
    }
    ui.horizontal(|ui| {
        ui.label("Add");
        for kind in EffectKind::ALL
            .iter()
            .filter(|k| k.applies_to(track_kind))
            // A duck follows the mic over the whole timeline: track only.
            .filter(|k| **k != EffectKind::Duck || matches!(owner, EffectOwner::Track(_)))
            // A censor is a track effect over a range.
            .filter(|k| **k != EffectKind::Censor || matches!(owner, EffectOwner::Track(_)))
            // A zoom is a clip effect.
            .filter(|k| **k != EffectKind::Zoom || matches!(owner, EffectOwner::Clip(_)))
        {
            if ui.small_button(kind.info().label).clicked() {
                commands.push(EditCommand::AddEffect {
                    owner,
                    params: kind.default_params(),
                    index: None,
                });
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::{ClipId, EffectParams, GainParams};
    use vodsmith_core::testutil::*;

    fn project() -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, A1, secs(0), secs(10))]);
        for g in [0.5, 2.0] {
            run(
                &mut p,
                EditCommand::AddEffect {
                    owner: EffectOwner::Clip(ClipId(10)),
                    params: EffectParams::Gain(GainParams { gain: g }),
                    index: None,
                },
            );
        }
        p
    }

    #[test]
    fn every_kind_has_a_ui() {
        let p = project();
        for kind in EffectKind::ALL {
            let _ = ui_for(*kind).summary(&Effect {
                params: kind.default_params(),
                ..p.effects[0].clone()
            });
        }
    }

    #[test]
    fn reorder_commands_stay_inside_the_list() {
        let p = project();
        let (a, b) = (&p.effects[0], &p.effects[1]);
        assert!(move_command(&p, a, true).is_none());
        assert_eq!(
            move_command(&p, a, false),
            Some(EditCommand::MoveEffect { id: a.id, index: 1 })
        );
        assert!(move_command(&p, b, false).is_none());
        assert_eq!(
            move_command(&p, b, true),
            Some(EditCommand::MoveEffect { id: b.id, index: 0 })
        );
    }

    #[test]
    fn section_renders_and_labels_the_effects() {
        use egui_kittest::Harness;
        use egui_kittest::kittest::Queryable;
        let p = project();
        let mut h = Harness::builder()
            .with_accessibility_check(false)
            .with_context_setup(theme::apply)
            .build_ui(move |ui| {
                let mut commands = Vec::new();
                section(ui, &p, EffectOwner::Clip(ClipId(10)), &mut commands);
            });
        h.run();
        assert_eq!(h.query_all_by_label("Remove").count(), 2);
    }
}
