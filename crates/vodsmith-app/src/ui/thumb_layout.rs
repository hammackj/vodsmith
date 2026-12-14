//! The thumbnail layout editor.
//!
//! A window opened from the Assets tab. It works on a copy of the series'
//! `thumbnail_layout`: the live canvas shows `render_layout` at preview size
//! (drawn on a worker, the last finished image stays up meanwhile), slots are
//! selected, dragged (snapping to the canvas anchor points and centre lines,
//! Alt turns it off, as on the timeline) and resized by their corners. A side
//! list holds the slots in z order and an inspector edits the selected one.
//! Ctrl+Z undoes inside the window. Save writes the series file atomically
//! (`SeriesList::edit`), Cancel drops the copy.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{
    Align2, Color32, ComboBox, Context, DragValue, Key, Modifiers, Pos2, Rect, RichText, Role,
    Sense, Stroke, TextureHandle, TextureOptions, Ui, WidgetInfo, pos2, vec2,
};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::series::{Series, TITLE_PLACEHOLDERS};
use vodsmith_core::thumblayout::{
    Align, Anchor, AssetRef, EpisodeValues, Preset, Rgba, Shadow, Slot, SlotKind, TextSlot,
    ThumbLayout,
};
use vodsmith_media::library::write_atomic;
use vodsmith_media::series::{EPISODES_DIR, SeriesList};
use vodsmith_media::series_assets::{self, AssetKind};
use vodsmith_media::thumbkra::export_layout_kra;
use vodsmith_media::thumbrender::{FrameInput, LayoutExport, render_layout};

use super::start::SeriesStore;
use super::{theme, widgets};

/// Snap distance on screen, as on the timeline (`timeline::snap`).
const SNAP_TOLERANCE_PX: f32 = 8.0;
/// Corner handle size on screen.
const HANDLE: f32 = 9.0;
/// Width of the preview render.
const PREVIEW_W: u32 = 960;
/// Smallest slot width, fraction of the canvas.
const MIN_FRACTION: f64 = 0.02;
const SAMPLE_TITLE: &str = "Sample episode title";

/// What the window asks the app to do after a frame.
#[derive(Default)]
pub struct Output {
    pub toasts: Vec<(String, bool)>,
}

enum Msg {
    Frame(Option<Arc<image::RgbaImage>>),
    /// The Krita template export finished: layer count and warnings, or why not.
    Kra(Result<KraDone, String>),
    Rendered {
        gen_id: u64,
        size: [usize; 2],
        rgba: Vec<u8>,
        warnings: Vec<String>,
        /// Text slots' letters relative to their slot, see [`Ink`].
        ink: HashMap<String, Ink>,
    },
}

/// Where a text slot's letters sit inside its slot: offset and size as
/// fractions of the slot's width, so they follow moves and resizes until
/// the next preview measures them again.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Ink {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Ink {
    /// Measured `bounds` (pixels of a `size` render) of `slot`.
    fn measure(slot: &Slot, size: (u32, u32), bounds: [u32; 4]) -> Option<Ink> {
        let r = slot.rect(size, None);
        (r.w > 0.0).then(|| Ink {
            x: (f64::from(bounds[0]) - r.x) / r.w,
            y: (f64::from(bounds[1]) - r.y) / r.w,
            w: f64::from(bounds[2]) / r.w,
            h: f64::from(bounds[3]) / r.w,
        })
    }

    /// The letters' rectangle for a slot now at `r`.
    fn place(self, r: PxRect) -> PxRect {
        PxRect {
            x: r.x + self.x * r.w,
            y: r.y + self.y * r.w,
            w: self.w * r.w,
            h: self.h * r.w,
        }
    }
}

struct KraDone {
    path: PathBuf,
    layers: usize,
    warnings: Vec<String>,
}

/// The Krita template written into the series folder.
const KRA_TEMPLATE: &str = "thumbnail_template.kra";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    const ALL: [Corner; 4] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

    fn right(self) -> bool {
        matches!(self, Corner::TopRight | Corner::BottomRight)
    }

    fn bottom(self) -> bool {
        matches!(self, Corner::BottomLeft | Corner::BottomRight)
    }
}

enum DragKind {
    Move,
    Resize(Corner),
}

struct Drag {
    kind: DragKind,
    id: String,
    start: Slot,
    /// The slot rectangle when the drag began, canvas pixels.
    rect: PxRect,
    /// The slot as drawn then (a text slot's letters), canvas pixels.
    drawn: PxRect,
    /// The other visible slots as drawn: what a move snaps to.
    others: Vec<PxRect>,
    grab: (f64, f64),
}

/// A rectangle in canvas pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PxRect {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl PxRect {
    fn contains(self, p: (f64, f64)) -> bool {
        p.0 >= self.x && p.0 <= self.x + self.w && p.1 >= self.y && p.1 <= self.y + self.h
    }

    fn corner(self, c: Corner) -> (f64, f64) {
        (
            if c.right() { self.x + self.w } else { self.x },
            if c.bottom() { self.y + self.h } else { self.y },
        )
    }
}

fn px_rect(slot: &Slot, canvas: (u32, u32), aspect: Option<f64>) -> PxRect {
    let r = slot.rect(canvas, aspect);
    PxRect {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
    }
}

// ------------------------------------------------------------ pure maths

/// The best shift (canvas pixels) that puts one of `edges` on one of
/// `lines` within `tol`, and the line it lands on.
fn snap_axis(edges: [f64; 3], lines: &[f64], tol: f64) -> Option<(f64, f64)> {
    let mut best: Option<(f64, f64)> = None;
    for e in edges {
        for &l in lines {
            let d = l - e;
            if d.abs() <= tol && best.is_none_or(|(b, _)| d.abs() < b.abs()) {
                best = Some((d, l));
            }
        }
    }
    best
}

/// Snap guides found while moving: canvas x lines and y lines.
#[derive(Clone, Debug, Default, PartialEq)]
struct Guides {
    x: Vec<f64>,
    y: Vec<f64>,
}

/// The slot's offset after moving it by `delta` canvas pixels from `start`.
/// With `snap` its edges and centre lines meet the canvas edges and centre
/// lines (the nine anchor points) within `tol` pixels.
#[cfg(test)]
fn moved_offset(
    start: &Slot,
    rect: PxRect,
    delta: (f64, f64),
    canvas: (u32, u32),
    snap: bool,
    tol: f64,
) -> ((f64, f64), Guides) {
    moved_offset_among(start, rect, delta, canvas, snap, tol, &[])
}

/// [`moved_offset`], also snapping to the edges and centre lines of
/// `others` (the other slots as drawn). `rect` is the dragged slot as drawn.
fn moved_offset_among(
    start: &Slot,
    rect: PxRect,
    delta: (f64, f64),
    canvas: (u32, u32),
    snap: bool,
    tol: f64,
    others: &[PxRect],
) -> ((f64, f64), Guides) {
    let (cw, ch) = (f64::from(canvas.0), f64::from(canvas.1));
    let mut d = delta;
    let mut guides = Guides::default();
    if snap {
        let mut xs = vec![0.0, cw / 2.0, cw];
        let mut ys = vec![0.0, ch / 2.0, ch];
        for o in others {
            xs.extend([o.x, o.x + o.w / 2.0, o.x + o.w]);
            ys.extend([o.y, o.y + o.h / 2.0, o.y + o.h]);
        }
        let x = rect.x + d.0;
        if let Some((shift, line)) = snap_axis([x, x + rect.w / 2.0, x + rect.w], &xs, tol) {
            d.0 += shift;
            guides.x.push(line);
        }
        let y = rect.y + d.1;
        if let Some((shift, line)) = snap_axis([y, y + rect.h / 2.0, y + rect.h], &ys, tol) {
            d.1 += shift;
            guides.y.push(line);
        }
    }
    (
        (start.offset.0 + d.0 / cw, start.offset.1 + d.1 / ch),
        guides,
    )
}

