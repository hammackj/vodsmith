//! The left panel's Assets tab: the series' logos, still
//! images, fonts, audio and video, from `vodsmith_media::series_assets`.
//!
//! Add (file dialog or drop), Remove (asks first), Reveal in folder, "Set as
//! series/game logo" on images, and audio and video that can be dragged onto
//! the timeline to import them into the episode.
//!
//! The tab never draws a font family before egui has it (an unknown named
//! family panics), and falls back to the file's family name as plain text for
//! fonts that are large or do not load.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use egui::{
    Align2, Color32, FontData, FontFamily, FontId, Rect, RichText, Role, Sense, Stroke, Ui,
    WidgetInfo, vec2,
};
use vodsmith_core::model::Project;
use vodsmith_media::gallery::ImageRef;
use vodsmith_media::logos::{self, LogoKind};
use vodsmith_media::series_assets::{self, AssetKind, Detail, SeriesAsset, SystemFont};

use super::start::SeriesStore;
use super::textures::TextureCache;
use super::{theme, widgets};

/// Cell width and the picture height inside it.
const CELL_W: f32 = 76.0;
const PIC_H: f32 = 48.0;
/// Fonts above this size are listed by name only (egui would load them all).
const MAX_PREVIEW_FONT: u64 = 6 * 1024 * 1024;
/// System fonts shown at once in the picker.
const SYSTEM_FONT_ROWS: usize = 60;

/// A dragged audio or video asset, carried by egui's drag and drop until it
/// is released over the timeline.
#[derive(Clone, Debug)]
pub struct AssetDrag(pub PathBuf);

/// What the app has to do after the tab ran.
#[derive(Default)]
pub struct Outcome {
    pub toasts: Vec<(String, bool)>,
    /// Audio and video to import into the episode.
    pub import: Vec<PathBuf>,
    /// A folder to show in the file manager.
    pub reveal: Option<PathBuf>,
    /// Open the thumbnail layout editor for this series id.
    pub edit_layout: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Sel {
    Logo(LogoKind),
    Asset(AssetKind, String),
}

struct Target {
    id: String,
    name: String,
    dir: PathBuf,
}

struct Entry {
    asset: SeriesAsset,
    image: ImageRef,
    detail: Option<Detail>,
}

enum Msg {
    Detail(PathBuf, Detail),
    Picked(Vec<PathBuf>),
    SystemFonts(Vec<SystemFont>),
}

pub struct AssetsTab {
    ctx: egui::Context,
    textures: TextureCache,
    store: SeriesStore,
    loaded: Option<(PathBuf, Option<String>)>,
    target: Option<Target>,
    entries: Vec<Entry>,
    logos: Vec<(LogoKind, Option<ImageRef>)>,
    selected: Option<Sel>,
    confirm_remove: Option<(AssetKind, String)>,
    /// Font files handed to egui, with the family name they were given.
    fonts: HashMap<PathBuf, Option<String>>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    picker_open: bool,
    system_fonts: Option<Vec<SystemFont>>,
    system_fonts_asked: bool,
    system_open: bool,
    system_filter: String,
    out: Outcome,
    /// Where the panel was drawn last, so a drag released outside it counts
    /// as a drop on the timeline.
    pub panel_rect: Option<Rect>,
}

impl AssetsTab {
    pub fn new(ctx: &egui::Context) -> AssetsTab {
        let (tx, rx) = channel();
        AssetsTab {
            ctx: ctx.clone(),
            textures: TextureCache::new(ctx),
            store: SeriesStore::default(),
            loaded: None,
            target: None,
            entries: Vec::new(),
            logos: Vec::new(),
            selected: None,
            confirm_remove: None,
            fonts: HashMap::new(),
            tx,
            rx,
            picker_open: false,
            system_fonts: None,
            system_fonts_asked: false,
            system_open: false,
            system_filter: String::new(),
            out: Outcome::default(),
            panel_rect: None,
        }
    }

    /// The tab has a series to show (drops go to it, not to the media panel).
    pub fn has_series(&self) -> bool {
        self.target.is_some()
    }

    /// What the app has to do now; empties it.
    pub fn take_outcome(&mut self) -> Outcome {
        std::mem::take(&mut self.out)
    }

