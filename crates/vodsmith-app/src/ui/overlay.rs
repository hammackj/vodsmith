//! Image overlays in the editor.
//!
//! - **Add**: "Edit > Add image overlay..." opens a window with the three
//!   presets (watermark, corner card, subscribe card), an image from the
//!   episode's series assets (or a file path), a corner, a start and a
//!   length. One `AddOverlay` (in a `Batch` with an `AddTrack` when no
//!   overlay track is free), so one undo step.
//! - **Place on the preview**: with an image overlay selected and the
//!   playhead inside it, its box is drawn over the preview. Dragging the
//!   body moves it; the corner handle scales it (the picture keeps its
//!   shape). One drag is one `EditOverlay`; with position keys, every key
//!   moves (or scales) with the box, so an animated card keeps its motion.
//! - **Edit**: double-click the clip: opacity, size, position and fades.
//!
//! Pointer handling is in [`overlay`] and [`OverlayState`]; what the pointer
//! did leaves as [`OverlayEvent`]s and [`event_command`] turns them into
//! commands, so the logic is plain functions the tests call.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use egui::{Context, DragValue, Rect, Sense, Stroke, Ui, pos2, vec2};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{ClipContent, ClipId, OverlayKey, OverlayPlace, Project};
use vodsmith_core::overlay::{
    self, CARD_SLIDE, CARD_WIDTH, MARGIN, WATERMARK_WIDTH, anchor_at, anchor_xy, card_at, watermark,
};
use vodsmith_core::thumblayout::Anchor;
use vodsmith_core::time::{Ns, Range};
use vodsmith_media::series_assets::{self, AssetKind, Detail, SeriesAsset};

use super::{theme, widgets};

/// `x y w h`, fractions of the frame.
pub type Rect4 = [f64; 4];

const HANDLE: f32 = 12.0;
/// Smallest width of an overlay a drag may make.
const MIN_W: f64 = 0.03;
/// How long a card lasts when the form does not say.
const CARD_SECS: f64 = 6.0;

// --- What the preview shows -------------------------------------------------

/// The selected overlay at the playhead.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub clip: ClipId,
    /// Where the picture is at the playhead.
    pub rect: Rect4,
    /// Width over height of the picture.
    pub aspect: f64,
    /// The overlay has position keys.
    pub keyed: bool,
    /// Width over height of the project's frame.
    pub frame_aspect: f64,
}

/// Height of an overlay of width `w` as a fraction of the frame height.
pub fn height_of(w: f64, aspect: f64, frame_aspect: f64) -> f64 {
    w * frame_aspect / aspect.max(1e-6)
}

/// The view of the single selected image overlay, if the playhead is inside
/// it. `aspects` caches picture shapes by path.
pub fn view(
    project: &Project,
    selected: Option<ClipId>,
    playhead: Ns,
    aspects: &mut Aspects,
) -> Option<View> {
    let c = project.clip(selected?)?;
    let ClipContent::Image {
        image, place, keys, ..
    } = &c.content
    else {
        return None;
    };
    if playhead < c.timeline_start || playhead >= c.timeline_end() {
        return None;
    }
    let aspect = aspects.get(image);
    let p = place.at(keys, playhead - c.timeline_start);
    let frame_aspect = f64::from(project.settings.width) / f64::from(project.settings.height);
    Some(View {
        clip: c.id,
        rect: [p.x, p.y, p.w, height_of(p.w, aspect, frame_aspect)],
        aspect,
        keyed: !keys.is_empty(),
        frame_aspect,
    })
}

/// Picture shapes (width over height) by file path, read once.
#[derive(Default)]
pub struct Aspects(HashMap<String, f64>);

impl Aspects {
    pub fn get(&mut self, path: &str) -> f64 {
        *self
            .0
            .entry(path.to_string())
            .or_insert_with(|| match image_size(Path::new(path)) {
                Some((w, h)) => f64::from(w) / f64::from(h),
                None => 1.0,
            })
    }
}

/// Pixel size of a picture file.
pub fn image_size(path: &Path) -> Option<(u32, u32)> {
    let probe = SeriesAsset {
        kind: AssetKind::Image,
        name: String::new(),
        path: path.to_path_buf(),
        bytes: 0,
    };
    match series_assets::describe(&probe) {
        Detail::Image { width, height } if width > 0 && height > 0 => Some((width, height)),
        _ => None,
    }
}

