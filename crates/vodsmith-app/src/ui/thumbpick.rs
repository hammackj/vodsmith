//! Pick a thumbnail from the export's PNG candidates.
//!
//! After an export that wrote candidates a card offers "Pick thumbnail…";
//! the episode panel's "Thumbnail…" opens the same window. The window shows
//! the current episode JPG (with "Open in Krita" and "Re-export JPG") and the
//! candidates as a grid, decoded off the UI thread. Clicking a candidate
//! hands its PNG to the "Make thumbnail" dialog of `framegrab.rs`.
//!
//! In a series with a thumbnail layout the grid shows each
//! candidate with the layout applied (`<candidate>-layout.jpg`),
//! and clicking one makes it the episode's thumbnail at once (the JPG and,
//! when it fits in 2 MB, the PNG); Adjust… under it opens the placement
//! window first. Find candidates writes a fresh set (ten) when there are
//! none, or new ones are wanted.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use egui::{Align2, RichText, Role, Sense, Vec2, WidgetInfo};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::Project;
use vodsmith_media::gallery::ImageRef;
use vodsmith_media::{thumbepisode, thumbmake};

use super::start::SeriesStore;
use super::textures::TextureCache;
use super::thumb_episode::{self, ThumbEpisode};
use super::{theme, widgets};

/// How long the "candidates ready" card stays when nobody touches it.
const CARD_SECS: u64 = 20;
const CELL_W: f32 = 240.0;
const CELL_H: f32 = 135.0;
const COLUMNS: usize = 5;
/// How many candidates Find candidates writes.
const FIND: usize = 10;

/// What a frame of this UI asks the app to do.
#[derive(Default)]
pub struct Output {
    pub toasts: Vec<(String, bool)>,
    /// A candidate was clicked: open "Make thumbnail" with this PNG.
    pub pick: Option<PathBuf>,
    /// Start Krita on this file.
    pub krita: Option<PathBuf>,
    /// Programs the template window asks for (`xdg-open`, `krita`).
    pub launch: Vec<(&'static str, PathBuf)>,
}

/// How a picked frame becomes the thumbnail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Route {
    /// The series' Krita template.
    #[default]
    Krita,
    /// The series' thumbnail layout, rendered natively.
    Template,
}

/// What the series offers for the open episode.
struct TemplateInfo {
    store: SeriesStore,
    series_id: String,
    episode: u32,
    title: Option<String>,
    /// The series has a Krita template too, so the user chooses.
    has_krita: bool,
    /// The frame of the episode's saved sidecar, if it still exists.
    saved_frame: Option<PathBuf>,
}

/// One candidate PNG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub number: u32,
    pub kind: String,
    /// Timeline time in whole seconds.
    pub secs: u64,
}

impl Candidate {
    /// The time as `H:MM:SS`.
    pub fn time(&self) -> String {
        format!(
            "{}:{:02}:{:02}",
            self.secs / 3600,
            (self.secs / 60) % 60,
            self.secs % 60
        )
    }

    /// The accessible name of the candidate's button.
    pub fn label(&self) -> String {
        format!(
            "Use candidate {} ({}, {})",
            self.number,
            self.kind,
            self.time()
        )
    }
}

/// Parses `NN-<kind>-HHhMMmSSs.png` (the names `vodsmith_media::thumbs`
/// writes).
fn parse_name(path: &Path) -> Option<Candidate> {
    let name = path.file_name()?.to_str()?.strip_suffix(".png")?;
    let (n, rest) = name.split_once('-')?;
    let (kind, time) = rest.rsplit_once('-')?;
    let number = n.parse().ok()?;
    let (h, rest) = time.split_once('h')?;
    let (m, rest) = rest.split_once('m')?;
    let s = rest.strip_suffix('s')?;
    let secs =
        h.parse::<u64>().ok()? * 3600 + m.parse::<u64>().ok()? * 60 + s.parse::<u64>().ok()?;
    Some(Candidate {
        path: path.to_path_buf(),
        number,
        kind: kind.to_string(),
        secs,
    })
}

