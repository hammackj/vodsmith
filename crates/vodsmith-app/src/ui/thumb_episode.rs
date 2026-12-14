//! The episode thumbnail from the series' layout: a
//! window with the render, drag to pan and wheel to
//! zoom the frame inside its slot, the thumbnail title override, Export,
//! Open in Krita and Open folder.
//!
//! Export runs on a background thread with a toast when it ends (the
//! persistent job queue is for resumable analysis jobs; a `JobKind` for a
//! quick render the user is watching was not worth it). It writes the JPG
//! and the sidecar and moves the series counters like the Krita route, see
//! [`vodsmith_media::thumbepisode`]. "Open in Krita" writes the layered
//! `.kra` off the UI thread and asks the app to launch Krita.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use egui::{Align2, Context, RichText, Sense, TextureHandle, TextureOptions, Vec2};
use image::RgbaImage;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::series::Series;
use vodsmith_core::thumblayout::{EpisodeValues, FramePlacement, SlotKind, ThumbLayout};
use vodsmith_media::series::SeriesList;
use vodsmith_media::thumbepisode::{self, EpisodeThumb};
use vodsmith_media::thumbkra;
use vodsmith_media::thumbrender::{self, FrameInput, LayoutExport};

use super::start::SeriesStore;
use super::{theme, widgets};

/// Width of the preview on screen, and the width it is rendered at.
const PREVIEW_W: f32 = 640.0;
const MAX_ZOOM: f64 = 8.0;
/// One press of the zoom buttons.
const ZOOM_STEP: f64 = 1.25;
/// The frame is scaled down to this width for the preview.
const FRAME_PX: u32 = 1280;
/// How often the open window looks at the series file's modified time, so a
/// layout saved in the layout editor (or by the agent) shows at once.
const SERIES_CHECK_EVERY: Duration = Duration::from_millis(750);

/// What a frame of this UI asks the app to do.
#[derive(Default)]
pub struct Output {
    pub toasts: Vec<(String, bool)>,
    /// Programs to start (`xdg-open`, `krita`) through `framegrab.launch`.
    pub launch: Vec<(&'static str, PathBuf)>,
    /// A JPG was exported.
    pub exported: Option<PathBuf>,
}

/// The `SeriesList` as the project sees it (the library plus the series
/// folder above the project), like the API does.
pub fn project_list(store: &SeriesStore, project_dir: &Path) -> Result<SeriesList, String> {
    match store {
        SeriesStore::UserLibrary => SeriesList::for_project(project_dir),
        SeriesStore::Folder(p) => SeriesList::for_project_in(p, project_dir),
        SeriesStore::Empty => Ok(SeriesList::default()),
    }
    .map_err(|e| e.to_string())
}

/// When the series file or the project (its choice of series logo) last
/// changed.
fn series_file_mtime(series_dir: &Path, paths: &ProjectPaths) -> Option<SystemTime> {
    let modified = |p: PathBuf| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    modified(vodsmith_media::series::series_file(series_dir)).max(modified(paths.project_file()))
}

/// `placement` after the pointer moved by `drag` (slot pixels) over a frame
/// of `img` pixels shown in a slot of `slot` pixels. Dragging moves the
/// picture with the pointer; the result stays inside -1..1.
pub fn pan_after_drag(
    placement: FramePlacement,
    drag: (f64, f64),
    slot: (f64, f64),
    img: (f64, f64),
) -> FramePlacement {
    let cover = (slot.0 / img.0).max(slot.1 / img.1);
    let s = cover * placement.zoom.clamp(1.0, MAX_ZOOM);
    let axis = |pan: f64, d: f64, slot: f64, img: f64| {
        let visible = (slot / s).min(img);
        let overflow = (img - visible) / 2.0;
        if overflow < 1e-6 {
            0.0
        } else {
            (pan - d / s / overflow).clamp(-1.0, 1.0)
        }
    };
    FramePlacement {
        zoom: placement.zoom,
        pan: (
            axis(placement.pan.0, drag.0, slot.0, img.0),
            axis(placement.pan.1, drag.1, slot.1, img.1),
        ),
    }
}

/// `placement` after `scroll` (points, positive = away from the user).
pub fn zoom_after_scroll(placement: FramePlacement, scroll: f64) -> FramePlacement {
    let zoom = (placement.zoom * (scroll * 0.002).exp()).clamp(1.0, MAX_ZOOM);
    FramePlacement { zoom, ..placement }
}

enum Msg {
    Frame(Option<Arc<RgbaImage>>),
    Rendered {
        size: [usize; 2],
        rgba: Vec<u8>,
        key: (FramePlacement, Option<String>),
    },
    Exported(Result<(PathBuf, Vec<String>), String>),
    Kra(Result<(PathBuf, Vec<String>), String>),
}

struct State {
    store: SeriesStore,
    paths: ProjectPaths,
    series: Series,
    series_dir: PathBuf,
    /// The series file's (or the project's) modified time when `series` was
    /// read.
    series_mtime: Option<SystemTime>,
    last_series_check: Instant,
    episode: u32,
    /// `{ep_title}`: the project's subtitle.
    title: Option<String>,
    title_override: String,
    placement: FramePlacement,
    frame: PathBuf,
    preview_frame: Option<Arc<RgbaImage>>,
    texture: Option<TextureHandle>,
    /// What the texture shows / what is being rendered.
    shown: Option<(FramePlacement, Option<String>)>,
    requested: Option<(FramePlacement, Option<String>)>,
    exporting: bool,
    kra_busy: bool,
    jpg: PathBuf,
    warnings: Vec<String>,
}

impl State {
    fn effective_title(&self) -> Option<String> {
        let t = self.title_override.trim();
        (!t.is_empty())
            .then(|| t.to_string())
            .or_else(|| self.title.clone())
    }

