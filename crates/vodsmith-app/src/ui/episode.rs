//! The episode in the editor: the top bar breadcrumb, the Episode
//! panel (title, number, subtitle, description, tags), the list for
//! File > Switch episode, and "Add to series..." for a loose project.
//!
//! Every change is an `EditCommand` returned to the app (author: user), so
//! edits undo like any other: the title and description with `SetMetadata`,
//! the number and subtitle with `SetEpisode` (`set_episode_command`, which
//! lets the title follow the series' pattern until it is edited by hand).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use egui::{Id, Key, Rect, RichText, TextEdit, Ui, vec2};
use vodsmith_core::edit::{
    EditCommand, MAX_TITLE, YOUTUBE_DESCRIPTION, YOUTUBE_TAGS, YOUTUBE_TITLE, tags_chars,
};
use vodsmith_core::model::{Project, VideoMetadata};
use vodsmith_core::series::{Series, game_display_name, generated_title, set_episode_command};
use vodsmith_media::gallery::{ImageRef, LibraryScan};
use vodsmith_media::logos::{self, LogoKind};

use super::start::SeriesStore;
use super::textures::TextureCache;
use super::{theme, widgets};

const PANEL_W: f32 = 380.0;
const ID_TITLE: &str = "episode-title";
const ID_NUMBER: &str = "episode-number";
const ID_SUBTITLE: &str = "episode-subtitle";
const ID_DESCRIPTION: &str = "episode-description";
const ID_TAGS: &str = "episode-tags";
const ID_RELEASE: &str = "episode-release";
const ID_SUMMARY: &str = "episode-summary";
const ID_GUIDE: &str = "episode-guide-url";

/// The panel's fields, for the error shown under each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    Title,
    Number,
    Subtitle,
    Description,
    Tags,
    AddToSeries,
    ReleaseDate,
    Summary,
    SeriesLogo,
    GuideUrl,
}

/// An edit the panel wants made, and the field it came from (so a refusal
/// can be shown under that field).
pub type FieldEdit = (Field, EditCommand);

/// A refused edit: the message, and the text that was refused. It shows
/// while the field still holds that text; typing again clears it.
#[derive(Clone, Debug)]
struct FieldError {
    text: String,
    message: String,
}

/// One row of File > Switch episode.
#[derive(Clone)]
pub struct SwitchItem {
    pub label: String,
    pub dir: PathBuf,
    pub cover: Option<egui::TextureHandle>,
    /// The episode being edited (shown, not clickable).
    pub current: bool,
}

/// What the top bar shows for the open project.
#[derive(Clone, Default)]
pub struct EpisodeBar {
    /// `Series name › #35 Title`, or the project title alone.
    pub crumb: String,
    pub logo: Option<egui::TextureHandle>,
    /// The other episodes of this series (File > Switch episode); empty
    /// for a loose project.
    pub switch: Vec<SwitchItem>,
}

type ScanResult = Option<LibraryScan>;

/// Key for the data read from the library: reload when it changes.
#[derive(Clone, PartialEq, Eq)]
struct LoadKey {
    dir: PathBuf,
    series: Option<String>,
}

pub struct EpisodeUi {
    ctx: egui::Context,
    textures: TextureCache,
    /// The Episode panel is open.
    open: bool,
    /// The breadcrumb's rect last frame: the panel opens below it.
    anchor: Rect,
    title: String,
    number: String,
    subtitle: String,
    description: String,
    tags: String,
    /// When it goes out and the summary.
    release: String,
    summary: String,
    /// The written guide's link.
    guide: String,
    /// The metadata the buffers were last filled from.
    shown: Option<VideoMetadata>,
    /// The library's series (patterns, names, the Add to series list).
    series: Vec<Series>,
    /// The global default description and tags (Settings), read with the
    /// series.
    global_defaults: (Option<String>, Vec<String>),
    /// The episode's series gets a rendered library outro through a link.
    linked_outro: bool,
    logo: Option<ImageRef>,
    loaded: Option<LoadKey>,
    scan: Option<Arc<LibraryScan>>,
    scan_rx: Option<Receiver<ScanResult>>,
    /// "Add to series" form of a loose project.
    add_to: Option<String>,
    add_number: String,
    add_subtitle: String,
    errors: HashMap<Field, FieldError>,
    /// "Thumbnail…" was clicked (the app opens the picker).
    thumb_requested: bool,
    /// An intro/outro toggle or "Update intro/outro" was clicked;
    /// the app runs it.
    bookend_request: Option<super::bookends::Action>,
    /// The series of the episode this short video was made from, when the
    /// open project is one (its layout can become the series' default).
    short_series: Option<String>,
    /// "Save as the series' short layout" (true) or "Use the built-in
    /// layout" (false) was clicked, for this series.
    short_layout_request: Option<(String, bool)>,
}