/// The candidates in `dir`, in their numbered order.
pub fn scan(dir: &Path) -> Vec<Candidate> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut v: Vec<Candidate> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| parse_name(&e.path()))
        .collect();
    v.sort_by_key(|c| (c.number, c.path.clone()));
    v
}

type Reexport = Result<PathBuf, String>;

#[derive(Default)]
struct Episode {
    /// Series id (or folder name) and number: the stem of the files.
    name: String,
    number: Option<u32>,
}

#[derive(Default)]
pub struct ThumbPick {
    textures: Option<TextureCache>,
    open: bool,
    /// Where the last export wrote candidates (this session).
    last_dir: Option<PathBuf>,
    candidates: Vec<Candidate>,
    /// The episode's exported JPG and its `.kra`, when they exist.
    current: Option<(ImageRef, Option<PathBuf>)>,
    episode: Episode,
    /// The "candidates ready" card and when it goes away.
    offer: Option<(PathBuf, Instant)>,
    reexport_rx: Option<Receiver<Reexport>>,
    paths: Option<ProjectPaths>,
    /// The card asked for the window (the app opens it with the project).
    pick_requested: bool,
    /// The layout route is available (the series has a layout).
    template: Option<TemplateInfo>,
    route: Route,
    win: Option<ThumbEpisode>,
    /// The episode's `.kra` and `.jpg` while the window is open, watched
    /// for renders made elsewhere (agent, CLI).
    watched: Option<(PathBuf, PathBuf)>,
    last_check: Option<Instant>,
    /// The project, for Find candidates.
    project: Option<std::sync::Arc<Project>>,
    /// Find candidates is running: its folder, or why it failed.
    finding: Option<Receiver<Result<PathBuf, String>>>,
    /// A candidate is being made the thumbnail.
    using: Option<Receiver<Result<PathBuf, String>>>,
}

/// How often the open window looks at the episode JPG's modified time.
const WATCH_EVERY: Duration = Duration::from_millis(750);

impl ThumbPick {
    /// A different project is open (or none): forget everything.
    pub fn reset(&mut self) {
        self.open = false;
        self.last_dir = None;
        self.candidates.clear();
        self.current = None;
        self.offer = None;
        self.reexport_rx = None;
        self.paths = None;
        self.pick_requested = false;
        self.template = None;
        self.route = Route::Krita;
        self.watched = None;
        self.last_check = None;
        self.project = None;
        self.finding = None;
        self.using = None;
        if let Some(w) = self.win.as_mut() {
            w.reset();
        }
    }

    #[cfg(test)]
    pub fn route(&self) -> Route {
        self.route
    }

    #[cfg(test)]
    pub fn current_image(&self) -> Option<&ImageRef> {
        self.current.as_ref().map(|c| &c.0)
    }

    #[cfg(test)]
    pub fn episode_window(&mut self) -> Option<&mut ThumbEpisode> {
        self.win.as_mut()
    }

    /// The card's "Pick thumbnail…" was clicked.
    pub fn take_request(&mut self) -> bool {
        std::mem::take(&mut self.pick_requested)
    }

    /// An export wrote candidates into `dir`: offer to pick one.
    pub fn offer(&mut self, dir: PathBuf) {
        self.last_dir = Some(dir.clone());
        self.offer = Some((dir, Instant::now() + Duration::from_secs(CARD_SECS)));
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.open
    }

    #[cfg(test)]
    pub fn offered(&self) -> bool {
        self.offer.is_some()
    }

