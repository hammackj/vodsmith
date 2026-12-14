//! Gain presets: the "Apply gain preset" submenu used
//! by the clip and track menus, and the "Audio gain presets" window where the
//! presets and the role defaults are edited.
//!
//! The presets are per user (`vodsmith_media::gain_presets`, saved at once on
//! every change). The window shows each gain in dB and in %, and takes a
//! typed value in either (`-45%`, `+1 dB`, `x0.55`).

use std::collections::HashMap;

use egui::{Align2, Grid, RichText, TextEdit, Ui};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::gain::{self, GainTarget};
use vodsmith_core::model::{AudioRole, Project};
use vodsmith_media::gain_presets::GainSettings;

use super::{theme, widgets};

/// Roles that can have a starting gain, in the order of the track list.
const ROLES: [(AudioRole, &str); 5] = [
    (AudioRole::Mic, "Mic"),
    (AudioRole::Game, "Game"),
    (AudioRole::Music, "Music"),
    (AudioRole::Other, "Other"),
    (AudioRole::Mix, "Mix"),
];

/// The "Apply gain preset" submenu: one item per preset, each showing its
/// dB and %, disabled (with the reason) when it cannot be applied. A click
/// queues the command in `edits`.
pub fn preset_submenu(
    ui: &mut Ui,
    project: &Project,
    target: GainTarget<'_>,
    edits: &mut Vec<EditCommand>,
) {
    ui.menu_button("Apply gain preset", |ui| {
        for p in GainSettings::load_or_default().presets() {
            let cmd = gain::apply_preset(project, target, p.gain);
            let resp = ui.add_enabled(cmd.is_ok(), egui::Button::new(p.label()));
            let resp = match &cmd {
                Err(e) => resp.on_disabled_hover_text(e.to_string()),
                Ok(_) => resp,
            };
            if resp.clicked()
                && let Ok(cmd) = cmd
            {
                edits.push(cmd);
                ui.close();
            }
        }
    });
}

/// Text for a gain edit box: dB, which round-trips through [`gain::parse_gain`].
fn edit_text(g: f64) -> String {
    format!("{:+.2} dB", gain::linear_to_db(g))
}

#[derive(Default)]
pub struct GainPresetsWindow {
    settings: Option<GainSettings>,
    /// Text being typed, keyed by row.
    buffers: HashMap<String, String>,
    new_name: String,
    new_gain: String,
    error: Option<String>,
}

impl GainPresetsWindow {
    pub fn open(&mut self) {
        self.open_with(GainSettings::load_or_default());
    }

    /// Opens on `settings` (tests give a file in a temp directory).
    pub fn open_with(&mut self, settings: GainSettings) {
        self.settings = Some(settings);
        self.buffers.clear();
        self.new_name.clear();
        self.new_gain = "-3 dB".into();
        self.error = None;
    }

    pub fn close(&mut self) {
        self.settings = None;
    }

    /// The text of a row's edit box, as typed or as stored.
    fn buffer(&mut self, key: &str, stored: f64) -> &mut String {
        self.buffers
            .entry(key.to_string())
            .or_insert_with(|| edit_text(stored))
    }