    fn layout(&self) -> &ThumbLayout {
        self.series
            .thumbnail_layout
            .as_ref()
            .expect("checked when opened")
    }

    fn frame_slot(&self) -> (f64, f64) {
        let l = self.layout();
        l.slots
            .iter()
            .find(|s| matches!(s.kind, SlotKind::Frame) && s.visible)
            .map_or((f64::from(l.size.0), f64::from(l.size.1)), |s| {
                let r = s.rect(l.size, None);
                (r.w.max(1.0), r.h.max(1.0))
            })
    }
}

pub struct ThumbEpisode {
    ctx: Context,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    s: Option<State>,
    /// A render is running.
    in_flight: bool,
}

impl ThumbEpisode {
    pub fn new(ctx: &Context) -> Self {
        let (tx, rx) = channel();
        ThumbEpisode {
            ctx: ctx.clone(),
            tx,
            rx,
            s: None,
            in_flight: false,
        }
    }

    pub fn reset(&mut self) {
        self.s = None;
    }

    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.s.is_some()
    }

    #[cfg(test)]
    pub fn placement(&self) -> Option<FramePlacement> {
        self.s.as_ref().map(|s| s.placement)
    }

    #[cfg(test)]
    pub fn title_override(&self) -> Option<&str> {
        self.s.as_ref().map(|s| s.title_override.as_str())
    }

    #[cfg(test)]
    pub fn set_choices(&mut self, placement: FramePlacement, title: &str) {
        if let Some(s) = self.s.as_mut() {
            s.placement = placement;
            s.title_override = title.to_string();
        }
    }

    #[cfg(test)]
    pub fn layout(&self) -> Option<&ThumbLayout> {
        self.s.as_ref().map(|s| s.layout())
    }

    #[cfg(test)]
    pub fn rendered(&self) -> bool {
        self.s.as_ref().is_some_and(|s| s.texture.is_some())
    }

