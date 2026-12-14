//! Controls of the Colour effect: a slider per parameter with a
//! reset, copy and paste of the settings between clips, and the track
//! header's Colour menu (the same effect owned by a track).
//!
//! The settings clipboard lives in egui's temp memory for the session
//! ([`clipboard`]). Paste is built by `vodsmith_core::colour::paste_command`
//! (a `Batch`, one undo step).

use egui::{Id, Slider, Ui};
use vodsmith_core::colour::{self, ColourParams};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{EffectKind, EffectOwner, EffectParam};
use vodsmith_core::model::{Effect, EffectParams, Project, Track, TrackKind};

use super::EffectUi;

pub struct ColourUi;

fn clipboard_id() -> Id {
    Id::NULL.with("colour_clipboard")
}

/// The copied settings, if any.
pub fn clipboard(ctx: &egui::Context) -> Option<ColourParams> {
    ctx.data(|d| d.get_temp::<ColourParams>(clipboard_id()))
}

fn copy(ctx: &egui::Context, params: ColourParams) {
    ctx.data_mut(|d| d.insert_temp(clipboard_id(), params));
}

/// The command for a finished slider edit; `None` when nothing changed.
pub fn param_command(effect: &Effect, param: EffectParam, value: f64) -> Option<EditCommand> {
    let cur = effect.params.static_value(param)?;
    if (cur - value).abs() < 1e-9 {
        return None;
    }
    Some(EditCommand::EditEffect {
        id: effect.id,
        enabled: None,
        params: Some(effect.params.with_static_value(param, value)?),
    })
}

/// Reset to neutral: the params and every key list of the effect, in one
/// step. `None` when the effect already is neutral.
pub fn reset_command(effect: &Effect) -> Option<EditCommand> {
    let neutral = EffectParams::Colour(ColourParams::NEUTRAL);
    let mut commands = Vec::new();
    if effect.params != neutral {
        commands.push(EditCommand::EditEffect {
            id: effect.id,
            enabled: None,
            params: Some(neutral),
        });
    }
    for k in &effect.keys {
        commands.push(EditCommand::SetEffectKeys {
            id: effect.id,
            param: k.param,
            keys: Vec::new(),
        });
    }
    match commands.len() {
        0 => None,
        1 => commands.pop(),
        _ => Some(EditCommand::Batch { commands }),
    }
}

/// The sliders, Reset and Copy for `effect`.
pub fn controls(ui: &mut Ui, effect: &Effect) -> Option<EditCommand> {
    let EffectParams::Colour(_) = effect.params else {
        return None;
    };
    let info = EffectKind::Colour.info();
    let mut out = None;
    for p in info.params {
        let cur = effect.params.static_value(p.param)?;
        let keys = effect.keys_of(p.param).map_or(0, <[_]>::len);
        ui.horizontal(|ui| {
            ui.label(p.label);
            if keys > 0 {
                ui.label(format!("{keys} keys"));
                if ui.small_button("Clear keys").clicked() {
                    out = Some(EditCommand::SetEffectKeys {
                        id: effect.id,
                        param: p.param,
                        keys: Vec::new(),
                    });
                }
                return;
            }
            // The value being dragged lives in egui's temp memory until the
            // edit ends, so one drag is one command.
            let id = Id::NULL.with(("colour", effect.id.0, p.param.name()));
            let mut v = ui.data(|d| d.get_temp::<f64>(id)).unwrap_or(cur);
            let resp = ui.add(Slider::new(&mut v, p.min..=p.max).fixed_decimals(2));
            if resp.changed() {
                ui.data_mut(|d| d.insert_temp(id, v));
            }
            if resp.drag_stopped() || resp.lost_focus() {
                ui.data_mut(|d| d.remove::<f64>(id));
                out = param_command(effect, p.param, v);
            }
            if ui
                .small_button("Reset")
                .on_hover_text(format!("Reset {} to {}", p.label, p.neutral))
                .clicked()
            {
                out = param_command(effect, p.param, p.neutral);
            }
        });
    }
    ui.horizontal(|ui| {
        if ui.button("Reset colour").clicked() {
            out = reset_command(effect);
        }
        if ui.button("Copy colour").clicked()
            && let EffectParams::Colour(c) = effect.params
        {
            copy(ui.ctx(), c);
        }
    });
    out
}

/// "Paste colour" for `owner`: enabled once something was copied. Pushes one
/// `Batch` (or a single command) per click.
pub fn paste_row(
    ui: &mut Ui,
    project: &Project,
    owner: EffectOwner,
    commands: &mut Vec<EditCommand>,
) {
    let copied = clipboard(ui.ctx());
    let cmd = copied.and_then(|c| colour::paste_command(project, &[owner], c));
    let r = ui
        .add_enabled(copied.is_some(), egui::Button::new("Paste colour"))
        .on_hover_text("Apply the copied colour settings here")
        .on_disabled_hover_text("Copy colour from a clip first");
    if r.clicked() {
        commands.extend(cmd);
    }
}

