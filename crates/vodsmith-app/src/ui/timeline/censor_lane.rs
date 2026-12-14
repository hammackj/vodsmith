//! A censor's range on the lane of its track: a thin bar at the
//! top of the lane from its start to its end, with a handle at each end.
//! Click the bar to put its box on the preview; drag a handle to change the
//! range (one `EditEffect`, one undo step, when the drag ends).
//!
//! The bar is drawn and handled here, after the canvas, so it sits above the
//! clips without the clip gestures knowing about it.

use egui::{CursorIcon, Id, Rect, Sense, Stroke, Ui, pos2, vec2};
use vodsmith_core::censor::CensorParams;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{EffectId, EffectOwner, EffectParams, Project};
use vodsmith_core::time::{FrameRate, Ns};

use super::TimelineState;
use crate::ui::{censor as editor, theme};

const BAR_H: f32 = 8.0;
const BAR_GAP: f32 = 2.0;
const HANDLE_W: f32 = 8.0;

/// Which end of the range a handle moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Start,
    End,
}

/// The range after dragging `end` to `to`, kept at least a frame long and
/// inside the timeline's start. Frame-snapped.
pub fn dragged_range(c: &CensorParams, end: End, to: Ns, fps: FrameRate) -> (Ns, Ns) {
    let frame = fps.frame_duration_approx();
    let to = fps.snap(to);
    match end {
        End::Start => (to.max(Ns::ZERO).min(c.end - frame), c.end),
        End::End => (c.start, to.max(c.start + frame)),
    }
}

fn drag_id() -> Id {
    Id::NULL.with("censor_range_drag")
}

fn markers_id() -> Id {
    Id::NULL.with("censor_range_markers")
}

/// Where the bars were drawn last frame (the UI tests aim at these).
#[cfg(test)]
pub fn last_markers(ctx: &egui::Context) -> Vec<(EffectId, Rect)> {
    ctx.data(|d| d.get_temp::<Vec<(EffectId, Rect)>>(markers_id()))
        .unwrap_or_default()
}

/// Draws the bars of every censor and handles their pointer input.
pub fn show(ui: &mut Ui, state: &mut TimelineState, project: &Project, canvas: Rect) {
    let view = &state.view;
    let content = Rect::from_min_max(
        pos2(canvas.min.x + view.header_w, canvas.min.y + view.fixed_h()),
        canvas.max,
    );
    let live: Option<(EffectId, End, Ns)> = ui.data(|d| d.get_temp(drag_id()));
    let selected = editor::selected(ui.ctx());
    let mut markers = Vec::new();
    let mut edits = Vec::new();
    let mut new_selection = None;
    let painter = ui.painter().with_clip_rect(content);
    for e in &project.effects {
        let (EffectOwner::Track(track), EffectParams::Censor(c)) = (e.owner, &e.params) else {
            continue;
        };
        let Some(lane) = view.lane_for_track(track) else {
            continue;
        };
        let (mut start, mut end) = (c.start, c.end);
        if let Some((id, which, to)) = live
            && id == e.id
        {
            (start, end) = dragged_range(c, which, to, view.fps);
        }
        let y = canvas.min.y + lane.top + BAR_GAP;
        let bar = Rect::from_min_max(
            pos2(canvas.min.x + view.x_for(start), y),
            pos2(
                canvas.min.x + view.x_for(end).max(view.x_for(start) + 2.0),
                y + BAR_H,
            ),
        );
        let visible = bar.intersect(content);
        if visible.width() <= 0.0 || visible.height() <= 0.0 {
            continue;
        }
        markers.push((e.id, bar));
        let on = e.enabled;
        let sel = selected == Some(e.id);
        let colour = if on { theme::ACCENT } else { theme::TEXT_MUTED };
        painter.rect_filled(bar, 2, colour.gamma_multiply(if sel { 0.9 } else { 0.55 }));
        painter.rect_stroke(
            bar,
            2,
            Stroke::new(if sel { 2.0 } else { 1.0 }, colour),
            egui::StrokeKind::Inside,
        );
        let id = Id::NULL.with(("censor_bar", e.id.0));
        let body = ui.interact(
            visible.shrink2(vec2(HANDLE_W.min(visible.width() / 3.0), 0.0)),
            id,
            Sense::click(),
        );
        if body.clicked() {
            new_selection = Some(e.id);
        }
        body.on_hover_text(format!(
            "Censor, {}: click to edit its box on the preview; drag an end to change the range",
            c.style.name()
        ));
        for (which, x) in [(End::Start, bar.left()), (End::End, bar.right())] {
            let hit = Rect::from_center_size(pos2(x, bar.center().y), vec2(HANDLE_W, BAR_H + 4.0))
                .intersect(content);
            if hit.width() <= 0.0 {
                continue;
            }
            let hid = Id::NULL.with(("censor_range_handle", e.id.0, which as u8));
            let resp = ui.interact(hit, hid, Sense::click_and_drag());
            if resp.hovered() || resp.dragged() {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            }
            if resp.clicked() {
                new_selection = Some(e.id);
            }
            if resp.dragged()
                && let Some(p) = resp.interact_pointer_pos()
            {
                let to = view.t_for_raw(p.x - canvas.min.x);
                ui.data_mut(|d| d.insert_temp(drag_id(), (e.id, which, to)));
            }
            if resp.drag_stopped() {
                ui.data_mut(|d| d.remove::<(EffectId, End, Ns)>(drag_id()));
                if let Some((_, _, to)) = live.filter(|l| l.0 == e.id && l.1 == which) {
                    let (s, en) = dragged_range(c, which, to, view.fps);
                    if (s, en) != (c.start, c.end) {
                        edits.push(EditCommand::EditEffect {
                            id: e.id,
                            enabled: None,
                            params: Some(EffectParams::Censor(CensorParams {
                                start: s,
                                end: en,
                                ..*c
                            })),
                        });
                    }
                }
            }
        }
    }
    ui.ctx().data_mut(|d| d.insert_temp(markers_id(), markers));
    if let Some(id) = new_selection {
        editor::select(ui.ctx(), Some(id));
    }
    state.edits.extend(edits);
}

#[cfg(test)]
mod tests {
    use super::*;

    const FPS: FrameRate = FrameRate::new(60, 1);

    fn c() -> CensorParams {
        CensorParams {
            start: Ns(2_000_000_000),
            end: Ns(6_000_000_000),
            ..CensorParams::DEFAULT
        }
    }

    #[test]
    fn dragging_an_end_snaps_and_keeps_a_frame_of_range() {
        let (s, e) = dragged_range(&c(), End::Start, Ns(3_000_000_001), FPS);
        assert_eq!((s, e), (Ns(3_000_000_000), Ns(6_000_000_000)));
        let (s, _) = dragged_range(&c(), End::Start, Ns(9_000_000_000), FPS);
        assert_eq!(s, Ns(6_000_000_000) - FPS.frame_duration_approx());
        let (s, _) = dragged_range(&c(), End::Start, Ns(-5), FPS);
        assert_eq!(s, Ns::ZERO);
        let (_, e) = dragged_range(&c(), End::End, Ns(0), FPS);
        assert_eq!(e, Ns(2_000_000_000) + FPS.frame_duration_approx());
    }
}
