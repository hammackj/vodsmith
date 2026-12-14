//! The "New series" and "Edit series" dialog of the gallery: name,
//! id, game, title pattern, thumbnail template, the two logos, the intro and
//! outro clips and the number the next episode gets. The form rows are the settings dialog's Series
//! rows.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use egui::{Align2, Grid, RichText, TextEdit};
use vodsmith_core::model::{BookendTransition, TransitionKind};
use vodsmith_core::series::{Series, check_series_id};
use vodsmith_core::time::Ns;
use vodsmith_media::gallery::slugify;
use vodsmith_media::logos::{self, LogoKind};
use vodsmith_media::series::{apply_pattern_updates, pattern_updates};
use vodsmith_media::series_assets::{self, AssetKind};

use super::analysis_settings::{PatternSample, pattern_error, save_series, series_rows};

/// The title pattern a series starts with: episode title, series, number.
pub const DEFAULT_TITLE_PATTERN: &str = "{subtitle} - {series} - {ep}";
use super::start::SeriesStore;
use super::{theme, widgets};

/// What happens to a logo when the dialog is saved.
#[derive(Clone, Debug, Default, PartialEq)]
enum LogoChoice {
    #[default]
    Keep,
    Set(PathBuf),
    Clear,
}

/// The series' intro or outro clip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bookend {
    Intro,
    Outro,
}

impl Bookend {
    fn label(self) -> &'static str {
        match self {
            Bookend::Intro => "Intro",
            Bookend::Outro => "Outro",
        }
    }
}

/// What the user did this frame.
#[derive(Debug, PartialEq)]
pub enum DialogOutcome {
    None,
    /// Saved this series id.
    Saved(String),
    Cancelled,
}

pub struct SeriesDialog {
    new: bool,
    draft: Series,
    /// The user typed an id, so it no longer follows the name.
    id_touched: bool,
    series_logo: LogoChoice,
    game_logo: LogoChoice,
    error: Option<String>,
    /// The series as stored when the dialog opened (edit only).
    original: Option<Series>,
    /// What the pattern preview is made for.
    sample: PatternSample,
    /// Result of "Update following episodes".
    note: Option<String>,
    picker: Option<Receiver<(LogoKind, Option<PathBuf>)>>,
    /// More series logos to add on save (episodes alternate between them),
    /// and stored ones to remove.
    alt_add: Vec<PathBuf>,
    alt_remove: Vec<String>,
    alt_picker: Option<Receiver<Option<PathBuf>>>,
    /// A clip chosen with "Choose clip…": copied into the series' video
    /// assets and set as the intro / outro on save.
    intro_file: Option<PathBuf>,
    outro_file: Option<PathBuf>,
    clip_picker: Option<Receiver<(Bookend, Option<PathBuf>)>>,
    /// A Save that copies a clip, running on a worker.
    saving: Option<Receiver<Result<String, String>>>,
    /// "Thumbnail layout…" was clicked.
    layout_request: bool,
    /// The series' video assets, read when the dialog first shows.
    videos: Option<Vec<String>>,
    /// The library's outros `(id, name)`, read with the videos.
    outros: Vec<(String, String)>,
    /// "Next episode" as typed; saved as `last_episode` = this - 1.
    next: String,
    /// The highest episode number that already exists (0 = none). A new
    /// episode never gets a number at or below it.
    existing: u32,
}

impl SeriesDialog {
    pub fn new_series() -> SeriesDialog {
        SeriesDialog::with(Series::default(), true)
    }

    pub fn edit(series: Series) -> SeriesDialog {
        SeriesDialog::with(series, false)
    }

