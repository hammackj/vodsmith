//! The analysis settings dialog: silence levels, visual activity,
//! dead-air threshold / minimum cut / weights and the whisper model.
//!
//! Settings live in `.vodsmith/analysis.json` (`vodsmith_media::settings`). The
//! dialog edits a draft; "Save" stores it, "Save and re-run" also queues the
//! analyses again under the new parameters. Parameters are part of the cache
//! key, so the re-run computes new artifacts and the old ones stay cached.

use egui::{Align2, ComboBox, DragValue, Grid, RichText, TextEdit, Ui};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use vodsmith_core::series::{
    Series, TITLE_PLACEHOLDERS, check_title_pattern, expand_title_pattern,
};
use vodsmith_media::logos::{self, LogoKind};
use vodsmith_media::models;
use vodsmith_media::series::SeriesList;
use vodsmith_media::settings::{AnalysisSettings, SilenceSettings};

use super::{theme, widgets};

/// What the user did this frame.
#[derive(Debug, PartialEq)]
pub enum DialogResult {
    None,
    /// Settings were saved.
    Saved,
    /// Saved; the analyses should be queued again.
    SaveAndRerun,
}

/// What the user asked for on a logo row this frame.
#[derive(Debug)]
enum LogoAction {
    Pick(usize, LogoKind),
    Clear(usize, LogoKind),
}

/// Logo previews (decoded once per file) and the pending requests.
#[derive(Default)]
struct LogoUi {
    /// Keyed by series id, kind and recorded file name; `None`: unreadable.
    textures: HashMap<(String, LogoKind, String), Option<egui::TextureHandle>>,
    pending: Vec<LogoAction>,
}

const PREVIEW_PX: u32 = 192;

#[derive(Default)]
pub struct SettingsDialog {
    /// The library folder the series were read from.
    library: Option<PathBuf>,
    logo_ui: LogoUi,
    draft: Option<AnalysisSettings>,
    /// The user's series list being edited, and which entries are
    /// not saved yet (their id is still editable).
    series: Vec<Series>,
    new_series: Vec<bool>,
    error: Option<String>,
}

impl SettingsDialog {
    pub fn is_open(&self) -> bool {
        self.draft.is_some()
    }

    pub fn open(&mut self, current: AnalysisSettings) {
        self.draft = Some(current);
        self.error = None;
        self.load_series(SeriesList::load_default());
    }

    /// [`open`](Self::open) with the series read from this library folder
    /// (tests, so they never touch the user's library).
    #[cfg(test)]
    pub(super) fn open_in(&mut self, current: AnalysisSettings, library: &Path) {
        self.draft = Some(current);
        self.error = None;
        self.load_series(SeriesList::load_from(library));
    }

    fn load_series(&mut self, list: vodsmith_media::Result<SeriesList>) {
        self.logo_ui = LogoUi::default();
        match list {
            Ok(l) => {
                self.library = l.root().map(Path::to_path_buf);
                self.series = l.series;
            }
            Err(e) => {
                self.library = None;
                self.series = Vec::new();
                self.error = Some(format!("series library: {e}"));
            }
        }
        self.new_series = vec![false; self.series.len()];
    }

    /// The saved series list, from the library the dialog opened.
    fn library_list(&self) -> Result<SeriesList, String> {
        match &self.library {
            Some(root) => SeriesList::load_from(root),
            None => SeriesList::load_default(),
        }
        .map_err(|e| e.to_string())
    }

    /// Attaches `src` as the logo of series `idx` (or clears it when `None`)
    /// and shows the result in the draft.
    fn apply_logo(&mut self, idx: usize, kind: LogoKind, src: Option<&Path>) {
        let Some(id) = self.series.get(idx).map(|s| s.id.clone()) else {
            return;
        };
        let result = self.library_list().and_then(|mut list| {
            match src {
                Some(p) => logos::attach(&mut list, &id, kind, p).map(Some),
                None => logos::clear(&mut list, &id, kind).map(|_| None),
            }
            .map_err(|e| e.to_string())
        });
        match result {
            Ok(name) => {
                let s = &mut self.series[idx];
                match kind {
                    LogoKind::Series => s.series_logo = name,
                    LogoKind::Game => s.game_logo = name,
                }
                self.error = None;
            }
            Err(e) => self.error = Some(format!("logo: {e}")),
        }
    }