impl EpisodeUi {
    pub fn new(ctx: &egui::Context) -> EpisodeUi {
        EpisodeUi {
            ctx: ctx.clone(),
            textures: TextureCache::new(ctx),
            open: false,
            anchor: Rect::ZERO,
            title: String::new(),
            number: String::new(),
            subtitle: String::new(),
            description: String::new(),
            tags: String::new(),
            release: String::new(),
            summary: String::new(),
            guide: String::new(),
            shown: None,
            series: Vec::new(),
            global_defaults: (None, Vec::new()),
            linked_outro: false,
            logo: None,
            loaded: None,
            scan: None,
            scan_rx: None,
            add_to: None,
            add_number: String::new(),
            add_subtitle: String::new(),
            errors: HashMap::new(),
            thumb_requested: false,
            bookend_request: None,
            short_series: None,
            short_layout_request: None,
        }
    }

    /// The short layout button clicked: the series id, and whether to save
    /// the open short's layout (else go back to the built-in one).
    pub fn take_short_layout_request(&mut self) -> Option<(String, bool)> {
        self.short_layout_request.take()
    }

    /// The panel's "Thumbnail…" was clicked since the last call.
    pub fn take_thumb_request(&mut self) -> bool {
        std::mem::take(&mut self.thumb_requested)
    }

    /// The intro/outro action the user asked for since the last call.
    pub fn take_bookend_request(&mut self) -> Option<super::bookends::Action> {
        self.bookend_request.take()
    }

    /// Intro and outro of the series: a toggle each (on = on this episode)
    /// and "Update intro/outro". Shown when the series names one, or the
    /// episode still has one.
    fn bookend_section(&mut self, ui: &mut Ui, project: &Project) {
        use super::bookends::Action;
        use vodsmith_media::bookends::{self, Sides};
        let (intro, outro) = bookends::current(project);
        let series = self.series_of(&project.metadata);
        let has_intro = series.is_some_and(|s| s.intro.is_some());
        let has_outro = series.is_some_and(|s| s.outro.is_some() || self.linked_outro);
        if !(has_intro || has_outro || !intro.is_empty() || !outro.is_empty()) {
            return;
        }
        widgets::section_header(ui, "Series intro and outro");
        ui.add_space(theme::SP_6);
        ui.horizontal(|ui| {
            for (label, on, offered, sides) in [
                ("Intro", !intro.is_empty(), has_intro, Sides::INTRO),
                ("Outro", !outro.is_empty(), has_outro, Sides::OUTRO),
            ] {
                let mut checked = on;
                // Off and not named by the series: nothing to add.
                let enabled = on || offered;
                if ui
                    .add_enabled(enabled, egui::Checkbox::new(&mut checked, label))
                    .changed()
                {
                    self.bookend_request = Some(if checked {
                        Action::Add(sides)
                    } else {
                        Action::Remove(sides)
                    });
                }
            }
            ui.add_enabled_ui(!intro.is_empty() || !outro.is_empty(), |ui| {
                if widgets::button(ui, "Update intro/outro")
                    .on_hover_text("Replace them with the series' current files")
                    .clicked()
                {
                    self.bookend_request = Some(Action::Update);
                }
            });
        });
        ui.add_space(theme::SP_8);
    }

    /// A project was opened or closed: forget everything about the last.
    pub fn reset(&mut self) {
        self.open = false;
        self.shown = None;
        self.loaded = None;
        self.scan = None;
        self.scan_rx = None;
        self.add_to = None;
        self.errors.clear();
    }

    /// The text a field holds now.
    fn text_of(&self, field: Field) -> String {
        match field {
            Field::Title => self.title.clone(),
            Field::Number => self.number.clone(),
            Field::Subtitle => self.subtitle.clone(),
            Field::Description => self.description.clone(),
            Field::Tags => self.tags.clone(),
            Field::AddToSeries => format!("{}|{}", self.add_number, self.add_subtitle),
            Field::ReleaseDate => self.release.clone(),
            Field::Summary => self.summary.clone(),
            Field::SeriesLogo => String::new(),
            Field::GuideUrl => self.guide.clone(),
        }
    }