    fn with(mut draft: Series, new: bool) -> SeriesDialog {
        // The pattern is in the field to edit, not a hint to retype: a
        // series without one starts from the default format. The original stays as it was, so saving shows it
        // as a change.
        let original = (!new).then(|| draft.clone());
        if draft.title_pattern.is_none() {
            draft.title_pattern = Some(DEFAULT_TITLE_PATTERN.into());
        }
        SeriesDialog {
            new,
            id_touched: false,
            series_logo: LogoChoice::Keep,
            game_logo: LogoChoice::Keep,
            error: None,
            original,
            sample: PatternSample::generic(draft.last_episode),
            next: draft.last_episode.saturating_add(1).to_string(),
            note: None,
            draft,
            picker: None,
            alt_add: Vec::new(),
            alt_remove: Vec::new(),
            alt_picker: None,
            intro_file: None,
            outro_file: None,
            clip_picker: None,
            saving: None,
            layout_request: false,
            videos: None,
            outros: Vec::new(),
            existing: 0,
        }
    }

    /// The number the gallery offers next (`next`) and the highest existing
    /// episode, so the field shows what "New episode" will use.
    pub fn with_next(mut self, next: u32, existing: u32) -> SeriesDialog {
        self.next = next.to_string();
        self.existing = existing;
        self
    }

    /// The typed next episode, if it is a number from 1.
    fn next_number(&self) -> Option<u32> {
        self.next.trim().parse::<u32>().ok().filter(|n| *n >= 1)
    }