    /// Files dropped onto the window while the tab is showing.
    pub fn add_dropped(&mut self, paths: Vec<PathBuf>) {
        for p in paths {
            self.add_file(&p);
        }
    }

    /// Follows the open project: finds its series and reads the folder when
    /// the project changed. Call once per frame while a project is open.
    pub fn update(&mut self, store: &SeriesStore, dir: &Path, project: &Project) {
        self.store = store.clone();
        self.textures.poll();
        self.drain();
        let key = (dir.to_path_buf(), project.metadata.series.clone());
        if self.loaded.as_ref() != Some(&key) {
            self.loaded = Some(key);
            self.target = None;
            self.selected = None;
            self.confirm_remove = None;
            if let Some(id) = project.metadata.series.as_deref() {
                match store.list() {
                    Ok(list) => {
                        if let (Some(s), Some(d)) = (list.get(id), list.dir_of(id)) {
                            self.target = Some(Target {
                                id: id.to_owned(),
                                name: s.name.clone(),
                                dir: d.to_path_buf(),
                            });
                        }
                    }
                    Err(e) => tracing::warn!("assets: cannot read the series library: {e}"),
                }
            }
            self.refresh();
        }
    }

    /// No project: forget the series.
    pub fn reset(&mut self) {
        self.loaded = None;
        self.target = None;
        self.entries.clear();
        self.logos.clear();
        self.selected = None;
        self.confirm_remove = None;
    }

    /// Reads the series folder again; details arrive from a worker.
    fn refresh(&mut self) {
        let Some(t) = &self.target else {
            self.entries.clear();
            self.logos.clear();
            return;
        };
        let old: HashMap<PathBuf, Option<Detail>> = self
            .entries
            .drain(..)
            .map(|e| (e.asset.path, e.detail))
            .collect();
        let assets = series_assets::list(&t.dir);
        let mut todo = Vec::new();
        for asset in assets {
            let detail = old.get(&asset.path).cloned().flatten();
            if detail.is_none() {
                todo.push(asset.clone());
            }
            self.entries.push(Entry {
                image: ImageRef::of(asset.path.clone()),
                asset,
                detail,
            });
        }
        if let Ok(list) = self.store.list() {
            self.logos = [LogoKind::Series, LogoKind::Game]
                .into_iter()
                .map(|k| (k, logos::path(&list, &t.id, k).map(ImageRef::of)))
                .collect();
        }
        if !todo.is_empty() {
            let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
            std::thread::spawn(move || {
                for a in todo {
                    let d = series_assets::describe(&a);
                    let _ = tx.send(Msg::Detail(a.path, d));
                    ctx.request_repaint();
                }
            });
        }
    }