    fn run_logo_actions(&mut self) {
        for a in std::mem::take(&mut self.logo_ui.pending) {
            match a {
                LogoAction::Pick(i, kind) => {
                    let picked = rfd::FileDialog::new()
                        .set_title(format!("Choose the {} logo", kind.stem()))
                        .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                        .pick_file();
                    if let Some(p) = picked {
                        self.apply_logo(i, kind, Some(&p));
                    }
                }
                LogoAction::Clear(i, kind) => self.apply_logo(i, kind, None),
            }
        }
    }

    pub fn close(&mut self) {
        self.draft = None;
        self.error = None;
    }

    /// Draws the dialog. `save` stores the draft and reports why it could not.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        save: impl FnOnce(&AnalysisSettings) -> Result<(), String>,
    ) -> DialogResult {
        let Some(draft) = self.draft.as_mut() else {
            return DialogResult::None;
        };
        let (series, new_series) = (&mut self.series, &mut self.new_series);
        let (logo_ui, library) = (&mut self.logo_ui, self.library.as_deref());
        let mut action = DialogResult::None;
        let mut cancel = false;
        let mut open = true;
        egui::Window::new("Analysis settings")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                body(ui, draft);
                ui.add_space(theme::SP_8);
                series_section(ui, series, new_series, logo_ui, library);
                if let Some(e) = &self.error {
                    ui.add_space(theme::SP_6);
                    ui.label(RichText::new(e).color(theme::EV_DEATH));
                }
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    if widgets::primary_button(ui, "Save and re-run", theme::BUTTON_H).clicked() {
                        action = DialogResult::SaveAndRerun;
                    }
                    if widgets::button(ui, "Save").clicked() {
                        action = DialogResult::Saved;
                    }
                    if widgets::button(ui, "Defaults").clicked() {
                        *draft = AnalysisSettings::default();
                    }
                    if widgets::button(ui, "Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        if cancel || !open {
            self.close();
            return DialogResult::None;
        }
        self.run_logo_actions();
        if action != DialogResult::None {
            let saved = self
                .library_list()
                .and_then(|l| save_series(l, &self.series));
            if let Err(e) = saved {
                self.error = Some(e);
                return DialogResult::None;
            }
            let Some(draft) = self.draft.as_ref() else {
                return DialogResult::None;
            };
            match save(draft) {
                Ok(()) => self.close(),
                Err(e) => {
                    self.error = Some(e);
                    return DialogResult::None;
                }
            }
        }
        action
    }
}

/// Stores the edited series in `list`: new entries (with an id and a name)
/// are added, existing ones updated; each record is written atomically.
/// Entries with neither id nor name are skipped. Series are never removed
/// here (projects refer to them by id).
pub(super) fn save_series(mut list: SeriesList, drafts: &[Series]) -> Result<(), String> {
    for d in drafts {
        if d.id.trim().is_empty() && d.name.trim().is_empty() {
            continue;
        }
        // This dialog does not edit the thumbnail layout or the extra series
        // logos: keep the stored ones, saved elsewhere since it opened.
        let mut d = d.clone();
        if let Some(stored) = list.get(&d.id) {
            d.thumbnail_layout = stored.thumbnail_layout.clone();
            d.series_logo_alts = stored.series_logo_alts.clone();
            d.short_layout = stored.short_layout;
        }
        let d = &d;
        // Untouched entries are left alone, so a counter bumped by a render
        // while the dialog was open is not reset.
        if list.get(&d.id) == Some(d) {
            continue;
        }
        let result = if list.get(&d.id).is_some() {
            list.edit(&d.id, |s| *s = d.clone())
        } else {
            list.add(d.clone()).inspect(|()| {
                // Offer the game's logo when another series has one.
                if let Err(e) = logos::inherit_game_logo(&mut list, &d.id) {
                    tracing::warn!("could not copy the game logo: {e}");
                }
            })
        };
        result.map_err(|e| format!("series {:?}: {e}", d.id))?;
    }
    Ok(())
}

