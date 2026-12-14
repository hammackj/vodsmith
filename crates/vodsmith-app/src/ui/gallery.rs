//! The start screen: a gallery of 16:9 cards like Krita's "Recent
//! Images". The library view has one card per series and one per outro,
//! the series view one per episode, and an outro's page
//! its project, render, links and assets. The library is scanned and images are decoded on worker
//! threads; a frame never waits for either.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::SystemTime;

use egui::epaint::{CornerRadius, RectShape};
use egui::{
    Align, CentralPanel, Color32, FontId, Frame, Key, Layout, Margin, Pos2, Rect, RichText,
    ScrollArea, Sense, Stroke, StrokeKind, TextEdit, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use vodsmith_media::gallery::{
    Cover, EpisodeEntry, EpisodeMedia, ImageRef, LibraryScan, OutroEntry, SeriesEntry, VideoEntry,
    relative_time,
};
use vodsmith_media::outro::Take;
use vodsmith_media::outros::OutroList;
use vodsmith_media::series_assets::{self, AssetKind};

use super::series_dialog::{DialogOutcome, SeriesDialog};
use super::start::{EpisodeChoice, SeriesStore};
use super::stats::{self, StatsAction};
use super::textures::TextureCache;
use super::topbar::FileAction;
use super::{fonts, theme, widgets};

const GAP: f32 = 16.0;
const MIN_CARD_W: f32 = 220.0;
const MAX_CARD_W: f32 = 340.0;
const TEXT_H: f32 = 54.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    Library,
    Series(String),
    /// An outro's page.
    Outro(String),
}

/// What the start screen asks the app to do.
#[derive(Debug)]
pub enum GalleryAction {
    File(FileAction),
    NewEpisode(EpisodeChoice),
    /// Open the thumbnail layout editor for this series id.
    EditLayout(String),
    /// Put episodes in the render queue; `unrendered`: only the
    /// ones not exported since they last changed.
    QueueEpisodes {
        dirs: Vec<PathBuf>,
        unrendered: bool,
    },
    /// Make a new outro: the app asks for the members export.
    NewOutro {
        name: String,
        games: Vec<String>,
    },
    /// Open an outro's project in the editor.
    OpenOutro(String),
    /// Render an outro and make it current.
    RenderOutro(String),
    /// Open an outro's project and ask for a new members export.
    OutroMembers(String),
    /// Put one of the outro's assets on its project.
    OutroTake {
        id: String,
        file: PathBuf,
        take: Take,
    },
    /// Make a standalone video with this name and open it.
    NewVideo(String),
    /// Move a standalone video (its id) to the library's trash.
    RemoveVideo(String),
    /// Use one of an episode's title ideas as its episode title, or (`None`)
    /// dismiss the ideas, from the series page.
    PickTitle {
        dir: PathBuf,
        title: Option<String>,
    },
    /// Read these projects' linked videos from YouTube again;
    /// `quiet`: the page's own once-a-session reading, which says nothing
    /// when it cannot (not signed in).
    RefreshStats {
        dirs: Vec<PathBuf>,
        quiet: bool,
    },
}

/// How often the visible gallery looks for covers changed elsewhere.
const RESCAN_EVERY: std::time::Duration = std::time::Duration::from_secs(8);

type ScanResult = Result<(LibraryScan, QueueMarks), String>;

/// Where a library project is in the render queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueMark {
    /// Waiting, `n`th of the waiting ones.
    Waiting(usize),
    Rendering,
}

impl QueueMark {
    fn text(self) -> String {
        match self {
            QueueMark::Waiting(n) => format!("Queued #{n}"),
            QueueMark::Rendering => "Rendering".to_string(),
        }
    }

    /// The words a card's label gets.
    fn words(self) -> String {
        match self {
            QueueMark::Waiting(n) => format!(", queued #{n} to render"),
            QueueMark::Rendering => ", rendering now".to_string(),
        }
    }
}

/// Project folders in the render queue (as queued and canonical).
type QueueMarks = std::collections::HashMap<PathBuf, QueueMark>;

/// The waiting and rendering entries of the render queue.
fn queue_marks(dir: Option<PathBuf>) -> QueueMarks {
    use crate::render_queue::{Queue, State};
    let mut marks = QueueMarks::new();
    let Some(Ok(q)) = dir
        .or_else(crate::render_queue::default_dir)
        .map(|d| Queue::load(&d))
    else {
        return marks;
    };
    let mut waiting = 0;
    for e in &q.entries {
        let mark = match e.state {
            State::Waiting => {
                waiting += 1;
                QueueMark::Waiting(waiting)
            }
            State::Rendering => QueueMark::Rendering,
            _ => continue,
        };
        if let Ok(c) = e.project_dir.canonicalize() {
            marks.insert(c, mark);
        }
        marks.insert(e.project_dir.clone(), mark);
    }
    marks
}

pub struct Gallery {
    ctx: egui::Context,
    view: View,
    scan: Option<Arc<LibraryScan>>,
    /// The library's projects in the render queue, read with each scan.
    queued: Arc<QueueMarks>,
    /// The render queue's folder; `None` is the default one.
    queue_dir: Option<PathBuf>,
    scan_rx: Option<Receiver<ScanResult>>,
    error: Option<String>,
    textures: TextureCache,
    dialog: Option<SeriesDialog>,
    /// Subtitle typed next to "New episode".
    subtitle: String,
    /// The first card takes keyboard focus on the next frame.
    focus_first: bool,
    /// When the last scan was started: covers rendered by the CLI or the
    /// agent meanwhile show up on the next periodic one.
    last_scan: Option<std::time::Instant>,
    /// The New outro window: name and games.
    new_outro: Option<(String, Vec<String>)>,
    /// The New video window: its name.
    new_video: Option<String>,
    /// Remove outro… was clicked: asking first.
    confirm_remove: bool,
    /// Adding assets to an outro: the files picked, and its folder.
    asset_picker: Option<(Receiver<Vec<PathBuf>>, PathBuf)>,
    /// A line for the outro page (an asset added, a link changed, an error).
    outro_note: Option<(String, bool)>,
    /// The stats were read again from YouTube this session (or asked to
    /// be), so the page does not ask on its own again.
    stats_read: bool,
}

impl Gallery {
    pub fn new(ctx: &egui::Context) -> Gallery {
        Gallery {
            ctx: ctx.clone(),
            view: View::Library,
            scan: None,
            queued: Arc::new(QueueMarks::new()),
            queue_dir: None,
            scan_rx: None,
            error: None,
            textures: TextureCache::new(ctx),
            dialog: None,
            subtitle: String::new(),
            focus_first: true,
            last_scan: None,
            new_outro: None,
            new_video: None,
            confirm_remove: false,
            asset_picker: None,
            outro_note: None,
            stats_read: false,
        }
    }

    #[cfg(test)]
    pub fn use_queue_dir_for_test(&mut self, dir: PathBuf) {
        self.queue_dir = Some(dir);
    }

    /// Shows an outro's page (after it was made).
    pub fn show_outro(&mut self, id: &str) {
        self.go(View::Outro(id.to_string()));
    }

