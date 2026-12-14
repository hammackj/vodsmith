//! Shorts: the Shorts panel, the crop keys the
//! frame over the preview sets, and the render requests. Every change to a
//! short is an `EditCommand` (`AddShort`, `EditShort`, `SetCropKeys`,
//! `RemoveShort`) returned to the app, which runs it as one undo step and
//! reports a refusal back through [`ShortsUi::report`].
//!
//! Where things are:
//! - top bar > Shorts opens the panel (a window);
//! - "New short from In/Out" (or from the selected clips / range) adds a
//!   short and selects it for cropping;
//! - a selected short shows its 9:16 frame over the preview, and the key
//!   strip under it (see `crop_overlay`);
//! - the length limit is a per-user setting, kept in egui's persisted memory
//!   like the wheel preference (`timeline::zoom::kdenlive_wheel`);
//! - each suggested highlight has a thumbnail (the frame in its middle), a
//!   Play button that plays just its range, and a number matching its band
//!   on the timeline ruler, where clicking the number selects it here.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{Id, Key, RichText, Ui};
use vodsmith_api::ShortSuggestion;
use vodsmith_core::edit::{CaptionsEdit, EditCommand, crop_at, crop_window_width, crop_x_bounds};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{
    CaptionLayout, CaptionStyle, CropKey, DEFAULT_SHORT_LIMIT, Project, Short, ShortId,
};
use vodsmith_core::time::{Ns, Range};
use vodsmith_media::jobs::{JobKind, JobState, JobStatus};
use vodsmith_media::shorts::{ShortJob, short_outputs, shorts_dir};

use super::crop_overlay::{CropEvent, CropView};
use super::{theme, widgets};

/// Bounds of the length limit setting, seconds.
pub const LIMIT_MIN_SECS: u32 = 5;
pub const LIMIT_MAX_SECS: u32 = 600;

fn limit_id() -> Id {
    // Saved in egui memory under its pre-rename (Cutline) id: keep it.
    Id::NULL.with("cutline_shorts_limit_secs")
}

/// The per-user length limit of a short (default 60 s).
pub fn limit(ctx: &egui::Context) -> Ns {
    let default = (DEFAULT_SHORT_LIMIT.0 / 1_000_000_000) as u32;
    let secs = ctx
        .data_mut(|d| d.get_persisted::<u32>(limit_id()))
        .unwrap_or(default)
        .clamp(LIMIT_MIN_SECS, LIMIT_MAX_SECS);
    Ns(i64::from(secs) * 1_000_000_000)
}

pub fn set_limit_secs(ctx: &egui::Context, secs: u32) {
    let secs = secs.clamp(LIMIT_MIN_SECS, LIMIT_MAX_SECS);
    ctx.data_mut(|d| d.insert_persisted(limit_id(), secs));
}

/// What the panel needs to know each frame.
pub struct Input<'a> {
    pub project: &'a Project,
    /// The In/Out marks, when both are set.
    pub in_out: Option<Range>,
    /// The selected range or clips.
    pub selection: Option<Range>,
    pub jobs: &'a [JobStatus],
    /// `<exports>/<name>`, where the shorts folder goes.
    pub export_dir: PathBuf,
    /// The highlights proposed and still open, best first: read from the
    /// shared session, so an agent's `suggest_shorts` shows up here.
    pub suggestions: &'a [ShortSuggestion],
    /// A Suggest run is in progress.
    pub suggesting: bool,
    /// Where the proxies are, for the suggestion thumbnails.
    pub paths: &'a ProjectPaths,
    /// The shorts made into their own video: their folders.
    pub videos: &'a std::collections::HashMap<ShortId, PathBuf>,
}

/// What the user asked for; the app carries it out.
#[derive(Default)]
pub struct Output {
    pub edits: Vec<EditCommand>,
    pub render: Option<ShortId>,
    pub cancel: Option<ShortId>,
    pub open_folder: Option<PathBuf>,
    pub seek: Option<Ns>,
    /// Suggest highlights was pressed.
    pub suggest: bool,
    /// Suggestions to turn into shorts (one undo step for all of them).
    pub accept: Vec<ShortSuggestion>,
    /// Suggestions to drop.
    pub reject: Vec<String>,
    /// Play just this range (a suggestion's Play button).
    pub play: Option<Range>,
    /// Make this short its own vertical video.
    pub make_video: Option<ShortId>,
    /// Open a short's video in the editor.
    pub open_video: Option<PathBuf>,
}

