//! File > Settings…: the user settings that are not part of any
//! project. The export folder and the default export preset can be chosen
//! here; the library folder is shown (`vodsmith library --set` moves it).
//!
//! Automatic updates (AppImage builds) are turned on and off here.
//!
//! They all live in `settings.json` in the config directory
//! (`vodsmith_media::library`).

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use egui::{Context, Id, RichText, vec2};

use super::{theme, widgets};

/// Which font field the installed-font picker fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FontTarget {
    Default,
    Project,
}

/// The installed font families, sorted, once each.
fn installed_families() -> Vec<String> {
    let mut v: Vec<String> = vodsmith_media::series_assets::system_fonts()
        .into_iter()
        .map(|f| f.family)
        .collect();
    v.sort_by_key(|f| f.to_lowercase());
    v.dedup();
    v
}

#[derive(Default)]
pub struct SettingsUi {
    open: bool,
    /// The export folder setting as last read or saved.
    exports: Option<PathBuf>,
    /// The presets to choose from, and the default one's name.
    presets: Vec<String>,
    preset: String,
    /// The default font field, and the open project's font field.
    font: String,
    project_font: String,
    /// The default font changed: the open project's preview is rebuilt.
    font_changed: bool,
    /// The installed font families (`fc-list`, read once, like the Assets
    /// tab's picker), which picker is open and its filter.
    families: Option<Vec<String>>,
    families_rx: Option<Receiver<Vec<String>>>,
    picking: Option<FontTarget>,
    filter: String,
    picker: Option<Receiver<Option<PathBuf>>>,
    /// The default description and tags of every video (unless its
    /// series has its own), as edited.
    description: Option<String>,
    tags: Vec<String>,
    /// `updates.auto`, and whether this is an AppImage (the only build
    /// that updates itself).
    auto_update: bool,
    appimage: bool,
    /// The last save's result: `(text, is_error)`.
    note: Option<(String, bool)>,
}

impl SettingsUi {
    pub fn open(&mut self) {
        self.open = true;
        self.exports = vodsmith_media::library::exports_root();
        self.presets = crate::export::all_from_config()
            .into_iter()
            .map(|p| p.name)
            .collect();
        self.preset = crate::export::default_preset().name;
        self.font = vodsmith_media::library::default_font().unwrap_or_default();
        self.project_font.clear();
        (self.description, self.tags) = vodsmith_media::library::default_description();
        self.auto_update = vodsmith_media::library::auto_update();
        self.appimage = vodsmith_api::update::appimage_path().is_some();
        self.note = None;
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Whether the default font changed since the last call.
    pub fn take_font_changed(&mut self) -> bool {
        std::mem::take(&mut self.font_changed)
    }

    /// Per frame: the window while it is open. `project_font` is the open
    /// project's own font (`Some(None)`: it uses the default; `None`: no
    /// project open); the result is the edit that changes it.
    pub fn update(
        &mut self,
        ctx: &Context,
        project_font: Option<Option<&str>>,
    ) -> Option<vodsmith_core::edit::EditCommand> {
        if !self.open {
            return None;
        }
        let mut project_edit = None;
        let mut font_save: Option<Option<String>> = None;
        if let Some(rx) = &self.families_rx
            && let Ok(f) = rx.try_recv()
        {
            self.families = Some(f);
            self.families_rx = None;
        }
        let mut open_picker: Option<FontTarget> = None;
        let mut picked: Option<(FontTarget, String)> = None;
        if let Some(rx) = &self.picker
            && let Ok(picked) = rx.try_recv()
        {
            self.picker = None;
            if let Some(dir) = picked {
                self.save(Some(dir));
            }
        }
        let mut open = true;
        let mut choose = false;
        let mut clear = false;
        let mut preset_picked = None;
        egui::Window::new("Settings")
            .id(Id::NULL.with("vodsmith_settings"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(460.0);
                egui::Grid::new("settings_grid")
                    .num_columns(2)
                    .spacing([theme::SP_12, theme::SP_8])
                    .show(ui, |ui| {
                        ui.label("Export folder");
                        ui.vertical(|ui| {
                            let shown = self.exports.as_ref().map_or_else(
                                || "each project's .vodsmith/exports".to_string(),
                                |d| d.display().to_string(),
                            );
                            ui.label(RichText::new(shown).color(theme::TEXT));
                            ui.horizontal(|ui| {
                                choose = widgets::button(ui, "Choose\u{2026}").clicked();
                                if self.exports.is_some() {
                                    clear = widgets::button(ui, "Use project folders").clicked();
                                }
                            });
                            ui.label(
                                RichText::new(
                                    "Each video gets its own subfolder with its captions, \
                                     chapters, thumbnails and shorts. The Export dialog \
                                     can still pick another folder for one export.",
                                )
                                .color(theme::TEXT_MUTED)
                                .small(),
                            );
                        });
                        ui.end_row();

                        ui.label("Default export preset");
                        ui.vertical(|ui| {
                            egui::ComboBox::from_id_salt("settings-default-preset")
                                .selected_text(self.preset.clone())
                                .width(260.0)
                                .show_ui(ui, |ui| {
                                    for name in &self.presets {
                                        if ui.selectable_label(*name == self.preset, name).clicked()
                                        {
                                            preset_picked = Some(name.clone());
                                        }
                                    }
                                });
                            ui.label(
                                RichText::new(
                                    "New exports, the render queue and `vodsmith render` \
                                     start from it; the Export dialog can still pick \
                                     another for one export.",
                                )
                                .color(theme::TEXT_MUTED)
                                .small(),
                            );
                        });
                        ui.end_row();

                        ui.label("Default font");
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.font)
                                        .hint_text("Inter")
                                        .desired_width(200.0),
                                );
                                if widgets::button(ui, "Choose\u{2026}").clicked() {
                                    open_picker = Some(FontTarget::Default);
                                }
                                if widgets::button(ui, "Save").clicked() {
                                    font_save = Some(Some(self.font.trim().to_string()));
                                }
                                if widgets::button(ui, "Use Inter").clicked() {
                                    font_save = Some(None);
                                }
                            });
                            if self.picking == Some(FontTarget::Default)
                                && let Some(p) = self.family_list(ui, FontTarget::Default)
                            {
                                picked = Some(p);
                            }
                            ui.label(
                                RichText::new(
                                    "An installed font family, e.g. TikTok Sans. Titles, \
                                     captions and new text use it unless the project has \
                                     its own font.",
                                )
                                .color(theme::TEXT_MUTED)
                                .small(),
                            );
                        });
                        ui.end_row();