    /// Scans the library on a worker. `before` runs on that worker first
    /// (the cover frame of the project just closed).
    pub fn refresh(&mut self, store: &SeriesStore, before: Option<Box<dyn FnOnce() + Send>>) {
        let (tx, rx) = channel();
        self.scan_rx = Some(rx);
        self.last_scan = Some(std::time::Instant::now());
        let (store, ctx) = (store.clone(), self.ctx.clone());
        let queue_dir = self.queue_dir.clone();
        std::thread::spawn(move || {
            if let Some(job) = before {
                job();
            }
            let _ = tx.send(
                store
                    .scan()
                    .map(|s| (s, queue_marks(queue_dir)))
                    .map_err(|e| e.to_string()),
            );
            ctx.request_repaint();
        });
    }

    fn poll_scan(&mut self) {
        let Some(rx) = &self.scan_rx else { return };
        if let Ok(result) = rx.try_recv() {
            self.scan_rx = None;
            match result {
                Ok((s, marks)) => {
                    self.scan = Some(Arc::new(s));
                    self.queued = Arc::new(marks);
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
    }

    fn go(&mut self, view: View) {
        self.view = view;
        self.focus_first = true;
    }

    /// Shows this series' page (the editor closed an episode of it).
    pub fn show_series(&mut self, id: &str) {
        self.go(View::Series(id.to_string()));
    }

    /// Shows the library page.
    pub fn show_library(&mut self) {
        self.go(View::Library);
    }

    /// The scan so far (`None` until the first one lands).
    #[cfg(test)]
    pub fn scan(&self) -> Option<&Arc<LibraryScan>> {
        self.scan.as_ref()
    }

    #[cfg(test)]
    pub fn view(&self) -> &View {
        &self.view
    }

    #[cfg(test)]
    pub fn scanning(&self) -> bool {
        self.scan_rx.is_some()
    }

    #[cfg(test)]
    pub fn dialog(&self) -> Option<&SeriesDialog> {
        self.dialog.as_ref()
    }

    #[cfg(test)]
    pub fn dialog_mut(&mut self) -> Option<&mut SeriesDialog> {
        self.dialog.as_mut()
    }

    pub fn show(
        &mut self,
        ui: &mut Ui,
        recents: &[PathBuf],
        store: &SeriesStore,
    ) -> Option<GalleryAction> {
        self.poll_scan();
        self.textures.poll();
        if self.scan_rx.is_none()
            && self.dialog.is_none()
            && self.scan.is_some()
            && self.last_scan.is_some_and(|t| t.elapsed() >= RESCAN_EVERY)
        {
            self.refresh(store, None);
        }
        ui.ctx().request_repaint_after(RESCAN_EVERY);
        let mut action = None;
        let now = SystemTime::now();
        let scan = self.scan.clone();

        // A series that vanished (library edited elsewhere) sends us back.
        // (Not while a scan runs: the series may be newer than this scan.)
        if let (View::Series(id), Some(s)) = (&self.view, &scan)
            && self.scan_rx.is_none()
            && !s.series.iter().any(|e| e.series.id == *id)
        {
            self.view = View::Library;
        }

        let dialog_open = self.dialog.is_some();
        if !dialog_open
            && matches!(self.view, View::Series(_) | View::Outro(_))
            && !ui.ctx().egui_wants_keyboard_input()
            && ui.input(|i| i.key_pressed(Key::Escape))
        {
            self.go(View::Library);
        }

        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(theme::BG)
                    .inner_margin(Margin::symmetric(24, 20)),
            )
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.view.clone() {
                        View::Library => {
                            action = self.library_view(ui, scan.as_deref(), recents, now);
                        }
                        View::Series(id) => {
                            let entry = scan
                                .as_deref()
                                .and_then(|s| s.series.iter().find(|e| e.series.id == id));
                            if let Some(entry) = entry {
                                // The series' shorts made into videos.
                                let shorts: Vec<&VideoEntry> = scan
                                    .as_deref()
                                    .map(|s| {
                                        s.videos
                                            .iter()
                                            .filter(|v| {
                                                v.video.short.as_ref().is_some_and(|x| {
                                                    x.series.as_deref() == Some(id.as_str())
                                                })
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                action = self.series_view(ui, entry, &shorts, now);
                            }
                        }
                        View::Outro(id) => {
                            let entry = scan
                                .as_deref()
                                .and_then(|s| s.outros.iter().find(|e| e.outro.id == id));
                            match entry {
                                Some(entry) => {
                                    action =
                                        self.outro_view(ui, entry, scan.as_deref(), store, now);
                                }
                                // Removed, or not scanned yet after making it.
                                None if self.scan_rx.is_none() => self.go(View::Library),
                                None => self.loading_note(ui),
                            }
                        }
                    });
            });

        if let Some(a) = self.new_outro_window(ui.ctx()) {
            action = Some(a);
        }
        if let Some(a) = self.new_video_window(ui.ctx()) {
            action = Some(a);
        }
        if let Some(d) = &mut self.dialog {
            if let Some(id) = d.take_layout_request() {
                action = Some(GalleryAction::EditLayout(id));
            }
            match d.show(ui.ctx(), store) {
                DialogOutcome::None => {}
                DialogOutcome::Cancelled => self.dialog = None,
                DialogOutcome::Saved(_) => {
                    self.dialog = None;
                    self.refresh(store, None);
                }
            }
        }
        action
    }

    fn loading_note(&self, ui: &mut Ui) {
        if let Some(e) = &self.error {
            ui.label(RichText::new(format!("Cannot read the library: {e}")).color(theme::EV_DEATH));
        } else {
            ui.label(RichText::new("Loading the library…").color(theme::TEXT_MUTED));
        }
    }

    fn library_view(
        &mut self,
        ui: &mut Ui,
        scan: Option<&LibraryScan>,
        recents: &[PathBuf],
        now: SystemTime,
    ) -> Option<GalleryAction> {
        let mut action = None;
        if let Some(scan) = scan {
            let now_secs = unix(now);
            match stats::library_section(ui, scan, now_secs) {
                Some(StatsAction::OpenSeries(id)) => self.go(View::Series(id)),
                Some(StatsAction::Refresh) => {
                    self.stats_read = true;
                    action = Some(GalleryAction::RefreshStats {
                        dirs: linked_dirs(scan),
                        quiet: false,
                    });
                }
                None => {}
            }
            if action.is_none() && !self.stats_read {
                // Once a session, when the numbers are over 12 hours old: the
                // lines over time get a point a day without asking.
                let all = linked_dirs(scan);
                let newest = scan
                    .series
                    .iter()
                    .flat_map(|s| s.episodes.iter().filter_map(|e| e.youtube.as_ref()))
                    .chain(scan.videos.iter().filter_map(|v| v.youtube.as_ref()))
                    .filter_map(|b| b.remote.as_ref().map(|r| r.fetched_at))
                    .max();
                if let Some(t) = newest.filter(|t| *t > 0)
                    && now_secs - t > STATS_STALE_SECS
                {
                    self.stats_read = true;
                    action = Some(GalleryAction::RefreshStats {
                        dirs: all,
                        quiet: true,
                    });
                }
            }
        }
        ui.horizontal(|ui| {
            widgets::section_header(ui, "Series");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, "Open project…").clicked() {
                    action = Some(GalleryAction::File(FileAction::Open));
                }
                if widgets::button(ui, "New project…").clicked() {
                    action = Some(GalleryAction::File(FileAction::New));
                }
            });
        });
        ui.add_space(theme::SP_8);

        let Some(scan) = scan else {
            self.loading_note(ui);
            return action;
        };
        let mut open_series = None;
        let mut new_series = false;
        let count = scan.series.len() + 1;
        let mut first = self.focus_first;
        grid(ui, count, |ui, i, w| {
            let r = if let Some(e) = scan.series.get(i) {
                let spec = series_card(e, now);
                let r = self.card(ui, w, &spec);
                if r.clicked() {
                    open_series = Some(e.series.id.clone());
                }
                r
            } else {
                let r = new_series_card(ui, w);
                if r.clicked() {
                    new_series = true;
                }
                r
            };
            if i == 0 && std::mem::take(&mut first) {
                r.request_focus();
            }
        });
        self.focus_first = first;
        if let Some(id) = open_series {
            self.go(View::Series(id));
        }
        if new_series {
            self.dialog = Some(SeriesDialog::new_series());
        }

        // Outros: a card each, then New outro….
        ui.add_space(theme::SP_16);
        widgets::section_header(ui, "Outros");
        ui.add_space(theme::SP_8);
        let mut open_outro = None;
        let mut new_outro = false;
        grid(ui, scan.outros.len() + 1, |ui, i, w| {
            if let Some(e) = scan.outros.get(i) {
                let spec = outro_card(e, now);
                if self.card(ui, w, &spec).clicked() {
                    open_outro = Some(e.outro.id.clone());
                }
            } else if new_card(ui, w, "New outro\u{2026}").clicked() {
                new_outro = true;
            }
        });
        if let Some(id) = open_outro {
            self.outro_note = None;
            self.go(View::Outro(id));
        }
        if new_outro {
            self.new_outro = Some((String::new(), Vec::new()));
        }

        // Standalone videos: a card each, then New video….
        ui.add_space(theme::SP_16);
        widgets::section_header(ui, "Videos");
        ui.add_space(theme::SP_8);
        let mut new_video = false;
        // A series' shorts are on its page.
        let videos: Vec<&VideoEntry> = scan
            .videos
            .iter()
            .filter(|v| v.video.short.as_ref().is_none_or(|s| s.series.is_none()))
            .collect();
        grid(ui, videos.len() + 1, |ui, i, w| {
            if let Some(e) = videos.get(i) {
                let spec = queued(video_card(e, now), self.queued.get(&e.dir).copied());
                let r = self.card(ui, w, &spec);
                if r.clicked() {
                    action = Some(GalleryAction::File(FileAction::Recent(e.dir.clone())));
                }
                r.context_menu(|ui| {
                    if ui.button("Add to render queue").clicked() {
                        action = Some(GalleryAction::QueueEpisodes {
                            dirs: vec![e.dir.clone()],
                            unrendered: false,
                        });
                        ui.close();
                    }
                    if ui.button("Move to trash").clicked() {
                        action = Some(GalleryAction::RemoveVideo(e.video.id.clone()));
                        ui.close();
                    }
                });
            } else if new_card(ui, w, "New video\u{2026}").clicked() {
                new_video = true;
            }
        });
        if new_video {
            self.new_video = Some(String::new());
        }

        if !recents.is_empty() {
            ui.add_space(theme::SP_16);
            widgets::section_header(ui, "Recent projects");
            ui.add_space(theme::SP_6);
            for r in recents {
                if ui.link(r.display().to_string()).clicked() {
                    action = Some(GalleryAction::File(FileAction::Recent(r.clone())));
                }
            }
        }
        action
    }