/// The offset that puts a rectangle's top-left at `(x, y)` for `slot`'s
/// anchor, given the rectangle's size.
fn offset_for(slot: &Slot, canvas: (u32, u32), x: f64, y: f64, w: f64, h: f64) -> (f64, f64) {
    let (cw, ch) = (f64::from(canvas.0), f64::from(canvas.1));
    let (ax, ay) = slot.anchor.fraction();
    ((x - ax * cw + ax * w) / cw, (y - ay * ch + ay * h) / ch)
}

/// Resizes `start` by dragging `corner` to `pointer` (canvas pixels), the
/// opposite corner fixed and the aspect kept.
#[cfg(test)]
fn resized(
    start: &Slot,
    rect: PxRect,
    corner: Corner,
    pointer: (f64, f64),
    canvas: (u32, u32),
) -> Slot {
    resized_drawn(start, rect, rect, corner, pointer, canvas)
}

/// [`resized`] by a corner of `drawn` (the slot as drawn: a text slot's
/// letters) of the slot at `rect`: the slot scales about the opposite
/// corner of `drawn`.
fn resized_drawn(
    start: &Slot,
    rect: PxRect,
    drawn: PxRect,
    corner: Corner,
    pointer: (f64, f64),
    canvas: (u32, u32),
) -> Slot {
    let (cw, ch) = (f64::from(canvas.0), f64::from(canvas.1));
    let fixed = drawn.corner(match (corner.right(), corner.bottom()) {
        (true, true) => Corner::TopLeft,
        (false, true) => Corner::TopRight,
        (true, false) => Corner::BottomLeft,
        (false, false) => Corner::BottomRight,
    });
    let ratio = drawn.h / drawn.w.max(1.0);
    let dx = (pointer.0 - fixed.0).abs();
    let dy = (pointer.1 - fixed.1).abs();
    // The drawn box's new width; the slot scales by the same factor.
    let k = dx
        .max(dy / ratio.max(0.01))
        .max(MIN_FRACTION * cw * drawn.w / rect.w.max(1.0))
        / drawn.w.max(1.0);
    let w = rect.w * k;
    let h = rect.h * k;
    let x = fixed.0 + (rect.x - fixed.0) * k;
    let y = fixed.1 + (rect.y - fixed.1) * k;
    let mut s = start.clone();
    s.width = w / cw;
    match &mut s.kind {
        SlotKind::Text(t) => {
            let k = w / rect.w.max(1.0);
            t.size *= k;
            t.outline.0 *= k;
            // Text height follows its size and line count.
            s.height = start.height.map(|_| h / ch);
        }
        SlotKind::Image(_) => s.height = start.height.map(|_| h / ch),
        SlotKind::Frame | SlotKind::Panel { .. } => s.height = Some(h / ch),
    }
    s.offset = offset_for(start, canvas, x, y, w, h);
    s
}

/// Slot ids top first (the order the list shows): by `z`, last drawn first.
fn z_order(layout: &ThumbLayout) -> Vec<String> {
    let mut v: Vec<&Slot> = layout.slots.iter().collect();
    v.sort_by_key(|s| std::cmp::Reverse(s.z));
    v.into_iter().map(|s| s.id.clone()).collect()
}

/// Gives the slots `z` 0.. following `top_first` (topmost first).
fn set_z_order(layout: &mut ThumbLayout, top_first: &[String]) {
    let n = top_first.len() as i32;
    for (i, id) in top_first.iter().enumerate() {
        if let Some(s) = layout.slots.iter_mut().find(|s| &s.id == id) {
            s.z = n - 1 - i as i32;
        }
    }
}

/// Moves `id` to row `to` (0 = top) of the list.
fn reorder(layout: &mut ThumbLayout, id: &str, to: usize) {
    let mut order = z_order(layout);
    let Some(from) = order.iter().position(|s| s == id) else {
        return;
    };
    let item = order.remove(from);
    order.insert(to.min(order.len()), item);
    set_z_order(layout, &order);
}

fn unique_id(layout: &ThumbLayout, base: &str) -> String {
    (1..)
        .map(|n| format!("{base}{n}"))
        .find(|id| !layout.slots.iter().any(|s| &s.id == id))
        .expect("an unused id")
}

/// The newest frame of the series' newest episode that has one.
/// The episode title the preview shows: the newest episode's that has one,
/// so the layout is placed with real text (a level number, a short name)
/// rather than a sample that fits differently.
pub fn sample_title(series_dir: &Path) -> Option<String> {
    let mut eps: Vec<PathBuf> = std::fs::read_dir(series_dir.join(EPISODES_DIR))
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    eps.sort();
    eps.iter().rev().find_map(|ep| {
        let p = vodsmith_core::io::load(&ProjectPaths::new(ep)).ok()?;
        p.metadata
            .subtitle
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
    })
}

pub fn sample_frame(series_dir: &Path) -> Option<PathBuf> {
    let mut eps: Vec<PathBuf> = std::fs::read_dir(series_dir.join(EPISODES_DIR))
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    eps.sort();
    for ep in eps.iter().rev() {
        let frames = ep.join("thumbnails").join("frames");
        let Ok(rd) = std::fs::read_dir(&frames) else {
            continue;
        };
        let mut files: Vec<PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| matches!(e.to_lowercase().as_str(), "jpg" | "jpeg" | "png"))
            })
            .collect();
        files.sort();
        if let Some(f) = files.pop() {
            return Some(f);
        }
    }
    None
}

// -------------------------------------------------------------- session

struct Session {
    id: String,
    dir: PathBuf,
    store: SeriesStore,
    series: Series,
    next_episode: u32,
    /// The episode title the preview draws (editable in the inspector).
    preview_title: String,
    images: Vec<String>,
    fonts: Vec<String>,
    layout: ThumbLayout,
    /// The layout a preset last produced; `None`: it came from the file.
    pristine: Option<ThumbLayout>,
    undo: Vec<ThumbLayout>,
    redo: Vec<ThumbLayout>,
    /// A gesture (drag, typing) is in progress: its edits share one undo step.
    holding: bool,
    selected: Option<String>,
    drag: Option<Drag>,
    guides: Guides,
    confirm_preset: Option<Preset>,
    aspects: HashMap<String, Option<f64>>,
    /// Text slots' letters as the last preview measured them.
    ink: HashMap<String, Ink>,
    sample: Option<Arc<image::RgbaImage>>,
    sample_loaded: bool,
    /// The layout and series logo (1 = the series logo, 2.. its
    /// alternatives) of the last render started.
    requested: Option<(ThumbLayout, u32, String)>,
    /// Which of the series' logos the preview shows in the series logo
    /// slots. Each episode picks its own (Episode panel > Series logo);
    /// this is only for seeing the layout with each of them.
    preview_logo: u32,
    in_flight: bool,
    gen_id: u64,
    texture: Option<TextureHandle>,
    warnings: Vec<String>,
    renders: u64,
    error: Option<String>,
    /// "Export as Krita template" is running.
    kra_running: bool,
    /// Ask before overwriting the existing template file.
    confirm_kra: bool,
    kra_status: Option<String>,
    kra_done: u32,
    start_kra: bool,
}

enum Close {
    Save,
    Cancel,
}

pub struct ThumbLayoutEditor {
    ctx: Context,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    s: Option<Session>,
    toasts: Vec<(String, bool)>,
}