    fn drain(&mut self) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Detail(path, d) => {
                    if let Some(e) = self.entries.iter_mut().find(|e| e.asset.path == path) {
                        e.detail = Some(d);
                    }
                }
                Msg::Picked(paths) => {
                    self.picker_open = false;
                    for p in paths {
                        self.add_file(&p);
                    }
                }
                Msg::SystemFonts(f) => self.system_fonts = Some(f),
            }
        }
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.out.toasts.push((text.into(), error));
    }

    /// Adds one file to the series and selects it.
    pub fn add_file(&mut self, src: &Path) {
        let Some(t) = &self.target else {
            self.toast("Open a project from a series to add assets", true);
            return;
        };
        match series_assets::add(&t.dir, src) {
            Ok(a) => self.added(a),
            Err(e) => self.toast(e.to_string(), true),
        }
    }

    fn added(&mut self, a: SeriesAsset) {
        self.toast(format!("Added {} to {}", a.name, a.kind.title()), false);
        self.selected = Some(Sel::Asset(a.kind, a.name));
        self.refresh();
    }

    fn pick_files(&mut self) {
        if self.picker_open {
            return;
        }
        self.picker_open = true;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Add series assets")
                .pick_files()
                .unwrap_or_default();
            let _ = tx.send(Msg::Picked(picked));
            ctx.request_repaint();
        });
    }

    fn remove(&mut self, kind: AssetKind, name: &str) {
        let Some(t) = &self.target else { return };
        match series_assets::remove(&t.dir, kind, name) {
            Ok(_) => {
                self.toast(format!("Removed {name}"), false);
                self.selected = None;
                self.refresh();
            }
            Err(e) => self.toast(e.to_string(), true),
        }
    }

    fn set_logo(&mut self, kind: LogoKind, asset: &SeriesAsset) {
        let Some(t) = &self.target else { return };
        let id = t.id.clone();
        let result = self
            .store
            .list()
            .and_then(|mut list| logos::attach(&mut list, &id, kind, &asset.path));
        match result {
            Ok(_) => {
                self.toast(
                    format!("{} is now the {} logo", asset.name, kind.stem()),
                    false,
                );
                self.refresh();
            }
            Err(e) => self.toast(e.to_string(), true),
        }
    }

    /// Gives egui the font file so the cell can draw its name in it. `None`
    /// until egui has it (the family is known from the next pass on).
    fn font_family(&mut self, asset: &SeriesAsset) -> Option<FontFamily> {
        let name = match self.fonts.get(&asset.path) {
            Some(n) => n.clone(),
            None => {
                let n = (asset.bytes <= MAX_PREVIEW_FONT)
                    .then(|| std::fs::read(&asset.path).ok())
                    .flatten()
                    .filter(|b| series_assets::font_names(b).is_some())
                    .map(|bytes| {
                        let name = format!("series-asset:{}", asset.path.display());
                        self.ctx.add_font(egui::epaint::text::FontInsert::new(
                            &name,
                            FontData::from_owned(bytes),
                            vec![egui::epaint::text::InsertFontFamily {
                                family: FontFamily::Name(name.clone().into()),
                                priority: egui::epaint::text::FontPriority::Highest,
                            }],
                        ));
                        name
                    });
                self.fonts.insert(asset.path.clone(), n.clone());
                n
            }
        }?;
        let family = FontFamily::Name(name.into());
        let known = self
            .ctx
            .fonts(|f| f.definitions().families.contains_key(&family));
        known.then_some(family)
    }

    // ----- drawing -----

    /// Contents of the Assets tab.
    pub fn panel(&mut self, ui: &mut Ui) {
        self.panel_rect = Some(ui.max_rect());
        self.textures.poll();
        self.drain();
        let Some(name) = self.target.as_ref().map(|t| t.name.clone()) else {
            ui.label(
                RichText::new(
                    "Open a project from a series to use its assets: logos, fonts, \
                     images, music and intro clips shared by every episode.",
                )
                .color(theme::TEXT_MUTED),
            );
            return;
        };
        ui.horizontal_wrapped(|ui| {
            if widgets::button(ui, "Add…").clicked() {
                self.pick_files();
            }
            if widgets::button(ui, "Thumbnail layout").clicked() {
                self.out.edit_layout = self.target.as_ref().map(|t| t.id.clone());
            }
            if widgets::button(ui, "Add system font…").clicked() {
                self.system_open = !self.system_open;
                if self.system_open && !self.system_font_ask() {
                    self.system_open = false;
                }
            }
            if self.picker_open {
                ui.spinner();
            }
        });
        ui.label(
            RichText::new(format!("{name} · drop files here"))
                .text_style(theme::label_style())
                .color(theme::TEXT_MUTED),
        );
        ui.add_space(theme::SP_8);
        if self.system_open {
            self.system_font_picker(ui);
        }
        self.confirm_row(ui);
        self.action_row(ui);

        egui::ScrollArea::vertical()
            .id_salt("series_assets")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::section_header(ui, "Logos");
                ui.add_space(theme::SP_4);
                self.logo_cells(ui);
                for kind in AssetKind::ALL {
                    ui.add_space(theme::SP_12);
                    widgets::section_header(ui, kind.title());
                    ui.add_space(theme::SP_4);
                    self.kind_cells(ui, kind);
                }
            });
        self.drag_ghost(ui);
    }

    /// Starts the `fc-list` read once. Returns whether the picker can open.
    fn system_font_ask(&mut self) -> bool {
        if !self.system_fonts_asked {
            self.system_fonts_asked = true;
            let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(Msg::SystemFonts(series_assets::system_fonts()));
                ctx.request_repaint();
            });
        }
        true
    }

    fn system_font_picker(&mut self, ui: &mut Ui) {
        let mut chosen: Option<SystemFont> = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(&mut self.system_filter)
                    .hint_text("Filter installed fonts")
                    .desired_width(f32::INFINITY),
            );
            match &self.system_fonts {
                None => {
                    ui.label(RichText::new("Reading installed fonts…").color(theme::TEXT_MUTED));
                }
                Some(fonts) if fonts.is_empty() => {
                    ui.label(
                        RichText::new("No installed fonts found (is fontconfig installed?)")
                            .color(theme::TEXT_MUTED),
                    );
                }
                Some(fonts) => {
                    let f = self.system_filter.trim().to_lowercase();
                    egui::ScrollArea::vertical()
                        .id_salt("system_fonts")
                        .max_height(140.0)
                        .show(ui, |ui| {
                            let shown = fonts
                                .iter()
                                .filter(|s| {
                                    f.is_empty()
                                        || format!("{} {}", s.family, s.style)
                                            .to_lowercase()
                                            .contains(&f)
                                })
                                .take(SYSTEM_FONT_ROWS);
                            for s in shown {
                                let label = format!("{} {}", s.family, s.style);
                                if ui.selectable_label(false, label.trim()).clicked() {
                                    chosen = Some(s.clone());
                                }
                            }
                        });
                }
            }
        });
        ui.add_space(theme::SP_8);
        if let Some(font) = chosen {
            let Some(t) = &self.target else { return };
            match series_assets::add_system_font(&t.dir, &font) {
                Ok(a) => {
                    self.system_open = false;
                    self.added(a);
                }
                Err(e) => self.toast(e.to_string(), true),
            }
        }
    }

    fn confirm_row(&mut self, ui: &mut Ui) {
        let Some((kind, name)) = self.confirm_remove.clone() else {
            return;
        };
        let used = self
            .target
            .as_ref()
            .map(|t| series_assets::used_by(&t.dir, kind, &name))
            .unwrap_or_default();
        let mut decided = None;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            let mut text = format!("Remove {name} from the series? The file is deleted.");
            if !used.is_empty() {
                text.push_str(&format!(" It is used by {}.", used.join(", ")));
            }
            ui.label(RichText::new(text).color(theme::TEXT));
            ui.horizontal(|ui| {
                if widgets::button(ui, "Remove").clicked() {
                    decided = Some(true);
                }
                if widgets::button(ui, "Cancel").clicked() {
                    decided = Some(false);
                }
            });
        });
        ui.add_space(theme::SP_8);
        match decided {
            Some(true) => {
                self.confirm_remove = None;
                self.remove(kind, &name);
            }
            Some(false) => self.confirm_remove = None,
            None => {}
        }
    }

    /// Buttons for the selected cell.
    fn action_row(&mut self, ui: &mut Ui) {
        let Some(sel) = self.selected.clone() else {
            return;
        };
        let asset = match &sel {
            Sel::Asset(kind, name) => self
                .entries
                .iter()
                .find(|e| e.asset.kind == *kind && e.asset.name == *name)
                .map(|e| e.asset.clone()),
            Sel::Logo(_) => None,
        };
        let reveal_target = match (&sel, &asset) {
            (_, Some(a)) => a.path.parent().map(Path::to_path_buf),
            (Sel::Logo(_), None) => self.target.as_ref().map(|t| t.dir.join(logos::LOGOS_DIR)),
            _ => None,
        };
        let mut reveal = false;
        let mut remove = false;
        let mut logo = None;
        ui.horizontal_wrapped(|ui| {
            let title = match &sel {
                Sel::Asset(_, n) => n.clone(),
                Sel::Logo(k) => format!("{} logo", k.stem()),
            };
            ui.label(RichText::new(title).color(theme::TEXT));
            if widgets::button(ui, "Reveal in folder").clicked() {
                reveal = true;
            }
            if let Some(a) = &asset {
                if a.kind == AssetKind::Image {
                    if widgets::button(ui, "Set as series logo").clicked() {
                        logo = Some(LogoKind::Series);
                    }
                    if widgets::button(ui, "Set as game logo").clicked() {
                        logo = Some(LogoKind::Game);
                    }
                }
                if widgets::button(ui, "Remove…").clicked() {
                    remove = true;
                }
            }
        });
        ui.add_space(theme::SP_8);
        if reveal {
            self.out.reveal = reveal_target;
        }
        if remove && let Some(a) = &asset {
            self.confirm_remove = Some((a.kind, a.name.clone()));
        }
        if let (Some(k), Some(a)) = (logo, &asset) {
            self.set_logo(k, a);
        }
    }

    fn logo_cells(&mut self, ui: &mut Ui) {
        let logos = self.logos.clone();
        ui.horizontal_wrapped(|ui| {
            for (kind, image) in &logos {
                let sel = Sel::Logo(*kind);
                let label = match image {
                    Some(_) => format!("{} logo", kind.stem()),
                    None => format!("{} logo, not set", kind.stem()),
                };
                let tex = image.as_ref().and_then(|i| self.textures.get(i));
                let selected = self.selected.as_ref() == Some(&sel);
                let resp = cell(ui, &label, selected, Sense::click(), |p, pic| {
                    match &tex {
                        Some(t) => paint_picture(p, pic, t),
                        None => muted_text(p, pic, if image.is_some() { "…" } else { "none" }),
                    }
                    kind.stem().to_owned()
                });
                if resp.clicked() {
                    self.selected = Some(sel);
                }
            }
        });
    }

    fn kind_cells(&mut self, ui: &mut Ui, kind: AssetKind) {
        let ids: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.asset.kind == kind)
            .map(|(i, _)| i)
            .collect();
        if ids.is_empty() {
            ui.label(RichText::new("None yet").color(theme::TEXT_MUTED));
            return;
        }
        ui.horizontal_wrapped(|ui| {
            for i in ids {
                let asset = self.entries[i].asset.clone();
                let detail = self.entries[i].detail.clone();
                let image = self.entries[i].image.clone();
                let sel = Sel::Asset(kind, asset.name.clone());
                let selected = self.selected.as_ref() == Some(&sel);
                let family = (kind == AssetKind::Font)
                    .then(|| self.font_family(&asset))
                    .flatten();
                let tex = (kind == AssetKind::Image)
                    .then(|| self.textures.get(&image))
                    .flatten();
                let draggable = matches!(kind, AssetKind::Audio | AssetKind::Video);
                let sense = if draggable {
                    Sense::click_and_drag()
                } else {
                    Sense::click()
                };
                let label = format!("Asset {}", asset.name);
                let resp = cell(ui, &label, selected, sense, |p, pic| {
                    paint_body(p, pic, kind, &detail, tex.as_ref(), family.clone());
                    asset.name.clone()
                });
                if resp.clicked() {
                    self.selected = Some(sel);
                }
                if draggable && resp.drag_started() {
                    egui::DragAndDrop::set_payload(ui.ctx(), AssetDrag(asset.path.clone()));
                }
            }
        });
    }

    /// While an asset is dragged, a small label follows the pointer, and a
    /// release outside the panel imports the file.
    fn drag_ghost(&mut self, ui: &Ui) {
        let ctx = ui.ctx();
        let Some(drag) = egui::DragAndDrop::payload::<AssetDrag>(ctx) else {
            return;
        };
        let name = drag
            .0
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(pos) = ctx.pointer_latest_pos() else {
            return;
        };
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            egui::Id::unique("asset_drag_ghost"),
        ));
        let text = format!("Drop on the timeline to import {name}");
        let galley = painter.layout_no_wrap(text, FontId::proportional(12.0), theme::TEXT);
        let rect = Rect::from_min_size(pos + vec2(14.0, 14.0), galley.size() + vec2(12.0, 8.0));
        painter.rect_filled(rect, theme::R_SMALL, theme::SURFACE_3);
        painter.galley(rect.min + vec2(6.0, 4.0), galley, theme::TEXT);
        ctx.request_repaint();
    }

    /// A drag released on the timeline, without the pointer.
    #[cfg(test)]
    pub fn import_for_test(&mut self, path: &Path) {
        self.out.import.push(path.to_path_buf());
    }

    /// Call once per frame from the app: a released drag outside the panel
    /// imports the dragged file.
    pub fn finish_drag(&mut self, ctx: &egui::Context) {
        let Some(drag) = egui::DragAndDrop::payload::<AssetDrag>(ctx) else {
            return;
        };
        if !ctx.input(|i| i.pointer.any_released()) {
            return;
        }
        let over_panel = ctx
            .pointer_latest_pos()
            .zip(self.panel_rect)
            .is_some_and(|(p, r)| r.contains(p));
        if !over_panel {
            self.out.import.push(drag.0.clone());
        }
    }
}