    fn series_view(
        &mut self,
        ui: &mut Ui,
        entry: &SeriesEntry,
        shorts: &[&VideoEntry],
        now: SystemTime,
    ) -> Option<GalleryAction> {
        let mut action = None;
        let mut back = false;
        let mut edit = false;
        ui.horizontal(|ui| {
            if widgets::button(ui, "← Library").clicked() {
                back = true;
            }
            if let Some(tex) = entry
                .series_logo
                .as_ref()
                .and_then(|l| self.textures.get(l))
            {
                ui.add(
                    egui::Image::new(&tex)
                        .max_height(40.0)
                        .alt_text(format!("{} logo", entry.series.name)),
                );
            }
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(&entry.series.name)
                        .text_style(theme::heading_style())
                        .color(theme::TEXT),
                );
                if let Some(g) = entry.series.game.as_deref().filter(|g| !g.is_empty()) {
                    ui.label(
                        RichText::new(vodsmith_core::series::game_display_name(g))
                            .color(theme::TEXT_MUTED),
                    );
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, "Edit").clicked() {
                    edit = true;
                }
                // The series' thumbnail template: every episode's
                // thumbnail and export candidates use it.
                if widgets::button(ui, "Thumbnail layout\u{2026}")
                    .on_hover_text(
                        "Edit the thumbnail template of this series: the logo, episode \
                         number and title over the frame",
                    )
                    .clicked()
                {
                    action = Some(GalleryAction::EditLayout(entry.series.id.clone()));
                }
                if !entry.episodes.is_empty()
                    && widgets::button(ui, "Queue unrendered")
                        .on_hover_text(
                            "Put every episode not exported since its last change in the \
                             render queue",
                        )
                        .clicked()
                {
                    action = Some(GalleryAction::QueueEpisodes {
                        dirs: entry.episodes.iter().map(|e| e.dir.clone()).collect(),
                        unrendered: true,
                    });
                }
                let label = format!("New episode #{}", entry.next_episode);
                if widgets::primary_button(ui, &label, theme::BUTTON_H_PRIMARY).clicked() {
                    action = Some(GalleryAction::NewEpisode(EpisodeChoice {
                        series: entry.series.id.clone(),
                        episode: entry.next_episode,
                        subtitle: self.subtitle.trim().to_string(),
                    }));
                }
                ui.add(
                    TextEdit::singleline(&mut self.subtitle)
                        .hint_text("Episode title (optional)")
                        .desired_width(180.0),
                );
            });
        });
        if back {
            self.go(View::Library);
        }
        if edit {
            let latest = entry.episodes.iter().max_by_key(|e| e.number);
            let existing = latest.map_or(0, |e| e.number);
            let mut dialog =
                SeriesDialog::edit(entry.series.clone()).with_next(entry.next_episode, existing);
            if let Some(latest) = latest {
                dialog = dialog.with_latest(latest.number, latest.subtitle.clone());
            }
            self.dialog = Some(dialog);
        }
        ui.add_space(theme::SP_16);
        if let Some(a) = title_ideas(ui, entry) {
            action = Some(a);
        }
        match stats::series_section(ui, entry, shorts, unix(now)) {
            Some(StatsAction::Refresh) => {
                self.stats_read = true;
                let mut dirs: Vec<PathBuf> = entry.episodes.iter().map(|e| e.dir.clone()).collect();
                dirs.extend(shorts.iter().map(|v| v.dir.clone()));
                action = Some(GalleryAction::RefreshStats { dirs, quiet: false });
            }
            Some(StatsAction::OpenSeries(_)) | None => {}
        }
        widgets::section_header(ui, "Episodes");
        ui.add_space(theme::SP_8);
        if entry.episodes.is_empty() {
            ui.label(RichText::new("No episodes yet.").color(theme::TEXT_MUTED));
            return action;
        }
        let mut first = self.focus_first;
        self.focus_first = false;
        let episodes = self.episode_grid(ui, entry, now, &mut first);
        action = action.or(episodes);
        self.focus_first = first;

        // Shorts made into their own videos, newest first.
        ui.add_space(theme::SP_16);
        widgets::section_header(ui, "Shorts");
        ui.add_space(theme::SP_8);
        if shorts.is_empty() {
            ui.label(
                RichText::new(
                    "No shorts yet. Accept a short (or press Make video in an episode's \
                     Shorts panel) and its vertical video shows up here.",
                )
                .color(theme::TEXT_MUTED),
            );
            return action;
        }
        grid(ui, shorts.len(), |ui, i, w| {
            let e = shorts[i];
            let spec = queued(short_card(e, now), self.queued.get(&e.dir).copied());
            let r = self.card(ui, w, &spec);
            if r.clicked() {
                action = Some(GalleryAction::File(FileAction::Recent(e.dir.clone())));
            }
            r.context_menu(|ui| {
                if ui.button("Add to render queue").clicked() {
                    action = Some(GalleryAction::QueueEpisodes {
                        dirs: vec![e.dir.clone()],
                        unrendered: false,
                    });
                    ui.close();
                }
                if let Some(src) = &e.video.short
                    && ui.button("Open its episode").clicked()
                {
                    action = Some(GalleryAction::File(FileAction::Recent(src.project.clone())));
                    ui.close();
                }
                if ui.button("Move to trash").clicked() {
                    action = Some(GalleryAction::RemoveVideo(e.video.id.clone()));
                    ui.close();
                }
            });
        });
        action
    }

    /// The episode cards of a series page; the action of the one clicked.
    fn episode_grid(
        &mut self,
        ui: &mut Ui,
        entry: &SeriesEntry,
        now: SystemTime,
        first: &mut bool,
    ) -> Option<GalleryAction> {
        let mut action = None;
        grid(ui, entry.episodes.len(), |ui, i, w| {
            let e = &entry.episodes[i];
            let spec = queued(
                episode_card(entry, e, now),
                self.queued.get(&e.dir).copied(),
            );
            let r = self.card(ui, w, &spec);
            if r.clicked() {
                action = Some(GalleryAction::File(FileAction::Recent(e.dir.clone())));
            }
            r.context_menu(|ui| {
                if ui.button("Add to render queue").clicked() {
                    action = Some(GalleryAction::QueueEpisodes {
                        dirs: vec![e.dir.clone()],
                        unrendered: false,
                    });
                    ui.close();
                }
            });
            if i == 0 && std::mem::take(first) {
                r.request_focus();
            }
        });
        action
    }

    /// The New outro window: a name and the games it serves (it can be
    /// linked to series later, on its page).
    fn new_outro_window(&mut self, ctx: &egui::Context) -> Option<GalleryAction> {
        let games: Vec<String> = {
            let mut g: Vec<String> = self
                .scan
                .as_ref()
                .map(|s| {
                    s.series
                        .iter()
                        .filter_map(|e| e.series.game.clone())
                        .collect()
                })
                .unwrap_or_default();
            g.sort();
            g.dedup();
            g
        };
        let (name, chosen) = self.new_outro.as_mut()?;
        let mut open = true;
        let mut create = false;
        let mut cancel = false;
        egui::Window::new("New outro")
            .id(egui::Id::NULL.with("new_outro_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(360.0);
                ui.horizontal(|ui| {
                    ui.label("Name");
                    ui.add(
                        TextEdit::singleline(name)
                            .hint_text("e.g. Channel members")
                            .desired_width(240.0),
                    );
                });
                if !games.is_empty() {
                    ui.add_space(theme::SP_6);
                    ui.label("Use it for the series of");
                    ui.horizontal_wrapped(|ui| {
                        for g in &games {
                            let mut on = chosen.contains(g);
                            let label = vodsmith_core::series::game_display_name(g);
                            if ui.checkbox(&mut on, label).changed() {
                                if on {
                                    chosen.push(g.clone());
                                } else {
                                    chosen.retain(|x| x != g);
                                }
                            }
                        }
                    });
                }
                ui.add_space(theme::SP_6);
                ui.label(
                    RichText::new("Next you pick YouTube's members export for its credit roll.")
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    let ok = !name.trim().is_empty();
                    create = ui
                        .add_enabled_ui(ok, |ui| {
                            widgets::primary_button(ui, "Create outro", theme::BUTTON_H)
                        })
                        .inner
                        .clicked();
                    cancel = widgets::button(ui, "Cancel").clicked();
                });
            });
        if !open || cancel {
            self.new_outro = None;
            return None;
        }
        if create {
            let (name, games) = self.new_outro.take()?;
            return Some(GalleryAction::NewOutro {
                name: name.trim().to_string(),
                games,
            });
        }
        None
    }

    /// The New video window: a name, then the editor opens on the
    /// empty project.
    fn new_video_window(&mut self, ctx: &egui::Context) -> Option<GalleryAction> {
        let name = self.new_video.as_mut()?;
        let mut open = true;
        let (mut create, mut cancel) = (false, false);
        egui::Window::new("New video")
            .id(egui::Id::NULL.with("new_video_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(360.0);
                ui.horizontal(|ui| {
                    ui.label("Name");
                    let r = ui.add(
                        TextEdit::singleline(name)
                            .hint_text("e.g. Raid night highlights")
                            .desired_width(240.0),
                    );
                    if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        create = !name.trim().is_empty();
                    }
                });
                ui.add_space(theme::SP_6);
                ui.label(
                    RichText::new(
                        "A video of its own, in no series: no episode number, intro or \
                         outro. It opens in the editor.",
                    )
                    .color(theme::TEXT_MUTED),
                );
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    let ok = !name.trim().is_empty();
                    create |= ui
                        .add_enabled_ui(ok, |ui| {
                            widgets::primary_button(ui, "Create video", theme::BUTTON_H)
                        })
                        .inner
                        .clicked();
                    cancel = widgets::button(ui, "Cancel").clicked();
                });
            });
        if !open || cancel {
            self.new_video = None;
            return None;
        }
        if create {
            let name = self.new_video.take()?;
            return Some(GalleryAction::NewVideo(name.trim().to_string()));
        }
        None
    }

    /// An outro's page: its project, render, links and assets.
    fn outro_view(
        &mut self,
        ui: &mut Ui,
        entry: &OutroEntry,
        scan: Option<&LibraryScan>,
        store: &SeriesStore,
        now: SystemTime,
    ) -> Option<GalleryAction> {
        let id = entry.outro.id.clone();
        let mut action = None;
        let mut back = false;
        self.poll_asset_picker(store);
        ui.horizontal(|ui| {
            if widgets::button(ui, "\u{2190} Library").clicked() {
                back = true;
            }
            ui.vertical(|ui| {
                ui.label(
                    RichText::new(&entry.outro.name)
                        .text_style(theme::heading_style())
                        .color(theme::TEXT),
                );
                let rendered = entry.rendered.map_or("Not rendered yet".to_string(), |t| {
                    format!("Rendered {}", relative_time(now, t))
                });
                ui.label(RichText::new(rendered).color(theme::TEXT_MUTED));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::button(ui, "Remove outro\u{2026}").clicked() {
                    self.confirm_remove = true;
                }
                if widgets::button(ui, "Update members\u{2026}").clicked() {
                    action = Some(GalleryAction::OutroMembers(id.clone()));
                }
                if widgets::button(ui, "Render\u{2026}").clicked() {
                    action = Some(GalleryAction::RenderOutro(id.clone()));
                }
                if widgets::primary_button(ui, "Open in editor", theme::BUTTON_H_PRIMARY).clicked()
                {
                    action = Some(GalleryAction::OpenOutro(id.clone()));
                }
            });
        });
        if back {
            self.go(View::Library);
            return action;
        }
        if self.confirm_remove {
            ui.add_space(theme::SP_8);
            ui.horizontal(|ui| {
                ui.colored_label(
                    theme::EV_DEATH,
                    "Remove this outro? Its folder goes to the library's .trash folder.",
                );
                if widgets::button(ui, "Remove").clicked() {
                    self.confirm_remove = false;
                    match store
                        .list()
                        .ok()
                        .and_then(|l| l.root().map(Path::to_path_buf))
                    {
                        Some(root) => {
                            match OutroList::load_from(&root).and_then(|mut l| l.remove(&id)) {
                                Ok(_) => {
                                    self.refresh(store, None);
                                    self.go(View::Library);
                                }
                                Err(e) => self.outro_note = Some((e.to_string(), true)),
                            }
                        }
                        None => self.outro_note = Some(("no library folder".into(), true)),
                    }
                }
                if widgets::button(ui, "Keep").clicked() {
                    self.confirm_remove = false;
                }
            });
        }
        if let Some((n, err)) = &self.outro_note {
            ui.add_space(theme::SP_6);
            let c = if *err {
                theme::EV_DEATH
            } else {
                theme::TEXT_MUTED
            };
            ui.label(RichText::new(n).color(c));
        }

        // Links: games and series.
        ui.add_space(theme::SP_16);
        widgets::section_header(ui, "Used for");
        ui.add_space(theme::SP_6);
        let series: Vec<(String, String, Option<String>)> = scan
            .map(|s| {
                s.series
                    .iter()
                    .map(|e| {
                        (
                            e.series.id.clone(),
                            e.series.name.clone(),
                            e.series.game.clone(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut games: Vec<String> = series.iter().filter_map(|s| s.2.clone()).collect();
        games.sort();
        games.dedup();
        let mut new_games = entry.outro.games.clone();
        let mut new_series = entry.outro.series.clone();
        ui.label(RichText::new("Every series of these games:").color(theme::TEXT_MUTED));
        ui.horizontal_wrapped(|ui| {
            for g in &games {
                let mut on = new_games.contains(g);
                if ui
                    .checkbox(&mut on, vodsmith_core::series::game_display_name(g))
                    .changed()
                {
                    if on {
                        new_games.push(g.clone());
                    } else {
                        new_games.retain(|x| x != g);
                    }
                }
            }
        });
        ui.label(RichText::new("And these series:").color(theme::TEXT_MUTED));
        ui.horizontal_wrapped(|ui| {
            for (sid, name, _) in &series {
                let mut on = new_series.contains(sid);
                if ui.checkbox(&mut on, name).changed() {
                    if on {
                        new_series.push(sid.clone());
                    } else {
                        new_series.retain(|x| x != sid);
                    }
                }
            }
        });
        ui.label(
            RichText::new(
                "A series that picks an outro (or a video file) in its own window keeps it.",
            )
            .color(theme::TEXT_MUTED)
            .small(),
        );
        if new_games != entry.outro.games || new_series != entry.outro.series {
            let root = store
                .list()
                .ok()
                .and_then(|l| l.root().map(Path::to_path_buf));
            let result = root
                .ok_or_else(|| "no library folder".to_string())
                .and_then(|r| {
                    OutroList::load_from(&r)
                        .and_then(|mut l| {
                            l.edit(&id, |o| {
                                o.games = new_games.clone();
                                o.series = new_series.clone();
                            })
                        })
                        .map_err(|e| e.to_string())
                });
            match result {
                Ok(()) => self.refresh(store, None),
                Err(e) => self.outro_note = Some((e, true)),
            }
        }

        // Assets: background takes and music.
        ui.add_space(theme::SP_16);
        ui.horizontal(|ui| {
            widgets::section_header(ui, "Footage and music");
            if widgets::button(ui, "Add\u{2026}").clicked() && self.asset_picker.is_none() {
                let (tx, rx) = channel();
                self.asset_picker = Some((rx, entry.dir.clone()));
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let picked = rfd::FileDialog::new()
                        .set_title("Add footage or music to the outro")
                        .add_filter(
                            "Video and audio",
                            &[
                                "mp4", "mov", "mkv", "webm", "avi", "wav", "mp3", "flac", "ogg",
                                "m4a",
                            ],
                        )
                        .pick_files()
                        .unwrap_or_default();
                    let _ = tx.send(picked);
                    ctx.request_repaint();
                });
            }
        });
        ui.add_space(theme::SP_6);
        let assets: Vec<_> = series_assets::list(&entry.dir)
            .into_iter()
            .filter(|a| matches!(a.kind, AssetKind::Video | AssetKind::Audio))
            .collect();
        if assets.is_empty() {
            ui.label(
                RichText::new(
                    "No footage or music yet: Add\u{2026} takes for the background and a song.",
                )
                .color(theme::TEXT_MUTED),
            );
        }
        for a in assets {
            ui.horizontal(|ui| {
                ui.label(&a.name);
                if a.kind == AssetKind::Video && widgets::button(ui, "Use as footage").clicked() {
                    action = Some(GalleryAction::OutroTake {
                        id: id.clone(),
                        file: a.path.clone(),
                        take: Take::Footage,
                    });
                }
                if widgets::button(ui, "Use as music").clicked() {
                    action = Some(GalleryAction::OutroTake {
                        id: id.clone(),
                        file: a.path.clone(),
                        take: Take::Music,
                    });
                }
            });
        }
        action
    }

    /// Copies the files picked for an outro into its assets.
    fn poll_asset_picker(&mut self, store: &SeriesStore) {
        let Some((rx, dir)) = &self.asset_picker else {
            return;
        };
        let Ok(files) = rx.try_recv() else { return };
        let dir = dir.clone();
        self.asset_picker = None;
        let mut added = Vec::new();
        for f in files {
            match series_assets::add(&dir, &f) {
                Ok(a) => added.push(a.name),
                Err(e) => {
                    self.outro_note = Some((e.to_string(), true));
                    return;
                }
            }
        }
        if !added.is_empty() {
            self.outro_note = Some((format!("Added {}", added.join(", ")), false));
            self.refresh(store, None);
        }
    }

    /// One card: cover, optional badge, name and detail lines, small logo
    /// and status dot.
    /// The cover's YouTube mark, bottom left: a play triangle and the view
    /// count (drawn, not glyphs: the fonts may not have them), with an amber
    /// dot when the project's text differs from the video's.
    fn youtube_pill(
        &self,
        ui: &Ui,
        p: &egui::Painter,
        img_rect: Rect,
        id: egui::Id,
        b: &vodsmith_media::ytlink::Badge,
    ) {
        let text = b
            .views
            .map_or_else(String::new, vodsmith_media::ytlink::short_count);
        let g = p.layout_no_wrap(text, FontId::proportional(11.5), Color32::WHITE);
        let tri = 9.0;
        let dot = if b.differs.any() { 10.0 } else { 0.0 };
        let gap = if g.size().x > 0.0 { 5.0 } else { 0.0 };
        let size = vec2(8.0 + tri + gap + g.size().x + dot + 8.0, 20.0);
        let r = Rect::from_min_size(
            pos2(img_rect.left() + 8.0, img_rect.bottom() - 8.0 - size.y),
            size,
        );
        p.rect_filled(r, CornerRadius::same(theme::R_SMALL), YOUTUBE_RED);
        let c = pos2(r.left() + 8.0 + tri / 2.0, r.center().y);
        p.add(egui::Shape::convex_polygon(
            vec![
                c + vec2(-tri / 2.0 + 1.0, -tri / 2.0),
                c + vec2(tri / 2.0 + 1.0, 0.0),
                c + vec2(-tri / 2.0 + 1.0, tri / 2.0),
            ],
            Color32::WHITE,
            egui::Stroke::NONE,
        ));
        let tx = r.left() + 8.0 + tri + gap;
        p.galley(
            pos2(tx, r.center().y - g.size().y / 2.0),
            g.clone(),
            Color32::WHITE,
        );
        if b.differs.any() {
            p.circle_filled(pos2(r.right() - 9.0, r.center().y), 4.0, theme::EV_LEVEL);
        }
        let mut tip = b.url();
        if let Some(pr) = &b.privacy {
            tip.push_str(&format!(" ({pr})"));
        }
        if let Some(v) = b.views {
            tip.push_str(&format!("\n{v} views"));
        }
        if b.differs.any() {
            tip.push_str(&format!(
                "\nThe {} here differs from YouTube's: File > YouTube uploads\u{2026} updates it",
                b.differs.names().join(" and ")
            ));
        }
        ui.interact(r, id.with("youtube"), Sense::hover())
            .on_hover_text(tip);
    }

    fn card(&mut self, ui: &mut Ui, w: f32, spec: &CardSpec) -> egui::Response {
        let img_h = w * 9.0 / 16.0;
        let (rect, resp) = ui.allocate_exact_size(vec2(w, img_h + TEXT_H), Sense::click());
        resp.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, &spec.label));
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        if !ui.is_rect_visible(rect) {
            return resp;
        }
        let p = ui.painter_at(rect);
        let radius = CornerRadius::same(theme::R_BUTTON);
        p.rect_filled(rect, radius, theme::SURFACE_2);

        let img_rect = Rect::from_min_size(rect.min, vec2(w, img_h));
        let top = CornerRadius {
            nw: theme::R_BUTTON,
            ne: theme::R_BUTTON,
            sw: 0,
            se: 0,
        };
        let mut cover = spec.cover.clone();
        let mut tex = cover.image().and_then(|i| self.textures.get(i));
        // A cover that cannot be read (deleted, corrupt) falls back to the
        // series logo before "No cover".
        if tex.is_none()
            && let (Some(img), Some(logo)) = (cover.image(), &spec.fallback_logo)
            && img != logo
            && !self.textures.loading(img)
        {
            cover = Cover::Logo(logo.clone());
            tex = self.textures.get(logo);
        }
        match (&cover, tex) {
            (Cover::Thumbnail(_) | Cover::Frame(_), Some(t)) => {
                let uv = cover_uv(t.size_vec2());
                p.add(RectShape::filled(img_rect, top, Color32::WHITE).with_texture(t.id(), uv));
            }
            (Cover::Logo(_), Some(t)) => {
                p.rect_filled(img_rect, top, theme::SURFACE_3);
                let fit = contain(img_rect.shrink(w * 0.1), t.size_vec2());
                p.image(
                    t.id(),
                    fit,
                    Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            _ => {
                p.rect_filled(img_rect, top, theme::SURFACE_3);
                let text = if cover.image().is_some() {
                    ""
                } else {
                    "No cover"
                };
                p.text(
                    img_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    text,
                    FontId::proportional(12.0),
                    theme::TEXT_MUTED,
                );
            }
        }

        if let Some(b) = &spec.badge {
            let g = p.layout_no_wrap(b.clone(), theme::mono(), theme::ON_ACCENT);
            let size = g.size() + vec2(14.0, 6.0);
            let r = Rect::from_min_size(
                pos2(img_rect.right() - 8.0 - size.x, img_rect.top() + 8.0),
                size,
            );
            p.rect_filled(r, CornerRadius::same(theme::R_SMALL), theme::ACCENT);
            p.galley(r.center() - g.size() / 2.0, g, theme::ON_ACCENT);
        }

        if spec.drafts > 0 {
            // Episodes waiting to go up: a pencil (drawn, not a glyph: the
            // fonts may not have one) and the count, top left.
            let text = plural(spec.drafts, "draft");
            let g = p.layout_no_wrap(text, theme::mono(), Color32::WHITE);
            let icon = 12.0;
            let size = vec2(g.size().x + icon + 20.0, g.size().y + 6.0);
            let r = Rect::from_min_size(img_rect.min + vec2(8.0, 8.0), size);
            p.rect_filled(r, CornerRadius::same(theme::R_SMALL), theme::EV_LEVEL);
            let c = pos2(r.left() + 7.0 + icon / 2.0, r.center().y);
            let tip = c + vec2(-icon / 2.0 + 1.0, icon / 2.0 - 1.0);
            let end = c + vec2(icon / 2.0 - 1.0, -icon / 2.0 + 1.0);
            p.line_segment([tip, end], Stroke::new(3.0, Color32::WHITE));
            p.circle_filled(tip, 1.5, Color32::WHITE);
            p.galley(
                pos2(r.left() + icon + 12.0, r.center().y - g.size().y / 2.0),
                g,
                Color32::WHITE,
            );
        }

        if let Some(color) = spec.check {
            // Drawn, not a glyph: the fonts may not have one.
            let c = pos2(img_rect.left() + 20.0, img_rect.top() + 20.0);
            p.circle_filled(c, 11.0, color);
            p.circle_stroke(c, 11.0, egui::Stroke::new(1.5, theme::SURFACE_2));
            let tick = vec![
                c + vec2(-5.0, 0.5),
                c + vec2(-1.5, 4.0),
                c + vec2(5.5, -4.0),
            ];
            p.add(egui::Shape::line(
                tick,
                egui::Stroke::new(2.4, Color32::WHITE),
            ));
        }

        if let Some(b) = &spec.youtube {
            self.youtube_pill(ui, &p, img_rect, resp.id, b);
        }

        if let Some(q) = spec.queued {
            // Waiting or rendering in the render queue: bottom right, a
            // clock (drawn: the fonts may not have one) and where it is.
            let g = p.layout_no_wrap(q.text(), FontId::proportional(11.5), Color32::WHITE);
            let icon = 11.0;
            let size = vec2(8.0 + icon + 5.0 + g.size().x + 8.0, 20.0);
            let r = Rect::from_min_size(
                pos2(
                    img_rect.right() - 8.0 - size.x,
                    img_rect.bottom() - 8.0 - size.y,
                ),
                size,
            );
            let fill = match q {
                QueueMark::Rendering => theme::ACCENT,
                QueueMark::Waiting(_) => Color32::from_black_alpha(190),
            };
            p.rect_filled(r, CornerRadius::same(theme::R_SMALL), fill);
            let c = pos2(r.left() + 8.0 + icon / 2.0, r.center().y);
            let line = Stroke::new(1.5, Color32::WHITE);
            p.circle_stroke(c, icon / 2.0, line);
            p.line_segment([c, c + vec2(0.0, -icon / 2.0 + 2.0)], line);
            p.line_segment([c, c + vec2(icon / 2.0 - 2.0, 0.0)], line);
            p.galley(
                pos2(r.left() + 8.0 + icon + 5.0, r.center().y - g.size().y / 2.0),
                g,
                Color32::WHITE,
            );
        }

        // Name, detail, small logo and status dot.
        let left = rect.left() + 10.0;
        let mut right = rect.right() - 10.0;
        if let Some(l) = spec.small_logo.as_ref().and_then(|l| self.textures.get(l)) {
            let size = l.size_vec2();
            let h = 22.0;
            let lw = (size.x * h / size.y.max(1.0)).min(48.0);
            let r = Rect::from_min_size(pos2(right - lw, img_rect.bottom() + 8.0), vec2(lw, h));
            p.image(
                l.id(),
                r,
                Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                Color32::WHITE,
            );
            right -= lw + 8.0;
        }
        let text_w = (right - left).max(10.0);
        let name = elided(
            &p,
            &spec.title,
            FontId::new(13.5, fonts::semibold()),
            theme::TEXT,
            text_w,
        );
        p.galley(pos2(left, img_rect.bottom() + 8.0), name, theme::TEXT);
        let mut detail_w = rect.width() - 20.0;
        if let Some((_, _)) = spec.dot {
            detail_w -= 18.0;
        }
        let detail = elided(
            &p,
            &spec.detail,
            FontId::proportional(11.5),
            theme::TEXT_MUTED,
            detail_w,
        );
        let detail_pos = pos2(left, img_rect.bottom() + 30.0);
        let detail_h = detail.size().y;
        p.galley(detail_pos, detail, theme::TEXT_MUTED);
        if let Some((color, tip)) = spec.dot {
            let c = pos2(rect.right() - 16.0, detail_pos.y + detail_h / 2.0);
            p.circle_filled(c, 5.0, color);
            let hit = Rect::from_center_size(c, Vec2::splat(18.0));
            ui.interact(hit, resp.id.with("dot"), Sense::hover())
                .on_hover_text(tip);
        }

        let hovered = resp.hovered();
        let stroke = if resp.has_focus() {
            Stroke::new(2.0, theme::ACCENT)
        } else if hovered {
            Stroke::new(1.0, theme::ACCENT)
        } else {
            Stroke::new(1.0, theme::BORDER)
        };
        p.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
        resp
    }
}

/// The series page's "Title ideas": each episode with the agent's
/// ideas waiting, a button per idea that makes it the episode title (the
/// one in use is selected) and Dismiss, so they can be picked without
/// opening every episode. Nothing is shown when no episode has any.
fn title_ideas(ui: &mut Ui, entry: &SeriesEntry) -> Option<GalleryAction> {
    let waiting: Vec<&EpisodeEntry> = entry
        .episodes
        .iter()
        .filter(|e| !e.title_options.is_empty())
        .collect();
    if waiting.is_empty() {
        return None;
    }
    let mut action = None;
    widgets::section_header(ui, "Title ideas");
    ui.add_space(theme::SP_8);
    for e in waiting {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!("#{}", e.number))
                    .font(theme::mono())
                    .color(theme::TEXT_MUTED),
            )
            .on_hover_text(e.label());
            for o in &e.title_options {
                let current = e.subtitle.as_deref() == Some(o.as_str());
                if ui
                    .add(egui::Button::selectable(current, o.as_str()))
                    .on_hover_text(format!("Make \"{o}\" the title of episode {}", e.number))
                    .clicked()
                    && !current
                {
                    action = Some(GalleryAction::PickTitle {
                        dir: e.dir.clone(),
                        title: Some(o.clone()),
                    });
                }
            }
            if widgets::button(ui, "Dismiss")
                .on_hover_text("Clear this episode's ideas")
                .clicked()
            {
                action = Some(GalleryAction::PickTitle {
                    dir: e.dir.clone(),
                    title: None,
                });
            }
        });
        ui.add_space(theme::SP_4);
    }
    ui.add_space(theme::SP_16);
    action
}

