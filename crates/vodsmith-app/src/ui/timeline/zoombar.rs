//! The zoom scrollbar under the track lanes. The thumb is the
//! visible part of the timeline: drag its middle to pan, an end to zoom with
//! the other end fixed, click the track beside it to page, double-click the
//! thumb to fit. The playhead and the In/Out range show as marks in the
//! track. The thumb <-> (scroll, zoom) mapping is `TimelineView`'s.

use egui::{CornerRadius, CursorIcon, Id, Rect, Role, Sense, Stroke, Ui, WidgetInfo, pos2, vec2};
use vodsmith_core::model::Project;
use vodsmith_core::time::Ns;

use super::TimelineState;
use super::geometry::{ThumbEnd, ThumbHit};
use crate::ui::theme;

/// Height of the bar.
pub const BAR_H: f32 = 12.0;
/// Accessible name, and what tests look it up by.
pub const LABEL: &str = "Timeline zoom scrollbar";

/// What a drag on the bar is doing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BarDrag {
    Pan,
    /// Dragging an end; the pointer grabbed it `grab` px off the thumb edge.
    End(ThumbEnd, f32),
}

/// The track's rectangle for a canvas: right of the header column.
pub fn track_rect(canvas: Rect, header_w: f32) -> Rect {
    Rect::from_min_max(
        pos2(canvas.min.x + header_w, canvas.max.y),
        pos2(canvas.max.x, canvas.max.y + BAR_H),
    )
}

pub fn show(ui: &mut Ui, state: &mut TimelineState, project: &Project, canvas: Rect) {
    let duration = project.timeline_duration();
    let track = track_rect(canvas, state.view.header_w);
    let w = track.width();
    // Header column: plain background so the bar reads as part of the timeline.
    ui.painter().rect_filled(
        Rect::from_min_max(
            pos2(canvas.min.x, track.min.y),
            pos2(track.min.x, track.max.y),
        ),
        0,
        theme::HEADER,
    );
    let resp = ui.interact(track, Id::NULL.with("tl_zoombar"), Sense::click_and_drag());
    resp.widget_info(|| WidgetInfo::labeled(Role::ScrollBar, true, LABEL));
    let thumb = state.view.scrollbar_thumb(w, duration);
    let rel = |p: egui::Pos2| p.x - track.min.x;

    if resp.drag_started()
        && let Some(o) = ui.input(|i| i.pointer.press_origin())
    {
        state.bar_drag = match thumb.hit(rel(o)) {
            ThumbHit::Body => Some(BarDrag::Pan),
            ThumbHit::Start => Some(BarDrag::End(ThumbEnd::Start, rel(o) - thumb.x0)),
            ThumbHit::End => Some(BarDrag::End(ThumbEnd::End, rel(o) - thumb.x1)),
            ThumbHit::Before | ThumbHit::After => None,
        };
    }
    if resp.dragged()
        && let Some(drag) = state.bar_drag
    {
        match drag {
            BarDrag::Pan => state.view.pan_by_thumb(resp.drag_delta().x, w, duration),
            BarDrag::End(end, grab) => {
                if let Some(p) = resp.interact_pointer_pos() {
                    state
                        .view
                        .zoom_by_thumb_end(end, rel(p) - grab, w, duration);
                }
            }
        }
        state.touch_view();
    }
    if resp.drag_stopped() {
        state.bar_drag = None;
    }
    if let Some(p) = resp.interact_pointer_pos().filter(|_| resp.clicked()) {
        match thumb.hit(rel(p)) {
            ThumbHit::Before => {
                state.view.page(false, duration);
                state.touch_view();
            }
            ThumbHit::After => {
                state.view.page(true, duration);
                state.touch_view();
            }
            _ => {}
        }
    }
    if resp.double_clicked()
        && let Some(p) = resp.interact_pointer_pos()
        && !matches!(thumb.hit(rel(p)), ThumbHit::Before | ThumbHit::After)
    {
        state.view.zoom_to_fit(duration);
        state.touch_view();
    }

    // Cursor: resize over the ends (also while one is dragged).
    let hover = resp.hover_pos().map(|p| thumb.hit(rel(p)));
    if matches!(state.bar_drag, Some(BarDrag::End(..)))
        || matches!(hover, Some(ThumbHit::Start | ThumbHit::End))
    {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
    }

    paint(ui, state, project, track, hover, resp.dragged());
}

fn paint(
    ui: &Ui,
    state: &TimelineState,
    project: &Project,
    track: Rect,
    hover: Option<ThumbHit>,
    dragging: bool,
) {
    let duration = project.timeline_duration();
    let p = ui.painter_at(track.expand2(vec2(0.0, 1.0)));
    let r = CornerRadius::same(theme::R_SMALL / 2);
    p.rect_filled(track.shrink2(vec2(0.0, 1.0)), r, theme::SURFACE);
    let total = duration.0.max(1) as f64;
    let x_at = |t: Ns| {
        track.min.x + (t.0.clamp(0, duration.0.max(0)) as f64 / total) as f32 * track.width()
    };

    if let Some(range) = state.marks.range() {
        let rect = Rect::from_min_max(
            pos2(x_at(range.start), track.min.y + 1.0),
            pos2(
                x_at(range.end).max(x_at(range.start) + 1.0),
                track.max.y - 1.0,
            ),
        );
        p.rect_filled(rect, 0, theme::ACCENT_TINT);
    }

    let thumb = state.view.scrollbar_thumb(track.width(), duration);
    let rect = Rect::from_min_max(
        pos2(track.min.x + thumb.x0, track.min.y + 2.0),
        pos2(track.min.x + thumb.x1, track.max.y - 2.0),
    );
    let active =
        dragging || hover.is_some_and(|h| !matches!(h, ThumbHit::Before | ThumbHit::After));
    let fill = if active {
        theme::SURFACE_3
    } else {
        theme::SURFACE_2
    };
    p.rect(
        rect,
        r,
        fill,
        Stroke::new(
            1.0,
            if active {
                theme::TEXT_MUTED
            } else {
                theme::BORDER
            },
        ),
        egui::StrokeKind::Inside,
    );
    // Grips on the ends: where a drag zooms.
    for x in [rect.min.x + 3.0, rect.max.x - 3.0] {
        p.vline(
            x,
            rect.y_range().shrink(3.0),
            Stroke::new(1.0, theme::TEXT_MUTED),
        );
    }
    // The playhead on top.
    let x = x_at(state.playhead);
    p.vline(x, track.y_range(), Stroke::new(1.5, theme::PLAYHEAD));
}