/// One grid cell: a picture area and a name under it. `body` paints the
/// picture and returns the name text.
fn cell(
    ui: &mut Ui,
    label: &str,
    selected: bool,
    sense: Sense,
    body: impl FnOnce(&egui::Painter, Rect) -> String,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(CELL_W, PIC_H + 20.0), sense);
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
    let p = ui.painter_at(rect);
    let fill = if resp.hovered() {
        theme::SURFACE_3
    } else {
        theme::SURFACE_2
    };
    p.rect_filled(rect, theme::R_SMALL, fill);
    let stroke = if selected {
        Stroke::new(2.0, theme::ACCENT)
    } else {
        Stroke::new(1.0, theme::BORDER)
    };
    p.rect_stroke(rect, theme::R_SMALL, stroke, egui::StrokeKind::Inside);
    let pic = Rect::from_min_size(rect.min + vec2(2.0, 2.0), vec2(CELL_W - 4.0, PIC_H));
    let name = body(&p, pic);
    let galley = p.layout(
        name,
        FontId::proportional(theme::LABEL_PX),
        theme::TEXT,
        CELL_W - 6.0,
    );
    let pos = egui::pos2(rect.min.x + 3.0, rect.max.y - 18.0);
    // One line only; the rest is clipped by the cell.
    p.with_clip_rect(Rect::from_min_size(pos, vec2(CELL_W - 6.0, 16.0)))
        .galley(pos, galley, theme::TEXT);
    resp
}