fn new_series_card(ui: &mut Ui, w: f32) -> egui::Response {
    new_card(ui, w, "New series\u{2026}")
}

/// A "New …" card: a plus and `label`.
fn new_card(ui: &mut Ui, w: f32, label: &str) -> egui::Response {
    let img_h = w * 9.0 / 16.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, img_h + TEXT_H), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, label));
    let p = ui.painter_at(rect);
    let radius = CornerRadius::same(theme::R_BUTTON);
    p.rect_filled(rect, radius, theme::SURFACE);
    let c = rect.center() - vec2(0.0, 12.0);
    let color = if resp.hovered() || resp.has_focus() {
        theme::ACCENT
    } else {
        theme::TEXT_MUTED
    };
    p.line_segment(
        [c - vec2(14.0, 0.0), c + vec2(14.0, 0.0)],
        Stroke::new(2.0, color),
    );
    p.line_segment(
        [c - vec2(0.0, 14.0), c + vec2(0.0, 14.0)],
        Stroke::new(2.0, color),
    );
    p.text(
        c + vec2(0.0, 34.0),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::new(13.5, fonts::semibold()),
        color,
    );
    let stroke = if resp.has_focus() {
        Stroke::new(2.0, theme::ACCENT)
    } else {
        Stroke::new(1.0, theme::BORDER)
    };
    p.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Lays `count` cards of equal width in rows; `f(ui, index, width)` draws one.