/// Width of a suggestion thumbnail in the list, points (16:9).
const THUMB_W: f32 = 96.0;

/// A suggestion's thumbnail, keyed by its id and range (an id is reused
/// only by a new session, but the range makes that safe too).
fn thumb_key(s: &ShortSuggestion) -> String {
    format!("{}@{}-{}", s.id, s.range.start.0, s.range.end.0)
}

/// The frame at source time `at` of `video`, 160 px wide. Decodes, so it
/// runs on a worker.
fn decode_thumb(video: &std::path::Path, at: Ns) -> Option<egui::ColorImage> {
    let grabber = vodsmith_media::thumbs::FrameGrabber::open(video).ok()?;
    let frame = grabber.grab(at).ok()?;
    let img = image::load_from_memory_with_format(&frame.png, image::ImageFormat::Png).ok()?;
    let small = img.thumbnail(160, 90).to_rgba8();
    let size = [small.width() as usize, small.height() as usize];
    Some(egui::ColorImage::from_rgba_unmultiplied(
        size,
        small.as_raw(),
    ))
}

#[derive(Default)]
pub struct ShortsUi {
    open: bool,
    /// The short being cropped.
    selected: Option<ShortId>,
    preview_crop: bool,
    sel_key: Option<usize>,
    /// Name edit buffers.
    names: HashMap<ShortId, String>,
    /// The last refusal, shown in the panel.
    error: Option<String>,
    /// A New short was sent; select the newest short when it lands.
    pending_select: bool,
    /// Delete was pressed with a crop key selected.
    delete_key: bool,
    /// What the last Suggest run found (or why nothing).
    suggest_note: Option<String>,
    /// The suggestion picked on the timeline ruler (highlighted here).
    selected_suggestion: Option<String>,
    /// Suggestion thumbnails: `None` while decoding or when there is no
    /// frame to show.
    thumbs: HashMap<String, Option<egui::TextureHandle>>,
    thumb_tx: Option<Sender<(String, Option<egui::ColorImage>)>>,
    thumb_rx: Option<Receiver<(String, Option<egui::ColorImage>)>>,
}

impl ShortsUi {
    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// A different project is open (or none).
    pub fn reset(&mut self) {
        *self = ShortsUi::default();
    }

    /// Opens the panel with suggestion `id` highlighted (its number was
    /// clicked on the timeline ruler).
    pub fn select_suggestion(&mut self, id: &str) {
        self.open = true;
        self.selected_suggestion = Some(id.to_string());
    }

    #[cfg(test)]
    pub fn selected_suggestion(&self) -> Option<&str> {
        self.selected_suggestion.as_deref()
    }

    #[cfg(test)]
    pub fn thumb_ready(&self, s: &ShortSuggestion) -> bool {
        self.thumbs.get(&thumb_key(s)).is_some_and(Option::is_some)
    }