fn paint_picture(p: &egui::Painter, area: Rect, tex: &egui::TextureHandle) {
    let size = tex.size_vec2();
    let scale = (area.width() / size.x).min(area.height() / size.y);
    let rect = Rect::from_center_size(area.center(), size * scale);
    p.image(
        tex.id(),
        rect,
        Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

fn muted_text(p: &egui::Painter, area: Rect, text: &str) {
    p.text(
        area.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(theme::LABEL_PX),
        theme::TEXT_MUTED,
    );
}

fn paint_body(
    p: &egui::Painter,
    area: Rect,
    kind: AssetKind,
    detail: &Option<Detail>,
    tex: Option<&egui::TextureHandle>,
    family: Option<FontFamily>,
) {
    match kind {
        AssetKind::Image => match tex {
            Some(t) => paint_picture(p, area, t),
            None => muted_text(p, area, "…"),
        },
        AssetKind::Font => match (family, detail) {
            (Some(f), _) => {
                p.text(
                    area.center(),
                    Align2::CENTER_CENTER,
                    "Aa Bb",
                    FontId::new(22.0, f),
                    theme::TEXT,
                );
            }
            (None, Some(Detail::Font { family, .. })) => muted_text(p, area, family),
            (None, Some(_)) => muted_text(p, area, "unreadable"),
            (None, None) => muted_text(p, area, "…"),
        },
        AssetKind::Audio | AssetKind::Video => {
            let icon = if kind == AssetKind::Audio {
                "♪"
            } else {
                "▶"
            };
            p.text(
                area.center() - vec2(0.0, 8.0),
                Align2::CENTER_CENTER,
                icon,
                FontId::proportional(18.0),
                theme::TEXT,
            );
            let dur = match detail {
                Some(Detail::Media { duration }) => duration_text(duration.0),
                Some(_) => "unreadable".into(),
                None => "…".into(),
            };
            p.text(
                area.center() + vec2(0.0, 14.0),
                Align2::CENTER_CENTER,
                dur,
                FontId::proportional(theme::LABEL_PX),
                theme::TEXT_MUTED,
            );
        }
    }
}

/// `3:07` or `1:02:05`.
pub fn duration_text(ns: i64) -> String {
    let s = (ns.max(0) + 500_000_000) / 1_000_000_000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}