fn grid(ui: &mut Ui, count: usize, mut f: impl FnMut(&mut Ui, usize, f32)) {
    let avail = ui.available_width();
    let cols = (((avail + GAP) / (MIN_CARD_W + GAP)) as usize).max(1);
    let w = ((avail - GAP * (cols as f32 - 1.0)) / cols as f32).clamp(120.0, MAX_CARD_W);
    let mut i = 0;
    while i < count {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = GAP;
            for _ in 0..cols {
                if i < count {
                    f(ui, i, w);
                    i += 1;
                }
            }
        });
        ui.add_space(GAP - ui.spacing().item_spacing.y);
    }
}

/// UV rectangle that crops a texture to fill a 16:9 area.
pub fn cover_uv(size: Vec2) -> Rect {
    let (ia, ta) = (size.x / size.y.max(1.0), 16.0 / 9.0);
    if ia > ta {
        let f = ta / ia;
        Rect::from_min_max(pos2((1.0 - f) / 2.0, 0.0), pos2((1.0 + f) / 2.0, 1.0))
    } else {
        let f = ia / ta;
        Rect::from_min_max(pos2(0.0, (1.0 - f) / 2.0), pos2(1.0, (1.0 + f) / 2.0))
    }
}

/// The largest rect with `size`'s aspect that fits in `area`, centred.
fn contain(area: Rect, size: Vec2) -> Rect {
    let s = (area.width() / size.x.max(1.0)).min(area.height() / size.y.max(1.0));
    Rect::from_center_size(area.center(), size * s)
}