// --- Pointer state and events -----------------------------------------------

/// What the user did on the preview.
#[derive(Clone, Debug, PartialEq)]
pub enum OverlayEvent {
    /// The box was dragged or scaled: the overlay, its box when the drag
    /// started and when it ended.
    Placed {
        clip: ClipId,
        from: Rect4,
        to: Rect4,
    },
}

struct Drag {
    scale: bool,
    from: Rect4,
    /// Pointer travel since the press, fractions of the frame.
    delta: (f64, f64),
}

/// `r` moved by `(dx, dy)`, or (`scale`) widened by `dx` with the height
/// following the picture's shape. Stays inside the frame.
pub fn drag_rect(scale: bool, r: Rect4, dx: f64, dy: f64, aspect: f64, frame_aspect: f64) -> Rect4 {
    let [x, y, w, h] = r;
    if scale {
        // The corner moves with the pointer: take the larger of the two
        // travels, as a fraction of the width.
        let by_y = dy * aspect / frame_aspect;
        let nw = (w + if dx.abs() >= by_y.abs() { dx } else { by_y }).clamp(MIN_W, 1.0 - x);
        let nh = height_of(nw, aspect, frame_aspect);
        // Keep the bottom inside the frame too.
        if y + nh > 1.0 {
            let nw = ((1.0 - y) * aspect / frame_aspect).max(MIN_W);
            return [x, y, nw, height_of(nw, aspect, frame_aspect)];
        }
        [x, y, nw, nh]
    } else {
        [
            (x + dx).clamp(0.0, (1.0 - w).max(0.0)),
            (y + dy).clamp(0.0, (1.0 - h).max(0.0)),
            w,
            h,
        ]
    }
}

/// How near (preview points) an edge or the centre must come to a guide
/// line to snap to it.
const SNAP_PT: f64 = 8.0;

/// `r` moved so its nearest edge or centre meets a guide line within `tol`
/// (fractions of the frame, x and y): the frame's edges at the margin and
/// its centre lines, as the thumbnail editor snaps. Returns the rectangle
/// and the x and y lines it met. Hold Alt to drag without it.
pub fn snap_rect(
    r: Rect4,
    frame_aspect: f64,
    tol: (f64, f64),
) -> (Rect4, Option<f64>, Option<f64>) {
    fn axis(at: f64, len: f64, lines: [f64; 3], tol: f64) -> Option<(f64, f64)> {
        let mut best: Option<(f64, f64)> = None;
        for e in [at, at + len / 2.0, at + len] {
            for l in lines {
                let d = l - e;
                if d.abs() <= tol && best.is_none_or(|(b, _)| d.abs() < b.abs()) {
                    best = Some((d, l));
                }
            }
        }
        best
    }
    let my = MARGIN * frame_aspect;
    let [x, y, w, h] = r;
    let sx = axis(x, w, [MARGIN, 0.5, 1.0 - MARGIN], tol.0);
    let sy = axis(y, h, [my, 0.5, 1.0 - my], tol.1);
    (
        [
            x + sx.map_or(0.0, |s| s.0),
            y + sy.map_or(0.0, |s| s.0),
            w,
            h,
        ],
        sx.map(|s| s.1),
        sy.map(|s| s.1),
    )
}

/// Pointer state and the add window, and where things were drawn (the UI
/// tests aim at these).
#[derive(Default)]
pub struct OverlayState {
    drag: Option<Drag>,
    pub events: Vec<OverlayEvent>,
    pub aspects: Aspects,
    pub box_rect: Option<Rect>,
    pub handle_rect: Option<Rect>,
    /// The add window, when open.
    pub form: Option<Form>,
    /// The edit popover, when open.
    pub editing: Option<ClipId>,
}