                        if let Some(current) = project_font {
                            ui.label("This project's font");
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut self.project_font)
                                            .hint_text(current.unwrap_or("the default font"))
                                            .desired_width(200.0),
                                    );
                                    if widgets::button(ui, "Choose\u{2026}").clicked() {
                                        open_picker = Some(FontTarget::Project);
                                    }
                                    let typed = self.project_font.trim().to_string();
                                    if ui
                                        .add_enabled(!typed.is_empty(), egui::Button::new("Set"))
                                        .clicked()
                                    {
                                        project_edit = Some(
                                            vodsmith_core::edit::EditCommand::SetProjectFont {
                                                font: Some(typed),
                                            },
                                        );
                                    }
                                    if current.is_some()
                                        && widgets::button(ui, "Use the default").clicked()
                                    {
                                        project_edit = Some(
                                            vodsmith_core::edit::EditCommand::SetProjectFont {
                                                font: None,
                                            },
                                        );
                                    }
                                });
                                if self.picking == Some(FontTarget::Project)
                                    && let Some(p) = self.family_list(ui, FontTarget::Project)
                                {
                                    picked = Some(p);
                                }
                                ui.label(
                                    RichText::new(match current {
                                        Some(f) => format!("Uses {f} (its own); undoable."),
                                        None => "Uses the default font.".to_string(),
                                    })
                                    .color(theme::TEXT_MUTED)
                                    .small(),
                                );
                            });
                            ui.end_row();
                        }

                        ui.label("Default description");
                        ui.vertical(|ui| {
                            super::analysis_settings::description_edit(
                                ui,
                                &mut self.description,
                                "Thanks for watching! Links, members, socials\u{2026}",
                            );
                            ui.horizontal(|ui| {
                                ui.label("Tags");
                                super::analysis_settings::tags_edit(
                                    ui,
                                    &mut self.tags,
                                    "gaming, mmo",
                                );
                            });
                            if widgets::button(ui, "Save").clicked() {
                                self.note = Some(
                                    match vodsmith_media::library::set_default_description(
                                        self.description.as_deref(),
                                        &self.tags,
                                    ) {
                                        Ok(()) => ("Default description saved.".into(), false),
                                        Err(e) => {
                                            (format!("Default description not saved: {e}"), true)
                                        }
                                    },
                                );
                            }
                            ui.label(
                                RichText::new(
                                    "Added under every video's own description when it is \
                                     rendered or uploaded, unless its series has its own \
                                     (series settings). Placeholders as in title patterns: \
                                     {series}, {ep}, {subtitle}, {game}.",
                                )
                                .color(theme::TEXT_MUTED)
                                .small(),
                            );
                        });
                        ui.end_row();

                        ui.label("Updates");
                        ui.vertical(|ui| {
                            let toggled = ui
                                .add_enabled(
                                    self.appimage,
                                    egui::Checkbox::new(
                                        &mut self.auto_update,
                                        "Check for and install updates automatically \
                                         (AppImage only)",
                                    ),
                                )
                                .changed();
                            if toggled {
                                self.note = Some(
                                    match vodsmith_media::library::set_auto_update(self.auto_update)
                                    {
                                        Ok(()) => ("Saved.".to_string(), false),
                                        Err(e) => (e.to_string(), true),
                                    },
                                );
                            }
                            let hint = if self.appimage {
                                "Looks once a day; a new version is ready after a restart."
                            } else {
                                "Updates come from your build or package manager."
                            };
                            ui.label(RichText::new(hint).color(theme::TEXT_MUTED).small());
                        });
                        ui.end_row();

                        ui.label("Library folder");
                        ui.vertical(|ui| {
                            let lib = vodsmith_media::library::library_root()
                                .map_or_else(|e| e.to_string(), |d| d.display().to_string());
                            ui.label(RichText::new(lib).color(theme::TEXT));
                            ui.label(
                                RichText::new("Change it with `vodsmith library --set DIR`.")
                                    .color(theme::TEXT_MUTED)
                                    .small(),
                            );
                        });
                        ui.end_row();
                    });
                if let Some((n, err)) = &self.note {
                    ui.add_space(theme::SP_6);
                    let c = if *err {
                        theme::EV_DEATH
                    } else {
                        theme::TEXT_MUTED
                    };
                    ui.label(RichText::new(n).color(c));
                }
            });
        if let Some(t) = open_picker {
            self.picking = if self.picking == Some(t) {
                None
            } else {
                Some(t)
            };
            self.filter.clear();
            if self.families.is_none() && self.families_rx.is_none() {
                let (tx, rx) = channel();
                self.families_rx = Some(rx);
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(installed_families());
                    ctx.request_repaint();
                });
            }
        }
        // A family picked: saved at once (the project's as an edit).
        if let Some((t, family)) = picked {
            self.picking = None;
            match t {
                FontTarget::Default => {
                    self.font = family.clone();
                    font_save = Some(Some(family));
                }
                FontTarget::Project => {
                    project_edit = Some(vodsmith_core::edit::EditCommand::SetProjectFont {
                        font: Some(family),
                    });
                }
            }
        }
        if let Some(font) = font_save {
            self.note = Some(
                match vodsmith_media::library::set_default_font(font.as_deref()) {
                    Ok(f) => {
                        vodsmith_engine::timeline::set_default_font(f.clone());
                        self.font = f.unwrap_or_default();
                        self.font_changed = true;
                        ("Saved.".to_string(), false)
                    }
                    Err(e) => (e.to_string(), true),
                },
            );
        }
        if project_edit.is_some() {
            self.project_font.clear();
        }
        if !open {
            self.open = false;
            return project_edit;
        }
        if choose && self.picker.is_none() {
            let (tx, rx) = channel();
            self.picker = Some(rx);
            let start = self.exports.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let mut dialog = rfd::FileDialog::new().set_title("Export folder");
                if let Some(d) = start.filter(|d| d.is_dir()) {
                    dialog = dialog.set_directory(d);
                }
                let _ = tx.send(dialog.pick_folder());
                ctx.request_repaint();
            });
        }
        if clear {
            self.save(None);
        }
        if let Some(name) = preset_picked.filter(|n| *n != self.preset) {
            self.note = Some(
                match vodsmith_media::library::set_default_preset(Some(&name)) {
                    Ok(_) => {
                        self.preset = name;
                        ("Saved.".to_string(), false)
                    }
                    Err(e) => (e.to_string(), true),
                },
            );
        }
        project_edit
    }

    /// The filterable list of installed families; the one clicked.
    fn family_list(
        &mut self,
        ui: &mut egui::Ui,
        target: FontTarget,
    ) -> Option<(FontTarget, String)> {
        let mut chosen = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.filter)
                    .hint_text("Filter installed fonts")
                    .desired_width(260.0),
            );
            match &self.families {
                None => {
                    ui.label(
                        RichText::new("Reading installed fonts\u{2026}").color(theme::TEXT_MUTED),
                    );
                }
                Some(f) if f.is_empty() => {
                    ui.label(
                        RichText::new("No installed fonts found (is fontconfig installed?)")
                            .color(theme::TEXT_MUTED),
                    );
                }
                Some(families) => {
                    let q = self.filter.trim().to_lowercase();
                    egui::ScrollArea::vertical()
                        .id_salt(("settings_fonts", target as u8))
                        .max_height(160.0)
                        .show(ui, |ui| {
                            for f in families
                                .iter()
                                .filter(|f| q.is_empty() || f.to_lowercase().contains(&q))
                                .take(300)
                            {
                                if ui.selectable_label(false, f).clicked() {
                                    chosen = Some((target, f.clone()));
                                }
                            }
                        });
                }
            }
        });
        chosen
    }

    fn save(&mut self, dir: Option<PathBuf>) {
        self.note = Some(
            match vodsmith_media::library::set_exports_root(dir.as_deref()) {
                Ok(stored) => {
                    self.exports = stored;
                    ("Saved.".to_string(), false)
                }
                Err(e) => (e.to_string(), true),
            },
        );
    }
}