fn series_section(
    ui: &mut Ui,
    series: &mut Vec<Series>,
    new_series: &mut Vec<bool>,
    logo_ui: &mut LogoUi,
    library: Option<&Path>,
) {
    egui::CollapsingHeader::new("Series")
        .default_open(false)
        .show(ui, |ui| {
            for (i, s) in series.iter_mut().enumerate() {
                let is_new = new_series.get(i).copied().unwrap_or(false);
                let title = if s.name.is_empty() {
                    "New series".to_string()
                } else {
                    s.name.clone()
                };
                egui::CollapsingHeader::new(title)
                    .id_salt(("series", i))
                    .default_open(is_new)
                    .show(ui, |ui| {
                        Grid::new(("series_grid", i)).num_columns(2).show(ui, |ui| {
                            let sample = PatternSample::generic(s.last_episode);
                            series_rows(ui, s, is_new, &sample);
                            ui.label("Last episode");
                            ui.add(DragValue::new(&mut s.last_episode).range(0..=9999));
                            ui.end_row();
                            if is_new {
                                ui.label("Logos");
                                ui.label("Save the series first, then add its logos.");
                                ui.end_row();
                            } else {
                                logo_row(ui, i, s, LogoKind::Series, logo_ui, library);
                                logo_row(ui, i, s, LogoKind::Game, logo_ui, library);
                            }
                        });
                    });
            }
            if widgets::button(ui, "Add series").clicked() {
                series.push(Series::default());
                new_series.push(true);
            }
        });
}

/// The rows every series form shares (this dialog and the gallery's series
/// dialog): id (editable only for a new series), name, title pattern, game,
/// log character and thumbnail template. Returns true when the id was edited.
pub(super) fn series_rows(
    ui: &mut Ui,
    s: &mut Series,
    id_editable: bool,
    sample: &PatternSample,
) -> bool {
    let mut id_edited = false;
    ui.label("Id");
    if id_editable {
        id_edited = ui
            .add(TextEdit::singleline(&mut s.id).hint_text("my_series"))
            .changed();
    } else {
        ui.label(s.id.clone());
    }
    ui.end_row();
    ui.label("Name");
    ui.text_edit_singleline(&mut s.name);
    ui.end_row();
    ui.label("Title pattern");
    opt_text(
        ui,
        &mut s.title_pattern,
        super::series_dialog::DEFAULT_TITLE_PATTERN,
    );
    ui.end_row();
    ui.label("");
    pattern_help(ui, s, sample);
    ui.end_row();
    ui.label("Game");
    opt_text(ui, &mut s.game, "eq, eql, wow");
    ui.end_row();
    ui.label("Log character");
    opt_text(ui, &mut s.log_character, "");
    ui.end_row();
    ui.label("Thumbnail template");
    opt_text(
        ui,
        &mut s.thumbnail_template,
        "a .kra: absolute, or relative to the series folder",
    );
    ui.end_row();
    ui.label("Default description");
    description_edit(
        ui,
        &mut s.default_description,
        "Playlist, members and social links. Empty: the default in Settings",
    );
    ui.end_row();
    ui.label("");
    ui.label(
        RichText::new(
            "Added under every episode's own description; the title pattern's placeholders work here.",
        )
        .small()
        .color(theme::TEXT_MUTED),
    );
    ui.end_row();
    ui.label("Default tags");
    tags_edit(
        ui,
        &mut s.default_tags,
        "gaming, walkthrough (on top of each episode's)",
    );
    ui.end_row();
    youtube_channel_row(ui, s);
    id_edited
}