/// Draws the selected overlay's box over the preview and reads the drags.
pub fn overlay(ui: &mut Ui, frame: Rect, v: &View, state: &mut OverlayState) {
    let frame_aspect = v.frame_aspect;
    state.box_rect = None;
    state.handle_rect = None;
    let snap = !ui.input(|i| i.modifiers.alt);
    let tol = (
        SNAP_PT / f64::from(frame.width().max(1.0)),
        SNAP_PT / f64::from(frame.height().max(1.0)),
    );
    // Where a drag puts the box, snapped while moving.
    let placed = |d: &Drag| {
        let r = drag_rect(
            d.scale,
            d.from,
            d.delta.0,
            d.delta.1,
            v.aspect,
            frame_aspect,
        );
        if d.scale || !snap {
            (r, None, None)
        } else {
            snap_rect(r, frame_aspect, tol)
        }
    };
    let (live, guide_x, guide_y) = state.drag.as_ref().map_or((v.rect, None, None), placed);
    let stroke = Stroke::new(1.0, theme::ACCENT);
    if let Some(gx) = guide_x {
        let x = frame.left() + frame.width() * gx as f32;
        ui.painter().vline(x, frame.top()..=frame.bottom(), stroke);
    }
    if let Some(gy) = guide_y {
        let y = frame.top() + frame.height() * gy as f32;
        ui.painter().hline(frame.left()..=frame.right(), y, stroke);
    }
    let r = Rect::from_min_size(
        pos2(
            frame.left() + frame.width() * live[0] as f32,
            frame.top() + frame.height() * live[1] as f32,
        ),
        vec2(
            frame.width() * live[2] as f32,
            frame.height() * live[3] as f32,
        ),
    )
    .intersect(frame);
    if r.width() <= 1.0 || r.height() <= 1.0 {
        return;
    }
    state.box_rect = Some(r);
    ui.painter()
        .rect_filled(r, 0, theme::ACCENT.gamma_multiply(0.12));
    ui.painter().rect_stroke(
        r,
        0,
        Stroke::new(2.0, theme::ACCENT),
        egui::StrokeKind::Inside,
    );
    let corner = Rect::from_center_size(r.right_bottom(), vec2(HANDLE, HANDLE));
    let corner = corner.intersect(frame.expand(HANDLE));
    state.handle_rect = Some(corner);
    for (scale, hit) in [(false, r.shrink(HANDLE / 2.0)), (true, corner)] {
        if hit.width() <= 0.0 || hit.height() <= 0.0 {
            continue;
        }
        let id = ui.make_persistent_id(("overlay_handle", scale));
        let resp = ui.interact(hit, id, Sense::drag());
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(if scale {
                egui::CursorIcon::ResizeNwSe
            } else {
                egui::CursorIcon::Grab
            });
        }
        if resp.drag_started() {
            state.drag = Some(Drag {
                scale,
                from: v.rect,
                delta: (0.0, 0.0),
            });
        }
        if resp.dragged()
            && let Some(d) = state.drag.as_mut()
            && d.scale == scale
        {
            let dd = resp.drag_delta();
            d.delta.0 += f64::from(dd.x / frame.width().max(1.0));
            d.delta.1 += f64::from(dd.y / frame.height().max(1.0));
        }
        if resp.drag_stopped()
            && let Some(d) = state.drag.take()
        {
            state.events.push(OverlayEvent::Placed {
                clip: v.clip,
                from: d.from,
                to: placed(&d).0,
            });
        }
        if scale {
            ui.painter()
                .rect_filled(hit.shrink(HANDLE * 0.2), 1, theme::ACCENT);
        }
    }
}

/// The command for a drag: the place moves by the box's travel and every
/// key with it; a scale also scales the keys' widths.
pub fn event_command(project: &Project, ev: &OverlayEvent) -> Option<EditCommand> {
    let OverlayEvent::Placed { clip, from, to } = ev;
    let ClipContent::Image { place, keys, .. } = &project.clip(*clip)?.content else {
        return None;
    };
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let k = if from[2] > 0.0 { to[2] / from[2] } else { 1.0 };
    let new_place = OverlayPlace {
        x: place.x + dx,
        y: place.y + dy,
        w: (place.w * k).clamp(0.01, 2.0),
        ..*place
    };
    let new_keys: Vec<OverlayKey> = keys
        .iter()
        .map(|key| OverlayKey {
            at: key.at,
            x: key.x + dx,
            y: key.y + dy,
            w: (key.w * k).clamp(0.01, 2.0),
        })
        .collect();
    let same = |a: f64, b: f64| (a - b).abs() < 1e-6;
    if same(new_place.x, place.x)
        && same(new_place.y, place.y)
        && same(new_place.w, place.w)
        && new_keys == *keys
    {
        return None;
    }
    Some(EditCommand::EditOverlay {
        clip: *clip,
        image: None,
        place: Some(new_place),
        keys: (!keys.is_empty()).then_some(new_keys),
    })
}

// --- The add window -----------------------------------------------------------