impl ThumbLayoutEditor {
    pub fn new(ctx: &Context) -> Self {
        let (tx, rx) = channel();
        ThumbLayoutEditor {
            ctx: ctx.clone(),
            tx,
            rx,
            s: None,
            toasts: Vec::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.s.is_some()
    }

    /// Opens the editor on a copy of the series' layout.
    pub fn open(&mut self, store: &SeriesStore, id: &str) -> Result<(), String> {
        let list = store.list().map_err(|e| e.to_string())?;
        let series = list
            .get(id)
            .cloned()
            .ok_or_else(|| format!("no series {id:?}"))?;
        let dir = list
            .dir_of(id)
            .ok_or_else(|| format!("no folder for series {id:?}"))?
            .to_path_buf();
        let next_episode = list.next_episode(id).unwrap_or(1);
        let preview_title = sample_title(&dir).unwrap_or_else(|| SAMPLE_TITLE.to_owned());
        let assets = series_assets::list(&dir);
        let names = |k: AssetKind| -> Vec<String> {
            assets
                .iter()
                .filter(|a| a.kind == k)
                .map(|a| a.name.clone())
                .collect()
        };
        let (images, fonts) = (names(AssetKind::Image), names(AssetKind::Font));
        let (layout, pristine) = match &series.thumbnail_layout {
            Some(l) => (l.clone(), None),
            None => {
                let l = Preset::CornerBadge
                    .build(AssetRef::Font(fonts.first().cloned().unwrap_or_default()));
                (l.clone(), Some(l))
            }
        };
        // The sample frame is read off the UI thread, scaled to the preview.
        let (tx, ctx, frame) = (self.tx.clone(), self.ctx.clone(), sample_frame(&dir));
        std::thread::spawn(move || {
            let img = frame.and_then(|p| image::open(&p).ok()).map(|i| {
                let i = if i.width() > PREVIEW_W {
                    i.resize(PREVIEW_W, PREVIEW_W, image::imageops::FilterType::Triangle)
                } else {
                    i
                };
                Arc::new(i.to_rgba8())
            });
            let _ = tx.send(Msg::Frame(img));
            ctx.request_repaint();
        });
        self.s = Some(Session {
            id: id.to_owned(),
            dir,
            store: store.clone(),
            series,
            next_episode,
            preview_title,
            images,
            fonts,
            selected: layout.slots.first().map(|s| s.id.clone()),
            layout,
            pristine,
            undo: Vec::new(),
            redo: Vec::new(),
            holding: false,
            drag: None,
            guides: Guides::default(),
            ink: HashMap::new(),
            confirm_preset: None,
            aspects: HashMap::new(),
            sample: None,
            sample_loaded: false,
            requested: None,
            preview_logo: 1,
            in_flight: false,
            gen_id: 0,
            texture: None,
            warnings: Vec::new(),
            renders: 0,
            error: None,
            kra_running: false,
            confirm_kra: false,
            kra_status: None,
            kra_done: 0,
            start_kra: false,
        });
        Ok(())
    }

    fn drain(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            let Some(s) = self.s.as_mut() else { continue };
            match m {
                Msg::Kra(r) => {
                    s.kra_running = false;
                    s.kra_done += 1;
                    match r {
                        Ok(d) => {
                            s.kra_status = Some(format!(
                                "Krita template written: {} ({} layers)",
                                d.path.display(),
                                d.layers
                            ));
                            self.toasts.push((
                                format!("Krita template saved to {}", d.path.display()),
                                false,
                            ));
                            for w in d.warnings {
                                self.toasts.push((w, true));
                            }
                        }
                        Err(e) => {
                            s.kra_status = Some(format!("Krita export failed: {e}"));
                            self.toasts
                                .push((format!("Krita export failed: {e}"), true));
                        }
                    }
                }
                Msg::Frame(f) => {
                    s.sample = f;
                    s.sample_loaded = true;
                    s.requested = None;
                }
                Msg::Rendered {
                    gen_id,
                    size,
                    rgba,
                    warnings,
                    ink,
                } => {
                    s.in_flight = false;
                    if gen_id == s.gen_id {
                        s.ink = ink;
                        let img = egui::ColorImage::from_rgba_unmultiplied(size, &rgba);
                        s.texture = Some(self.ctx.load_texture(
                            "thumb_layout",
                            img,
                            TextureOptions::LINEAR,
                        ));
                        s.warnings = warnings;
                        s.renders += 1;
                    }
                }
            }
        }
    }

    /// One frame. Draws the window while a session is open.
    pub fn show(&mut self, ctx: &Context) -> Output {
        self.drain();
        let mut out = Output {
            toasts: std::mem::take(&mut self.toasts),
        };
        let Some(s) = self.s.as_mut() else {
            return out;
        };
        s.render_if_needed(&self.tx, ctx);
        let mut close = None;
        let mut open = true;
        let width = (ctx.content_rect().width() * 0.95).clamp(700.0, 1240.0);
        egui::Window::new("Thumbnail layout")
            .collapsible(false)
            .open(&mut open)
            .default_pos(pos2(
                ((ctx.content_rect().width() - width) / 2.0).max(0.0),
                40.0,
            ))
            .show(ctx, |ui| {
                ui.set_width(width);
                close = s.ui(ui);
            });
        s.keys(ctx);
        if s.start_kra {
            s.start_kra = false;
            s.spawn_kra(&self.tx, ctx);
        }
        if !open {
            close = Some(Close::Cancel);
        }
        match close {
            Some(Close::Save) => match s.save() {
                Ok(()) => {
                    out.toasts.push(("Thumbnail layout saved".into(), false));
                    self.s = None;
                }
                Err(e) => s.error = Some(e),
            },
            Some(Close::Cancel) => self.s = None,
            None => {}
        }
        out
    }

    #[cfg(test)]
    pub fn layout(&self) -> Option<&ThumbLayout> {
        self.s.as_ref().map(|s| &s.layout)
    }

    #[cfg(test)]
    pub fn selected(&self) -> Option<&str> {
        self.s.as_ref().and_then(|s| s.selected.as_deref())
    }

    #[cfg(test)]
    pub fn renders(&self) -> u64 {
        self.s.as_ref().map_or(0, |s| s.renders)
    }

    #[cfg(test)]
    pub fn kra_done(&self) -> u32 {
        self.s.as_ref().map_or(0, |s| s.kra_done)
    }

    #[cfg(test)]
    pub fn kra_status(&self) -> Option<&str> {
        self.s.as_ref().and_then(|s| s.kra_status.as_deref())
    }

    #[cfg(test)]
    pub fn sample_loaded(&self) -> bool {
        self.s.as_ref().is_some_and(|s| s.sample_loaded)
    }
}

impl Session {
    fn size(&self) -> (u32, u32) {
        self.layout.size
    }

    fn preview_size(&self) -> (u32, u32) {
        let (w, h) = self.size();
        let pw = PREVIEW_W.min(w);
        (
            pw,
            (f64::from(pw) * f64::from(h) / f64::from(w)).round() as u32,
        )
    }