    /// The "Next episode" row (in the dialog's grid).
    fn next_row(&mut self, ui: &mut egui::Ui) {
        ui.label(if self.new {
            "First episode"
        } else {
            "Next episode"
        });
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut self.next).desired_width(60.0));
            let note = match self.next_number() {
                None => Some("a number from 1".to_string()),
                Some(n) if n <= self.existing => Some(format!(
                    "#{} already exists, so the next one is #{}",
                    self.existing,
                    self.existing + 1
                )),
                Some(_) => None,
            };
            if let Some(n) = note {
                ui.label(RichText::new(n).color(theme::TEXT_MUTED));
            }
        });
        ui.end_row();
    }

    /// Preview the pattern for this episode (the series' latest).
    pub fn with_latest(mut self, episode: u32, subtitle: Option<String>) -> SeriesDialog {
        self.sample = PatternSample { episode, subtitle };
        self
    }

    /// Retitles the episodes that follow the stored pattern (saving the
    /// series first), and says how many changed.
    fn update_following(&mut self, store: &SeriesStore) {
        self.note = None;
        let Some(old) = self.original.clone() else {
            return;
        };
        if let Err(e) = self.job().run(store) {
            self.error = Some(e);
            return;
        }
        // The chosen clips are in the series now; a later Save must not
        // copy them again.
        self.intro_file = None;
        self.outro_file = None;
        let list = match store.list() {
            Ok(l) => l,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let Some(new) = list.get(&old.id).cloned() else {
            return;
        };
        let updates = pattern_updates(&list, &old, &new);
        let results = apply_pattern_updates(&updates);
        let done = results.iter().filter(|r| r.is_ok()).count();
        let skipped: Vec<String> = results
            .iter()
            .zip(&updates)
            .filter_map(|(r, u)| r.as_ref().err().map(|e| format!("#{} ({e})", u.episode)))
            .collect();
        self.original = Some(new);
        self.error = None;
        self.note = Some(if skipped.is_empty() {
            format!("Updated {done} episode title(s).")
        } else {
            format!(
                "Updated {done} episode title(s); skipped {}.",
                skipped.join(", ")
            )
        });
    }

    fn title(&self) -> &'static str {
        if self.new {
            "New series"
        } else {
            "Edit series"
        }
    }

    fn clip_file(&mut self, b: Bookend) -> &mut Option<PathBuf> {
        match b {
            Bookend::Intro => &mut self.intro_file,
            Bookend::Outro => &mut self.outro_file,
        }
    }

    fn clip_slot(&mut self, b: Bookend) -> &mut Option<String> {
        match b {
            Bookend::Intro => &mut self.draft.intro,
            Bookend::Outro => &mut self.draft.outro,
        }
    }

    #[cfg(test)]
    pub fn set_clip_for_test(&mut self, outro: bool, src: PathBuf) {
        let b = if outro {
            Bookend::Outro
        } else {
            Bookend::Intro
        };
        *self.clip_file(b) = Some(src);
    }

    fn pick_clip(&mut self, ctx: &egui::Context, b: Bookend) {
        if self.clip_picker.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.clip_picker = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title(format!("Choose the {} clip", b.label().to_lowercase()))
                .add_filter("Video", &["mp4", "mov", "mkv", "webm", "avi"])
                .pick_file();
            let _ = tx.send((b, picked));
            ctx.request_repaint();
        });
    }

    fn choice(&mut self, kind: LogoKind) -> &mut LogoChoice {
        match kind {
            LogoKind::Series => &mut self.series_logo,
            LogoKind::Game => &mut self.game_logo,
        }
    }

    #[cfg(test)]
    pub fn title_pattern_for_test(&self) -> Option<&str> {
        self.draft.title_pattern.as_deref()
    }

    #[cfg(test)]
    pub fn set_logo_for_test(&mut self, kind: LogoKind, src: PathBuf) {
        *self.choice(kind) = LogoChoice::Set(src);
    }

    #[cfg(test)]
    pub fn set_bookends_for_test(&mut self, intro: &str, outro: &str, t: BookendTransition) {
        self.draft.intro = Some(intro.to_string());
        self.draft.outro = Some(outro.to_string());
        self.draft.intro_transition = Some(t);
    }

    fn pick(&mut self, ctx: &egui::Context, kind: LogoKind) {
        if self.picker.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.picker = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title(format!("Choose the {} logo", kind.stem()))
                .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                .pick_file();
            let _ = tx.send((kind, picked));
            ctx.request_repaint();
        });
    }

    fn logo_row(&mut self, ui: &mut egui::Ui, kind: LogoKind) {
        let (title, current) = match kind {
            LogoKind::Series => ("Series logo", self.draft.series_logo.clone()),
            LogoKind::Game => ("Game logo", self.draft.game_logo.clone()),
        };
        ui.label(title);
        let text = match self.choice(kind).clone() {
            LogoChoice::Set(p) => p
                .file_name()
                .map_or(String::new(), |n| n.to_string_lossy().into_owned()),
            LogoChoice::Clear => "none".to_string(),
            LogoChoice::Keep => current.clone().unwrap_or_else(|| "none".to_string()),
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(text).weak());
            if widgets::button(ui, &format!("Choose {} logo…", kind.stem())).clicked() {
                self.pick(ui.ctx(), kind);
            }
            let has = !matches!(self.choice(kind), LogoChoice::Clear)
                && (current.is_some() || matches!(self.choice(kind), LogoChoice::Set(_)));
            if has && widgets::button(ui, &format!("Clear {} logo", kind.stem())).clicked() {
                *self.choice(kind) = LogoChoice::Clear;
            }
        });
        ui.end_row();
    }

    /// More series logos: logo 2, 3... (the stored ones, then those added
    /// in this dialog), each removable, and "Add series logo…". An episode
    /// picks one in its Episode panel.
    fn alt_logo_row(&mut self, ui: &mut egui::Ui) {
        ui.label("More series logos");
        ui.vertical(|ui| {
            let kept: Vec<String> = self
                .draft
                .series_logo_alts
                .iter()
                .filter(|a| !self.alt_remove.contains(a))
                .cloned()
                .collect();
            let mut n = 2;
            for name in kept {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Logo {n}: {name}")).weak());
                    if widgets::button(ui, &format!("Remove logo {n}")).clicked() {
                        self.alt_remove.push(name.clone());
                    }
                });
                n += 1;
            }
            let mut drop = None;
            for (i, p) in self.alt_add.iter().enumerate() {
                let file = p
                    .file_name()
                    .map_or(String::new(), |f| f.to_string_lossy().into_owned());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Logo {n}: {file} (new)")).weak());
                    if widgets::button(ui, &format!("Remove logo {n}")).clicked() {
                        drop = Some(i);
                    }
                });
                n += 1;
            }
            if let Some(i) = drop {
                self.alt_add.remove(i);
            }
            if widgets::button(ui, "Add series logo…")
                .on_hover_text("Another logo for this series: each episode picks one")
                .clicked()
                && self.alt_picker.is_none()
            {
                let (tx, rx) = channel();
                self.alt_picker = Some(rx);
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let picked = rfd::FileDialog::new()
                        .set_title("Add a series logo")
                        .add_filter("Images", &["png", "jpg", "jpeg", "webp"])
                        .pick_file();
                    let _ = tx.send(picked);
                    ctx.request_repaint();
                });
            }
        });
        ui.end_row();
    }

    /// The intro, outro and transition rows. The video assets are
    /// the ones in the series' Assets tab, so a new series has none yet.
    fn bookend_rows(&mut self, ui: &mut egui::Ui, store: &SeriesStore) {
        if self.videos.is_none() {
            self.outros = store
                .list()
                .ok()
                .and_then(|l| l.root().map(Path::to_path_buf))
                .and_then(|r| vodsmith_media::outros::OutroList::load_from(&r).ok())
                .map(|l| l.outros.into_iter().map(|o| (o.id, o.name)).collect())
                .unwrap_or_default();
        }
        let videos = self.videos.get_or_insert_with(|| {
            store
                .list()
                .ok()
                .and_then(|l| l.dir_of(&self.draft.id).map(Path::to_path_buf))
                .map(|dir| {
                    series_assets::list(&dir)
                        .into_iter()
                        .filter(|a| a.kind == AssetKind::Video)
                        .map(|a| a.name)
                        .collect()
                })
                .unwrap_or_default()
        });
        let videos = videos.clone();
        for b in [Bookend::Intro, Bookend::Outro] {
            let label = ui.label(b.label());
            if b == Bookend::Outro {
                label.on_hover_text(
                    "With none chosen, an outro linked to this series or its game is used",
                );
            }
            let file = self.clip_file(b).clone();
            let link = (b == Bookend::Outro)
                .then(|| self.draft.outro_link.clone())
                .flatten();
            let shown = match (&file, &link) {
                (Some(p), _) => p
                    .file_name()
                    .map_or(String::new(), |n| n.to_string_lossy().into_owned()),
                (None, Some(id)) => outro_label(&self.outros, id),
                (None, None) => self
                    .clip_slot(b)
                    .clone()
                    .unwrap_or_else(|| "none".to_string()),
            };
            let mut picked: Option<Option<String>> = None;
            let mut picked_outro: Option<String> = None;
            let mut choose = false;
            let outros = if b == Bookend::Outro {
                self.outros.clone()
            } else {
                Vec::new()
            };
            ui.horizontal(|ui| {
                egui::ComboBox::from_id_salt(format!("series_{}", b.label()))
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(false, "none").clicked() {
                            picked = Some(None);
                        }
                        // The library's outros first.
                        for (id, _) in &outros {
                            if ui
                                .selectable_label(false, outro_label(&outros, id))
                                .clicked()
                            {
                                picked_outro = Some(id.clone());
                            }
                        }
                        if !outros.is_empty() && !videos.is_empty() {
                            ui.separator();
                        }
                        // A name whose file was removed stays selectable so it
                        // can be seen and cleared.
                        for v in &videos {
                            if ui.selectable_label(false, v).clicked() {
                                picked = Some(Some(v.clone()));
                            }
                        }
                    });
                choose = widgets::button(ui, "Choose clip\u{2026}").clicked();
            });
            if let Some(v) = picked {
                *self.clip_file(b) = None;
                *self.clip_slot(b) = v;
                if b == Bookend::Outro {
                    self.draft.outro_link = None;
                }
            }
            if let Some(id) = picked_outro {
                self.outro_file = None;
                self.draft.outro = None;
                self.draft.outro_link = Some(id);
            }
            if choose {
                self.pick_clip(ui.ctx(), b);
            }
            ui.end_row();
        }
        if videos.is_empty() {
            ui.label("");
            ui.label(
                RichText::new("Choose a short clip, or add videos in the series Assets tab.")
                    .weak(),
            );
            ui.end_row();
        }
        ui.label("Intro/outro transition");
        ui.horizontal(|ui| {
            let t = &mut self.draft.intro_transition;
            let name = t.map_or("none", |t| t.kind.name());
            egui::ComboBox::from_id_salt("series_bookend_transition")
                .selected_text(name)
                .show_ui(ui, |ui| {
                    ui.selectable_value(t, None, "none");
                    for kind in [TransitionKind::DipToBlack, TransitionKind::Dissolve] {
                        let on = t.is_some_and(|t| t.kind == kind);
                        if ui.selectable_label(on, kind.name()).clicked() {
                            let duration = t.map_or(Ns(500_000_000), |t| t.duration);
                            *t = Some(BookendTransition { kind, duration });
                        }
                    }
                });
            if let Some(t) = t {
                let mut secs = t.duration.0 as f64 / 1e9;
                if ui
                    .add(
                        egui::DragValue::new(&mut secs)
                            .range(0.1..=3.0)
                            .speed(0.05)
                            .suffix(" s"),
                    )
                    .changed()
                {
                    t.duration = Ns((secs * 1e9).round() as i64);
                }
            }
        });
        ui.end_row();
    }

    /// What Save stores, copied out of the dialog so it can run on a worker.
    fn job(&self) -> SaveJob {
        SaveJob {
            new: self.new,
            draft: self.draft.clone(),
            next: self.next_number(),
            series_logo: self.series_logo.clone(),
            game_logo: self.game_logo.clone(),
            alt_add: self.alt_add.clone(),
            alt_remove: self.alt_remove.clone(),
            intro_file: self.intro_file.clone(),
            outro_file: self.outro_file.clone(),
        }
    }

    /// The id of the series whose layout editor the user asked for.
    pub fn take_layout_request(&mut self) -> Option<String> {
        std::mem::take(&mut self.layout_request).then(|| self.draft.id.clone())
    }

    pub fn show(&mut self, ctx: &egui::Context, store: &SeriesStore) -> DialogOutcome {
        if let Some(rx) = &self.picker
            && let Ok((kind, picked)) = rx.try_recv()
        {
            self.picker = None;
            if let Some(p) = picked {
                *self.choice(kind) = LogoChoice::Set(p);
            }
        }
        if let Some(rx) = &self.alt_picker
            && let Ok(picked) = rx.try_recv()
        {
            self.alt_picker = None;
            self.alt_add.extend(picked);
        }
        if let Some(rx) = &self.clip_picker
            && let Ok((b, picked)) = rx.try_recv()
        {
            self.clip_picker = None;
            if picked.is_some() {
                *self.clip_file(b) = picked;
            }
        }
        if let Some(rx) = &self.saving {
            match rx.try_recv() {
                Ok(Ok(id)) => return DialogOutcome::Saved(id),
                Ok(Err(e)) => {
                    self.saving = None;
                    self.error = Some(e);
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.saving = None;
                    self.error = Some("saving stopped unexpectedly".into());
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        let busy = self.saving.is_some();
        let mut outcome = DialogOutcome::None;
        let mut open = true;
        let mut save = false;
        let mut update = false;
        egui::Window::new(self.title())
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                Grid::new("series_dialog_grid")
                    .num_columns(2)
                    .show(ui, |ui| {
                        let id_edited = series_rows(ui, &mut self.draft, self.new, &self.sample);
                        if id_edited {
                            self.id_touched = true;
                        } else if self.new && !self.id_touched {
                            self.draft.id = slugify(&self.draft.name);
                        }
                        self.logo_row(ui, LogoKind::Series);
                        self.alt_logo_row(ui);
                        self.logo_row(ui, LogoKind::Game);
                        self.next_row(ui);
                        self.bookend_rows(ui, store);
                    });
                if !self.new {
                    ui.add_space(theme::SP_6);
                    if widgets::button(ui, "Thumbnail layout…").clicked() {
                        self.layout_request = true;
                    }
                }
                if let Some(e) = &self.error {
                    ui.add_space(theme::SP_6);
                    ui.label(RichText::new(e).color(theme::EV_DEATH));
                }
                if let Some(n) = &self.note {
                    ui.add_space(theme::SP_6);
                    ui.label(RichText::new(n).color(theme::TEXT_MUTED));
                }
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    if busy {
                        ui.spinner();
                        ui.label(
                            RichText::new("Copying the clip into the series\u{2026}")
                                .color(theme::TEXT_MUTED),
                        );
                        return;
                    }
                    let label = if self.new { "Create series" } else { "Save" };
                    if widgets::primary_button(ui, label, theme::BUTTON_H).clicked() {
                        save = true;
                    }
                    let changed = self
                        .original
                        .as_ref()
                        .is_some_and(|o| o.title_pattern != self.draft.title_pattern);
                    if changed
                        && pattern_error(&self.draft).is_none()
                        && widgets::button(ui, "Update following episodes").clicked()
                    {
                        update = true;
                    }
                    if widgets::button(ui, "Cancel").clicked() {
                        outcome = DialogOutcome::Cancelled;
                    }
                });
            });
        if busy {
            // The copy finishes either way; keep the window until it does.
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return DialogOutcome::None;
        }
        if !open {
            return DialogOutcome::Cancelled;
        }
        if update {
            self.update_following(store);
        }
        if save {
            self.error = None;
            let job = self.job();
            if job.copies_a_clip() {
                let (tx, rx) = std::sync::mpsc::channel();
                let (store, ctx) = (store.clone(), ctx.clone());
                std::thread::spawn(move || {
                    let _ = tx.send(job.run(&store));
                    ctx.request_repaint();
                });
                self.saving = Some(rx);
            } else {
                match job.run(store) {
                    Ok(id) => return DialogOutcome::Saved(id),
                    Err(e) => self.error = Some(e),
                }
            }
        }
        outcome
    }
}