    /// Starts decoding the thumbnails of new suggestions and takes in the
    /// finished ones.
    fn update_thumbs(&mut self, ctx: &egui::Context, input: &Input) {
        if self.thumb_rx.is_none() {
            let (tx, rx) = channel();
            self.thumb_tx = Some(tx);
            self.thumb_rx = Some(rx);
        }
        if let Some(rx) = &self.thumb_rx {
            while let Ok((key, img)) = rx.try_recv() {
                let tex = img.map(|i| ctx.load_texture(&key, i, egui::TextureOptions::LINEAR));
                self.thumbs.insert(key, tex);
            }
        }
        let keys: Vec<String> = input.suggestions.iter().map(thumb_key).collect();
        self.thumbs.retain(|k, _| keys.contains(k));
        for (s, key) in input.suggestions.iter().zip(keys) {
            if self.thumbs.contains_key(&key) {
                continue;
            }
            self.thumbs.insert(key.clone(), None);
            // Where the middle of the range comes from: the video proxy when
            // it is built (small, quick to decode), else the original.
            let mid = Ns(s.range.start.0 + s.range.len().0 / 2);
            let Ok((asset_id, source_at, _)) =
                vodsmith_media::framegrab::locate(input.project, mid)
            else {
                continue;
            };
            let Some(asset) = input.project.asset(asset_id) else {
                continue;
            };
            let proxy = vodsmith_media::proxy::video_path(&vodsmith_media::proxy::proxy_dir(
                input.paths,
                &asset.cache_key,
            ));
            let video = if proxy.is_file() {
                proxy
            } else {
                asset.path.clone()
            };
            let Some(tx) = self.thumb_tx.clone() else {
                continue;
            };
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send((key, decode_thumb(&video, source_at)));
                ctx.request_repaint();
            });
        }
    }

    #[cfg(test)]
    pub fn selected(&self) -> Option<ShortId> {
        self.selected
    }

    #[cfg(test)]
    pub fn preview_crop(&self) -> bool {
        self.preview_crop
    }

    /// The refusal of the last command (`None` = it worked).
    pub fn report(&mut self, refused: Option<String>) {
        if refused.is_some() {
            self.pending_select = false;
        }
        self.error = refused;
    }

    /// The outcome of a Suggest run, shown under the button.
    pub fn report_suggest(&mut self, note: Option<String>) {
        self.suggest_note = note;
    }

    #[cfg(test)]
    pub fn suggest_note(&self) -> Option<&str> {
        self.suggest_note.as_deref()
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Delete / Backspace remove the selected crop key; claimed before the
    /// keymap sees them (like the transcript's), but not while typing.
    pub fn claim_delete(&mut self, ctx: &egui::Context) {
        if self.selected.is_none() || self.sel_key.is_none() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let hit = ctx.input_mut(|i| {
            let a = i.consume_key(egui::Modifiers::NONE, Key::Delete);
            let b = i.consume_key(egui::Modifiers::NONE, Key::Backspace);
            a || b
        });
        self.delete_key |= hit;
    }

    /// The frame and strip for the preview, when a short is being cropped.
    pub fn crop_view(&self, project: &Project, playhead: Ns) -> Option<CropView> {
        let s = project.short(self.selected?)?;
        let (w, h) = (project.settings.width, project.settings.height);
        let bounds = crop_x_bounds(w, h);
        let rel = playhead - s.range.start;
        let at = (playhead >= s.range.start && playhead <= s.range.end).then_some(rel);
        Some(CropView {
            x: crop_at(s, rel).clamp(bounds.0, bounds.1),
            window: f64::from(crop_window_width(w, h)) / f64::from(w.max(1)),
            bounds,
            preview: self.preview_crop,
            keys: s.crop.iter().map(|k| k.at).collect(),
            len: s.range.len(),
            at,
            selected_key: self.sel_key.filter(|&i| i < s.crop.len()),
        })
    }

    /// Turns what the pointer did on the frame and strip (and a claimed
    /// Delete) into commands.
    pub fn apply_crop_events(
        &mut self,
        project: &Project,
        playhead: Ns,
        events: Vec<CropEvent>,
    ) -> Output {
        let mut out = Output::default();
        let Some(short) = self.selected.and_then(|id| project.short(id)) else {
            self.delete_key = false;
            return out;
        };
        let frame = project.settings.fps.frame_duration_approx();
        for ev in events {
            match ev {
                CropEvent::Select(i) => self.sel_key = i,
                CropEvent::Seek(rel) => out.seek = Some(short.range.start + rel),
                CropEvent::SetX(x) => {
                    if playhead < short.range.start || playhead > short.range.end {
                        self.error =
                            Some("Move the playhead into the short to set its crop".to_string());
                        continue;
                    }
                    let at = project.settings.fps.snap(playhead - short.range.start);
                    let keys = with_key(&short.crop, at, x, frame);
                    out.edits
                        .push(EditCommand::SetCropKeys { id: short.id, keys });
                }
                CropEvent::MoveKey { index, to } => {
                    if let Some(keys) =
                        with_key_moved(&short.crop, index, to, frame, short.range.len())
                    {
                        self.sel_key = keys.1;
                        out.edits.push(EditCommand::SetCropKeys {
                            id: short.id,
                            keys: keys.0,
                        });
                    }
                }
            }
        }
        if std::mem::take(&mut self.delete_key)
            && let Some(i) = self.sel_key.filter(|&i| i < short.crop.len())
        {
            let mut keys = short.crop.clone();
            keys.remove(i);
            self.sel_key = None;
            out.edits
                .push(EditCommand::SetCropKeys { id: short.id, keys });
        }
        out
    }

    /// The Shorts panel.
    pub fn show(&mut self, ctx: &egui::Context, input: &Input) -> Output {
        let mut out = Output::default();
        if self.pending_select {
            self.pending_select = false;
            if let Some(newest) = input.project.shorts.iter().max_by_key(|s| s.id) {
                self.selected = Some(newest.id);
                self.sel_key = None;
                out.seek = Some(newest.range.start);
            }
        }
        if self
            .selected
            .is_some_and(|id| input.project.short(id).is_none())
        {
            self.selected = None;
            self.sel_key = None;
        }
        self.names
            .retain(|id, _| input.project.short(*id).is_some());
        if !self.open {
            return out;
        }
        self.update_thumbs(ctx, input);
        // An agent can add suggestions at any time and nothing wakes the UI
        // for that (no project change), so look again soon.
        ctx.request_repaint_after(std::time::Duration::from_millis(400));
        let mut open = true;
        egui::Window::new("Shorts")
            .id(Id::unique("shorts-panel"))
            .open(&mut open)
            .default_width(440.0)
            .default_pos(ctx.content_rect().right_top() + egui::vec2(-470.0, 70.0))
            .show(ctx, |ui| {
                self.contents(ui, ctx, input, &mut out);
            });
        if !open {
            self.open = false;
        }
        out
    }

    fn contents(&mut self, ui: &mut Ui, ctx: &egui::Context, input: &Input, out: &mut Output) {
        let project = input.project;
        let limit_now = limit(ctx);

        // New short, from In/Out, else from the selection.
        let (range, label) = match (input.in_out, input.selection) {
            (Some(r), _) => (Some(r), "New short from In/Out"),
            (None, Some(r)) => (Some(r), "New short from selection"),
            (None, None) => (None, "New short from In/Out"),
        };
        ui.horizontal(|ui| {
            let clicked = ui
                .add_enabled_ui(range.is_some(), |ui| {
                    widgets::primary_button(ui, label, theme::BUTTON_H)
                })
                .inner
                .clicked();
            if clicked && let Some(range) = range {
                self.error = None;
                self.pending_select = true;
                out.edits.push(EditCommand::AddShort {
                    name: new_name(project),
                    range,
                    captions: None,
                    max_len: Some(limit_now),
                });
            }
            ui.label("Length limit");
            let mut secs = (limit_now.0 / 1_000_000_000) as u32;
            if ui
                .add(
                    egui::DragValue::new(&mut secs)
                        .range(LIMIT_MIN_SECS..=LIMIT_MAX_SECS)
                        .suffix(" s"),
                )
                .changed()
            {
                set_limit_secs(ctx, secs);
            }
        });
        if range.is_none() {
            ui.label(
                RichText::new("Set In (I) and Out (O) on the timeline, or select clips.")
                    .color(theme::TEXT_MUTED),
            );
        }
        if let Some(e) = &self.error {
            ui.colored_label(theme::EV_DEATH, e);
        }
        self.suggestions(ui, input, out);
        ui.separator();
        if project.shorts.is_empty() {
            ui.label(RichText::new("No shorts yet.").color(theme::TEXT_MUTED));
        }
        for s in &project.shorts {
            ui.push_id(s.id, |ui| self.row(ui, input, s, limit_now, out));
            ui.separator();
        }
    }

    /// The Suggested list: Suggest highlights, then one row per proposal.
    fn suggestions(&mut self, ui: &mut Ui, input: &Input, out: &mut Output) {
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Suggested").strong());
            let busy = input.suggesting;
            if ui
                .add_enabled(!busy, egui::Button::new("Suggest highlights"))
                .on_hover_text("Find moments worth a short, up to the length limit")
                .clicked()
            {
                self.suggest_note = None;
                out.suggest = true;
            }
            if busy {
                ui.spinner();
            }
            if ui
                .add_enabled(
                    !input.suggestions.is_empty(),
                    egui::Button::new("Accept all"),
                )
                .clicked()
            {
                self.error = None;
                self.pending_select = true;
                out.accept = input.suggestions.to_vec();
            }
        });
        if let Some(n) = &self.suggest_note
            && input.suggestions.is_empty()
        {
            ui.label(RichText::new(n).color(theme::TEXT_MUTED));
        }
        let revision = input.project.revision;
        for (i, s) in input.suggestions.iter().enumerate() {
            let selected = self.selected_suggestion.as_deref() == Some(s.id.as_str());
            let frame = egui::Frame::new()
                .inner_margin(theme::SP_4)
                .corner_radius(4)
                .fill(if selected {
                    theme::ACCENT_TINT
                } else {
                    egui::Color32::TRANSPARENT
                });
            ui.push_id(&s.id, |ui| {
                frame.show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let size = egui::vec2(THUMB_W, THUMB_W * 9.0 / 16.0);
                        match self.thumbs.get(&thumb_key(s)).and_then(Option::as_ref) {
                            Some(tex) => {
                                ui.add(egui::Image::new((tex.id(), size)));
                            }
                            None => {
                                let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
                                ui.painter().rect_filled(rect, 2, theme::SURFACE_3);
                            }
                        }
                        ui.vertical(|ui| {
                            ui.horizontal(|ui| {
                                // The number on the timeline ruler's band.
                                ui.label(widgets::mono_text(format!("{}", i + 1)).strong());
                                let text = format!(
                                    "{} to {} ({})",
                                    s.range.start.to_clock(),
                                    s.range.end.to_clock(),
                                    s.range.len().to_clock()
                                );
                                if ui
                                    .add(egui::Button::new(widgets::mono_text(text)).frame(false))
                                    .on_hover_text("Jump to it")
                                    .clicked()
                                {
                                    out.seek = Some(s.range.start);
                                }
                                if s.revision != revision {
                                    ui.colored_label(theme::EV_LEVEL, "stale").on_hover_text(
                                        "The timeline changed since this was suggested",
                                    );
                                }
                            });
                            ui.horizontal(|ui| {
                                if widgets::button(ui, "\u{25b6} Play")
                                    .on_hover_text("Play just this range")
                                    .clicked()
                                {
                                    self.selected_suggestion = Some(s.id.clone());
                                    out.play = Some(s.range);
                                }
                                if widgets::button(ui, "Accept").clicked() {
                                    self.error = None;
                                    self.pending_select = true;
                                    out.accept = vec![s.clone()];
                                }
                                if widgets::button(ui, "Reject").clicked() {
                                    out.reject.push(s.id.clone());
                                }
                            });
                            ui.label(RichText::new(&s.reason).color(theme::TEXT_MUTED));
                        });
                    });
                });
            });
        }
    }

    fn row(&mut self, ui: &mut Ui, input: &Input, s: &Short, limit_now: Ns, out: &mut Output) {
        let project = input.project;
        let is_selected = self.selected == Some(s.id);
        ui.horizontal(|ui| {
            let buf = self.names.entry(s.id).or_insert_with(|| s.name.clone());
            let r = ui.add(egui::TextEdit::singleline(buf).desired_width(160.0));
            if !r.has_focus() && !r.lost_focus() && *buf != s.name {
                *buf = s.name.clone();
            }
            if r.lost_focus() && buf.trim() != s.name {
                self.error = None;
                out.edits.push(EditCommand::EditShort {
                    id: s.id,
                    name: Some(buf.clone()),
                    range: None,
                    captions: None,
                    max_len: None,
                    hide_titles: None,
                });
            }
            ui.label(widgets::mono_text(format!(
                "{} to {} ({})",
                s.range.start.to_clock(),
                s.range.end.to_clock(),
                s.range.len().to_clock()
            )));
        });
        ui.horizontal_wrapped(|ui| {
            let crop_label = if is_selected { "Done cropping" } else { "Crop" };
            if widgets::button(ui, crop_label)
                .on_hover_text("Show the 9:16 frame over the preview")
                .clicked()
            {
                if is_selected {
                    self.selected = None;
                } else {
                    self.selected = Some(s.id);
                    out.seek = Some(s.range.start);
                }
                self.sel_key = None;
            }
            let mut captions = s.captions.is_some();
            if ui.checkbox(&mut captions, "Captions").changed() {
                self.error = None;
                out.edits.push(EditCommand::EditShort {
                    id: s.id,
                    name: None,
                    range: None,
                    captions: Some(if captions {
                        CaptionsEdit::Set(CaptionStyle::default())
                    } else {
                        CaptionsEdit::Off
                    }),
                    max_len: None,
                    hide_titles: None,
                });
            }
            if let Some(cur) = s.captions {
                // Lines, or groups of 1-3 words with the spoken word lit.
                for (layout, label, tip) in [
                    (CaptionLayout::Lines, "Lines", "Wrapped caption lines"),
                    (
                        CaptionLayout::Words,
                        "Words",
                        "One to three words at a time, the spoken word highlighted",
                    ),
                ] {
                    if ui
                        .selectable_label(cur.style == layout, label)
                        .on_hover_text(tip)
                        .clicked()
                        && cur.style != layout
                    {
                        self.error = None;
                        out.edits.push(EditCommand::EditShort {
                            id: s.id,
                            name: None,
                            range: None,
                            captions: Some(CaptionsEdit::Set(CaptionStyle {
                                style: layout,
                                ..cur
                            })),
                            max_len: None,
                            hide_titles: None,
                        });
                    }
                }
            }
            let can_range = input.in_out.is_some_and(|r| r != s.range);
            if ui
                .add_enabled(can_range, egui::Button::new("Use In/Out"))
                .on_hover_text("Change this short's range to the In/Out marks")
                .clicked()
                && let Some(r) = input.in_out
            {
                self.error = None;
                out.edits.push(EditCommand::EditShort {
                    id: s.id,
                    name: None,
                    range: Some(r),
                    captions: None,
                    max_len: Some(limit_now),
                    hide_titles: None,
                });
            }
            match input.videos.get(&s.id) {
                Some(dir) => {
                    if widgets::button(ui, "Open video")
                        .on_hover_text("Open this short's own vertical video in the editor")
                        .clicked()
                    {
                        out.open_video = Some(dir.clone());
                    }
                }
                None => {
                    if widgets::button(ui, "Make video")
                        .on_hover_text(
                            "Make this short its own 1080x1920 video, with its own timeline \
                             and export (listed under the series' Shorts)",
                        )
                        .clicked()
                    {
                        self.error = None;
                        out.make_video = Some(s.id);
                    }
                }
            }
            if widgets::button(ui, "Remove").clicked() {
                self.error = None;
                out.edits.push(EditCommand::RemoveShort { id: s.id });
            }
        });

        // Titles are not reframed by the render.
        let titles = project.clips.iter().any(|c| {
            c.is_title() && Range::new(c.timeline_start, c.timeline_end()).overlaps(s.range)
        });
        if titles || s.hide_titles {
            if titles && !s.hide_titles {
                ui.colored_label(
                    theme::EV_LEVEL,
                    "This range has titles. They are not reframed and may be cut off.",
                );
            }
            let mut hide = s.hide_titles;
            if ui
                .checkbox(&mut hide, "Hide titles in this short")
                .changed()
            {
                self.error = None;
                out.edits.push(EditCommand::EditShort {
                    id: s.id,
                    name: None,
                    range: None,
                    captions: None,
                    max_len: None,
                    hide_titles: Some(hide),
                });
            }
        }

        if is_selected {
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.preview_crop, "Preview crop");
                let has_keys = !s.crop.is_empty();
                if ui
                    .add_enabled(has_keys, egui::Button::new("Clear crop keys"))
                    .clicked()
                {
                    self.sel_key = None;
                    out.edits.push(EditCommand::SetCropKeys {
                        id: s.id,
                        keys: Vec::new(),
                    });
                }
            });
            ui.label(
                RichText::new(
                    "Drag the frame over the preview to set the crop at the playhead. \
                     Diamonds under it are the keys: drag to move, Delete to remove.",
                )
                .color(theme::TEXT_MUTED),
            );
        }

        self.render_controls(ui, input, s, out);
    }

    fn render_controls(&mut self, ui: &mut Ui, input: &Input, s: &Short, out: &mut Output) {
        let key = ShortJob::key(s.id);
        let status = input
            .jobs
            .iter()
            .filter(|j| j.kind == JobKind::Short && j.asset == key)
            .max_by_key(|j| j.id);
        let outputs = short_outputs(&input.export_dir, input.project, s);
        ui.horizontal(|ui| match status {
            Some(j) if !j.state.is_finished() => {
                ui.add(
                    egui::ProgressBar::new(j.progress.clamp(0.0, 1.0))
                        .desired_width(180.0)
                        .text(if j.message.is_empty() {
                            "queued".to_string()
                        } else {
                            j.message.clone()
                        }),
                );
                if widgets::button(ui, "Cancel render").clicked() {
                    out.cancel = Some(s.id);
                }
            }
            _ => {
                if widgets::button(ui, "Render").clicked() {
                    self.error = None;
                    out.render = Some(s.id);
                }
                match status.map(|j| &j.state) {
                    Some(JobState::Failed(e)) => {
                        ui.colored_label(theme::EV_DEATH, format!("Render failed: {e}"));
                    }
                    Some(JobState::Cancelled) => {
                        ui.label(RichText::new("Render cancelled").color(theme::TEXT_MUTED));
                    }
                    _ => {}
                }
                if outputs.video.exists() {
                    ui.label(
                        RichText::new(format!(
                            "Rendered: {}",
                            outputs
                                .video
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default()
                        ))
                        .color(theme::TEXT_MUTED),
                    );
                }
            }
        });
        let folder = shorts_dir(&input.export_dir);
        if ui
            .add_enabled(folder.exists(), egui::Button::new("Open folder"))
            .clicked()
        {
            out.open_folder = Some(folder);
        }
    }
}