    /// The outcome of an edit the panel made: a refusal is kept under the
    /// field (the typed text stays), a success clears it.
    pub fn report(&mut self, field: Field, error: Option<String>) {
        // A `SetEpisode` can be refused for the other field of the pair.
        let field = match (field, error.as_deref()) {
            (Field::Number | Field::Subtitle, Some(m)) if m.contains("subtitle") => Field::Subtitle,
            (Field::Number | Field::Subtitle, Some(_)) => Field::Number,
            (f, _) => f,
        };
        match error {
            Some(message) => {
                let text = self.text_of(field);
                self.errors.insert(field, FieldError { text, message });
            }
            None => {
                self.errors.remove(&field);
                if matches!(field, Field::Number | Field::Subtitle) {
                    self.errors.remove(&Field::Number);
                    self.errors.remove(&Field::Subtitle);
                }
            }
        }
    }

    /// The refusal under `field`, while the field still holds the refused
    /// text.
    pub fn error_of(&self, field: Field) -> Option<&str> {
        let e = self.errors.get(&field)?;
        (e.text == self.text_of(field)).then_some(e.message.as_str())
    }

    /// Red text under a field.
    fn show_error(&self, ui: &mut Ui, field: Field) {
        if let Some(m) = self.error_of(field) {
            ui.add(egui::Label::new(RichText::new(m).color(theme::EV_DEATH)).wrap());
        }
    }

    pub fn ctx(&self) -> &egui::Context {
        &self.ctx
    }