/// Which preset the window places.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Watermark,
    CornerCard,
    SubscribeCard,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::Watermark, Preset::CornerCard, Preset::SubscribeCard];

    pub fn label(self) -> &'static str {
        match self {
            Preset::Watermark => "Watermark",
            Preset::CornerCard => "Corner card",
            Preset::SubscribeCard => "Subscribe card",
        }
    }

    fn anchor(self) -> Anchor {
        match self {
            Preset::Watermark => Anchor::TopRight,
            Preset::CornerCard | Preset::SubscribeCard => Anchor::BottomRight,
        }
    }

    fn width(self) -> f64 {
        match self {
            Preset::Watermark => WATERMARK_WIDTH,
            Preset::CornerCard => CARD_WIDTH,
            Preset::SubscribeCard => 0.25,
        }
    }
}

/// The add window's fields.
pub struct Form {
    pub preset: Preset,
    /// The episode's series image assets: name and file.
    pub assets: Vec<(String, PathBuf)>,
    /// Index into `assets`, or none to use `path`.
    pub asset: Option<usize>,
    /// A file path typed or picked, used when no asset is chosen.
    pub path: String,
    /// Where it sits: one of the nine points of the position grid.
    pub anchor: Anchor,
    /// Seconds from the timeline start.
    pub start: f64,
    /// Seconds; ignored for a watermark that covers the episode.
    pub length: f64,
    /// A watermark lasts for the whole episode.
    pub whole: bool,
    pub slide: f64,
    pub error: Option<String>,
}

impl Form {
    /// A window for the episode, with its series images and the playhead.
    pub fn new(assets: Vec<(String, PathBuf)>, playhead: Ns) -> Form {
        let preset = Preset::Watermark;
        Form {
            preset,
            asset: (!assets.is_empty()).then_some(0),
            assets,
            path: String::new(),
            anchor: preset.anchor(),
            start: playhead.0 as f64 / 1e9,
            length: CARD_SECS,
            whole: true,
            slide: CARD_SLIDE.0 as f64 / 1e9,
            error: None,
        }
    }

    fn set_preset(&mut self, p: Preset) {
        if self.preset != p {
            self.preset = p;
            self.anchor = p.anchor();
        }
    }

    /// The picture's path as chosen.
    pub fn image(&self) -> Option<PathBuf> {
        match self.asset {
            Some(i) => self.assets.get(i).map(|(_, p)| p.clone()),
            None => {
                let t = self.path.trim();
                (!t.is_empty()).then(|| PathBuf::from(t))
            }
        }
    }
}

fn ns(secs: f64) -> Ns {
    Ns((secs * 1e9).round() as i64)
}

/// The command the window's fields mean for `project`; the error is a line
/// for the window.
pub fn form_command(project: &Project, f: &Form) -> Result<EditCommand, String> {
    let path = f.image().ok_or("Choose an image or give a file path.")?;
    if !path.is_file() {
        return Err(format!("{} does not exist.", path.display()));
    }
    let (iw, ih) = image_size(&path).ok_or_else(|| {
        format!(
            "{} is not a readable PNG, JPEG or WebP picture.",
            path.display()
        )
    })?;
    let aspect = f64::from(iw) / f64::from(ih);
    let frame_aspect = f64::from(project.settings.width) / f64::from(project.settings.height);
    let whole = f.preset == Preset::Watermark && f.whole;
    let start = if whole {
        Ns::ZERO
    } else {
        ns(f.start.max(0.0))
    };
    let end = if whole {
        project.timeline_duration()
    } else {
        start + ns(f.length)
    };
    if end <= start {
        return Err(if whole {
            "The timeline is empty: there is nothing to cover.".to_string()
        } else {
            "The length must be above zero.".to_string()
        });
    }
    let width = f.preset.width();
    let preset = match f.preset {
        Preset::Watermark => {
            let mut w = watermark(overlay::Corner::TopRight, aspect, frame_aspect);
            // The default width follows the preset; keep it in one place.
            w.place.w = width;
            let (x, y) = anchor_xy(f.anchor, width, aspect, frame_aspect);
            w.place.x = x;
            w.place.y = y;
            w
        }
        Preset::CornerCard | Preset::SubscribeCard => card_at(
            f.anchor,
            width,
            end - start,
            ns(f.slide),
            aspect,
            frame_aspect,
        ),
    };
    Ok(overlay::add_command(
        project,
        None,
        Range::new(start, end),
        path.to_string_lossy().into_owned(),
        preset.place,
        preset.keys,
    ))
}