    pub fn show(&mut self, ctx: &egui::Context) {
        if self.settings.is_none() {
            return;
        }
        let mut open = true;
        egui::Window::new("Audio gain presets")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| self.contents(ui));
        if !open {
            self.close();
        }
    }

    fn contents(&mut self, ui: &mut Ui) {
        let Some(mut settings) = self.settings.take() else {
            return;
        };
        let mut result: Result<(), String> = Ok(());
        let keep = |r: vodsmith_media::Result<()>, out: &mut Result<(), String>| {
            if let Err(e) = r {
                *out = Err(e.to_string());
            }
        };
        ui.label(
            RichText::new(
                "Applying a preset multiplies the gain already there. Type a value as \
                 -45%, +1 dB or x0.55.",
            )
            .color(theme::TEXT_MUTED),
        );
        ui.add_space(theme::SP_8);
        widgets::section_header(ui, "Presets");
        let presets = settings.presets();
        Grid::new("gain_presets_grid")
            .num_columns(4)
            .spacing([theme::SP_12, theme::SP_8])
            .show(ui, |ui| {
                for p in &presets {
                    ui.label(&p.name);
                    ui.label(widgets::mono_text(gain::describe_gain(p.gain)));
                    let key = format!("preset:{}", p.name);
                    let text = self.buffer(&key, p.gain);
                    let r = ui.add(TextEdit::singleline(text).desired_width(90.0));
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::TextInput,
                            true,
                            format!("Gain of {}", p.name),
                        )
                    });
                    if r.lost_focus() {
                        let typed = self.buffers.get(&key).cloned().unwrap_or_default();
                        match gain::parse_gain(&typed) {
                            Ok(g) if typed.trim() != edit_text(p.gain) => {
                                keep(settings.set_preset(&p.name, g), &mut result)
                            }
                            Ok(_) => {}
                            Err(e) => result = Err(e),
                        }
                        self.buffers.remove(&key);
                    }
                    let builtin = GainSettings::is_builtin(&p.name);
                    let edited = builtin
                        && gain::builtin_presets()
                            .iter()
                            .any(|b| b.name == p.name && (b.gain - p.gain).abs() > 1e-12);
                    if builtin && !edited {
                        ui.label("");
                    } else {
                        let label = if builtin { "Reset" } else { "Delete" };
                        if widgets::button(ui, label).clicked() {
                            self.buffers.remove(&key);
                            keep(settings.remove_preset(&p.name).map(|_| ()), &mut result);
                        }
                    }
                    ui.end_row();
                }
            });
        ui.add_space(theme::SP_8);
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.new_name)
                    .hint_text("New preset name")
                    .desired_width(150.0),
            );
            ui.add(TextEdit::singleline(&mut self.new_gain).desired_width(90.0));
            if widgets::button(ui, "Add preset").clicked() {
                match gain::parse_gain(&self.new_gain) {
                    Ok(g) => {
                        keep(settings.set_preset(&self.new_name, g), &mut result);
                        if result.is_ok() {
                            self.new_name.clear();
                        }
                    }
                    Err(e) => result = Err(e),
                }
            }
        });

        ui.add_space(theme::SP_12);
        widgets::section_header(ui, "New episodes start with");
        ui.label(
            RichText::new(
                "Set as the track's gain when a track is created for a role; a role \
                 ticked Start muted gets a muted track (OBS's Mix always does).",
            )
            .color(theme::TEXT_MUTED),
        );
        Grid::new("gain_roles_grid")
            .num_columns(5)
            .spacing([theme::SP_12, theme::SP_8])
            .show(ui, |ui| {
                for (role, name) in ROLES {
                    let current = settings.role_gain(role);
                    let mut on = current.is_some();
                    if ui.checkbox(&mut on, name).changed() {
                        self.buffers.remove(&format!("role:{name}"));
                        keep(settings.set_role_gain(role, on.then_some(1.0)), &mut result);
                    }
                    match current {
                        Some(g) => {
                            ui.label(widgets::mono_text(gain::describe_gain(g)));
                            let key = format!("role:{name}");
                            let text = self.buffer(&key, g);
                            let r = ui.add(TextEdit::singleline(text).desired_width(90.0));
                            r.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::TextInput,
                                    true,
                                    format!("Start gain of {name}"),
                                )
                            });
                            if r.lost_focus() {
                                let typed = self.buffers.get(&key).cloned().unwrap_or_default();
                                match gain::parse_gain(&typed) {
                                    Ok(_) if typed.trim() == edit_text(g) => {}
                                    Ok(v) if v > 0.0 => {
                                        keep(settings.set_role_gain(role, Some(v)), &mut result)
                                    }
                                    Ok(_) => {
                                        result = Err("a start gain must be above silence".into())
                                    }
                                    Err(e) => result = Err(e),
                                }
                                self.buffers.remove(&key);
                            }
                        }
                        None => {
                            ui.label(RichText::new("off").color(theme::TEXT_MUTED));
                            ui.label("");
                        }
                    }
                    if role == AudioRole::Mix {
                        ui.label("");
                    } else {
                        let mut muted = settings.role_muted(role);
                        if ui
                            .checkbox(&mut muted, "Start muted")
                            .on_hover_text(format!("New {name} tracks start muted"))
                            .changed()
                        {
                            keep(settings.set_role_muted(role, muted), &mut result);
                        }
                    }
                    ui.end_row();
                }
            });
        ui.horizontal(|ui| {
            if widgets::button(ui, "Music -45 %, Mic +1 dB").clicked() {
                self.buffers.clear();
                keep(settings.set_kdenlive_role_defaults(), &mut result);
            }
            if widgets::button(ui, "Turn all off").clicked() {
                self.buffers.clear();
                for (role, _) in ROLES {
                    keep(settings.set_role_gain(role, None), &mut result);
                }
            }
        });
        if let Err(e) = result {
            self.error = Some(e);
        } else if self.error.is_some() && ui.input(|i| i.pointer.any_click()) {
            self.error = None;
        }
        if let Some(e) = &self.error {
            ui.add_space(theme::SP_8);
            ui.colored_label(theme::EV_DEATH, e);
        }
        self.settings = Some(settings);
    }

    /// The preset list as the window shows it (tests).
    #[cfg(test)]
    pub(super) fn presets(&self) -> Vec<gain::GainPreset> {
        self.settings
            .as_ref()
            .map(GainSettings::presets)
            .unwrap_or_default()
    }
}