    pub fn set_anchor(&mut self, rect: Rect) {
        self.anchor = rect;
    }

    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            // Pick up library changes made meanwhile.
            self.loaded = None;
        }
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Reads the library for this project when it changed: the series
    /// (patterns), the logo and, on a worker, the episodes.
    fn load(&mut self, store: &SeriesStore, dir: &std::path::Path, meta: &VideoMetadata) {
        self.textures.poll();
        if let Some(rx) = &self.scan_rx
            && let Ok(done) = rx.try_recv()
        {
            self.scan_rx = None;
            if let Some(s) = done {
                self.scan = Some(Arc::new(s));
            }
        }
        let key = LoadKey {
            dir: dir.to_path_buf(),
            series: meta.series.clone(),
        };
        if self.loaded.as_ref() == Some(&key) {
            return;
        }
        self.loaded = Some(key);
        self.logo = None;
        self.short_series = vodsmith_media::videos::short_source(dir).and_then(|s| s.series);
        self.global_defaults = vodsmith_media::library::default_description();
        match store.list() {
            Ok(list) => {
                self.series = list.series.clone();
                self.linked_outro = meta
                    .series
                    .as_deref()
                    .and_then(|id| list.get(id))
                    .zip(
                        list.root()
                            .and_then(|r| vodsmith_media::outros::OutroList::load_from(r).ok()),
                    )
                    .and_then(|(s, o)| o.linked_for(s))
                    .is_some_and(|l| l.file.is_some());
                self.logo = meta
                    .series
                    .as_deref()
                    .and_then(|id| logos::path(&list, id, LogoKind::Series))
                    .map(ImageRef::of);
            }
            Err(e) => {
                tracing::warn!("ignoring the unreadable series library: {e}");
                self.series.clear();
            }
        }
        if meta.series.is_some() {
            let (tx, rx) = channel();
            self.scan_rx = Some(rx);
            let (store, ctx) = (store.clone(), self.ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(store.scan().ok());
                ctx.request_repaint();
            });
        }
    }

    /// The series record of the open project, if the library has it.
    fn series_of(&self, meta: &VideoMetadata) -> Option<&Series> {
        let id = meta.series.as_deref()?;
        self.series.iter().find(|s| s.id == id)
    }

    /// The top bar's view of the project. Call [`EpisodeUi::update`] first.
    pub fn bar(&mut self, project: &Project, dir: &std::path::Path) -> EpisodeBar {
        let meta = &project.metadata;
        let title = meta.title.trim();
        let crumb = match meta.series.as_deref() {
            Some(id) => {
                let name = self.series_of(meta).map_or(id, |s| s.name.as_str());
                let ep = meta.episode.map(|e| format!("#{e}"));
                let subtitle = meta.subtitle.as_deref().map(str::trim).unwrap_or("");
                // The default title repeats the series name, so it is left
                // out; a title edited by hand is shown in full.
                let generated = vodsmith_core::series::generated_title(
                    self.series_of(meta)
                        .map(std::slice::from_ref)
                        .unwrap_or(&[]),
                    meta,
                );
                let hand_edited = !title.is_empty() && generated.as_deref() != Some(title);
                let last = if !subtitle.is_empty() {
                    subtitle
                } else if hand_edited {
                    title
                } else {
                    ""
                };
                let tail = [ep.as_deref(), Some(last)]
                    .into_iter()
                    .flatten()
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                if tail.is_empty() {
                    name.to_string()
                } else {
                    format!("{name} › {tail}")
                }
            }
            None if title.is_empty() => dir
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            None => title.to_string(),
        };
        let logo = self.logo.clone().and_then(|l| self.textures.get(&l));
        let mut switch = Vec::new();
        let mut episodes = Vec::new();
        if let (Some(id), Some(scan)) = (meta.series.as_deref(), self.scan.clone())
            && let Some(entry) = scan.series.iter().find(|e| e.series.id == id)
        {
            episodes = entry.episodes.clone();
        }
        let here = same_dir(dir);
        for e in episodes {
            let current = here(&e.dir);
            // The project open now is newer than the scan.
            let label = if current {
                let number = meta.episode.filter(|n| *n > 0).unwrap_or(e.number);
                format!("#{number} {}", shown_title(meta, &e.title))
            } else {
                format!("#{} {}", e.number, shown_title_of(&e.title, &e.subtitle))
            };
            let cover = e.cover.image().cloned().and_then(|i| self.textures.get(&i));
            switch.push(SwitchItem {
                label: label.trim().to_string(),
                dir: e.dir.clone(),
                cover,
                current,
            });
        }
        // Ascending numbers read better in a list.
        switch.reverse();
        EpisodeBar {
            crumb,
            logo,
            switch,
        }
    }

    /// Reads the library and keeps the panel's buffers current. Call once
    /// per frame while a project is open.
    pub fn update(&mut self, store: &SeriesStore, dir: &std::path::Path, project: &Project) {
        self.load(store, dir, &project.metadata);
        let meta = &project.metadata;
        if self.shown.as_ref() == Some(meta) {
            return;
        }
        let focused = |name: &str| self.ctx.memory(|m| m.has_focus(Id::unique(name)));
        let (ft, fn_, fs, fd, fg) = (
            focused(ID_TITLE),
            focused(ID_NUMBER),
            focused(ID_SUBTITLE),
            focused(ID_DESCRIPTION),
            focused(ID_TAGS),
        );
        if !ft {
            self.title = meta.title.clone();
        }
        if !fn_ {
            self.number = meta.episode.map(|e| e.to_string()).unwrap_or_default();
        }
        if !fs {
            self.subtitle = meta.subtitle.clone().unwrap_or_default();
        }
        if !fd {
            self.description = meta.description.clone();
        }
        if !fg {
            self.tags = meta.tags.join(", ");
        }
        if !focused(ID_RELEASE) {
            self.release = meta.release_date.clone().unwrap_or_default();
        }
        if !focused(ID_SUMMARY) {
            self.summary = meta.summary.clone().unwrap_or_default();
        }
        if !focused(ID_GUIDE) {
            self.guide = meta.guide_url.clone().unwrap_or_default();
        }
        self.shown = Some(meta.clone());
    }

    /// The Episode panel, under the breadcrumb. Returns the edits the user
    /// made.
    pub fn show(&mut self, ctx: &egui::Context, project: &Project) -> Vec<FieldEdit> {
        let mut cmds = Vec::new();
        let anchor = self.anchor;
        if !self.open {
            return cmds;
        }
        let area = egui::Area::new(Id::unique("episode-panel"))
            .order(egui::Order::Foreground)
            .fixed_pos(anchor.left_bottom() + vec2(0.0, 6.0))
            .show(ctx, |ui| {
                widgets::panel_frame(theme::SURFACE_2)
                    .corner_radius(theme::R_BUTTON)
                    .show(ui, |ui| {
                        ui.set_width(PANEL_W);
                        self.contents(ui, project, &mut cmds);
                    });
            });
        // Escape or a click elsewhere closes it (not while a pop-up of the
        // panel is open).
        let outside = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !area.response.rect.contains(p) && !anchor.contains(p))
        }) && !egui::Popup::is_any_open(ctx);
        if outside || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.open = false;
        }
        cmds
    }

    fn contents(&mut self, ui: &mut Ui, project: &Project, cmds: &mut Vec<FieldEdit>) {
        let meta = &project.metadata;
        widgets::section_header(ui, "Episode");
        ui.add_space(theme::SP_6);

        if let Some(id) = meta.series.as_deref() {
            let (name, game) = match self.series_of(meta) {
                Some(s) => (s.name.clone(), s.game.clone()),
                None => (format!("{id} (not in the library)"), None),
            };
            let line = match game.as_deref().filter(|g| !g.is_empty()) {
                Some(g) => format!("{name} · {}", game_display_name(g)),
                None => name,
            };
            ui.label(RichText::new(line).color(theme::TEXT_MUTED));
            ui.add_space(theme::SP_6);
        }

        // Title: follows the pattern until edited by hand.
        ui.label("Title");
        let r = ui.add(
            TextEdit::singleline(&mut self.title)
                .id(Id::unique(ID_TITLE))
                .desired_width(f32::INFINITY),
        );
        if r.lost_focus() && self.title.trim() != meta.title {
            cmds.push((
                Field::Title,
                EditCommand::SetMetadata {
                    title: Some(self.title.trim().to_string()),
                    description: None,
                    tags: None,
                },
            ));
        }
        let chars = self.title.trim().chars().count();
        // Red past what VODsmith stores, amber past what YouTube allows
        // (the hint says so in words, color is not the only signal).
        let over = chars > MAX_TITLE;
        let long = chars > YOUTUBE_TITLE;
        ui.horizontal(|ui| {
            self.show_error(ui, Field::Title);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                let counter = RichText::new(format!("{chars}/{YOUTUBE_TITLE}"));
                ui.label(if over {
                    counter.color(theme::EV_DEATH)
                } else if long {
                    counter.color(theme::WARN)
                } else {
                    counter.color(theme::TEXT_MUTED)
                });
            });
        });
        if long && !over {
            warn_hint(ui, format!("Longer than YouTube allows ({YOUTUBE_TITLE})"));
        }
        let generated = generated_title(&self.series, meta);
        match &generated {
            Some(g) if *g == meta.title => {
                ui.label(RichText::new("Follows the series pattern").color(theme::TEXT_MUTED));
            }
            Some(g) => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Edited by hand \u{b7}").color(theme::TEXT_MUTED));
                    if widgets::button(ui, "Use pattern")
                        .on_hover_text(g.as_str())
                        .clicked()
                    {
                        cmds.push((
                            Field::Title,
                            EditCommand::SetMetadata {
                                title: Some(g.clone()),
                                description: None,
                                tags: None,
                            },
                        ));
                    }
                });
            }
            None => {}
        }
        ui.add_space(theme::SP_8);

        // Number and subtitle (one SetEpisode; the title may follow).
        if meta.series.is_some() {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label("Episode number");
                    let r = ui.add(
                        TextEdit::singleline(&mut self.number)
                            .id(Id::unique(ID_NUMBER))
                            .desired_width(90.0),
                    );
                    if r.lost_focus() {
                        self.commit_episode(Field::Number, meta, cmds);
                    }
                    self.show_error(ui, Field::Number);
                });
                ui.vertical(|ui| {
                    ui.label("Episode title");
                    let r = ui.add(
                        TextEdit::singleline(&mut self.subtitle)
                            .id(Id::unique(ID_SUBTITLE))
                            .desired_width(PANEL_W - 110.0),
                    );
                    if r.lost_focus() {
                        self.commit_episode(Field::Subtitle, meta, cmds);
                    }
                    self.show_error(ui, Field::Subtitle);
                });
            });
            ui.add_space(theme::SP_8);
        }

        self.title_ideas(ui, meta, cmds);
        self.bookend_section(ui, project);

        // When it goes out: the Nox card's due date follows it.
        ui.label("Release date");
        let (r, picked) = ui
            .horizontal(|ui| {
                let r = ui.add(
                    TextEdit::singleline(&mut self.release)
                        .id(Id::unique(ID_RELEASE))
                        .hint_text("YYYY-MM-DD or YYYY-MM-DD HH:MM")
                        .desired_width(200.0),
                );
                let current = super::date_picker::Day::parse(&self.release);
                (r, super::date_picker::button(ui, ID_RELEASE, current))
            })
            .inner;
        match picked {
            Some(super::date_picker::Picked::Day(day)) => {
                self.release = super::date_picker::with_day(&self.release, day);
            }
            Some(super::date_picker::Picked::Clear) => self.release.clear(),
            None => {}
        }
        if r.lost_focus() || picked.is_some() {
            let typed = Some(self.release.trim().to_string()).filter(|d| !d.is_empty());
            if typed != meta.release_date {
                cmds.push((
                    Field::ReleaseDate,
                    EditCommand::SetReleaseDate { date: typed },
                ));
            }
        }
        self.show_error(ui, Field::ReleaseDate);
        ui.add_space(theme::SP_8);
        self.series_logo_choice(ui, meta, cmds);
        self.short_layout_row(ui);

        // Goes in the description as a "Written guide:" line.
        ui.label("Written guide link");
        let r = ui.add(
            TextEdit::singleline(&mut self.guide)
                .id(Id::unique(ID_GUIDE))
                .hint_text("https://example.com/...")
                .desired_width(f32::INFINITY),
        );
        if r.lost_focus() {
            let typed = Some(self.guide.trim().to_string()).filter(|u| !u.is_empty());
            if typed != meta.guide_url {
                cmds.push((Field::GuideUrl, EditCommand::SetGuideUrl { url: typed }));
            }
        }
        self.show_error(ui, Field::GuideUrl);
        ui.add_space(theme::SP_8);

        ui.label("Description");
        let r = ui.add(
            TextEdit::multiline(&mut self.description)
                .id(Id::unique(ID_DESCRIPTION))
                .desired_rows(4)
                .desired_width(f32::INFINITY),
        );
        if r.lost_focus() && self.description != meta.description {
            cmds.push((
                Field::Description,
                EditCommand::SetMetadata {
                    title: None,
                    description: Some(self.description.clone()),
                    tags: None,
                },
            ));
        }
        self.show_error(ui, Field::Description);
        // A short's video uses the series of the episode it was made from.
        let defaults_series = self.series_of(meta).or_else(|| {
            let id = self.short_series.as_deref()?;
            self.series.iter().find(|s| s.id == id)
        });
        let defaults = vodsmith_core::outputs::description::Defaults::for_video(
            defaults_series,
            self.global_defaults.0.as_deref(),
            &self.global_defaults.1,
            meta,
        );
        let guide_line = vodsmith_core::outputs::description::guide_line(
            meta,
            &format!("{}\n{}", self.description, defaults.text),
        );
        let added: Vec<&str> = guide_line
            .as_deref()
            .into_iter()
            .chain(defaults.text_to_add(&self.description))
            .collect();
        if !added.is_empty() {
            let text = added.join("\n\n");
            ui.label(
                RichText::new(format!("Added below when rendered and uploaded:\n{text}"))
                    .small()
                    .color(theme::TEXT_MUTED),
            )
            .on_hover_text(
                "The written guide link, and the series' default description (series settings) or else the one in Settings",
            );
        }
        if self.description.chars().count() > YOUTUBE_DESCRIPTION {
            warn_hint(
                ui,
                format!("Longer than YouTube allows ({YOUTUBE_DESCRIPTION})"),
            );
        }
        ui.add_space(theme::SP_8);

        ui.label("Tags (comma separated)");
        let r = ui.add(
            TextEdit::singleline(&mut self.tags)
                .id(Id::unique(ID_TAGS))
                .desired_width(f32::INFINITY),
        );
        if r.lost_focus() {
            let tags = parse_tags(&self.tags);
            if tags != meta.tags {
                cmds.push((
                    Field::Tags,
                    EditCommand::SetMetadata {
                        title: None,
                        description: None,
                        tags: Some(tags),
                    },
                ));
            }
        }
        self.show_error(ui, Field::Tags);
        let own_tags = parse_tags(&self.tags);
        let extra: Vec<&String> = defaults
            .tags
            .iter()
            .filter(|t| !own_tags.iter().any(|o| o.eq_ignore_ascii_case(t)))
            .collect();
        if !extra.is_empty() {
            let extra: Vec<&str> = extra.iter().map(|t| t.as_str()).collect();
            ui.label(
                RichText::new(format!("Also added: {}", extra.join(", ")))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        }
        if tags_chars(&parse_tags(&self.tags)) > YOUTUBE_TAGS {
            warn_hint(
                ui,
                format!("Longer than YouTube allows ({YOUTUBE_TAGS} characters in total)"),
            );
        }

        ui.add_space(theme::SP_8);
        ui.label("Summary");
        let r = ui.add(
            TextEdit::multiline(&mut self.summary)
                .id(Id::unique(ID_SUMMARY))
                .hint_text("A few sentences on what happens (the agent can write it)")
                .desired_rows(3)
                .desired_width(f32::INFINITY),
        );
        if r.lost_focus() {
            let typed = Some(self.summary.trim().to_string()).filter(|t| !t.is_empty());
            if typed != meta.summary {
                cmds.push((Field::Summary, EditCommand::SetSummary { text: typed }));
            }
        }
        self.show_error(ui, Field::Summary);
        // The summary as the description's first paragraph.
        if let Some(s) = meta.summary.as_deref()
            && !meta.description.trim_start().starts_with(s.trim())
            && widgets::button(ui, "Add to description")
                .on_hover_text("Put the summary at the top of the description")
                .clicked()
        {
            let description =
                vodsmith_core::edit::description_with_summary(&meta.description, None, s);
            self.description = description.clone();
            cmds.push((
                Field::Description,
                EditCommand::SetMetadata {
                    title: None,
                    description: Some(description),
                    tags: None,
                },
            ));
        }

        ui.add_space(theme::SP_8);
        if widgets::button(ui, "Thumbnail…").clicked() {
            self.thumb_requested = true;
            self.open = false;
        }

        if meta.series.is_none() {
            ui.add_space(theme::SP_12);
            ui.separator();
            self.add_to_series(ui, meta, cmds);
        }
    }

    /// In a short video: save where its logo and captions are as the
    /// series' layout for new short videos, or go back to the built-in one.
    fn short_layout_row(&mut self, ui: &mut Ui) {
        let Some(id) = self.short_series.clone() else {
            return;
        };
        let saved = self
            .series
            .iter()
            .find(|s| s.id == id)
            .is_some_and(|s| s.short_layout.is_some());
        ui.label("Short layout");
        ui.horizontal_wrapped(|ui| {
            if widgets::button(ui, "Save as series layout")
                .on_hover_text(
                    "New short videos of this series start with the logo and captions \
                     where they are in this one",
                )
                .clicked()
            {
                self.short_layout_request = Some((id.clone(), true));
            }
            if saved
                && widgets::button(ui, "Use built-in layout")
                    .on_hover_text("New short videos start with the logo at the top again")
                    .clicked()
            {
                self.short_layout_request = Some((id.clone(), false));
            }
        });
        ui.add_space(theme::SP_8);
    }

    /// Which of the series' logos this episode uses (thumbnail and shorts),
    /// when the series has more than one.
    fn series_logo_choice(&self, ui: &mut Ui, meta: &VideoMetadata, cmds: &mut Vec<FieldEdit>) {
        let Some(series) = self.series_of(meta) else {
            return;
        };
        let logos = series.series_logos();
        if logos.len() < 2 {
            return;
        }
        ui.label("Series logo");
        let current = meta.series_logo.unwrap_or(1);
        ui.horizontal_wrapped(|ui| {
            for (i, file) in logos.iter().enumerate() {
                let n = i as u32 + 1;
                if ui
                    .add(egui::Button::selectable(current == n, format!("Logo {n}")))
                    .on_hover_text(format!(
                        "{file}: used on this episode's thumbnail and shorts"
                    ))
                    .clicked()
                    && current != n
                {
                    cmds.push((
                        Field::SeriesLogo,
                        EditCommand::SetSeriesLogo { number: Some(n) },
                    ));
                }
            }
        });
        self.show_error(ui, Field::SeriesLogo);
        ui.add_space(theme::SP_8);
    }

    /// The number and subtitle fields were left: one `SetEpisode`.
    /// The agent's title ideas: a button each that uses it (the
    /// episode title of a series episode, else the whole title), and
    /// Dismiss.
    fn title_ideas(&mut self, ui: &mut Ui, meta: &VideoMetadata, cmds: &mut Vec<FieldEdit>) {
        if meta.title_options.is_empty() {
            return;
        }
        let episode = meta.series.is_some();
        ui.label(
            RichText::new(if episode {
                "Episode title ideas from the agent"
            } else {
                "Title ideas from the agent"
            })
            .color(theme::TEXT_MUTED),
        );
        let mut picked = None;
        let mut dismiss = false;
        ui.horizontal_wrapped(|ui| {
            for o in &meta.title_options {
                let current = if episode {
                    meta.subtitle.as_deref() == Some(o.as_str())
                } else {
                    meta.title == *o
                };
                if ui
                    .add(egui::Button::selectable(current, o.as_str()))
                    .on_hover_text("Use this title")
                    .clicked()
                {
                    picked = Some(o.clone());
                }
            }
            dismiss = widgets::button(ui, "Dismiss")
                .on_hover_text("Clear the ideas")
                .clicked();
        });
        if let Some(o) = picked {
            if episode {
                self.subtitle = o.clone();
                cmds.push((
                    Field::Subtitle,
                    set_episode_command(
                        &self.series,
                        meta,
                        meta.series.clone(),
                        meta.episode,
                        Some(o),
                    ),
                ));
            } else {
                cmds.push((
                    Field::Title,
                    EditCommand::SetMetadata {
                        title: Some(o),
                        description: None,
                        tags: None,
                    },
                ));
            }
        }
        if dismiss {
            cmds.push((
                Field::Title,
                EditCommand::SetTitleOptions {
                    options: Vec::new(),
                },
            ));
        }
        ui.add_space(theme::SP_8);
    }

    fn commit_episode(&mut self, field: Field, meta: &VideoMetadata, cmds: &mut Vec<FieldEdit>) {
        let number = self.number.trim();
        let episode = if number.is_empty() {
            None
        } else {
            match number.parse::<u32>() {
                Ok(n) => Some(n),
                Err(_) => {
                    // Not a number: say so and keep what was typed.
                    self.errors.insert(
                        Field::Number,
                        FieldError {
                            text: self.number.clone(),
                            message: "the episode number must be a whole number".to_string(),
                        },
                    );
                    return;
                }
            }
        };
        let subtitle = Some(self.subtitle.trim().to_string()).filter(|s| !s.is_empty());
        if episode == meta.episode && subtitle == meta.subtitle {
            return;
        }
        cmds.push((
            field,
            set_episode_command(&self.series, meta, meta.series.clone(), episode, subtitle),
        ));
    }

    /// "Add to series...": sets series and episode, moves nothing.
    fn add_to_series(&mut self, ui: &mut Ui, meta: &VideoMetadata, cmds: &mut Vec<FieldEdit>) {
        widgets::section_header(ui, "Add to series…");
        ui.add_space(theme::SP_6);
        if self.series.is_empty() {
            ui.label(RichText::new("The library has no series yet.").color(theme::TEXT_MUTED));
            return;
        }
        let mut picked = None;
        for s in &self.series {
            let on = self.add_to.as_deref() == Some(s.id.as_str());
            if ui.selectable_label(on, &s.name).clicked() {
                picked = Some(s.clone());
            }
        }
        if let Some(s) = picked {
            self.add_number = self.next_episode(&s).to_string();
            self.add_to = Some(s.id);
        }
        let Some(id) = self.add_to.clone() else {
            ui.label(RichText::new("The project stays where it is.").color(theme::TEXT_MUTED));
            return;
        };
        ui.horizontal(|ui| {
            ui.label("Episode");
            ui.add(TextEdit::singleline(&mut self.add_number).desired_width(60.0));
            ui.label("Episode title");
            ui.add(TextEdit::singleline(&mut self.add_subtitle).desired_width(150.0));
        });
        let number = self.add_number.trim().parse::<u32>().ok();
        ui.add_enabled_ui(number.is_some(), |ui| {
            if widgets::primary_button(ui, "Add to series", theme::BUTTON_H_PRIMARY).clicked() {
                cmds.push((
                    Field::AddToSeries,
                    set_episode_command(
                        &self.series,
                        meta,
                        Some(id),
                        number,
                        Some(self.add_subtitle.trim().to_string()),
                    ),
                ));
                // Kept open until the edit goes through (see `report`).
            }
        });
        self.show_error(ui, Field::AddToSeries);
        ui.label(RichText::new("The project stays where it is.").color(theme::TEXT_MUTED));
    }

    /// The number a new episode of `s` would get.
    fn next_episode(&self, s: &Series) -> u32 {
        let scanned = self
            .scan
            .as_ref()
            .and_then(|sc| sc.series.iter().find(|e| e.series.id == s.id))
            .map_or(0, |e| e.next_episode);
        s.next_episode().max(scanned)
    }
}

fn parse_tags(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from)
        .collect()
}

/// What an episode of the switch list is called: its title, else subtitle.
fn shown_title_of(title: &str, subtitle: &Option<String>) -> String {
    if !title.trim().is_empty() {
        title.trim().to_string()
    } else {
        subtitle.clone().unwrap_or_default()
    }
}

fn shown_title(meta: &VideoMetadata, scanned: &str) -> String {
    if meta.title.trim().is_empty() {
        scanned.trim().to_string()
    } else {
        meta.title.trim().to_string()
    }
}

/// A predicate: is this the same directory as `dir` (after resolving links)?
fn same_dir(dir: &std::path::Path) -> impl Fn(&std::path::Path) -> bool {
    let want = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    move |other| other.canonicalize().unwrap_or_else(|_| other.to_path_buf()) == want
}

/// A non-blocking amber hint; the text carries the meaning.
fn warn_hint(ui: &mut Ui, text: String) {
    ui.add(egui::Label::new(RichText::new(text).color(theme::WARN)).wrap());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_split_on_commas_and_trim() {
        assert_eq!(
            parse_tags(" eq, gaming ,, brightvale "),
            ["eq", "gaming", "brightvale"]
        );
        assert!(parse_tags(" , ").is_empty());
    }
}