    /// Starts a render when the layout changed and none is running.
    fn render_if_needed(&mut self, tx: &Sender<Msg>, ctx: &Context) {
        let wanted = (
            self.layout.clone(),
            self.preview_logo,
            self.preview_title.clone(),
        );
        if self.in_flight || self.requested.as_ref() == Some(&wanted) {
            return;
        }
        self.gen_id += 1;
        self.in_flight = true;
        self.requested = Some(wanted);
        let (layout, series, dir, sample, size, gen_id) = (
            self.layout.clone(),
            self.preview_series(),
            self.dir.clone(),
            self.sample.clone(),
            self.preview_size(),
            self.gen_id,
        );
        let values = EpisodeValues {
            episode: Some(self.next_episode),
            title: Some(self.preview_title.clone()),
        };
        let (tx, ctx) = (tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let frame = sample.as_deref().map(|image| FrameInput {
                image,
                placement: Default::default(),
            });
            let r = render_layout(&layout, &series, &dir, &values, frame, size);
            let ink = layout
                .slots
                .iter()
                .filter_map(|slot| {
                    let b = r.text_bounds.get(&slot.id)?;
                    Some((slot.id.clone(), Ink::measure(slot, size, *b)?))
                })
                .collect();
            let _ = tx.send(Msg::Rendered {
                gen_id,
                size: [r.image.width() as usize, r.image.height() as usize],
                rgba: r.image.into_raw(),
                warnings: r.warnings,
                ink,
            });
            ctx.request_repaint();
        });
    }

    /// The series as the preview draws it: with the logo picked to preview.
    fn preview_series(&self) -> Series {
        self.series.with_series_logo(Some(self.preview_logo))
    }

    fn aspect_of(&mut self, slot: &Slot) -> Option<f64> {
        let SlotKind::Image(r) = &slot.kind else {
            return None;
        };
        let rel = r.relative_path(&self.preview_series())?;
        let dir = &self.dir;
        *self.aspects.entry(rel.clone()).or_insert_with(|| {
            let (w, h) = image::image_dimensions(dir.join(&rel)).ok()?;
            (h > 0).then(|| f64::from(w) / f64::from(h))
        })
    }

    fn rect_of(&mut self, slot: &Slot) -> PxRect {
        let a = self.aspect_of(slot);
        px_rect(slot, self.size(), a)
    }

    /// The slot as drawn: a text slot's letters once a preview measured
    /// them, else its rectangle. Selection, handles, clicks and snapping
    /// use this.
    fn drawn_of(&mut self, slot: &Slot) -> PxRect {
        let r = self.rect_of(slot);
        match (&slot.kind, self.ink.get(&slot.id)) {
            (SlotKind::Text(_), Some(ink)) => ink.place(r),
            _ => r,
        }
    }

    /// The visible slots other than `id`, as drawn.
    fn others_drawn(&mut self, id: &str) -> Vec<PxRect> {
        let others: Vec<Slot> = self
            .layout
            .slots
            .iter()
            .filter(|s| s.visible && s.id != id)
            .cloned()
            .collect();
        others.iter().map(|s| self.drawn_of(s)).collect()
    }

    fn selected_slot(&self) -> Option<&Slot> {
        let id = self.selected.as_ref()?;
        self.layout.slots.iter().find(|s| &s.id == id)
    }

    fn selected_mut(&mut self) -> Option<&mut Slot> {
        let id = self.selected.clone()?;
        self.layout.slots.iter_mut().find(|s| s.id == id)
    }

    fn edited(&self) -> bool {
        match &self.pristine {
            Some(p) => p != &self.layout,
            None => true,
        }
    }

    fn undo(&mut self) {
        if let Some(prev) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.layout, prev));
            self.after_history();
        }
    }

    fn redo(&mut self) {
        if let Some(next) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.layout, next));
            self.after_history();
        }
    }

    fn after_history(&mut self) {
        // The change must not be recorded again as a new edit.
        self.holding = true;
        self.drag = None;
        if self.selected_slot().is_none() {
            self.selected = None;
        }
    }

    fn keys(&mut self, ctx: &Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (redo, redo_y, undo, del) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z),
                i.consume_key(Modifiers::COMMAND, Key::Y),
                i.consume_key(Modifiers::COMMAND, Key::Z),
                i.consume_key(Modifiers::NONE, Key::Delete),
            )
        });
        if redo || redo_y {
            self.redo();
        } else if undo {
            self.undo();
        }
        if del {
            self.delete_selected();
        }
    }

    fn delete_selected(&mut self) {
        let Some(id) = self.selected.take() else {
            return;
        };
        self.record();
        self.layout.slots.retain(|s| s.id != id);
    }

    /// Pushes the layout as it is now onto the undo stack, before an edit
    /// made in one step (the frame's own bookkeeping then skips it).
    fn record(&mut self) {
        self.undo.push(self.layout.clone());
        self.redo.clear();
        self.holding = true;
    }

    fn kra_target(&self) -> PathBuf {
        self.dir.join(KRA_TEMPLATE)
    }

    /// Builds the layered `.kra` of the edited layout on a worker, copies it
    /// into the series folder and records it as the series' template.
    fn spawn_kra(&mut self, tx: &Sender<Msg>, ctx: &Context) {
        self.kra_running = true;
        self.kra_status = None;
        let mut series = self.series.clone();
        series.thumbnail_layout = Some(self.layout.clone());
        let (dir, store, id, episode, frame) = (
            self.dir.clone(),
            self.store.clone(),
            self.id.clone(),
            self.next_episode,
            sample_frame(&self.dir),
        );
        let target = self.kra_target();
        let (tx, ctx) = (tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = export_kra(&series, &dir, &store, &id, episode, frame, &target);
            let _ = tx.send(Msg::Kra(r));
            ctx.request_repaint();
        });
    }

    fn save(&mut self) -> Result<(), String> {
        let mut list: SeriesList = self.store.list().map_err(|e| e.to_string())?;
        let layout = self.layout.clone();
        list.edit(&self.id, |s| s.thumbnail_layout = Some(layout))
            .map_err(|e| e.to_string())
    }

    fn apply_preset(&mut self, p: Preset) {
        let font = self
            .layout
            .slots
            .iter()
            .find_map(|s| match &s.kind {
                SlotKind::Text(t) => Some(t.font.clone()),
                _ => None,
            })
            .unwrap_or_else(|| AssetRef::Font(self.fonts.first().cloned().unwrap_or_default()));
        let mut l = p.build(font);
        l.size = self.layout.size;
        self.record();
        self.layout = l.clone();
        self.pristine = Some(l);
        self.selected = self.layout.slots.first().map(|s| s.id.clone());
    }

    // ---------------------------------------------------------------- ui

    fn ui(&mut self, ui: &mut Ui) -> Option<Close> {
        let before = self.layout.clone();
        let total = ui.available_width();
        let height = (ui.ctx().content_rect().height() - 170.0).clamp(420.0, 800.0);
        let mut close = None;
        self.top_bar(ui, &mut close);
        if let Some(e) = self.error.clone() {
            ui.label(RichText::new(e).color(theme::EV_DEATH));
        }
        ui.add_space(theme::SP_6);
        ui.horizontal_top(|ui| {
            ui.allocate_ui(vec2(210.0, height), |ui| {
                ui.set_max_width(210.0);
                self.slot_list(ui);
            });
            let right = 300.0;
            let mid = (total - 210.0 - right - 36.0).max(200.0);
            ui.allocate_ui(vec2(mid, height), |ui| {
                ui.set_max_width(mid);
                ui.vertical(|ui| {
                    self.canvas(ui);
                    if !self.warnings.is_empty() {
                        ui.label(
                            RichText::new(self.warnings.join(" · "))
                                .color(theme::WARN)
                                .text_style(theme::label_style()),
                        );
                    }
                });
            });
            ui.allocate_ui(vec2(right, height), |ui| {
                ui.set_max_width(right);
                ui.vertical(|ui| {
                    egui::ScrollArea::vertical()
                        .id_salt("thumb_layout_inspector")
                        .show(ui, |ui| self.inspector(ui));
                });
            });
        });
        // Undo bookkeeping: one step per gesture (a drag or a typing run).
        let ctx = ui.ctx();
        let busy = ctx.input(|i| i.pointer.any_down()) || ctx.egui_wants_keyboard_input();
        if self.layout != before {
            if !self.holding {
                self.undo.push(before);
                self.redo.clear();
            }
            self.holding = busy;
        } else if !busy {
            self.holding = false;
        }
        close
    }

    fn top_bar(&mut self, ui: &mut Ui, close: &mut Option<Close>) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Preset").color(theme::TEXT_MUTED));
            for p in Preset::ALL {
                if widgets::button(ui, p.label()).clicked() {
                    if self.edited() {
                        self.confirm_preset = Some(p);
                    } else {
                        self.apply_preset(p);
                    }
                }
            }
            ui.separator();
            for size in [(1920u32, 1080u32), (1280, 720)] {
                let label = format!("{}×{}", size.0, size.1);
                if ui
                    .selectable_label(self.layout.size == size, label)
                    .clicked()
                    && self.layout.size != size
                {
                    self.layout.size = size;
                }
            }
            ui.separator();
            if ui
                .add_enabled(!self.undo.is_empty(), egui::Button::new("Undo"))
                .clicked()
            {
                self.undo();
            }
            if ui
                .add_enabled(!self.redo.is_empty(), egui::Button::new("Redo"))
                .clicked()
            {
                self.redo();
            }
            ui.separator();
            let busy = self.kra_running;
            if ui
                .add_enabled(!busy, egui::Button::new("Export as Krita template"))
                .clicked()
            {
                if self.kra_target().exists() {
                    self.confirm_kra = true;
                } else {
                    self.start_kra = true;
                }
            }
            if busy {
                ui.spinner();
            }
            ui.separator();
            if widgets::primary_button(ui, "Save layout", theme::BUTTON_H).clicked() {
                *close = Some(Close::Save);
            }
            if widgets::button(ui, "Cancel").clicked() {
                *close = Some(Close::Cancel);
            }
        });
        if self.confirm_kra {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{KRA_TEMPLATE} already exists in the series folder. Overwrite it?"
                    ))
                    .color(theme::WARN),
                );
                if widgets::button(ui, "Overwrite").clicked() {
                    self.confirm_kra = false;
                    self.start_kra = true;
                }
                if widgets::button(ui, "Keep existing file").clicked() {
                    self.confirm_kra = false;
                }
            });
        }
        if let Some(t) = &self.kra_status {
            ui.label(
                RichText::new(t)
                    .text_style(theme::label_style())
                    .color(theme::TEXT_MUTED),
            );
        }
        if let Some(p) = self.confirm_preset {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Replace the edited layout with {}? Undo brings it back.",
                        p.label()
                    ))
                    .color(theme::WARN),
                );
                if widgets::button(ui, "Replace").clicked() {
                    self.confirm_preset = None;
                    self.apply_preset(p);
                }
                if widgets::button(ui, "Keep my layout").clicked() {
                    self.confirm_preset = None;
                }
            });
        }
    }

    fn slot_list(&mut self, ui: &mut Ui) {
        ui.vertical(|ui| {
            widgets::section_header(ui, "Slots");
            ui.horizontal_wrapped(|ui| {
                if widgets::button(ui, "Add Text").clicked() {
                    self.add_text();
                }
                if widgets::button(ui, "Add Image").clicked() {
                    self.add_image();
                }
                if widgets::button(ui, "Add Panel").clicked() {
                    self.add_panel();
                }
            });
            ui.add_space(theme::SP_4);
            let order = z_order(&self.layout);
            let mut drop_at: Option<(String, usize)> = None;
            let mut toggle: Option<String> = None;
            for (row, id) in order.iter().enumerate() {
                let Some(slot) = self.layout.slots.iter().find(|s| &s.id == id) else {
                    continue;
                };
                let (visible, kind) = (slot.visible, slot_kind_name(&slot.kind));
                ui.horizontal(|ui| {
                    let eye =
                        ui.add(egui::Button::new(if visible { "Hide" } else { "Show" }).small());
                    let label = format!("{} {id}", if visible { "Hide" } else { "Show" });
                    eye.widget_info(|| WidgetInfo::labeled(Role::Button, true, &label));
                    if eye.clicked() {
                        toggle = Some(id.clone());
                    }
                    let (rect, resp) = ui.allocate_exact_size(
                        vec2(ui.available_width(), 24.0),
                        Sense::click_and_drag(),
                    );
                    let name = format!("Slot {id}");
                    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, &name));
                    let selected = self.selected.as_deref() == Some(id.as_str());
                    let fill = if selected {
                        theme::ACCENT_TINT
                    } else if resp.hovered() {
                        theme::SURFACE_3
                    } else {
                        theme::SURFACE_2
                    };
                    let p = ui.painter_at(rect);
                    p.rect_filled(rect, theme::R_SMALL, fill);
                    p.text(
                        rect.left_center() + vec2(6.0, 0.0),
                        Align2::LEFT_CENTER,
                        format!("{id} · {kind}"),
                        egui::FontId::proportional(theme::BASE_PX),
                        if visible {
                            theme::TEXT
                        } else {
                            theme::TEXT_MUTED
                        },
                    );
                    if resp.clicked() {
                        self.selected = Some(id.clone());
                    }
                    if resp.drag_started() {
                        resp.dnd_set_drag_payload(id.clone());
                        self.selected = Some(id.clone());
                    }
                    if let Some(from) = resp.dnd_release_payload::<String>() {
                        drop_at = Some(((*from).clone(), row));
                    }
                });
            }
            if let Some(id) = toggle {
                self.record();
                if let Some(s) = self.layout.slots.iter_mut().find(|s| s.id == id) {
                    s.visible = !s.visible;
                }
            }
            if let Some((id, to)) = drop_at {
                self.record();
                reorder(&mut self.layout, &id, to);
            }
        });
    }

    fn add_slot(&mut self, base: &str, kind: SlotKind, width: f64) {
        self.record();
        let z = self.layout.slots.iter().map(|s| s.z).max().unwrap_or(-1) + 1;
        let id = unique_id(&self.layout, base);
        self.layout.slots.push(Slot {
            id: id.clone(),
            kind,
            anchor: Anchor::Center,
            offset: (0.0, 0.0),
            width,
            height: None,
            z,
            visible: true,
        });
        self.selected = Some(id);
    }

    fn add_text(&mut self) {
        let font = AssetRef::Font(self.fonts.first().cloned().unwrap_or_default());
        self.add_slot(
            "text",
            SlotKind::Text(TextSlot {
                pattern: "{ep_title}".into(),
                font,
                size: 120.0,
                fill: [255, 255, 255, 255],
                outline: (6.0, [0, 0, 0, 255]),
                shadow: None,
                uppercase: false,
                max_lines: 2,
                align: Align::Center,
            }),
            0.6,
        );
    }

    fn add_image(&mut self) {
        let r = match self.images.first() {
            Some(n) => AssetRef::Image(n.clone()),
            None => AssetRef::SeriesLogo,
        };
        self.add_slot("image", SlotKind::Image(r), 0.2);
    }

    fn add_panel(&mut self) {
        self.add_slot(
            "panel",
            SlotKind::Panel {
                colour: [0, 0, 0, 255],
                opacity: 0.6,
                radius: 0.0,
            },
            0.5,
        );
        if let Some(s) = self.selected_mut() {
            s.height = Some(0.2);
        }
    }

    // ------------------------------------------------------------ canvas

    fn hit(&mut self, p: (f64, f64)) -> Option<String> {
        let mut order: Vec<Slot> = self
            .layout
            .slots
            .iter()
            .filter(|s| s.visible)
            .cloned()
            .collect();
        order.sort_by_key(|s| std::cmp::Reverse(s.z));
        order
            .iter()
            .find(|s| self.drawn_of(s).contains(p))
            .map(|s| s.id.clone())
    }

    fn canvas(&mut self, ui: &mut Ui) {
        let (cw, ch) = self.size();
        let avail = ui.available_size();
        let scale = (avail.x / cw as f32).min((avail.y - 24.0).max(100.0) / ch as f32);
        let size = vec2(cw as f32 * scale, ch as f32 * scale);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
        resp.widget_info(|| WidgetInfo::labeled(Role::Canvas, true, "Thumbnail canvas"));
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 0.0, Color32::from_gray(60));
        match &self.texture {
            Some(t) => {
                p.image(
                    t.id(),
                    rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            None => {
                p.text(
                    rect.center(),
                    Align2::CENTER_CENTER,
                    "Rendering…",
                    egui::FontId::proportional(theme::BASE_PX),
                    theme::TEXT_MUTED,
                );
            }
        }
        let to_canvas = |q: Pos2| {
            (
                f64::from((q.x - rect.min.x) / scale),
                f64::from((q.y - rect.min.y) / scale),
            )
        };
        let to_screen = |r: PxRect| {
            Rect::from_min_size(
                rect.min + vec2(r.x as f32, r.y as f32) * scale,
                vec2(r.w as f32, r.h as f32) * scale,
            )
        };

        // Interaction.
        let alt = ui.input(|i| i.modifiers.alt);
        if resp.drag_started()
            && let Some(origin) = ui.input(|i| i.pointer.press_origin())
        {
            let g = to_canvas(origin);
            let handle = self.selected_slot().cloned().and_then(|s| {
                let r = self.drawn_of(&s);
                let tol = f64::from(HANDLE / scale);
                Corner::ALL.into_iter().find(|c| {
                    let cp = r.corner(*c);
                    s.visible && (cp.0 - g.0).abs() <= tol && (cp.1 - g.1).abs() <= tol
                })
            });
            let target = match handle {
                Some(_) => self.selected.clone(),
                None => self.hit(g),
            };
            self.selected = target.clone();
            if let Some(id) = target
                && let Some(slot) = self.layout.slots.iter().find(|s| s.id == id).cloned()
            {
                let r = self.rect_of(&slot);
                let drawn = self.drawn_of(&slot);
                let others = self.others_drawn(&id);
                self.drag = Some(Drag {
                    kind: handle.map_or(DragKind::Move, DragKind::Resize),
                    id,
                    start: slot,
                    rect: r,
                    drawn,
                    others,
                    grab: g,
                });
            }
        } else if resp.clicked()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            let g = to_canvas(pos);
            self.selected = self.hit(g);
        }
        if resp.dragged()
            && let (Some(d), Some(pos)) = (self.drag.as_ref(), resp.interact_pointer_pos())
        {
            let g = to_canvas(pos);
            let canvas = (cw, ch);
            let (new, guides) = match d.kind {
                DragKind::Move => {
                    let (off, guides) = moved_offset_among(
                        &d.start,
                        d.drawn,
                        (g.0 - d.grab.0, g.1 - d.grab.1),
                        canvas,
                        !alt,
                        f64::from(SNAP_TOLERANCE_PX / scale),
                        &d.others,
                    );
                    let mut s = d.start.clone();
                    s.offset = off;
                    (s, guides)
                }
                DragKind::Resize(c) => (
                    resized_drawn(&d.start, d.rect, d.drawn, c, g, canvas),
                    Guides::default(),
                ),
            };
            let id = d.id.clone();
            self.guides = guides;
            if let Some(slot) = self.layout.slots.iter_mut().find(|s| s.id == id) {
                *slot = new;
            }
        }
        if resp.drag_stopped() {
            self.drag = None;
            self.guides = Guides::default();
        }

        // Overlays.
        if let Some(sel) = self.selected_slot().cloned()
            && sel.visible
        {
            let r = to_screen(self.drawn_of(&sel));
            p.rect_stroke(
                r,
                0.0,
                Stroke::new(2.0, theme::ACCENT),
                egui::StrokeKind::Inside,
            );
            for c in Corner::ALL {
                let pt = match (c.right(), c.bottom()) {
                    (false, false) => r.left_top(),
                    (true, false) => r.right_top(),
                    (false, true) => r.left_bottom(),
                    (true, true) => r.right_bottom(),
                };
                let h = Rect::from_center_size(pt, vec2(HANDLE, HANDLE));
                p.rect_filled(h, 1.0, theme::ACCENT);
                p.rect_stroke(
                    h,
                    1.0,
                    Stroke::new(1.0, theme::BG),
                    egui::StrokeKind::Inside,
                );
            }
        }
        for x in &self.guides.x {
            let sx = rect.min.x + *x as f32 * scale;
            p.line_segment(
                [pos2(sx, rect.min.y), pos2(sx, rect.max.y)],
                Stroke::new(1.0, theme::PLAYHEAD),
            );
        }
        for y in &self.guides.y {
            let sy = rect.min.y + *y as f32 * scale;
            p.line_segment(
                [pos2(rect.min.x, sy), pos2(rect.max.x, sy)],
                Stroke::new(1.0, theme::PLAYHEAD),
            );
        }
        ui.label(
            RichText::new(
                "Drag to move (snaps to the canvas anchors and centre lines and to the \
                 other slots' edges and centres, hold Alt to turn snapping off), drag a \
                 corner to resize, Ctrl+Z undoes.",
            )
            .text_style(theme::label_style())
            .color(theme::TEXT_MUTED),
        );
    }

    // --------------------------------------------------------- inspector

    fn inspector(&mut self, ui: &mut Ui) {
        widgets::section_header(ui, "Canvas");
        rgba_row(ui, "Background", &mut self.layout.background);
        ui.add_space(theme::SP_8);
        self.logo_preview(ui);
        let Some(mut slot) = self.selected_slot().cloned() else {
            ui.label(
                RichText::new("Select a slot on the canvas or in the list.")
                    .color(theme::TEXT_MUTED),
            );
            return;
        };
        let before = slot.clone();
        widgets::section_header(ui, &format!("Slot {}", slot.id));
        ui.horizontal(|ui| {
            if widgets::button(ui, "Raise").clicked() {
                self.move_row(&slot.id, -1);
            }
            if widgets::button(ui, "Lower").clicked() {
                self.move_row(&slot.id, 1);
            }
            if widgets::button(ui, "Delete slot").clicked() {
                self.delete_selected();
            }
        });
        ui.checkbox(&mut slot.visible, "Visible");
        ui.add_space(theme::SP_4);
        ui.label("Anchor");
        let rect = self.rect_of(&slot);
        let canvas = self.size();
        let anchor = widgets::anchor_grid(ui, "anchor_grid", "Anchor", Some(slot.anchor));
        if let Some(a) = anchor {
            // The slot keeps its place on the canvas.
            slot.anchor = a;
            slot.offset = offset_for(&slot, canvas, rect.x, rect.y, rect.w, rect.h);
        }
        ui.add_space(theme::SP_4);
        pct_row(ui, "Offset x", &mut slot.offset.0, -1.0, 1.0);
        pct_row(ui, "Offset y", &mut slot.offset.1, -1.0, 1.0);
        pct_row(ui, "Width", &mut slot.width, MIN_FRACTION, 2.0);
        let mut auto = slot.height.is_none();
        if ui.checkbox(&mut auto, "Automatic height").changed() {
            slot.height = if auto {
                None
            } else {
                Some(rect.h / f64::from(canvas.1))
            };
        }
        if let Some(h) = slot.height.as_mut() {
            pct_row(ui, "Height", h, MIN_FRACTION, 2.0);
        }
        ui.add_space(theme::SP_8);
        match &mut slot.kind {
            SlotKind::Frame => {
                ui.label(
                    RichText::new("The episode's frame, scaled to cover the slot.")
                        .color(theme::TEXT_MUTED),
                );
            }
            SlotKind::Image(r) => self.image_picker(ui, r),
            SlotKind::Panel {
                colour,
                opacity,
                radius,
            } => {
                rgba_row(ui, "Colour", colour);
                pct_row(ui, "Opacity", opacity, 0.0, 1.0);
                num_row(ui, "Corner radius", radius, 0.0, 400.0);
            }
            SlotKind::Text(t) => self.text_inspector(ui, t),
        }
        if slot != before
            && let Some(s) = self.selected_mut()
        {
            *s = slot;
        }
    }

    fn move_row(&mut self, id: &str, by: i32) {
        let order = z_order(&self.layout);
        if let Some(i) = order.iter().position(|s| s == id) {
            let to = (i as i32 + by).clamp(0, order.len() as i32 - 1) as usize;
            if to != i {
                self.record();
                reorder(&mut self.layout, id, to);
            }
        }
    }

    /// With more than one series logo: which one the preview shows. The
    /// layout keeps "Series logo"; each episode picks its logo.
    fn logo_preview(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label("Preview title");
            ui.add(
                egui::TextEdit::singleline(&mut self.preview_title)
                    .desired_width(160.0)
                    .hint_text(SAMPLE_TITLE),
            )
            .on_hover_text(
                "The episode title the preview draws, to place text slots with real text. \
                 It starts as the newest episode's title; it is not saved.",
            );
        });
        ui.add_space(theme::SP_8);
        let count = self.series.series_logos().len() as u32;
        if count < 2 {
            return;
        }
        ui.label("Preview with");
        ui.horizontal_wrapped(|ui| {
            for n in 1..=count {
                if ui
                    .add(egui::Button::selectable(
                        self.preview_logo == n,
                        format!("Logo {n}"),
                    ))
                    .on_hover_text("Show this series logo in the preview")
                    .clicked()
                {
                    self.preview_logo = n;
                }
            }
        });
        ui.label(
            RichText::new(
                "Series logo slots show the logo each episode picks (Episode panel > \
                 Series logo); this only changes the preview.",
            )
            .text_style(theme::label_style())
            .color(theme::TEXT_MUTED),
        );
        ui.add_space(theme::SP_8);
    }

    fn image_picker(&self, ui: &mut Ui, r: &mut AssetRef) {
        ui.label("Picture");
        let name = match r {
            AssetRef::SeriesLogo => "Series logo".to_owned(),
            AssetRef::GameLogo => "Game logo".to_owned(),
            AssetRef::Image(n) | AssetRef::Font(n) => n.clone(),
        };
        ComboBox::from_id_salt("slot_image")
            .selected_text(name)
            .show_ui(ui, |ui| {
                ui.selectable_value(r, AssetRef::SeriesLogo, "Series logo");
                ui.selectable_value(r, AssetRef::GameLogo, "Game logo");
                for n in &self.images {
                    ui.selectable_value(r, AssetRef::Image(n.clone()), n);
                }
            });
    }

    fn text_inspector(&self, ui: &mut Ui, t: &mut TextSlot) {
        let l = ui.label("Pattern");
        ui.add(
            egui::TextEdit::multiline(&mut t.pattern)
                .desired_rows(2)
                .desired_width(f32::INFINITY),
        )
        .labelled_by(l.id);
        ui.label(
            RichText::new(format!("Placeholders: {TITLE_PLACEHOLDERS}"))
                .text_style(theme::label_style())
                .color(theme::TEXT_MUTED),
        );
        ui.horizontal_wrapped(|ui| {
            for ph in ["{ep_title}", "{ep}", "{series}", "{game}"] {
                if ui.small_button(format!("Insert {ph}")).clicked() {
                    t.pattern.push_str(ph);
                }
            }
        });
        ui.add_space(theme::SP_4);
        ui.label("Font");
        let font = match &t.font {
            AssetRef::Font(n) | AssetRef::Image(n) => n.clone(),
            _ => String::new(),
        };
        ComboBox::from_id_salt("slot_font")
            .selected_text(if font.is_empty() {
                "(none)".into()
            } else {
                font
            })
            .show_ui(ui, |ui| {
                for n in &self.fonts {
                    ui.selectable_value(&mut t.font, AssetRef::Font(n.clone()), n);
                }
            });
        if self.fonts.is_empty() {
            ui.label(
                RichText::new("Add a font in the Assets tab to draw text.").color(theme::WARN),
            );
        }
        num_row(ui, "Size", &mut t.size, 8.0, 1200.0);
        rgba_row(ui, "Fill", &mut t.fill);
        num_row(ui, "Outline width", &mut t.outline.0, 0.0, 200.0);
        rgba_row(ui, "Outline colour", &mut t.outline.1);
        let mut shadow = t.shadow.is_some();
        if ui.checkbox(&mut shadow, "Shadow").changed() {
            t.shadow = shadow.then_some(Shadow {
                offset: (6.0, 6.0),
                blur: 8.0,
                colour: [0, 0, 0, 200],
            });
        }
        if let Some(s) = t.shadow.as_mut() {
            num_row(ui, "Shadow x", &mut s.offset.0, -100.0, 100.0);
            num_row(ui, "Shadow y", &mut s.offset.1, -100.0, 100.0);
            num_row(ui, "Shadow blur", &mut s.blur, 0.0, 100.0);
            rgba_row(ui, "Shadow colour", &mut s.colour);
        }
        ui.checkbox(&mut t.uppercase, "Uppercase");
        let mut lines = f64::from(t.max_lines);
        num_row(ui, "Max lines", &mut lines, 1.0, 8.0);
        t.max_lines = lines.round() as u32;
        ui.horizontal(|ui| {
            for (a, l) in [
                (Align::Left, "Left"),
                (Align::Center, "Centre"),
                (Align::Right, "Right"),
            ] {
                ui.selectable_value(&mut t.align, a, l);
            }
        });
    }
}