    /// Opens the window for `frame`. The sidecar of the episode restores the
    /// title override, and the placement when it was for the same frame.
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &mut self,
        store: &SeriesStore,
        paths: &ProjectPaths,
        series_id: &str,
        episode: u32,
        title: Option<String>,
        frame: PathBuf,
    ) -> Result<(), String> {
        let list = project_list(store, paths.root())?;
        // With the series logo this episode chose.
        let series = list
            .get(series_id)
            .map(|s| vodsmith_media::logos::for_episode(s, paths))
            .ok_or_else(|| format!("no series {series_id:?}"))?;
        if series.thumbnail_layout.is_none() {
            return Err(format!("series {series_id:?} has no thumbnail layout"));
        }
        let series_dir = list
            .dir_of(series_id)
            .map(Path::to_path_buf)
            .ok_or_else(|| format!("no folder for series {series_id:?}"))?;
        let saved = thumbepisode::saved_choices(paths, series_id, episode);
        let (placement, title_override) = match saved {
            Some(side) => (
                if side.frame == frame {
                    side.placement
                } else {
                    FramePlacement::default()
                },
                side.title_override.unwrap_or_default(),
            ),
            None => (FramePlacement::default(), String::new()),
        };
        let (tx, ctx, path) = (self.tx.clone(), self.ctx.clone(), frame.clone());
        std::thread::spawn(move || {
            let img = image::open(&path).ok().map(|i| {
                let i = if i.width() > FRAME_PX {
                    i.resize(FRAME_PX, FRAME_PX, image::imageops::FilterType::Triangle)
                } else {
                    i
                };
                Arc::new(i.to_rgba8())
            });
            let _ = tx.send(Msg::Frame(img));
            ctx.request_repaint();
        });
        self.in_flight = false;
        let series_mtime = series_file_mtime(&series_dir, paths);
        self.s = Some(State {
            store: store.clone(),
            paths: paths.clone(),
            series,
            series_dir,
            series_mtime,
            last_series_check: Instant::now(),
            episode,
            title,
            title_override,
            placement,
            frame,
            preview_frame: None,
            texture: None,
            shown: None,
            requested: None,
            exporting: false,
            kra_busy: false,
            jpg: thumbrender::jpg_path(paths, series_id, episode),
            warnings: Vec::new(),
        });
        Ok(())
    }

    /// Re-reads the series when its file changed (a layout saved in the
    /// layout editor, by the agent or the CLI) and renders the preview again.
    fn reload_series_if_changed(&mut self) {
        let Some(s) = self.s.as_mut() else { return };
        if s.last_series_check.elapsed() < SERIES_CHECK_EVERY {
            return;
        }
        s.last_series_check = Instant::now();
        let mtime = series_file_mtime(&s.series_dir, &s.paths);
        if mtime == s.series_mtime {
            return;
        }
        s.series_mtime = mtime;
        let Some(series) = project_list(&s.store, s.paths.root())
            .ok()
            .and_then(|l| {
                l.get(&s.series.id)
                    .map(|n| vodsmith_media::logos::for_episode(n, &s.paths))
            })
            .filter(|n| n.thumbnail_layout.is_some())
        else {
            return;
        };
        if series != s.series {
            s.series = series;
            // Render again with the new layout.
            s.requested = None;
        }
    }

    fn render_if_needed(&mut self) {
        let Some(s) = self.s.as_mut() else { return };
        let Some(frame) = s.preview_frame.clone() else {
            return;
        };
        let key = (s.placement, s.effective_title());
        if self.in_flight || s.requested.as_ref() == Some(&key) {
            return;
        }
        self.in_flight = true;
        s.requested = Some(key.clone());
        let (layout, series, dir) = (s.layout().clone(), s.series.clone(), s.series_dir.clone());
        let episode = s.episode;
        let size = (
            PREVIEW_W as u32,
            (PREVIEW_W * layout.size.1 as f32 / layout.size.0 as f32).round() as u32,
        );
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let values = EpisodeValues {
                episode: Some(episode),
                title: key.1.clone(),
            };
            let r = thumbrender::render_layout(
                &layout,
                &series,
                &dir,
                &values,
                Some(FrameInput {
                    image: &frame,
                    placement: key.0,
                }),
                size,
            );
            let _ = tx.send(Msg::Rendered {
                size: [r.image.width() as usize, r.image.height() as usize],
                rgba: r.image.into_raw(),
                key,
            });
            ctx.request_repaint();
        });
    }

    fn start_export(&mut self) {
        let Some(s) = self.s.as_mut().filter(|s| !s.exporting) else {
            return;
        };
        s.exporting = true;
        let (store, paths, id, ep) = (
            s.store.clone(),
            s.paths.clone(),
            s.series.id.clone(),
            s.episode,
        );
        let (title, over) = (s.title.clone(), s.title_override.clone());
        let (frame, placement) = (s.frame.clone(), s.placement);
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let r = project_list(&store, paths.root()).and_then(|mut list| {
                thumbepisode::export_episode(
                    &mut list,
                    &EpisodeThumb {
                        paths: &paths,
                        series_id: &id,
                        episode: ep,
                        title: title.as_deref(),
                        title_override: Some(&over),
                        frame: &frame,
                        placement,
                    },
                )
                // The copy beside the rendered video, where the upload happens.
                .map(|d| {
                    let jpg = d.layout.jpg;
                    (jpg.beside_video.unwrap_or(jpg.path), d.layout.warnings)
                })
                .map_err(|e| e.to_string())
            });
            let _ = tx.send(Msg::Exported(r));
            ctx.request_repaint();
        });
    }

    fn start_kra(&mut self) {
        let Some(s) = self.s.as_mut().filter(|s| !s.kra_busy) else {
            return;
        };
        s.kra_busy = true;
        let (paths, series, dir, ep) = (
            s.paths.clone(),
            s.series.clone(),
            s.series_dir.clone(),
            s.episode,
        );
        let (title, over) = (s.title.clone(), s.title_override.clone());
        let (frame, placement) = (s.frame.clone(), s.placement);
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let work = paths
                .state_dir()
                .join("tmp")
                .join(format!("thumbkra-{}-{ep}", std::process::id()));
            let r = std::fs::create_dir_all(&work)
                .map_err(|e| e.to_string())
                .and_then(|()| {
                    thumbkra::export_layout_kra(
                        &LayoutExport {
                            paths: &paths,
                            name: &series.id,
                            series: &series,
                            series_dir: &dir,
                            episode: ep,
                            title: title.as_deref(),
                            title_override: Some(&over),
                            frame: &frame,
                            placement,
                        },
                        &work,
                        None,
                    )
                    .map(|k| (k.path, k.warnings))
                    .map_err(|e| e.to_string())
                });
            let _ = std::fs::remove_dir_all(&work);
            let _ = tx.send(Msg::Kra(r));
            ctx.request_repaint();
        });
    }

    /// Takes worker results and draws the window. Call every frame.
    pub fn update(&mut self, ctx: &Context) -> Output {
        let mut out = Output::default();
        while let Ok(m) = self.rx.try_recv() {
            let Some(s) = self.s.as_mut() else { continue };
            match m {
                Msg::Frame(img) => {
                    if img.is_none() {
                        out.toasts
                            .push((format!("Cannot read {}", s.frame.display()), true));
                    }
                    s.preview_frame = img;
                }
                Msg::Rendered { size, rgba, key } => {
                    self.in_flight = false;
                    let img = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                    s.texture =
                        Some(ctx.load_texture("episode_thumb", img, TextureOptions::LINEAR));
                    s.shown = Some(key);
                }
                Msg::Exported(r) => {
                    s.exporting = false;
                    match r {
                        Ok((jpg, warnings)) => {
                            out.toasts.push((
                                format!(
                                    "Thumbnail exported: {}",
                                    jpg.file_name().map_or_else(String::new, |n| n
                                        .to_string_lossy()
                                        .into_owned())
                                ),
                                false,
                            ));
                            for w in &warnings {
                                out.toasts.push((w.clone(), true));
                            }
                            s.warnings = warnings;
                            s.jpg = jpg.clone();
                            out.exported = Some(jpg);
                        }
                        Err(e) => out.toasts.push((format!("Export failed: {e}"), true)),
                    }
                }
                Msg::Kra(r) => {
                    s.kra_busy = false;
                    match r {
                        Ok((path, warnings)) => {
                            for w in warnings {
                                out.toasts.push((w, true));
                            }
                            out.launch.push(("krita", path));
                        }
                        Err(e) => out.toasts.push((format!("Krita export failed: {e}"), true)),
                    }
                }
            }
        }
        self.reload_series_if_changed();
        if self.s.is_some() {
            ctx.request_repaint_after(SERIES_CHECK_EVERY);
        }
        self.render_if_needed();
        self.show(ctx, &mut out);
        out
    }

    fn show(&mut self, ctx: &Context, out: &mut Output) {
        let Some(s) = self.s.as_mut() else { return };
        let mut open = true;
        let (mut export, mut krita, mut folder, mut reset) = (false, false, false, false);
        let busy = s.exporting || s.kra_busy;
        let slot = s.frame_slot();
        let img_dims = s
            .preview_frame
            .as_ref()
            .map(|i| (f64::from(i.width()), f64::from(i.height())));
        let layout_size = s.layout().size;
        egui::Window::new("Episode thumbnail")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                let h = PREVIEW_W * layout_size.1 as f32 / layout_size.0 as f32;
                let (rect, resp) =
                    ui.allocate_exact_size(Vec2::new(PREVIEW_W, h), Sense::click_and_drag());
                resp.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::Role::Image, true, "Thumbnail preview")
                });
                match &s.texture {
                    Some(t) => {
                        egui::Image::from_texture(t).paint_at(ui, rect);
                    }
                    None => {
                        ui.painter()
                            .rect_filled(rect, theme::R_SMALL, theme::SURFACE_3);
                        ui.ctx().request_repaint_after(Duration::from_millis(50));
                    }
                }
                if let Some(img) = img_dims {
                    // Display pixels to slot pixels.
                    let to_slot = f64::from(layout_size.0) / f64::from(PREVIEW_W);
                    if resp.dragged() {
                        let d = resp.drag_delta();
                        s.placement = pan_after_drag(
                            s.placement,
                            (f64::from(d.x) * to_slot, f64::from(d.y) * to_slot),
                            slot,
                            img,
                        );
                    }
                    if resp.hovered() {
                        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                        if scroll != 0.0 {
                            s.placement = zoom_after_scroll(s.placement, f64::from(scroll));
                        }
                    }
                }
                // Zoom the frame in its slot (scroll on the preview does the
                // same): larger shows less of the screenshot, bigger.
                ui.horizontal(|ui| {
                    let mut zoom = s.placement.zoom;
                    let l = ui.label(RichText::new("Zoom").color(theme::TEXT));
                    if ui
                        .small_button("\u{2212}")
                        .on_hover_text("Zoom out")
                        .clicked()
                    {
                        zoom /= ZOOM_STEP;
                    }
                    ui.add(
                        egui::Slider::new(&mut zoom, 1.0..=MAX_ZOOM)
                            .logarithmic(true)
                            .fixed_decimals(2)
                            .suffix("\u{d7}"),
                    )
                    .labelled_by(l.id);
                    if ui.small_button("+").on_hover_text("Zoom in").clicked() {
                        zoom *= ZOOM_STEP;
                    }
                    for z in [1.0, 1.5, 2.0] {
                        if ui
                            .add(egui::Button::selectable(
                                (s.placement.zoom - z).abs() < 0.005,
                                format!("{z}\u{d7}"),
                            ))
                            .clicked()
                        {
                            zoom = z;
                        }
                    }
                    s.placement.zoom = zoom.clamp(1.0, MAX_ZOOM);
                });
                ui.label(
                    RichText::new("Drag the preview to move the frame; scroll on it to zoom.")
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Thumbnail title").color(theme::TEXT));
                    ui.add(
                        egui::TextEdit::singleline(&mut s.title_override)
                            .hint_text(s.title.clone().unwrap_or_default())
                            .desired_width(300.0),
                    );
                });
                for w in &s.warnings {
                    ui.label(RichText::new(w).color(theme::TEXT_MUTED));
                }
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!busy, |ui| {
                        export = widgets::button(ui, "Export").clicked();
                        krita = widgets::button(ui, "Open in Krita").clicked();
                    });
                    folder = widgets::button(ui, "Open folder").clicked();
                    reset = widgets::button(ui, "Reset frame").clicked();
                    if busy {
                        ui.spinner();
                    }
                });
            });
        if reset {
            s.placement = FramePlacement::default();
        }
        if folder && let Some(dir) = s.jpg.parent() {
            out.launch.push(("xdg-open", dir.to_path_buf()));
        }
        if !open {
            self.s = None;
            return;
        }
        if export {
            self.start_export();
        }
        if krita {
            self.start_kra();
        }
    }
}