    /// Opens the window: re-reads the candidates and the episode JPG.
    pub fn open(&mut self, project: &Project, paths: &ProjectPaths, store: &SeriesStore) {
        let meta = &project.metadata;
        let name = meta.series.clone().unwrap_or_else(|| {
            paths
                .root()
                .file_name()
                .map_or_else(|| "project".into(), |n| n.to_string_lossy().into_owned())
        });
        let dir = self.last_dir.clone().unwrap_or_else(|| {
            crate::export::thumbnails_dir(&crate::export::default_output(paths, meta))
        });
        self.candidates = scan(&dir);
        self.watched = meta
            .episode
            .map(|ep| thumbmake::episode_files(paths, &name, ep));
        self.last_check = None;
        self.current = None;
        self.refresh_current();
        self.episode = Episode {
            name,
            number: meta.episode,
        };
        self.paths = Some(paths.clone());
        self.project = Some(std::sync::Arc::new(project.clone()));
        self.template = None;
        if let (Some(id), Some(ep)) = (meta.series.as_deref(), meta.episode)
            && let Ok(list) = thumb_episode::project_list(store, paths.root())
            && let Some(series) = list.get(id)
            && series.thumbnail_layout.is_some()
        {
            let has_krita = thumbepisode::has_krita_template(series);
            self.template = Some(TemplateInfo {
                store: store.clone(),
                series_id: id.to_string(),
                episode: ep,
                title: meta.subtitle.clone(),
                has_krita,
                saved_frame: thumbepisode::saved_choices(paths, id, ep)
                    .map(|s| s.frame)
                    .filter(|f| f.is_file()),
            });
            // The shared rule: the layout only without a Krita
            // template; with both, Krita stays the default until the user
            // switches. The CLI and the agent use the same function.
            self.route = match thumbepisode::auto_route(Some(series)) {
                thumbepisode::AutoRoute::Layout => Route::Template,
                thumbepisode::AutoRoute::Krita => Route::Krita,
            };
        } else {
            self.route = Route::Krita;
        }
        self.open = true;
        self.offer = None;
    }

    /// Re-reads the episode JPG when it appeared or changed on disk (a
    /// thumbnail rendered by the agent or the CLI while the window is open).
    /// Returns true when the shown thumbnail changed.
    pub fn refresh_current(&mut self) -> bool {
        let Some((kra, jpg)) = self.watched.clone() else {
            return false;
        };
        let fresh = jpg.is_file().then(|| ImageRef::of(jpg));
        let kra = kra.is_file().then_some(kra);
        let next = fresh.map(|f| (f, kra));
        if next == self.current {
            return false;
        }
        self.current = next;
        if let Some(t) = self.template.as_mut()
            && let Some(paths) = self.paths.as_ref()
        {
            t.saved_frame = thumbepisode::saved_choices(paths, &t.series_id, t.episode)
                .map(|s| s.frame)
                .filter(|f| f.is_file());
        }
        true
    }

    fn reexport(&mut self, ctx: &egui::Context) {
        let (Some(paths), Some(ep)) = (self.paths.clone(), self.episode.number) else {
            return;
        };
        if self.reexport_rx.is_some() {
            return;
        }
        let name = self.episode.name.clone();
        let (tx, rx) = mpsc::channel();
        self.reexport_rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = thumbmake::export_again(&paths, &name, ep, None)
                .map(|j| j.path)
                .map_err(|e| e.to_string());
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }

    /// Find candidates: writes a fresh set into the folder the
    /// window reads, with the layout versions, off the UI thread.
    fn find(&mut self, ctx: &egui::Context) {
        let (Some(project), Some(paths)) = (self.project.clone(), self.paths.clone()) else {
            return;
        };
        if self.finding.is_some() {
            return;
        }
        let dir = self.last_dir.clone().unwrap_or_else(|| {
            crate::export::thumbnails_dir(&crate::export::default_output(&paths, &project.metadata))
        });
        let (tx, rx) = mpsc::channel();
        self.finding = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = crate::export::generate_thumbnails(&project, &paths, &dir, FIND)
                .map(|_| dir)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }

    /// Makes `frame` (a candidate PNG) the episode's thumbnail through the
    /// series' layout, off the UI thread.
    fn use_candidate(&mut self, ctx: &egui::Context, frame: PathBuf) {
        let (Some(t), Some(paths)) = (self.template.as_ref(), self.paths.clone()) else {
            return;
        };
        if self.using.is_some() {
            return;
        }
        let (store, id, ep, title) = (
            t.store.clone(),
            t.series_id.clone(),
            t.episode,
            t.title.clone(),
        );
        let (tx, rx) = mpsc::channel();
        self.using = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = (|| {
                let list = thumb_episode::project_list(&store, paths.root())?;
                let series = list.get(&id).ok_or("the series is gone")?.clone();
                let dir = list
                    .dir_of(&id)
                    .ok_or("the series has no folder")?
                    .to_path_buf();
                vodsmith_media::thumbrender::export_layout_jpg(
                    &vodsmith_media::thumbrender::LayoutExport {
                        paths: &paths,
                        name: &id,
                        series: &series,
                        series_dir: &dir,
                        episode: ep,
                        title: title.as_deref(),
                        title_override: None,
                        frame: &frame,
                        placement: Default::default(),
                    },
                )
                .map(|e| e.jpg.png.unwrap_or(e.jpg.path))
                .map_err(|e| e.to_string())
            })();
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }

    /// Draws the card and the window. Call every frame.
    pub fn update(&mut self, ctx: &egui::Context) -> Output {
        let mut out = Output::default();
        if let Some(rx) = &self.finding
            && let Ok(done) = rx.try_recv()
        {
            self.finding = None;
            match done {
                Ok(dir) => {
                    self.candidates = scan(&dir);
                    self.last_dir = Some(dir);
                    out.toasts.push((
                        format!("Found {} thumbnail candidates", self.candidates.len()),
                        false,
                    ));
                }
                Err(e) => out
                    .toasts
                    .push((format!("Finding candidates failed: {e}"), true)),
            }
        }
        if let Some(rx) = &self.using
            && let Ok(done) = rx.try_recv()
        {
            self.using = None;
            match done {
                Ok(file) => {
                    self.last_check = None;
                    self.refresh_current();
                    out.toasts
                        .push((format!("Thumbnail set: {}", file_name(&file)), false));
                }
                Err(e) => out.toasts.push((format!("Thumbnail not made: {e}"), true)),
            }
        }
        if let Some(rx) = &self.reexport_rx
            && let Ok(done) = rx.try_recv()
        {
            self.reexport_rx = None;
            match done {
                Ok(jpg) => {
                    out.toasts
                        .push((format!("Re-exported {}", file_name(&jpg)), false));
                    let kra = self.current.as_ref().and_then(|c| c.1.clone());
                    self.current = Some((ImageRef::of(jpg), kra));
                }
                Err(e) => out.toasts.push((format!("Re-export failed: {e}"), true)),
            }
        }
        if self.reexport_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(200));
        }
        if self.open && self.watched.is_some() {
            let due = self.last_check.is_none_or(|t| t.elapsed() >= WATCH_EVERY);
            if due {
                self.last_check = Some(Instant::now());
                self.refresh_current();
            }
            ctx.request_repaint_after(WATCH_EVERY);
        }
        if let Some(t) = self.textures.as_mut() {
            t.poll();
        }
        self.show_card(ctx);
        self.show_window(ctx, &mut out);
        if let Some(w) = self.win.as_mut() {
            let o = w.update(ctx);
            out.toasts.extend(o.toasts);
            out.launch.extend(o.launch);
            if let Some(jpg) = o.exported {
                self.current = Some((
                    ImageRef::of(jpg),
                    self.current.as_ref().and_then(|c| c.1.clone()),
                ));
                if let Some(t) = self.template.as_mut()
                    && let Some(paths) = self.paths.as_ref()
                {
                    t.saved_frame = thumbepisode::saved_choices(paths, &t.series_id, t.episode)
                        .map(|s| s.frame);
                }
            }
        }
        out
    }

    fn show_card(&mut self, ctx: &egui::Context) {
        let Some((dir, until)) = self.offer.clone() else {
            return;
        };
        let mut pick = false;
        let mut close = false;
        let n = scan(&dir).len();
        let resp = egui::Area::new(egui::Id::NULL.with("thumb_card"))
            .anchor(Align2::LEFT_BOTTOM, Vec2::new(16.0, -112.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(
                        RichText::new(format!("{n} thumbnail candidates written"))
                            .color(theme::TEXT)
                            .strong(),
                    );
                    ui.add_space(theme::SP_8);
                    ui.horizontal(|ui| {
                        pick = widgets::button(ui, "Pick thumbnail…").clicked();
                        close = widgets::button(ui, "Dismiss thumbnails").clicked();
                    });
                });
            });
        if resp.response.hovered() {
            self.offer = Some((dir, Instant::now() + Duration::from_secs(CARD_SECS)));
        } else if until <= Instant::now() {
            self.offer = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        if close {
            self.offer = None;
        }
        if pick {
            self.pick_requested = true;
        }
    }

    fn show_window(&mut self, ctx: &egui::Context, out: &mut Output) {
        if !self.open {
            return;
        }
        let textures = self.textures.get_or_insert_with(|| TextureCache::new(ctx));
        let mut open = true;
        let mut krita = None;
        let mut reexport = false;
        let busy = self.reexport_rx.is_some();
        let mut picked = None;
        let mut adjust = None;
        let mut find = false;
        let finding = self.finding.is_some();
        let using = self.using.is_some();
        let template = self.template.as_ref();
        let route = &mut self.route;
        egui::Window::new("Pick thumbnail")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                if let Some((jpg, kra)) = &self.current {
                    ui.label(
                        RichText::new("Current thumbnail")
                            .color(theme::TEXT)
                            .strong(),
                    );
                    image_cell(ui, textures, jpg, "Current thumbnail image", CELL_W * 1.5);
                    ui.horizontal(|ui| {
                        if let Some(kra) = kra
                            && widgets::button(ui, "Open in Krita").clicked()
                        {
                            krita = Some(kra.clone());
                        }
                        let b = ui.add_enabled_ui(!busy && kra.is_some(), |ui| {
                            widgets::button(ui, "Re-export JPG").clicked()
                        });
                        reexport = b.inner;
                        if busy {
                            ui.spinner();
                        }
                    });
                    if let Some(f) = template.and_then(|t| t.saved_frame.as_ref())
                        && widgets::button(ui, "Adjust placement…").clicked()
                    {
                        adjust = Some(f.clone());
                    }
                    ui.separator();
                } else {
                    ui.label(
                        RichText::new("No thumbnail has been made for this episode yet.")
                            .color(theme::TEXT_MUTED),
                    );
                }
                if let Some(t) = template {
                    if t.has_krita {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("Make it from").color(theme::TEXT));
                            ui.radio_value(route, Route::Template, "Template");
                            ui.radio_value(route, Route::Krita, "Krita");
                        });
                    } else {
                        ui.label(
                            RichText::new("Made from the series' thumbnail layout")
                                .color(theme::TEXT_MUTED),
                        );
                    }
                }
                ui.horizontal(|ui| {
                    let label = if self.candidates.is_empty() {
                        "Find candidates"
                    } else {
                        "Find new candidates"
                    };
                    find = ui
                        .add_enabled_ui(!finding, |ui| widgets::button(ui, label))
                        .inner
                        .clicked();
                    if finding || using {
                        ui.spinner();
                    }
                });
                if self.candidates.is_empty() {
                    ui.label(
                        RichText::new(
                            "No candidates yet: Find candidates looks for the first and \
                             last frame and the busiest moments, or grab a frame with G.",
                        )
                        .color(theme::TEXT_MUTED),
                    );
                    return;
                }
                let direct = template.is_some() && *route == Route::Template;
                ui.label(
                    RichText::new(if direct {
                        "Click one to make it the thumbnail (Adjust\u{2026} to place it first)"
                    } else {
                        "Click a candidate to make the thumbnail from it"
                    })
                    .color(theme::TEXT),
                );
                egui::Grid::new("thumb_candidates")
                    .spacing([theme::SP_8, theme::SP_8])
                    .show(ui, |ui| {
                        for (i, c) in self.candidates.iter().enumerate() {
                            ui.vertical(|ui| {
                                let r = candidate_cell(ui, textures, c, direct);
                                if r.clicked() {
                                    picked = Some(c.path.clone());
                                }
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} · {} · {}",
                                            c.number,
                                            c.kind,
                                            c.time()
                                        ))
                                        .color(theme::TEXT_MUTED),
                                    );
                                    if direct && ui.small_button("Adjust\u{2026}").clicked() {
                                        adjust = Some(c.path.clone());
                                    }
                                });
                            });
                            if (i + 1) % COLUMNS == 0 {
                                ui.end_row();
                            }
                        }
                    });
            });
        out.krita = krita;
        if reexport {
            self.reexport(ctx);
        }
        if find {
            self.find(ctx);
        }
        let route = self.route;
        // With the layout, a click makes it the thumbnail straight away.
        if let (Some(p), Route::Template, Some(_)) = (&picked, route, self.template.as_ref()) {
            let p = p.clone();
            picked = None;
            self.use_candidate(ctx, p);
        }
        if let Some(frame) = adjust
            && let (Some(t), Some(paths)) = (self.template.as_ref(), self.paths.as_ref())
        {
            let win = self.win.get_or_insert_with(|| ThumbEpisode::new(ctx));
            match win.open(
                &t.store,
                paths,
                &t.series_id,
                t.episode,
                t.title.clone(),
                frame,
            ) {
                Ok(()) => open = false,
                Err(e) => out
                    .toasts
                    .push((format!("Cannot open the thumbnail layout: {e}"), true)),
            }
        }
        if let Some(p) = picked {
            out.pick = Some(p);
            open = false;
        }
        if !open {
            self.open = false;
        }
    }
}