/// Runs the export in a scratch folder and moves the result into the series.
fn export_kra(
    series: &Series,
    dir: &Path,
    store: &SeriesStore,
    id: &str,
    episode: u32,
    frame: Option<PathBuf>,
    target: &Path,
) -> Result<KraDone, String> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let work = std::env::temp_dir().join(format!("vodsmith-kra-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let result = (|| {
        let frame = match frame {
            Some(f) => f,
            None => {
                let f = work.join("placeholder.png");
                image::RgbaImage::from_pixel(1280, 720, image::Rgba([90, 90, 96, 255]))
                    .save(&f)
                    .map_err(|e| e.to_string())?;
                f
            }
        };
        let paths = ProjectPaths::new(work.join("project"));
        let exported = export_layout_kra(
            &LayoutExport {
                paths: &paths,
                name: id,
                series,
                series_dir: dir,
                episode,
                title: Some(SAMPLE_TITLE),
                title_override: None,
                frame: &frame,
                placement: Default::default(),
            },
            &work.join("scratch"),
            None,
        )
        .map_err(|e| e.to_string())?;
        let bytes = std::fs::read(&exported.path).map_err(|e| e.to_string())?;
        write_atomic(target, &bytes).map_err(|e| e.to_string())?;
        // Inside the series folder: relative, so a moved folder keeps it.
        let abs = vodsmith_media::thumbmake::stored_path(dir, target);
        let mut list = store.list().map_err(|e| e.to_string())?;
        list.edit(id, |s| s.thumbnail_template = Some(abs))
            .map_err(|e| e.to_string())?;
        Ok(KraDone {
            path: target.to_path_buf(),
            layers: exported.layers.len(),
            warnings: exported.warnings,
        })
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn slot_kind_name(k: &SlotKind) -> &'static str {
    match k {
        SlotKind::Frame => "frame",
        SlotKind::Image(_) => "image",
        SlotKind::Text(_) => "text",
        SlotKind::Panel { .. } => "panel",
    }
}

fn rgba_row(ui: &mut Ui, label: &str, c: &mut Rgba) {
    ui.horizontal(|ui| {
        ui.label(label);
        let r = ui.color_edit_button_srgba_unmultiplied(c);
        r.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{label} colour")));
    });
}

fn num_row(ui: &mut Ui, label: &str, v: &mut f64, lo: f64, hi: f64) {
    ui.horizontal(|ui| {
        let l = ui.label(label);
        ui.add(DragValue::new(v).range(lo..=hi).speed(0.5))
            .labelled_by(l.id);
    });
}

/// A fraction shown as a percentage.
fn pct_row(ui: &mut Ui, label: &str, v: &mut f64, lo: f64, hi: f64) {
    ui.horizontal(|ui| {
        let l = ui.label(label);
        let mut pct = *v * 100.0;
        if ui
            .add(
                DragValue::new(&mut pct)
                    .range(lo * 100.0..=hi * 100.0)
                    .speed(0.1)
                    .suffix("%"),
            )
            .labelled_by(l.id)
            .changed()
        {
            *v = pct / 100.0;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> ThumbLayout {
        Preset::CornerBadge.build(AssetRef::Font("f.ttf".into()))
    }

    fn slot_of<'a>(l: &'a ThumbLayout, id: &str) -> &'a Slot {
        l.slots.iter().find(|s| s.id == id).unwrap()
    }

    #[test]
    fn move_snaps_edges_and_centres_within_tolerance() {
        let l = layout();
        let s = slot_of(&l, "series_logo");
        let r = px_rect(s, l.size, Some(1.0));
        // Dragging so the left edge ends 3 px from the canvas edge: snaps.
        let (off, g) = moved_offset(s, r, (-r.x + 3.0, 0.0), l.size, true, 8.0);
        assert!((off.0 * 1920.0).abs() < 1e-6, "{off:?}");
        assert_eq!(g.x, vec![0.0]);
        // Alt: no snapping.
        let (off, g) = moved_offset(s, r, (-r.x + 3.0, 0.0), l.size, false, 8.0);
        assert!((off.0 * 1920.0 - 3.0).abs() < 1e-6);
        assert!(g.x.is_empty());
        // Far from any line: untouched.
        let (_, g) = moved_offset(s, r, (200.0, 0.0), l.size, true, 8.0);
        assert!(g.x.is_empty());
    }

    #[test]
    fn centre_line_snaps() {
        let l = layout();
        let s = slot_of(&l, "series_logo");
        let r = px_rect(s, l.size, Some(1.0));
        let want = 960.0 - r.w / 2.0 - r.x + 4.0;
        let (off, g) = moved_offset(s, r, (want, 0.0), l.size, true, 8.0);
        let x = r.x + (off.0 - s.offset.0) * 1920.0;
        assert!((x + r.w / 2.0 - 960.0).abs() < 1e-6);
        assert_eq!(g.x, vec![960.0]);
    }

    #[test]
    fn resize_keeps_aspect_and_the_opposite_corner() {
        let l = layout();
        let s = slot_of(&l, "series_logo");
        let r = px_rect(s, l.size, Some(2.0));
        let out = resized(
            s,
            r,
            Corner::BottomRight,
            (r.x + r.w * 2.0, r.y + 5.0),
            l.size,
        );
        assert!((out.width - s.width * 2.0).abs() < 1e-9);
        let nr = px_rect(&out, l.size, Some(2.0));
        assert!((nr.x - r.x).abs() < 1e-6 && (nr.y - r.y).abs() < 1e-6);
        assert!((nr.w / nr.h - r.w / r.h).abs() < 1e-6);
        // From the top-left the bottom-right stays put.
        let out = resized(s, r, Corner::TopLeft, (r.x - 50.0, r.y - 50.0), l.size);
        let nr = px_rect(&out, l.size, Some(2.0));
        assert!(((nr.x + nr.w) - (r.x + r.w)).abs() < 1e-6);
        assert!(((nr.y + nr.h) - (r.y + r.h)).abs() < 1e-6);
    }

    #[test]
    fn text_resize_scales_the_size() {
        let l = layout();
        let s = slot_of(&l, "number");
        let r = px_rect(s, l.size, None);
        let out = resized(
            s,
            r,
            Corner::BottomLeft,
            (r.x - r.w / 2.0, r.y + r.h),
            l.size,
        );
        let (SlotKind::Text(a), SlotKind::Text(b)) = (&s.kind, &out.kind) else {
            panic!()
        };
        assert!((b.size / a.size - 1.5).abs() < 1e-6);
    }

    #[test]
    fn a_move_snaps_to_another_slots_edges_and_centre() {
        let l = layout();
        let s = slot_of(&l, "series_logo");
        let r = px_rect(s, l.size, Some(1.0));
        // Another slot whose left edge is at x = 700 and centre at y = 300.
        let other = PxRect {
            x: 700.0,
            y: 250.0,
            w: 200.0,
            h: 100.0,
        };
        let (off, g) = moved_offset_among(
            s,
            r,
            (700.0 - r.x + 5.0, 300.0 - (r.y + r.h / 2.0) - 4.0),
            l.size,
            true,
            8.0,
            &[other],
        );
        let x = r.x + (off.0 - s.offset.0) * 1920.0;
        let y = r.y + (off.1 - s.offset.1) * 1080.0;
        assert!((x - 700.0).abs() < 1e-6, "left edges line up: {x}");
        assert!((y + r.h / 2.0 - 300.0).abs() < 1e-6, "centres line up: {y}");
        assert_eq!((g.x, g.y), (vec![700.0], vec![300.0]));
    }

    #[test]
    fn a_text_slot_resizes_about_its_letters() {
        let l = layout();
        let s = slot_of(&l, "number");
        let r = px_rect(s, l.size, None);
        // The letters fill the right half of the slot, a little in from its top.
        let ink = Ink {
            x: 0.5,
            y: 0.05,
            w: 0.4,
            h: 0.3,
        };
        let drawn = ink.place(r);
        // Dragging the letters' top-left corner out to double their width.
        let out = resized_drawn(
            s,
            r,
            drawn,
            Corner::TopLeft,
            (drawn.x - drawn.w, drawn.y - drawn.h),
            l.size,
        );
        let (SlotKind::Text(a), SlotKind::Text(b)) = (&s.kind, &out.kind) else {
            panic!()
        };
        assert!((b.size / a.size - 2.0).abs() < 1e-6);
        let after = ink.place(px_rect(&out, l.size, None));
        let (br, bb) = (drawn.x + drawn.w, drawn.y + drawn.h);
        assert!(
            ((after.x + after.w) - br).abs() < 1e-6,
            "the right edge stays"
        );
        assert!(((after.y + after.h) - bb).abs() < 1e-6, "the bottom stays");
        assert!((after.w - drawn.w * 2.0).abs() < 1e-6);
    }

    #[test]
    fn reorder_rewrites_z() {
        let mut l = layout();
        assert_eq!(z_order(&l)[0], "number");
        reorder(&mut l, "frame", 0);
        assert_eq!(z_order(&l)[0], "frame");
        assert_eq!(slot_of(&l, "frame").z, 3);
        let mut zs: Vec<i32> = l.slots.iter().map(|s| s.z).collect();
        zs.sort();
        assert_eq!(zs, vec![0, 1, 2, 3]);
    }

    #[test]
    fn the_preview_title_is_the_newest_episodes() {
        let t = tempfile::tempdir().unwrap();
        assert_eq!(sample_title(t.path()), None);
        for (ep, sub) in [
            ("ep001", Some("60")),
            ("ep002", Some("65")),
            ("ep003", None),
        ] {
            let (mut p, paths) = vodsmith_core::io::create(
                t.path().join(EPISODES_DIR).join(ep),
                vodsmith_core::model::ProjectSettings::new(
                    vodsmith_core::time::FrameRate::new(60, 1),
                    1920,
                    1080,
                ),
            )
            .unwrap();
            p.metadata.subtitle = sub.map(str::to_string);
            vodsmith_core::io::save(&p, &paths).unwrap();
        }
        // Episode 3 has no title yet: episode 2's is used.
        assert_eq!(sample_title(t.path()).as_deref(), Some("65"));
    }

    #[test]
    fn sample_frame_is_the_newest_episodes() {
        let t = tempfile::tempdir().unwrap();
        for (ep, name) in [("ep001", "a.jpg"), ("ep002", "b.jpg"), ("ep002", "c.txt")] {
            let d = t
                .path()
                .join(EPISODES_DIR)
                .join(ep)
                .join("thumbnails/frames");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(name), b"x").unwrap();
        }
        let f = sample_frame(t.path()).unwrap();
        assert!(f.ends_with("ep002/thumbnails/frames/b.jpg"), "{f:?}");
        assert_eq!(sample_frame(&t.path().join("none")), None);
    }
}