/// The YouTube channel the series uploads to, picked from the channel list;
/// shown once there are two channels (or the series names one).
fn youtube_channel_row(ui: &mut Ui, s: &mut Series) {
    let reg = vodsmith_media::library::config_dir()
        .map(|c| vodsmith_api::youtube::channels::Registry::load(&c))
        .unwrap_or_default();
    if reg.channels.len() < 2 && s.youtube_channel.is_none() {
        return;
    }
    ui.label("YouTube channel");
    let default_name = reg.default_channel().map_or_else(
        || "The default channel".to_string(),
        |c| format!("Default: {}", c.title.as_deref().unwrap_or(&c.id)),
    );
    let shown = match &s.youtube_channel {
        Some(id) => reg
            .get(id)
            .map_or_else(|| format!("{id} (not connected)"), |c| c.label()),
        None => default_name.clone(),
    };
    ComboBox::from_id_salt(("series_youtube_channel", s.id.clone()))
        .selected_text(shown)
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut s.youtube_channel, None, default_name);
            for c in &reg.channels {
                ui.selectable_value(&mut s.youtube_channel, Some(c.id.clone()), c.label());
            }
        });
    ui.end_row();
}

/// A multi-line field for a default description; empty means `None`.
pub(super) fn description_edit(ui: &mut Ui, value: &mut Option<String>, hint: &str) {
    let mut text = value.clone().unwrap_or_default();
    if ui
        .add(
            TextEdit::multiline(&mut text)
                .hint_text(hint)
                .desired_rows(4)
                .desired_width(360.0),
        )
        .changed()
    {
        *value = Some(text).filter(|t| !t.is_empty());
    }
}

/// Comma-separated tags, as a list.
pub(super) fn split_tags(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from)
        .collect()
}

/// A one-line field for comma-separated tags. What was typed is kept while
/// it still means the same tags, so a trailing ", " does not vanish.
pub(super) fn tags_edit(ui: &mut Ui, tags: &mut Vec<String>, hint: &str) {
    let id = ui.next_auto_id().with("tags_text");
    let mut text = ui
        .data(|d| d.get_temp::<String>(id))
        .filter(|t| split_tags(t) == *tags)
        .unwrap_or_else(|| tags.join(", "));
    if ui
        .add(
            TextEdit::singleline(&mut text)
                .hint_text(hint)
                .desired_width(360.0),
        )
        .changed()
    {
        *tags = split_tags(&text);
    }
    ui.data_mut(|d| d.insert_temp(id, text));
}

/// One grid row: a small preview, the file name, and Choose / Clear buttons.
fn logo_row(
    ui: &mut Ui,
    idx: usize,
    s: &Series,
    kind: LogoKind,
    logo_ui: &mut LogoUi,
    library: Option<&Path>,
) {
    let title = match kind {
        LogoKind::Series => "Series logo",
        LogoKind::Game => "Game logo",
    };
    ui.label(title);
    ui.horizontal(|ui| {
        let name = kind.of(s).map(str::to_owned);
        if let (Some(name), Some(root)) = (&name, library) {
            let key = (s.id.clone(), kind, name.clone());
            let tex = logo_ui.textures.entry(key).or_insert_with(|| {
                let path = root.join(&s.id).join(name);
                match logos::load_preview(&path, PREVIEW_PX) {
                    Ok(img) => Some(ui.ctx().load_texture(
                        format!("logo-{}-{}", s.id, kind.stem()),
                        egui::ColorImage::from_rgba_unmultiplied(
                            [img.width, img.height],
                            &img.rgba,
                        ),
                        egui::TextureOptions::LINEAR,
                    )),
                    Err(e) => {
                        tracing::warn!("logo preview: {e}");
                        None
                    }
                }
            });
            match tex {
                Some(t) => {
                    ui.add(
                        egui::Image::new(&*t)
                            .max_height(48.0)
                            .alt_text(format!("{title} preview")),
                    );
                }
                None => {
                    ui.label(RichText::new("cannot read").color(theme::EV_DEATH));
                }
            }
        } else {
            ui.label(RichText::new("none").weak());
        }
        if widgets::button(ui, "Choose…").clicked() {
            logo_ui.pending.push(LogoAction::Pick(idx, kind));
        }
        if name.is_some() && widgets::button(ui, "Clear").clicked() {
            logo_ui.pending.push(LogoAction::Clear(idx, kind));
        }
    });
    ui.end_row();
}