impl OverlayState {
    /// Shows the add window; the command to run when "Add" is pressed.
    pub fn show_form(
        &mut self,
        ctx: &Context,
        project: &Project,
        pick_file: &mut dyn FnMut() -> Option<PathBuf>,
    ) -> Option<EditCommand> {
        let form = self.form.as_mut()?;
        let mut open = true;
        let mut add = false;
        let mut cancel = false;
        egui::Window::new("Add image overlay")
            .id(egui::Id::NULL.with("add_overlay_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(340.0);
                egui::Grid::new("add_overlay_grid")
                    .num_columns(2)
                    .spacing([theme::SP_12, theme::SP_8])
                    .show(ui, |ui| {
                        ui.label("Preset");
                        let mut preset = form.preset;
                        egui::ComboBox::from_id_salt("overlay_preset")
                            .selected_text(preset.label())
                            .show_ui(ui, |ui| {
                                for p in Preset::ALL {
                                    ui.selectable_value(&mut preset, p, p.label());
                                }
                            });
                        form.set_preset(preset);
                        ui.end_row();

                        ui.label("Image");
                        ui.vertical(|ui| {
                            let shown = form
                                .asset
                                .and_then(|i| form.assets.get(i))
                                .map_or("A file...".to_string(), |(n, _)| n.clone());
                            egui::ComboBox::from_id_salt("overlay_image")
                                .selected_text(shown)
                                .show_ui(ui, |ui| {
                                    for (i, (name, _)) in form.assets.iter().enumerate() {
                                        ui.selectable_value(&mut form.asset, Some(i), name);
                                    }
                                    ui.selectable_value(&mut form.asset, None, "A file...");
                                });
                            if form.asset.is_none() {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut form.path)
                                            .hint_text("/path/to/picture.png")
                                            .desired_width(190.0),
                                    );
                                    if widgets::button(ui, "Browse").clicked()
                                        && let Some(p) = pick_file()
                                    {
                                        form.path = p.to_string_lossy().into_owned();
                                    }
                                });
                            }
                        });
                        ui.end_row();

                        ui.label("Position");
                        if let Some(a) = widgets::anchor_grid(
                            ui,
                            "overlay_form_anchor",
                            "Position",
                            Some(form.anchor),
                        ) {
                            form.anchor = a;
                        }
                        ui.end_row();

                        if form.preset == Preset::Watermark {
                            ui.label("Length");
                            ui.checkbox(&mut form.whole, "The whole episode");
                            ui.end_row();
                        }
                        if !(form.preset == Preset::Watermark && form.whole) {
                            ui.label("Start");
                            ui.add(
                                DragValue::new(&mut form.start)
                                    .range(0.0..=100_000.0)
                                    .speed(0.1)
                                    .suffix(" s"),
                            );
                            ui.end_row();
                            ui.label("Length");
                            ui.add(
                                DragValue::new(&mut form.length)
                                    .range(0.1..=100_000.0)
                                    .speed(0.1)
                                    .suffix(" s"),
                            );
                            ui.end_row();
                        }
                        if form.preset != Preset::Watermark {
                            ui.label("Slide");
                            ui.add(
                                DragValue::new(&mut form.slide)
                                    .range(0.0..=10.0)
                                    .speed(0.05)
                                    .suffix(" s"),
                            )
                            .on_hover_text("How long the card takes to slide in, and to slide out");
                            ui.end_row();
                        }
                    });
                if let Some(e) = &form.error {
                    ui.add_space(theme::SP_4);
                    ui.colored_label(theme::EV_DEATH, e);
                }
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    add = widgets::button(ui, "Add").clicked();
                    cancel = widgets::button(ui, "Cancel").clicked();
                });
            });
        let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if !open || cancel || escape {
            self.form = None;
            return None;
        }
        if add {
            match form_command(project, form) {
                Ok(cmd) => {
                    self.form = None;
                    return Some(cmd);
                }
                Err(e) => form.error = Some(e),
            }
        }
        None
    }
}

/// A value box was released, left, or set from outside (a screen reader):
/// time to turn it into a command.
fn committed(r: &egui::Response) -> bool {
    r.drag_stopped() || r.lost_focus() || (r.changed() && !r.dragged() && !r.has_focus())
}

// --- The edit popover ---------------------------------------------------------

