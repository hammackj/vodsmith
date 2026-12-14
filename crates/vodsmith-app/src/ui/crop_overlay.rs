//! The 9:16 crop frame over the preview, the key strip under it and the
//! "Preview crop" picture. Drawing and pointer
//! handling only: what the pointer did leaves as [`CropEvent`]s, and
//! `shorts.rs` turns them into `SetCropKeys` commands.

use egui::{Color32, Rect, Sense, Stroke, Ui, pos2, vec2};
use vodsmith_core::time::Ns;

use super::theme;

/// Height of the key strip under the preview.
pub const STRIP_H: f32 = 24.0;
/// Space between the preview and the strip.
pub const STRIP_GAP: f32 = 4.0;
const KEY_R: f32 = 6.0;

/// What the preview and the strip show of the short being edited.
#[derive(Clone, Debug, PartialEq)]
pub struct CropView {
    /// The window centre at the playhead, a fraction of the frame width.
    pub x: f64,
    /// The window width, a fraction of the frame width.
    pub window: f64,
    /// The allowed range of `x`.
    pub bounds: (f64, f64),
    /// "Preview crop": show the cropped picture instead of the frame.
    pub preview: bool,
    /// Key times, relative to the short's start.
    pub keys: Vec<Ns>,
    pub len: Ns,
    /// The playhead relative to the short's start, when inside it.
    pub at: Option<Ns>,
    pub selected_key: Option<usize>,
}

/// What the user did with the frame or the strip.
#[derive(Clone, Debug, PartialEq)]
pub enum CropEvent {
    /// The frame was dropped with its centre at `x`: set the crop at the
    /// playhead.
    SetX(f64),
    /// Jump the playhead to this time of the short.
    Seek(Ns),
    /// A key was dragged to a new time.
    MoveKey {
        index: usize,
        to: Ns,
    },
    Select(Option<usize>),
}

/// Pointer state between frames, and where things were drawn (the UI tests
/// aim at these).
#[derive(Default)]
pub struct CropState {
    drag_x: Option<f64>,
    drag_key: Option<(usize, Ns)>,
    pub events: Vec<CropEvent>,
    pub window_rect: Option<Rect>,
    pub strip_rect: Option<Rect>,
    pub key_rects: Vec<Rect>,
}

/// The window's rect over the preview rect `rect`.
pub fn window_rect(rect: Rect, window: f64, x: f64) -> Rect {
    let w = rect.width() * window as f32;
    let cx = rect.left() + rect.width() * x as f32;
    Rect::from_min_max(
        pos2(cx - w / 2.0, rect.top()),
        pos2(cx + w / 2.0, rect.bottom()),
    )
}

/// The part of the frame texture a cropped preview shows.
pub fn uv_rect(view: &CropView) -> Rect {
    let half = view.window as f32 / 2.0;
    let x = view.x as f32;
    Rect::from_min_max(pos2(x - half, 0.0), pos2(x + half, 1.0))
}

/// The 9:16 picture of "Preview crop", centred in `rect`.
pub fn preview_rect(rect: Rect) -> Rect {
    let w = rect.height() * 9.0 / 16.0;
    Rect::from_center_size(rect.center(), vec2(w.min(rect.width()), rect.height()))
}

/// Dims what the short leaves out and lets the user drag the window.
pub fn overlay(ui: &mut Ui, rect: Rect, view: &CropView, state: &mut CropState) {
    let x = state.drag_x.unwrap_or(view.x);
    let win = window_rect(rect, view.window, x);
    state.window_rect = Some(win);
    let dim = Color32::from_black_alpha(150);
    let p = ui.painter();
    p.rect_filled(
        Rect::from_min_max(rect.min, pos2(win.left().max(rect.left()), rect.bottom())),
        0,
        dim,
    );
    p.rect_filled(
        Rect::from_min_max(pos2(win.right().min(rect.right()), rect.top()), rect.max),
        0,
        dim,
    );
    p.rect_stroke(
        win,
        0,
        Stroke::new(2.0, theme::ACCENT),
        egui::StrokeKind::Inside,
    );
    let id = ui.make_persistent_id("short_crop_frame");
    let resp = ui.interact(win, id, Sense::drag());
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    resp.clone()
        .on_hover_text("Drag sideways to set the crop at the playhead");
    if resp.dragged() {
        let dx = resp.drag_delta().x / rect.width().max(1.0);
        let next = state.drag_x.unwrap_or(view.x) + f64::from(dx);
        state.drag_x = Some(next.clamp(view.bounds.0, view.bounds.1));
    }
    if resp.drag_stopped()
        && let Some(x) = state.drag_x.take()
    {
        state.events.push(CropEvent::SetX(x));
    }
}

