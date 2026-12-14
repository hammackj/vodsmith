//! Dragging lane edges to resize track rows.
//!
//! Each resizable lane (the game log and every track) gets a thin widget on
//! its bottom edge, spanning the header column and the lane. A drag changes
//! the height (Shift: every lane of the same kind), a double-click resets it.
//! The heights are view state: no `EditCommand`, no undo. They are written to
//! `.vodsmith/ui-state.json` when a drag ends (see `TimelineState::take_ui_dirty`).

use egui::{CursorIcon, Id, Rect, Role, Sense, Ui, WidgetInfo, pos2};
use vodsmith_core::model::Project;

use super::TimelineState;
use super::geometry::{LaneKind, RESIZE_BAND_PX};

/// A lane edge being dragged.
#[derive(Clone, Copy, Debug)]
pub struct ResizeDrag {
    lane: LaneKind,
    start_h: f32,
    /// Pointer travel since the press, in px.
    travel: f32,
}

/// Width kept free at the right for the vertical scrollbar.
const SCROLLBAR_W: f32 = 8.0;

/// The edge widgets of every visible resizable lane.
pub fn show(ui: &mut Ui, state: &mut TimelineState, project: &Project, canvas: Rect) {
    let fixed = state.view.fixed_h();
    let lanes: Vec<_> = state
        .view
        .lanes
        .iter()
        .filter(|l| l.kind != LaneKind::Ruler)
        .copied()
        .collect();
    let mut changed = false;
    for lane in lanes {
        let (min_y, name) = match lane.kind {
            LaneKind::GameLog => (canvas.min.y, "Game log".to_owned()),
            LaneKind::Keywords => (canvas.min.y, "Keywords".to_owned()),
            LaneKind::Track(id) => (
                canvas.min.y + fixed,
                project
                    .track(id)
                    .map_or_else(String::new, |t| t.name.clone()),
            ),
            LaneKind::Ruler => continue,
        };
        let half = RESIZE_BAND_PX / 2.0;
        let y = canvas.min.y + lane.bottom();
        let band = Rect::from_min_max(
            pos2(canvas.min.x, (y - half).max(min_y)),
            pos2(canvas.max.x - SCROLLBAR_W, (y + half).min(canvas.max.y)),
        );
        if band.height() <= 0.0 {
            continue;
        }
        let id = Id::NULL.with(("tl_resize", lane.kind.kind_key()));
        let resp = ui.interact(band, id, Sense::click_and_drag());
        resp.widget_info(|| {
            WidgetInfo::labeled(Role::Label, true, format!("Resize {name} lane height"))
        });
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeVertical);
        }
        let shift = ui.input(|i| i.modifiers.shift);
        if resp.double_clicked() {
            state.view.reset_lane_height(project, lane.kind, shift);
            state.resize = None;
            state.ui_dirty = true;
            changed = true;
            continue;
        }
        if resp.drag_started() {
            state.resize = Some(ResizeDrag {
                lane: lane.kind,
                start_h: lane.height,
                travel: 0.0,
            });
        }
        if resp.dragged()
            && let Some(d) = state.resize.as_mut()
            && d.lane == lane.kind
        {
            d.travel += resp.drag_delta().y;
            let (lane_kind, h) = (d.lane, d.start_h + d.travel);
            state.view.set_lane_height(project, lane_kind, h, shift);
            changed = true;
        }
        if resp.drag_stopped() {
            state.resize = None;
            state.ui_dirty = true;
        }
    }
    if changed {
        state.view.layout_lanes(project);
        ui.ctx().request_repaint();
    }
}