impl OverlayState {
    /// Shows the edit window of the overlay being edited; its commands.
    pub fn show_editor(&mut self, ctx: &Context, project: &Project) -> Vec<EditCommand> {
        let mut out = Vec::new();
        let Some(id) = self.editing else {
            return out;
        };
        let Some(c) = project.clip(id) else {
            self.editing = None;
            return out;
        };
        let ClipContent::Image {
            place, keys, image, ..
        } = &c.content
        else {
            self.editing = None;
            return out;
        };
        let aspect = self.aspects.get(image);
        let frame_aspect =
            f64::from(project.settings.width) / f64::from(project.settings.height.max(1));
        let mut open = true;
        egui::Window::new("Image overlay")
            .id(egui::Id::NULL.with("edit_overlay_window"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(300.0);
                let mut p = *place;
                let mut changed = false;
                egui::Grid::new("edit_overlay_grid")
                    .num_columns(2)
                    .spacing([theme::SP_12, theme::SP_8])
                    .show(ui, |ui| {
                        ui.label("Position");
                        let at = anchor_at(p.x, p.y, p.w, aspect, frame_aspect);
                        if let Some(a) =
                            widgets::anchor_grid(ui, "overlay_edit_anchor", "Position", at)
                        {
                            let (x, y) = anchor_xy(a, p.w, aspect, frame_aspect);
                            let from = [p.x, p.y, p.w, height_of(p.w, aspect, frame_aspect)];
                            let to = [x, y, from[2], from[3]];
                            // As a drag: the keys of a sliding card move along.
                            out.extend(event_command(
                                project,
                                &OverlayEvent::Placed { clip: id, from, to },
                            ));
                        }
                        ui.end_row();
                        ui.label("Opacity");
                        let mut pct = p.opacity * 100.0;
                        let r = ui.add(
                            DragValue::new(&mut pct)
                                .range(0.0..=100.0)
                                .speed(1.0)
                                .suffix(" %"),
                        );
                        if committed(&r) {
                            p.opacity = pct / 100.0;
                            changed = true;
                        }
                        ui.end_row();
                        ui.label("Width");
                        let mut pct = p.w * 100.0;
                        let r = ui.add(
                            DragValue::new(&mut pct)
                                .range(1.0..=200.0)
                                .speed(0.5)
                                .suffix(" %"),
                        );
                        if committed(&r) {
                            p.w = pct / 100.0;
                            changed = true;
                        }
                        ui.end_row();
                        ui.label("Left");
                        let mut pct = p.x * 100.0;
                        let r = ui.add(
                            DragValue::new(&mut pct)
                                .range(-100.0..=200.0)
                                .speed(0.5)
                                .suffix(" %"),
                        );
                        if committed(&r) {
                            p.x = pct / 100.0;
                            changed = true;
                        }
                        ui.end_row();
                        ui.label("Top");
                        let mut pct = p.y * 100.0;
                        let r = ui.add(
                            DragValue::new(&mut pct)
                                .range(-100.0..=200.0)
                                .speed(0.5)
                                .suffix(" %"),
                        );
                        if committed(&r) {
                            p.y = pct / 100.0;
                            changed = true;
                        }
                        ui.end_row();
                        for (label, fade_in) in [("Fade in", true), ("Fade out", false)] {
                            ui.label(label);
                            let cur = if fade_in { c.fade_in } else { c.fade_out };
                            let mut secs = cur.0 as f64 / 1e9;
                            let r = ui.add(
                                DragValue::new(&mut secs)
                                    .range(0.0..=3600.0)
                                    .speed(0.05)
                                    .suffix(" s"),
                            );
                            r.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::Role::SpinButton,
                                    true,
                                    format!("{label} (seconds)"),
                                )
                            });
                            if committed(&r) && ns(secs) != cur {
                                out.push(EditCommand::SetClipFades {
                                    clips: vec![id],
                                    fade_in: fade_in.then(|| ns(secs)),
                                    fade_out: (!fade_in).then(|| ns(secs)),
                                });
                            }
                            ui.end_row();
                        }
                    });
                if changed && p != *place {
                    out.push(EditCommand::EditOverlay {
                        clip: id,
                        image: None,
                        place: Some(p),
                        keys: None,
                    });
                }
                if !keys.is_empty() {
                    ui.add_space(theme::SP_4);
                    ui.label(format!("{} position keys (a sliding card).", keys.len()));
                    if widgets::button(ui, "Remove the slide").clicked() {
                        out.push(EditCommand::EditOverlay {
                            clip: id,
                            image: None,
                            place: None,
                            keys: Some(Vec::new()),
                        });
                    }
                }
            });
        if !open {
            self.editing = None;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::{O1, project_with_assets, run, secs};

    const FA: f64 = 16.0 / 9.0;

    #[test]
    fn dragging_the_body_moves_and_stays_in_the_frame() {
        let r = [0.5, 0.5, 0.2, 0.2];
        let m = drag_rect(false, r, 0.1, -0.1, 1.0, FA);
        assert!((m[0] - 0.6).abs() < 1e-9 && (m[1] - 0.4).abs() < 1e-9);
        assert_eq!((m[2], m[3]), (0.2, 0.2));
        let m = drag_rect(false, r, 5.0, 5.0, 1.0, FA);
        assert!((m[0] - 0.8).abs() < 1e-9 && (m[1] - 0.8).abs() < 1e-9);
        let m = drag_rect(false, r, -5.0, -5.0, 1.0, FA);
        assert_eq!((m[0], m[1]), (0.0, 0.0));
    }

    #[test]
    fn a_moved_box_snaps_to_the_margins_and_the_centre() {
        let tol = (0.01, 0.01);
        // The centre lands within reach of the frame's centre line.
        let (r, gx, gy) = snap_rect([0.395, 0.3, 0.2, 0.1], FA, tol);
        assert!((r[0] - 0.4).abs() < 1e-9, "{r:?}");
        assert_eq!((gx, gy), (Some(0.5), None));
        // The right edge onto the margin.
        let (r, gx, _) = snap_rect([0.775, 0.3, 0.2, 0.1], FA, tol);
        assert!((r[0] + r[2] - (1.0 - MARGIN)).abs() < 1e-9);
        assert_eq!(gx, Some(1.0 - MARGIN));
        // Out of reach: unchanged.
        let (r, gx, gy) = snap_rect([0.25, 0.3, 0.2, 0.1], FA, tol);
        assert_eq!((r, gx, gy), ([0.25, 0.3, 0.2, 0.1], None, None));
    }

    #[test]
    fn scaling_keeps_the_pictures_shape_and_the_frame() {
        // A square picture on 16:9: width w is height w * 16/9.
        let r = [0.1, 0.1, 0.1, 0.1 * FA];
        let s = drag_rect(true, r, 0.1, 0.0, 1.0, FA);
        assert!((s[2] - 0.2).abs() < 1e-9);
        assert!((s[3] - 0.2 * FA).abs() < 1e-9);
        // Never past the right or bottom edge.
        let s = drag_rect(true, r, 5.0, 0.0, 1.0, FA);
        assert!(s[0] + s[2] <= 1.0 + 1e-9 && s[1] + s[3] <= 1.0 + 1e-9);
        // Never vanishes.
        let s = drag_rect(true, r, -5.0, 0.0, 1.0, FA);
        assert!((s[2] - MIN_W).abs() < 1e-9);
    }

    fn with_overlay(keys: Vec<OverlayKey>) -> Project {
        let mut p = project_with_assets();
        vodsmith_core::testutil::insert(
            &mut p,
            vec![vodsmith_core::testutil::clip(
                100,
                vodsmith_core::testutil::V1,
                secs(0),
                secs(20),
            )],
        );
        run(
            &mut p,
            EditCommand::AddOverlay {
                track: O1,
                range: Range::new(secs(2), secs(12)),
                image: "/i/a.png".into(),
                place: OverlayPlace {
                    x: 0.5,
                    y: 0.5,
                    w: 0.2,
                    opacity: 1.0,
                },
                keys,
            },
        );
        p
    }

    fn id(p: &Project) -> ClipId {
        p.clips.iter().find(|c| c.is_image()).unwrap().id
    }

    #[test]
    fn a_drag_is_one_edit_that_moves_place_and_keys_together() {
        let p = with_overlay(Vec::new());
        let c = id(&p);
        let cmd = event_command(
            &p,
            &OverlayEvent::Placed {
                clip: c,
                from: [0.5, 0.5, 0.2, 0.2],
                to: [0.3, 0.4, 0.2, 0.2],
            },
        )
        .unwrap();
        let EditCommand::EditOverlay {
            place: Some(pl),
            keys: None,
            ..
        } = &cmd
        else {
            panic!("{cmd:?}")
        };
        assert!((pl.x - 0.3).abs() < 1e-9 && (pl.y - 0.4).abs() < 1e-9 && pl.w == 0.2);
        // A drag that did not move is no command.
        assert!(
            event_command(
                &p,
                &OverlayEvent::Placed {
                    clip: c,
                    from: [0.5, 0.5, 0.2, 0.2],
                    to: [0.5, 0.5, 0.2, 0.2],
                }
            )
            .is_none()
        );

        // With keys, every key moves by the same travel and scales together.
        let keys = vec![
            OverlayKey {
                at: Ns::ZERO,
                x: 1.0,
                y: 0.5,
                w: 0.2,
            },
            OverlayKey {
                at: secs(1),
                x: 0.5,
                y: 0.5,
                w: 0.2,
            },
        ];
        let p = with_overlay(keys);
        let c = id(&p);
        let cmd = event_command(
            &p,
            &OverlayEvent::Placed {
                clip: c,
                from: [0.5, 0.5, 0.2, 0.2],
                to: [0.4, 0.5, 0.4, 0.4],
            },
        )
        .unwrap();
        let EditCommand::EditOverlay {
            keys: Some(k),
            place: Some(pl),
            ..
        } = &cmd
        else {
            panic!("{cmd:?}")
        };
        assert!((k[0].x - 0.9).abs() < 1e-9 && (k[1].x - 0.4).abs() < 1e-9);
        assert!((k[0].w - 0.4).abs() < 1e-9 && (pl.w - 0.4).abs() < 1e-9);
        // The command applies and undoes like any other.
        vodsmith_core::testutil::assert_round_trip(&p, cmd);
    }

    #[test]
    fn the_view_follows_the_keys_at_the_playhead() {
        let keys = vec![
            OverlayKey {
                at: Ns::ZERO,
                x: 1.0,
                y: 0.5,
                w: 0.2,
            },
            OverlayKey {
                at: secs(2),
                x: 0.6,
                y: 0.5,
                w: 0.2,
            },
        ];
        let p = with_overlay(keys);
        let c = id(&p);
        let mut a = Aspects::default();
        // The file does not exist: the picture counts as square.
        assert!(view(&p, Some(c), secs(1), &mut a).is_none());
        let v = view(&p, Some(c), secs(3), &mut a).unwrap();
        assert!((v.rect[0] - 0.8).abs() < 1e-9 && v.keyed);
        assert!(view(&p, Some(c), secs(13), &mut a).is_none());
        assert!(view(&p, None, secs(3), &mut a).is_none());
    }

    #[test]
    fn the_form_builds_a_watermark_and_a_card_and_refuses_nonsense() {
        let dir = tempfile::tempdir().unwrap();
        let png = dir.path().join("logo.png");
        image::RgbaImage::from_pixel(40, 20, image::Rgba([1, 2, 3, 255]))
            .save(&png)
            .unwrap();
        let p = with_overlay(Vec::new());
        let mut f = Form::new(vec![("logo.png".into(), png.clone())], secs(5));
        // A watermark covers the whole timeline.
        let cmd = form_command(&p, &f).unwrap();
        // O1 is busy 2..12 s, so the batch makes a track.
        let EditCommand::Batch { commands } = &cmd else {
            panic!("{cmd:?}")
        };
        let EditCommand::AddOverlay {
            range, place, keys, ..
        } = &commands[1]
        else {
            panic!()
        };
        assert_eq!(range.start, Ns::ZERO);
        assert_eq!(range.end, p.timeline_duration());
        assert!(keys.is_empty() && place.opacity < 0.5);
        vodsmith_core::testutil::assert_round_trip(&p, cmd);

        f.set_preset(Preset::CornerCard);
        f.start = 20.0;
        f.length = 4.0;
        let cmd = form_command(&p, &f).unwrap();
        let EditCommand::AddOverlay { keys, range, .. } = &cmd else {
            panic!("{cmd:?}")
        };
        assert_eq!(keys.len(), 4);
        assert_eq!((range.start, range.end), (secs(20), secs(24)));
        vodsmith_core::testutil::assert_round_trip(&p, cmd);

        f.asset = None;
        assert!(form_command(&p, &f).unwrap_err().contains("Choose"));
        f.path = "/no/such.png".into();
        assert!(form_command(&p, &f).unwrap_err().contains("does not exist"));
        f.length = 0.0;
        f.asset = Some(0);
        assert!(form_command(&p, &f).is_err());
    }
}