/// A text field for an optional value; empty means `None`.
/// The episode a title pattern preview is made for.
#[derive(Clone, Debug)]
pub(super) struct PatternSample {
    pub episode: u32,
    pub subtitle: Option<String>,
}

impl PatternSample {
    /// A made-up episode for a series with no episodes.
    pub fn generic(last_episode: u32) -> PatternSample {
        PatternSample {
            episode: last_episode.max(1),
            subtitle: Some("Episode title".into()),
        }
    }
}

/// The error for the draft's title pattern, if it has one.
pub(super) fn pattern_error(s: &Series) -> Option<String> {
    s.title_pattern
        .as_deref()
        .and_then(|p| check_title_pattern(p).err())
}

/// Under the pattern field: the valid placeholders, the error when the
/// pattern is not valid, else a preview for the latest episode.
fn pattern_help(ui: &mut Ui, s: &Series, sample: &PatternSample) {
    ui.vertical(|ui| {
        ui.set_max_width(360.0);
        ui.label(
            RichText::new(format!("Placeholders: {TITLE_PLACEHOLDERS}"))
                .small()
                .color(theme::TEXT_MUTED),
        );
        if let Some(e) = pattern_error(s) {
            ui.label(RichText::new(e).small().color(theme::EV_DEATH));
        } else if let Some(p) = s.title_pattern.as_deref().filter(|p| !p.trim().is_empty()) {
            let title = expand_title_pattern(
                p,
                &s.name,
                s.game.as_deref(),
                Some(sample.episode),
                sample.subtitle.as_deref(),
            );
            ui.label(
                RichText::new(format!("Episode {}: {title}", sample.episode))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        }
    });
}

fn opt_text(ui: &mut Ui, value: &mut Option<String>, hint: &str) {
    let mut text = value.clone().unwrap_or_default();
    if ui
        .add(TextEdit::singleline(&mut text).hint_text(hint))
        .changed()
    {
        *value = Some(text).filter(|t| !t.is_empty());
    }
}

fn silence_rows(ui: &mut Ui, name: &str, s: &mut SilenceSettings) {
    ui.label(format!("{name} silent below"));
    ui.add(
        DragValue::new(&mut s.enter_db)
            .range(-100.0..=0.0)
            .suffix(" dBFS"),
    );
    ui.end_row();
    ui.label(format!("{name} audible above"));
    ui.add(
        DragValue::new(&mut s.leave_db)
            .range(-100.0..=0.0)
            .suffix(" dBFS"),
    );
    ui.end_row();
    ui.label(format!("{name} shortest silence"));
    ui.add(
        DragValue::new(&mut s.min_silence_secs)
            .range(0.1..=60.0)
            .speed(0.1)
            .suffix(" s"),
    );
    ui.end_row();
}

fn body(ui: &mut Ui, s: &mut AnalysisSettings) {
    widgets::section_header(ui, "Cuts");
    Grid::new("an_cuts").num_columns(2).show(ui, |ui| {
        use vodsmith_media::settings::DeadAirFrom;
        ui.label("Dead air from");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut s.dead_air_from, DeadAirFrom::Voice, "Voice only")
                .on_hover_text(
                    "A pause in your voice (the mic silent, nothing transcribed) is dead \
                     air, whatever the game does",
                );
            ui.selectable_value(&mut s.dead_air_from, DeadAirFrom::Everything, "Everything")
                .on_hover_text(
                    "The mic, game audio, picture, loading screens, game events and \
                     transcript, weighted (see Signal weights)",
                );
        });
        ui.end_row();
        ui.label("Dead-air threshold");
        ui.add(
            DragValue::new(&mut s.threshold)
                .range(0.0..=1.0)
                .speed(0.01),
        );
        ui.end_row();
        ui.label("Minimum cut length");
        ui.add(
            DragValue::new(&mut s.min_cut_secs)
                .range(0.5..=600.0)
                .speed(0.25)
                .suffix(" s"),
        );
        ui.end_row();
        ui.label("Cut no talking longer than").on_hover_text(
            "A stretch where you say nothing this long is proposed as a cut even while \
                 the game plays on (0 = off)",
        );
        ui.add(
            DragValue::new(&mut s.long_quiet_secs)
                .range(0.0..=3600.0)
                .speed(1.0)
                .suffix(" s"),
        );
        ui.end_row();
        ui.label("Trim ends: lead-in");
        ui.add(
            DragValue::new(&mut s.trim_lead_in_secs)
                .range(0.0..=60.0)
                .speed(0.05)
                .suffix(" s"),
        );
        ui.end_row();
        ui.label("Trim ends: tail-out");
        ui.add(
            DragValue::new(&mut s.trim_tail_out_secs)
                .range(0.0..=60.0)
                .speed(0.05)
                .suffix(" s"),
        );
        ui.end_row();
        ui.label("Shortest speech");
        ui.add(
            DragValue::new(&mut s.min_speech_secs)
                .range(0.05..=10.0)
                .speed(0.05)
                .suffix(" s"),
        );
        ui.end_row();
        ui.label("Voice-over first").on_hover_text(
            "The rough cut also finds the game's voice-over (transcribing the Game \
             audio), boosts the Game track over every line and ducks the Mic under it",
        );
        ui.checkbox(&mut s.rough_voice_over, "");
        ui.end_row();
    });
    ui.add_space(theme::SP_8);
    widgets::section_header(ui, "Audio");
    Grid::new("an_audio").num_columns(2).show(ui, |ui| {
        silence_rows(ui, "Mic", &mut s.mic);
        silence_rows(ui, "Game", &mut s.game);
    });
    ui.add_space(theme::SP_8);
    widgets::section_header(ui, "Video");
    Grid::new("an_video").num_columns(2).show(ui, |ui| {
        ui.label("Low activity below");
        ui.add(
            DragValue::new(&mut s.activity_low_diff)
                .range(0.0..=1.0)
                .speed(0.0005)
                .fixed_decimals(4),
        );
        ui.end_row();
        ui.label("Shortest low activity");
        ui.add(
            DragValue::new(&mut s.activity_low_min_secs)
                .range(0.5..=60.0)
                .speed(0.1)
                .suffix(" s"),
        );
        ui.end_row();
    });
    ui.add_space(theme::SP_8);
    egui::CollapsingHeader::new("Signal weights")
        .default_open(false)
        .show(ui, |ui| {
            let w = &mut s.weights;
            Grid::new("an_weights").num_columns(2).show(ui, |ui| {
                for (label, v) in [
                    ("Mic silent", &mut w.mic_silent),
                    ("Game audio low", &mut w.game_quiet),
                    ("Low visual change", &mut w.visual_low),
                    ("Loading screen", &mut w.loading),
                    ("No game events", &mut w.no_events),
                    ("No speech", &mut w.no_speech),
                ] {
                    ui.label(label);
                    ui.add(DragValue::new(v).range(0.0..=1.0).speed(0.01));
                    ui.end_row();
                }
            });
        });
    ui.add_space(theme::SP_8);
    widgets::section_header(ui, "Transcription");
    ui.horizontal(|ui| {
        ui.label("Whisper model");
        ComboBox::from_id_salt("an_model")
            .selected_text(s.whisper_model.clone())
            .show_ui(ui, |ui| {
                for m in models::MODELS {
                    ui.selectable_value(&mut s.whisper_model, m.name.to_string(), m.name);
                }
            });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_series_adds_updates_and_skips_blank() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library");
        let list = SeriesList::load_from(&path).unwrap();
        let nj = Series {
            id: "nj".into(),
            name: "NJ".into(),
            ..Default::default()
        };
        save_series(list, &[nj.clone(), Series::default()]).unwrap();
        let mut again = SeriesList::load_from(&path).unwrap();
        assert_eq!(again.series, vec![nj.clone()]);
        let edited = Series {
            last_episode: 4,
            ..nj
        };
        save_series(again.clone(), std::slice::from_ref(&edited)).unwrap();
        again = SeriesList::load_from(&path).unwrap();
        assert_eq!(again.series, vec![edited]);
        // A bad id is reported, not saved.
        let bad = Series {
            id: "Bad Id".into(),
            name: "x".into(),
            ..Default::default()
        };
        assert!(save_series(again, &[bad]).is_err());
    }

    #[test]
    fn save_series_keeps_a_layout_saved_while_the_dialog_was_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library");
        let mut list = SeriesList::load_from(&path).unwrap();
        let draft = Series {
            id: "nj".into(),
            name: "NJ".into(),
            ..Default::default()
        };
        list.add(draft.clone()).unwrap();
        // The layout editor saves while Settings holds the old draft.
        let layout = vodsmith_core::thumblayout::ThumbLayout::title_game(
            vodsmith_core::thumblayout::AssetRef::Font("Test Sans".into()),
        );
        list.edit("nj", |s| s.thumbnail_layout = Some(layout.clone()))
            .unwrap();
        let renamed = Series {
            name: "NJ 2".into(),
            ..draft
        };
        save_series(SeriesList::load_from(&path).unwrap(), &[renamed]).unwrap();
        let s = SeriesList::load_from(&path)
            .unwrap()
            .get("nj")
            .cloned()
            .unwrap();
        assert_eq!(s.name, "NJ 2");
        assert_eq!(s.thumbnail_layout, Some(layout));
    }

    fn png(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        image::RgbaImage::from_pixel(16, 8, image::Rgba([9, 99, 199, 255]))
            .save(&p)
            .unwrap();
        p
    }

    #[test]
    fn logo_pick_and_clear_update_the_draft_and_the_folder() {
        let t = tempfile::tempdir().unwrap();
        let lib = t.path().join("lib");
        let mut list = SeriesList::load_from(&lib).unwrap();
        list.add(Series {
            id: "nj".into(),
            name: "NJ".into(),
            game: Some("eq".into()),
            ..Default::default()
        })
        .unwrap();
        let mut d = SettingsDialog::default();
        d.open_in(AnalysisSettings::default(), &lib);
        d.apply_logo(0, LogoKind::Game, Some(&png(t.path(), "g.png")));
        assert_eq!(d.series[0].game_logo.as_deref(), Some("logos/game.png"));
        assert!(lib.join("nj/logos/game.png").is_file());
        assert!(d.error.is_none());

        // A new series of the same game starts with that logo.
        let fresh = Series {
            id: "sh".into(),
            name: "SH".into(),
            game: Some("eq".into()),
            ..Default::default()
        };
        save_series(SeriesList::load_from(&lib).unwrap(), &[fresh]).unwrap();
        assert!(lib.join("sh/logos/game.png").is_file());
        assert_eq!(
            SeriesList::load_from(&lib)
                .unwrap()
                .get("sh")
                .unwrap()
                .game_logo
                .as_deref(),
            Some("logos/game.png")
        );

        // A non-image is reported and changes nothing.
        let bad = t.path().join("b.png");
        std::fs::write(&bad, "text").unwrap();
        d.apply_logo(0, LogoKind::Series, Some(&bad));
        assert!(d.error.as_deref().unwrap().contains("logo"));
        assert!(d.series[0].series_logo.is_none());

        d.apply_logo(0, LogoKind::Game, None);
        assert!(d.series[0].game_logo.is_none());
        assert!(!lib.join("nj/logos/game.png").exists());
    }
}
