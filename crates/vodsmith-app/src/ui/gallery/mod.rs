//! The start screen: a gallery of 16:9 cards like Krita's "Recent
//! Images". The library view has one card per series and one per outro,
//! the series view one per episode, and an outro's page
//! its project, render, links and assets. The library is scanned and images are decoded on worker
//! threads; a frame never waits for either. Card contents and painting
//! are in `card`.

mod card;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::SystemTime;

use egui::{
    Align, CentralPanel, Frame, Key, Layout, Margin, RichText, ScrollArea, TextEdit, Ui, vec2,
};
use vodsmith_media::gallery::{
    EpisodeEntry, LibraryScan, OutroEntry, SeriesEntry, VideoEntry, relative_time,
};
use vodsmith_media::outro::Take;
use vodsmith_media::outros::OutroList;
use vodsmith_media::series_assets::{self, AssetKind};

use super::series_dialog::{DialogOutcome, SeriesDialog};
use super::start::{EpisodeChoice, SeriesStore};
use super::stats::{self, StatsAction};
use super::textures::TextureCache;
use super::topbar::FileAction;
use super::{theme, widgets};
use card::{
    episode_card, new_card, new_series_card, outro_card, queued, series_card, short_card,
    video_card,
};

const GAP: f32 = 16.0;
const MIN_CARD_W: f32 = 220.0;
const MAX_CARD_W: f32 = 340.0;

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
                let r = card::paint(&mut self.textures, ui, w, &spec);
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
                if card::paint(&mut self.textures, ui, w, &spec).clicked() {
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
                let r = card::paint(&mut self.textures, ui, w, &spec);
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
            let r = card::paint(&mut self.textures, ui, w, &spec);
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
            let r = card::paint(&mut self.textures, ui, w, &spec);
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