fn diamond(p: &egui::Painter, c: egui::Pos2, fill: Color32, stroke: Stroke) {
    p.add(egui::Shape::convex_polygon(
        vec![
            pos2(c.x, c.y - KEY_R),
            pos2(c.x + KEY_R, c.y),
            pos2(c.x, c.y + KEY_R),
            pos2(c.x - KEY_R, c.y),
        ],
        fill,
        stroke,
    ));
}

/// The strip of crop keys: click to jump, click a diamond to select it,
/// drag a diamond to move it in time.
pub fn strip(ui: &mut Ui, rect: Rect, view: &CropView, state: &mut CropState) {
    state.strip_rect = Some(rect);
    let pad = KEY_R + 2.0;
    let (x0, x1) = (
        rect.left() + pad,
        (rect.right() - pad).max(rect.left() + pad + 1.0),
    );
    let len = view.len.0.max(1) as f64;
    let to_x = |t: Ns| x0 + (x1 - x0) * (t.0 as f64 / len) as f32;
    let to_t = |x: f32| Ns((((x - x0) / (x1 - x0)).clamp(0.0, 1.0) as f64 * len) as i64);
    {
        let p = ui.painter();
        p.rect_filled(rect, theme::R_PREVIEW, theme::SURFACE);
        p.rect_stroke(
            rect,
            theme::R_PREVIEW,
            Stroke::new(1.0, theme::BORDER),
            egui::StrokeKind::Inside,
        );
        p.line_segment(
            [pos2(x0, rect.center().y), pos2(x1, rect.center().y)],
            Stroke::new(1.0, theme::BORDER),
        );
    }
    let bg = ui.interact(
        rect,
        ui.make_persistent_id("short_key_strip"),
        Sense::click_and_drag(),
    );
    bg.clone()
        .on_hover_text("Click to jump; crop keys are the diamonds");
    if (bg.clicked() || bg.dragged())
        && let Some(pos) = bg.interact_pointer_pos()
    {
        state.events.push(CropEvent::Seek(to_t(pos.x)));
    }
    if let Some(at) = view.at {
        let x = to_x(at);
        ui.painter().line_segment(
            [pos2(x, rect.top() + 2.0), pos2(x, rect.bottom() - 2.0)],
            Stroke::new(2.0, theme::PLAYHEAD),
        );
    }
    state.key_rects.clear();
    for (i, &t) in view.keys.iter().enumerate() {
        let shown = match state.drag_key {
            Some((di, to)) if di == i => to,
            _ => t,
        };
        let c = pos2(to_x(shown), rect.center().y);
        let hit = Rect::from_center_size(c, vec2(KEY_R * 2.0 + 4.0, rect.height()));
        state.key_rects.push(hit);
        let id = ui.make_persistent_id(("short_key", i));
        let resp = ui.interact(hit, id, Sense::click_and_drag());
        if resp.clicked() {
            state.events.push(CropEvent::Select(Some(i)));
            state.events.push(CropEvent::Seek(t));
        }
        if resp.drag_started() {
            state.events.push(CropEvent::Select(Some(i)));
        }
        if resp.dragged()
            && let Some(pos) = resp.interact_pointer_pos()
        {
            state.drag_key = Some((i, to_t(pos.x)));
        }
        if resp.drag_stopped()
            && let Some((di, to)) = state.drag_key.take()
        {
            state.events.push(CropEvent::MoveKey { index: di, to });
        }
        let selected = view.selected_key == Some(i);
        diamond(
            ui.painter(),
            c,
            if selected {
                theme::PLAYHEAD
            } else {
                theme::ACCENT
            },
            Stroke::new(1.0, theme::ON_ACCENT),
        );
    }
}