/// "Short 1", "Short 2", ...: the first name no short has.
pub fn new_name(project: &Project) -> String {
    (1..)
        .map(|n| format!("Short {n}"))
        .find(|name| project.shorts.iter().all(|s| &s.name != name))
        .expect("endless range")
}

/// `keys` with a key at `at` holding `x`: a key within half a frame of `at`
/// is moved, else one is inserted.
pub fn with_key(keys: &[CropKey], at: Ns, x: f64, frame: Ns) -> Vec<CropKey> {
    let mut out: Vec<CropKey> = keys.to_vec();
    match out
        .iter_mut()
        .find(|k| (k.at.0 - at.0).abs() * 2 < frame.0.max(1))
    {
        Some(k) => k.x = x,
        None => {
            out.push(CropKey { at, x });
            out.sort_by_key(|k| k.at);
        }
    }
    out
}

/// `keys` with key `index` moved to `to`, kept at least a frame from its
/// neighbours and inside `0 ..= len`; also the key's new index. `None` for
/// an unknown index.
pub fn with_key_moved(
    keys: &[CropKey],
    index: usize,
    to: Ns,
    frame: Ns,
    len: Ns,
) -> Option<(Vec<CropKey>, Option<usize>)> {
    let key = keys.get(index)?;
    let lo = index
        .checked_sub(1)
        .map_or(Ns::ZERO, |i| keys[i].at + frame);
    let hi = keys.get(index + 1).map_or(len, |k| k.at - frame);
    let at = if hi < lo { key.at } else { to.max(lo).min(hi) };
    let mut out = keys.to_vec();
    out[index].at = at;
    Some((out, Some(index)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(at: i64, x: f64) -> CropKey {
        CropKey { at: Ns(at), x }
    }

    #[test]
    fn a_key_near_the_playhead_is_moved_else_one_is_added_in_order() {
        let keys = [k(0, 0.3), k(100, 0.6)];
        let moved = with_key(&keys, Ns(98), 0.4, Ns(10));
        assert_eq!(moved, vec![k(0, 0.3), k(100, 0.4)]);
        let added = with_key(&keys, Ns(50), 0.5, Ns(10));
        assert_eq!(added, vec![k(0, 0.3), k(50, 0.5), k(100, 0.6)]);
        assert_eq!(with_key(&[], Ns(7), 0.5, Ns(10)), vec![k(7, 0.5)]);
    }

    #[test]
    fn a_dragged_key_stays_between_its_neighbours() {
        let keys = [k(0, 0.3), k(100, 0.6), k(200, 0.5)];
        let (v, _) = with_key_moved(&keys, 1, Ns(500), Ns(10), Ns(300)).unwrap();
        assert_eq!(v[1].at, Ns(190));
        let (v, _) = with_key_moved(&keys, 1, Ns(-5), Ns(10), Ns(300)).unwrap();
        assert_eq!(v[1].at, Ns(10));
        let (v, _) = with_key_moved(&keys, 2, Ns(900), Ns(10), Ns(300)).unwrap();
        assert_eq!(v[2].at, Ns(300));
        assert!(with_key_moved(&keys, 3, Ns(1), Ns(10), Ns(300)).is_none());
    }

    #[test]
    fn default_names_skip_taken_ones() {
        let mut p = vodsmith_core::testutil::project_with_assets();
        assert_eq!(new_name(&p), "Short 1");
        p.shorts.push(Short {
            id: ShortId(50),
            name: "Short 1".into(),
            range: Range::new(Ns(0), Ns(10)),
            crop: Vec::new(),
            captions: None,
            hide_titles: false,
            created_by: vodsmith_core::model::Author::User,
        });
        assert_eq!(new_name(&p), "Short 2");
    }
}