/// An image cell of the given width (16:9) with a placeholder while the
/// texture decodes.
fn image_cell(
    ui: &mut egui::Ui,
    textures: &mut TextureCache,
    img: &ImageRef,
    label: &str,
    width: f32,
) -> egui::Response {
    let size = Vec2::new(width, width * CELL_H / CELL_W);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    match textures.get(img) {
        Some(tex) => {
            egui::Image::from_texture(&tex).paint_at(ui, rect);
        }
        None => {
            ui.painter()
                .rect_filled(rect, theme::R_SMALL, theme::SURFACE_3);
            if textures.loading(img) {
                ui.ctx().request_repaint_after(Duration::from_millis(50));
            }
        }
    }
    if resp.hovered() {
        ui.painter().rect_stroke(
            rect,
            theme::R_SMALL,
            egui::Stroke::new(2.0, theme::ACCENT),
            egui::StrokeKind::Inside,
        );
    }
    resp
}

/// A candidate's cell: its layout version (`-layout.jpg`) when `layout`
/// and there is one, else the frame.
fn candidate_cell(
    ui: &mut egui::Ui,
    textures: &mut TextureCache,
    c: &Candidate,
    layout: bool,
) -> egui::Response {
    let stem = c.path.file_stem().unwrap_or_default().to_string_lossy();
    let with_layout = c.path.with_file_name(format!("{stem}-layout.jpg"));
    let shown = if layout && with_layout.is_file() {
        with_layout
    } else {
        c.path.clone()
    };
    image_cell(ui, textures, &ImageRef::of(shown), &c.label(), CELL_W)
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_names_parse_and_sort_by_number() {
        let t = tempfile::tempdir().unwrap();
        for n in [
            "02-peak-00h01m02s.png",
            "01-marker-01h00m00s.png",
            "notes.txt",
            "x.png",
        ] {
            std::fs::write(t.path().join(n), b"x").unwrap();
        }
        let v = scan(t.path());
        assert_eq!(v.len(), 2);
        assert_eq!(
            (v[0].number, v[0].kind.as_str(), v[0].secs),
            (1, "marker", 3600)
        );
        assert_eq!(v[0].time(), "1:00:00");
        assert_eq!(v[1].label(), "Use candidate 2 (peak, 0:01:02)");
        assert!(scan(&t.path().join("missing")).is_empty());
    }

    #[test]
    fn kinds_with_dashes_keep_their_text() {
        let c = parse_name(Path::new("/x/03-big-fight-00h10m05s.png")).unwrap();
        assert_eq!((c.kind.as_str(), c.secs), ("big-fight", 605));
    }
}