/// The Colour submenu of a video or overlay track's header: sliders for the
/// track's colour effect (made on first use), Reset, Copy, Paste and Remove.
pub fn track_menu(ui: &mut Ui, project: &Project, track: &Track, edits: &mut Vec<EditCommand>) {
    if track.kind == TrackKind::Audio {
        return;
    }
    let owner = EffectOwner::Track(track.id);
    ui.menu_button("Colour", |ui| match colour::colour_of(project, owner) {
        None => {
            if ui.button("Add colour correction").clicked() {
                edits.push(EditCommand::AddEffect {
                    owner,
                    params: EffectKind::Colour.default_params(),
                    index: None,
                });
                ui.close();
            }
            paste_row(ui, project, owner, edits);
        }
        Some(effect) => {
            edits.extend(controls(ui, effect));
            paste_row(ui, project, owner, edits);
            if ui.button("Remove colour").clicked() {
                edits.push(EditCommand::RemoveEffect { id: effect.id });
                ui.close();
            }
        }
    });
}

impl EffectUi for ColourUi {
    fn controls(&self, ui: &mut Ui, effect: &Effect) -> Option<EditCommand> {
        controls(ui, effect)
    }

    fn summary(&self, effect: &Effect) -> String {
        match effect.params {
            EffectParams::Colour(c) if c.is_neutral() => "neutral".into(),
            EffectParams::Colour(c) => format!(
                "sat {:.2}, con {:.2}, bri {:+.2}",
                c.saturation, c.contrast, c.brightness
            ),
            _ => String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use std::sync::{Arc, Mutex};
    use vodsmith_core::model::ClipId;
    use vodsmith_core::testutil::*;

    fn project() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(5)),
                clip(11, V1, secs(5), secs(5)),
            ],
        );
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Clip(ClipId(10)),
                params: EffectParams::Colour(ColourParams {
                    saturation: 0.0,
                    ..ColourParams::NEUTRAL
                }),
                index: None,
            },
        );
        p
    }

    #[test]
    fn param_and_reset_commands() {
        let p = project();
        let e = &p.effects[0];
        assert!(param_command(e, EffectParam::ColourSaturation, 0.0).is_none());
        let c = param_command(e, EffectParam::ColourHue, 0.3).unwrap();
        let mut q = p.clone();
        run(&mut q, c);
        assert_eq!(colour::copy_colour(&q, e.owner).map(|c| c.hue), Some(0.3));
        let reset = reset_command(&q.effects[0]).unwrap();
        run(&mut q, reset);
        assert!(colour::copy_colour(&q, e.owner).unwrap().is_neutral());
        assert!(reset_command(&q.effects[0]).is_none());
    }

    #[test]
    fn copy_then_paste_on_another_clip_is_one_batch() {
        let p = project();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let out = commands.clone();
        let q = p.clone();
        let mut h = Harness::builder()
            .with_accessibility_check(false)
            .with_context_setup(theme::apply)
            .build_ui(move |ui| {
                let mut c = Vec::new();
                super::super::section(ui, &q, EffectOwner::Clip(ClipId(10)), &mut c);
                ui.separator();
                super::super::section(ui, &q, EffectOwner::Clip(ClipId(11)), &mut c);
                out.lock().unwrap().extend(c);
            });
        h.run();
        // Nothing copied yet: the paste buttons are disabled.
        assert_eq!(h.query_all_by_label("Paste colour").count(), 2);
        h.get_by_label("Copy colour").click();
        h.run();
        assert_eq!(clipboard(&h.ctx).map(|c| c.saturation), Some(0.0));
        commands.lock().unwrap().clear();
        // The second "Paste colour" belongs to clip 11 (it has no colour).
        h.get_all_by_label("Paste colour").nth(1).unwrap().click();
        h.run();
        let got = commands.lock().unwrap().clone();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(matches!(
            &got[0],
            EditCommand::AddEffect {
                owner: EffectOwner::Clip(ClipId(11)),
                ..
            }
        ));
    }

    #[test]
    fn the_sliders_render_for_a_colour_effect() {
        let p = project();
        let mut h = Harness::builder()
            .with_accessibility_check(false)
            .with_context_setup(theme::apply)
            .build_ui(move |ui| {
                let mut c = Vec::new();
                super::super::section(ui, &p, EffectOwner::Clip(ClipId(10)), &mut c);
            });
        h.run();
        for l in ["Brightness", "Contrast", "Saturation", "Hue", "Gamma"] {
            assert_eq!(h.query_all_by_label(l).count(), 1, "{l}");
        }
        assert_eq!(h.query_all_by_label("Reset colour").count(), 1);
    }
}