fn elided(
    p: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    p.layout_job(job)
}

/// YouTube's red, for the cover mark of a linked video.
const YOUTUBE_RED: Color32 = Color32::from_rgb(0xD9, 0x1E, 0x1E);

struct CardSpec {
    label: String,
    title: String,
    detail: String,
    cover: Cover,
    badge: Option<String>,
    small_logo: Option<ImageRef>,
    /// Shown when `cover` cannot be read.
    fallback_logo: Option<ImageRef>,
    dot: Option<(Color32, &'static str)>,
    /// A check on the cover: rendered (green), or rendered before the last
    /// edits (grey).
    check: Option<Color32>,
    /// Its video on YouTube: a view count on the cover, marked when the
    /// project's text differs from the video's.
    youtube: Option<vodsmith_media::ytlink::Badge>,
    /// A series' episodes not on YouTube yet: a pill on the cover's top
    /// left ("2 drafts").
    drafts: usize,
    /// In the render queue: a pill on the cover's bottom right.
    queued: Option<QueueMark>,
}

/// The words a card's label gets for its YouTube video.
fn youtube_words(b: &Option<vodsmith_media::ytlink::Badge>) -> String {
    let Some(b) = b else { return String::new() };
    let views = b.views.map_or(String::new(), |v| {
        format!(", {} views", vodsmith_media::ytlink::short_count(v))
    });
    let differs = if b.differs.any() {
        format!(", {} differs from YouTube", b.differs.names().join(" and "))
    } else {
        String::new()
    };
    format!(", on YouTube{views}{differs}")
}

/// The cover check for a project's render state, and the words for its
/// label.
fn render_check(r: vodsmith_media::gallery::Rendered) -> (Option<Color32>, &'static str) {
    use vodsmith_media::gallery::Rendered;
    match r {
        Rendered::Current => (Some(theme::EV_LOOT), ", rendered"),
        Rendered::Changed => (Some(theme::TEXT_MUTED), ", rendered before the last edits"),
        Rendered::No => (None, ""),
    }
}

fn edited(at: Option<SystemTime>, now: SystemTime) -> String {
    at.map_or("never".to_string(), |t| {
        format!("edited {}", relative_time(now, t))
    })
}

fn series_card(e: &SeriesEntry, now: SystemTime) -> CardSpec {
    let name = e.series.name.clone();
    let (label, detail) = match e.latest_episode() {
        Some(n) => {
            let when = edited(e.activity, now);
            (
                format!("{name}, episode {n}, {when}"),
                format!("{} · {when}", plural(e.episodes.len(), "episode")),
            )
        }
        None => (format!("{name}, no episodes yet"), "No episodes yet".into()),
    };
    let drafts = e.drafts();
    let label = match drafts {
        0 => label,
        n => format!("{label}, {} not on YouTube yet", plural(n, "draft")),
    };
    CardSpec {
        label,
        title: name,
        detail,
        cover: e.cover.clone(),
        badge: e.latest_episode().map(|n| format!("#{n}")),
        small_logo: e.game_logo.clone(),
        fallback_logo: e.series_logo.clone(),
        dot: None,
        check: None,
        youtube: None,
        drafts,
        queued: None,
    }
}

/// A standalone video's card.
/// A short's video on its series page: the name, which episode, when.
fn short_card(e: &VideoEntry, now: SystemTime) -> CardSpec {
    let when = edited(e.edited, now);
    let from = e
        .video
        .short
        .as_ref()
        .and_then(|s| s.episode)
        .map_or("short".to_string(), |n| format!("short of episode {n}"));
    let (check, words) = render_check(e.rendered);
    CardSpec {
        label: format!(
            "{}, {from}, {when}{words}{}",
            e.video.name,
            youtube_words(&e.youtube)
        ),
        title: e.video.name.clone(),
        detail: format!("{from} \u{b7} {when}"),
        cover: e.cover.clone(),
        badge: None,
        small_logo: None,
        fallback_logo: None,
        dot: None,
        check,
        youtube: e.youtube.clone(),
        drafts: 0,
        queued: None,
    }
}

fn video_card(e: &VideoEntry, now: SystemTime) -> CardSpec {
    let when = edited(e.edited, now);
    let (check, words) = render_check(e.rendered);
    CardSpec {
        label: format!(
            "{}, video, {when}{words}{}",
            e.video.name,
            youtube_words(&e.youtube)
        ),
        title: e.video.name.clone(),
        detail: when,
        cover: e.cover.clone(),
        badge: None,
        small_logo: None,
        fallback_logo: None,
        dot: None,
        check,
        youtube: e.youtube.clone(),
        drafts: 0,
        queued: None,
    }
}

fn outro_card(e: &OutroEntry, now: SystemTime) -> CardSpec {
    let rendered = e.rendered.map_or("not rendered yet".to_string(), |t| {
        format!("rendered {}", relative_time(now, t))
    });
    CardSpec {
        label: format!("Outro {}, {}, {rendered}", e.outro.name, e.serves),
        title: e.outro.name.clone(),
        detail: format!("{} \u{b7} {rendered}", e.serves),
        cover: e.cover.clone(),
        badge: None,
        small_logo: None,
        fallback_logo: None,
        dot: None,
        check: None,
        youtube: None,
        drafts: 0,
        queued: None,
    }
}

const DUPLICATE_TIP: &str = "another episode in this series has the same number";

/// The dot's tip on an episode whose copies another process is making.
const PREPARING_TIP: &str = "Its editing copies are being made in the background";

fn episode_card(s: &SeriesEntry, e: &EpisodeEntry, now: SystemTime) -> CardSpec {
    let when = if e.preparing {
        "preparing editing copies\u{2026}".to_string()
    } else {
        edited(e.edited, now)
    };
    let (check, words) = render_check(e.rendered);
    let color = match e.media {
        EpisodeMedia::Online => theme::EV_LOOT,
        EpisodeMedia::OfflineWithProxies => theme::EV_LEVEL,
        EpisodeMedia::Missing => theme::EV_DEATH,
        EpisodeMedia::Unknown => theme::TEXT_MUTED,
    };
    CardSpec {
        label: format!(
            "{}, episode {}, {when}, {}{words}{}",
            s.series.name,
            e.number,
            e.media.label(),
            youtube_words(&e.youtube)
        ),
        title: e.label(),
        detail: when,
        cover: e.cover.clone(),
        badge: Some(format!("#{}", e.number)),
        small_logo: None,
        fallback_logo: s.series_logo.clone(),
        dot: if e.duplicate {
            Some((theme::WARN, DUPLICATE_TIP))
        } else if e.preparing {
            Some((theme::ACCENT, PREPARING_TIP))
        } else {
            Some((color, e.media.label()))
        },
        check,
        youtube: e.youtube.clone(),
        drafts: 0,
        queued: None,
    }
}

/// `spec` with its place in the render queue, if any.
fn queued(mut spec: CardSpec, mark: Option<QueueMark>) -> CardSpec {
    if let Some(m) = mark {
        spec.label.push_str(&m.words());
        spec.queued = Some(m);
    }
    spec
}

/// Stats older than this are read again once a session.
const STATS_STALE_SECS: i64 = 12 * 3600;

fn unix(t: SystemTime) -> i64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The library's projects linked to a YouTube video.
fn linked_dirs(scan: &LibraryScan) -> Vec<PathBuf> {
    scan.series
        .iter()
        .flat_map(|s| {
            s.episodes
                .iter()
                .filter(|e| e.youtube.is_some())
                .map(|e| e.dir.clone())
        })
        .chain(
            scan.videos
                .iter()
                .filter(|v| v.youtube.is_some())
                .map(|v| v.dir.clone()),
        )
        .collect()
}

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crop_fills_16_by_9() {
        // Wider than 16:9: crop the sides.
        let uv = cover_uv(vec2(1000.0, 400.0));
        assert!(uv.width() < 1.0 && (uv.height() - 1.0).abs() < 1e-6);
        assert!((uv.center().x - 0.5).abs() < 1e-6);
        // Taller: crop top and bottom.
        let uv = cover_uv(vec2(400.0, 400.0));
        assert!(uv.height() < 1.0 && (uv.width() - 1.0).abs() < 1e-6);
        // Exactly 16:9 is not cropped.
        let uv = cover_uv(vec2(480.0, 270.0));
        assert!((uv.width() - 1.0).abs() < 1e-5 && (uv.height() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn contain_keeps_aspect() {
        let r = contain(
            Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0)),
            vec2(200.0, 100.0),
        );
        assert_eq!((r.width(), r.height()), (100.0, 50.0));
    }
}