/// Everything Save needs, copied from the dialog. Adding an intro or outro
/// clip probes and copies a video (often gigabytes), so then it runs on a
/// worker while the dialog says so; without a clip it runs at once.
#[derive(Clone)]
struct SaveJob {
    new: bool,
    draft: Series,
    /// The typed next episode, if it is a number from 1.
    next: Option<u32>,
    series_logo: LogoChoice,
    game_logo: LogoChoice,
    alt_add: Vec<PathBuf>,
    alt_remove: Vec<String>,
    intro_file: Option<PathBuf>,
    outro_file: Option<PathBuf>,
}

impl SaveJob {
    fn copies_a_clip(&self) -> bool {
        self.intro_file.is_some() || self.outro_file.is_some()
    }

    /// Stores the series, its logos and any newly chosen intro / outro clip
    /// in the library.
    fn run(&self, store: &SeriesStore) -> Result<String, String> {
        let mut d = self.draft.clone();
        let next = self
            .next
            .ok_or("the next episode must be a whole number from 1")?;
        d.last_episode = next - 1;
        d.id = d.id.trim().to_string();
        d.name = d.name.trim().to_string();
        if d.name.is_empty() {
            return Err("give the series a name".into());
        }
        if self.new
            && let Some(why) = check_series_id(&d.id)
        {
            return Err(why.into());
        }
        let list = store.list().map_err(|e| e.to_string())?;
        if list.root().is_none() {
            return Err("there is no series library folder".into());
        }
        if self.new && list.get(&d.id).is_some() {
            return Err(format!("a series with id {:?} already exists", d.id));
        }
        // The layout is edited in its own editor, which saves it straight to
        // the series record: keep what is stored, not this dialog's copy.
        if !self.new
            && let Some(stored) = list.get(&d.id)
        {
            d.thumbnail_layout = stored.thumbnail_layout.clone();
            // The extra logos change below, file by file.
            d.series_logo_alts = stored.series_logo_alts.clone();
            // Saved from a short video, not edited here.
            d.short_layout = stored.short_layout;
        }
        save_series(list, std::slice::from_ref(&d))?;
        let mut list = store.list().map_err(|e| e.to_string())?;
        for (kind, choice) in [
            (LogoKind::Series, &self.series_logo),
            (LogoKind::Game, &self.game_logo),
        ] {
            match choice {
                LogoChoice::Keep => {}
                LogoChoice::Set(p) => {
                    logos::attach(&mut list, &d.id, kind, p)
                        .map_err(|e| format!("{} logo: {e}", kind.stem()))?;
                }
                LogoChoice::Clear => {
                    logos::clear(&mut list, &d.id, kind)
                        .map_err(|e| format!("{} logo: {e}", kind.stem()))?;
                }
            }
        }
        for name in &self.alt_remove {
            let number = list
                .get(&d.id)
                .and_then(|s| s.series_logo_alts.iter().position(|a| a == name))
                .map(|i| i as u32 + 2);
            if let Some(n) = number {
                logos::remove_alt(&mut list, &d.id, n).map_err(|e| format!("series logo: {e}"))?;
            }
        }
        for src in &self.alt_add {
            logos::add_alt(&mut list, &d.id, src).map_err(|e| format!("series logo: {e}"))?;
        }
        // Chosen clips go into the series' video assets (the folder exists
        // now, also for a new series) and become its intro / outro.
        let clips = [
            (Bookend::Intro, &self.intro_file),
            (Bookend::Outro, &self.outro_file),
        ];
        if clips.iter().any(|(_, f)| f.is_some()) {
            let dir = list
                .dir_of(&d.id)
                .ok_or("the series folder is missing")?
                .to_path_buf();
            for (b, file) in clips {
                let Some(src) = file else { continue };
                let asset = series_assets::add_video(&dir, src)
                    .map_err(|e| format!("{} clip: {e}", b.label().to_lowercase()))?;
                let slot = match b {
                    Bookend::Intro => &mut d.intro,
                    Bookend::Outro => {
                        d.outro_link = None;
                        &mut d.outro
                    }
                };
                *slot = Some(asset.name);
            }
            let list = store.list().map_err(|e| e.to_string())?;
            if let Some(stored) = list.get(&d.id) {
                // Keep what the logo step stored; only the clips change.
                let mut s = stored.clone();
                s.intro = d.intro.clone();
                s.outro = d.outro.clone();
                s.outro_link = d.outro_link.clone();
                save_series(list, std::slice::from_ref(&s))?;
            }
        }
        Ok(d.id)
    }
}

/// How an outro shows in the Outro list: `Outro: <name>`.
fn outro_label(outros: &[(String, String)], id: &str) -> String {
    let name = outros
        .iter()
        .find(|(i, _)| i == id)
        .map_or(id, |(_, n)| n.as_str());
    format!("Outro: {name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pattern is in the field to edit; a series' own
    /// pattern is kept.
    #[test]
    fn the_title_pattern_starts_filled_in() {
        assert_eq!(
            SeriesDialog::new_series().title_pattern_for_test(),
            Some(DEFAULT_TITLE_PATTERN)
        );
        let own = Series {
            title_pattern: Some("{series} #{ep}".into()),
            ..Series::default()
        };
        assert_eq!(
            SeriesDialog::edit(own).title_pattern_for_test(),
            Some("{series} #{ep}")
        );
    }
}
