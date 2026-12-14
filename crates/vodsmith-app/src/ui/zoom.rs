//! Punch-in zoom in the editor: "Punch in" at the
//! playhead, moving the centre by dragging the preview, and the list of
//! suggested punch-ins to accept or reject.
//!
//! - **Punch in** (transport row) adds a 1.3x zoom for 3 s at the playhead
//!   on the video clip there, with a quarter-second ease in and out
//!   (`EditCommand::PunchIn`, one undo step; a second one on the same clip
//!   joins its zoom effect).
//! - **Moving the centre**: while the playhead is inside a zoom, dragging the
//!   preview pans it like a map: the picture follows the pointer, and on
//!   release the punch-in under the playhead is re-centred (one `Batch`, one
//!   undo step). The preview shows the zoomed picture, so "where to look" is
//!   chosen on what is seen. [`pan_centre`] and [`pan_command`] are pure.
//! - **Punch-ins panel** (transport row): Suggest punch-ins asks the
//!   highlight scorer (`vodsmith_api::suggest_punch_ins`, the same list the
//!   agent's `suggest_punch_ins` fills); each row can be accepted, rejected
//!   or jumped to. Accepting is one undo step.

use egui::{Color32, Id, Rect, RichText, Sense, Stroke, Ui, pos2};
use vodsmith_api::PunchInSuggestionItem;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{EffectParam, Key};
use vodsmith_core::model::{EffectId, EffectParams, Project};
use vodsmith_core::time::Ns;
use vodsmith_core::zoom::{self, EPS};

use super::{theme, widgets};

/// What the preview shows of the zoom at the playhead.
#[derive(Clone, Debug, PartialEq)]
pub struct ZoomView {
    pub effect: EffectId,
    /// The playhead, relative to the zoomed clip.
    pub rel: Ns,
    /// `(left, top, width, height)` of the visible window, fractions of the
    /// frame.
    pub window: (f64, f64, f64, f64),
    /// The scale at the playhead.
    pub scale: f64,
    /// The scale at which the recording fills the frame (above 1 when its
    /// shape differs, as in a vertical short), at most `ZOOM_MAX`.
    pub fill: f64,
    /// The scale can change here: a constant zoom, or inside a punch-in.
    pub resizable: bool,
}

/// The zoom to pan at `playhead`: the zoom effect of the video clip there,
/// if it is zoomed in at that moment.
pub fn view(project: &Project, playhead: Ns) -> Option<ZoomView> {
    let clip = project.clip(zoom::clip_at(project, playhead)?)?;
    let e = project
        .effects_of(vodsmith_core::model::EffectOwner::Clip(clip.id))
        .into_iter()
        .find(|e| e.kind() == vodsmith_core::effect::EffectKind::Zoom)?;
    let rel = playhead - clip.timeline_start;
    let (scale, ..) = zoom::state_at(e, rel);
    let keyed = e.keys_of(EffectParam::ZoomScale).is_some();
    // A constant zoom (a short's video) is shown even at 1, so it can grow
    // again; a punch-in only where it zooms.
    if scale <= 1.0 + EPS && keyed {
        return None;
    }
    let (fw, fh) = (
        f64::from(project.settings.width.max(1)),
        f64::from(project.settings.height.max(1)),
    );
    let fill = project
        .asset(clip.asset)
        .and_then(|a| a.video.as_ref())
        .map_or(1.0, |v| {
            let src = f64::from(v.width.max(1)) / f64::from(v.height.max(1));
            let frame = fw / fh;
            (src / frame).max(frame / src)
        })
        .clamp(1.0, zoom::ZOOM_MAX);
    Some(ZoomView {
        effect: e.id,
        rel,
        window: zoom::window_at(e, rel),
        scale,
        fill,
        resizable: !keyed || zoom::stretch_at(e, rel).is_some(),
    })
}

/// The centre after the picture was dragged by `(dx, dy)`, fractions of the
/// preview (right and down positive): the picture follows the pointer, so
/// the window moves the other way by that part of its own size. Relative to
/// the window as it is (not the stored centre, which may lie outside the
/// frame's reach), and kept in the frame.
pub fn pan_centre(window: (f64, f64, f64, f64), dx: f64, dy: f64) -> (f64, f64) {
    let (l, t, w, h) = window;
    (
        (l + w / 2.0 - dx * w).clamp(0.0, 1.0),
        (t + h / 2.0 - dy * h).clamp(0.0, 1.0),
    )
}

/// The command that moves the centre of the zoom `id` at `rel` to
/// `(cx, cy)`: inside a punch-in the centre keys of that punch-in are
/// replaced (`Batch` of two `SetEffectKeys`); a constant zoom gets the new
/// static centre and loses its centre keys. `None` if nothing would change.
pub fn pan_command(
    project: &Project,
    id: EffectId,
    rel: Ns,
    cx: f64,
    cy: f64,
) -> Option<EditCommand> {
    place_command(project, id, rel, None, cx, cy)
}

/// [`pan_command`], also setting the scale to `scale` (Fill): one command,
/// so the new scale and centre do not undo each other.
pub fn place_command(
    project: &Project,
    id: EffectId,
    rel: Ns,
    scale: Option<f64>,
    cx: f64,
    cy: f64,
) -> Option<EditCommand> {
    let e = project.effect(id)?;
    let EffectParams::Zoom(mut z) = e.params else {
        return None;
    };
    if let (Some(s), None) = (scale, e.keys_of(EffectParam::ZoomScale)) {
        z.scale = s.clamp(1.0, zoom::ZOOM_MAX);
    }
    let mut commands = Vec::new();
    if e.keys_of(EffectParam::ZoomScale).is_some() {
        if let Some(s) = scale {
            commands.extend(scale_command(project, id, rel, s));
        }
        let (x, y) = zoom::recentre_keys(e, rel, cx, cy)?;
        for (param, keys) in [(EffectParam::ZoomX, x), (EffectParam::ZoomY, y)] {
            if e.keys_of(param) != Some(keys.as_slice()) {
                commands.push(EditCommand::SetEffectKeys { id, param, keys });
            }
        }
    } else if [EffectParam::ZoomX, EffectParam::ZoomY]
        .iter()
        .any(|p| e.keys_of(*p).is_some())
    {
        // A constant scale looking along keys (a short's crop): the keys
        // get the new point at the playhead, the motion around it stays.
        // An axis without keys takes the value.
        let mut params = z;
        for (param, v) in [(EffectParam::ZoomX, cx), (EffectParam::ZoomY, cy)] {
            let v = v.clamp(0.0, 1.0);
            match e.keys_of(param) {
                Some(keys) => {
                    let keys = with_key_at(keys, rel, v);
                    if e.keys_of(param) != Some(keys.as_slice()) {
                        commands.push(EditCommand::SetEffectKeys { id, param, keys });
                    }
                }
                None if param == EffectParam::ZoomX => params.cx = v,
                None => params.cy = v,
            }
        }
        if EffectParams::Zoom(params) != e.params {
            commands.push(EditCommand::EditEffect {
                id,
                enabled: None,
                params: Some(EffectParams::Zoom(params)),
            });
        }
    } else {
        let next = EffectParams::Zoom(zoom::ZoomParams {
            cx: cx.clamp(0.0, 1.0),
            cy: cy.clamp(0.0, 1.0),
            ..z
        });
        if next != e.params {
            commands.push(EditCommand::EditEffect {
                id,
                enabled: None,
                params: Some(next),
            });
        }
        for param in [EffectParam::ZoomX, EffectParam::ZoomY] {
            if e.keys_of(param).is_some() {
                commands.push(EditCommand::SetEffectKeys {
                    id,
                    param,
                    keys: Vec::<Key>::new(),
                });
            }
        }
    }
    match commands.len() {
        0 => None,
        1 => commands.pop(),
        _ => Some(EditCommand::Batch { commands }),
    }
}

/// `keys` with the value at `at` set to `v`: a key within a millisecond
/// takes it, else one is added in order.
pub fn with_key_at(keys: &[Key], at: Ns, v: f64) -> Vec<Key> {
    let mut out = keys.to_vec();
    match out.iter_mut().find(|k| (k.at.0 - at.0).abs() < 1_000_000) {
        Some(k) => k.value = v,
        None => {
            out.push(Key { at, value: v });
            out.sort_by_key(|k| k.at);
        }
    }
    out
}

/// The command that sets the zoom `id` to `scale` at `rel` (the picture
/// made bigger or smaller on the preview, the centre kept): inside a
/// punch-in its scale keys are multiplied (the ease in and out stays); a
/// constant zoom takes the scale for the whole clip. `None` if nothing
/// would change, or `rel` is between punch-ins.
pub fn scale_command(project: &Project, id: EffectId, rel: Ns, scale: f64) -> Option<EditCommand> {
    let e = project.effect(id)?;
    let EffectParams::Zoom(z) = e.params else {
        return None;
    };
    let scale = scale.clamp(1.0, zoom::ZOOM_MAX);
    match e.keys_of(EffectParam::ZoomScale) {
        Some(keys) => {
            let (a, b) = zoom::stretch_at(e, rel)?;
            let (now, ..) = zoom::state_at(e, rel);
            let k = scale / now.max(EPS);
            let keys: Vec<Key> = keys
                .iter()
                .map(|key| {
                    let inside = key.at > a && key.at < b && key.value > 1.0 + EPS;
                    Key {
                        at: key.at,
                        value: if inside {
                            (key.value * k).clamp(1.0 + 2.0 * EPS, zoom::ZOOM_MAX)
                        } else {
                            key.value
                        },
                    }
                })
                .collect();
            (e.keys_of(EffectParam::ZoomScale) != Some(keys.as_slice())).then_some(
                EditCommand::SetEffectKeys {
                    id,
                    param: EffectParam::ZoomScale,
                    keys,
                },
            )
        }
        None => {
            let next = EffectParams::Zoom(zoom::ZoomParams { scale, ..z });
            (next != e.params).then_some(EditCommand::EditEffect {
                id,
                enabled: None,
                params: Some(next),
            })
        }
    }
}

/// What the pointer did on the preview.
#[derive(Clone, Debug, PartialEq)]
pub enum ZoomEvent {
    Pan {
        effect: EffectId,
        rel: Ns,
        cx: f64,
        cy: f64,
    },
    /// The picture was made bigger or smaller (the corner handles, Fit).
    Scale {
        effect: EffectId,
        rel: Ns,
        scale: f64,
    },
    /// Fill: the scale and the centre at once.
    Place {
        effect: EffectId,
        rel: Ns,
        scale: f64,
        cx: f64,
        cy: f64,
    },
}

#[derive(Default)]
pub struct ZoomState {
    /// The Punch-ins panel is open.
    pub panel_open: bool,
    /// "Punch in" was pressed.
    pub punch_here: bool,
    /// A pan in progress: how far the pointer moved, in preview fractions.
    drag: Option<(f32, f32)>,
    /// A corner drag in progress: the scale it gives.
    resize: Option<f64>,
    pub events: Vec<ZoomEvent>,
    /// The preview rect the pan works on (for tests).
    pub frame_rect: Option<Rect>,
    note: Option<String>,
    error: Option<String>,
}

/// Draws the pan hint and handles the drag on the preview `rect`.
pub fn overlay(ui: &mut Ui, rect: Rect, view: &ZoomView, state: &mut ZoomState) {
    state.frame_rect = Some(rect);
    let id = Id::NULL.with(("zoom_pan", view.effect.0));
    let resp = ui.interact(rect, id, Sense::drag());
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(if resp.dragged() {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Grab
        });
    }
    resp.clone()
        .on_hover_text("Drag to move where the punch-in looks");
    if resp.dragged() {
        let d = resp.drag_delta();
        let (x, y) = state.drag.unwrap_or((0.0, 0.0));
        state.drag = Some((
            x + d.x / rect.width().max(1.0),
            y + d.y / rect.height().max(1.0),
        ));
    }
    let p = ui.painter();
    p.rect_stroke(
        rect.shrink(1.0),
        0,
        Stroke::new(1.5, theme::ACCENT_TINT),
        egui::StrokeKind::Inside,
    );
    if let Some((dx, dy)) = state.drag {
        let c = rect.center();
        let to = pos2(c.x + dx * rect.width(), c.y + dy * rect.height());
        p.line_segment([c, to], Stroke::new(2.0, theme::ACCENT));
        p.circle_filled(to, 5.0, theme::ACCENT);
        p.circle_stroke(c, 5.0, Stroke::new(1.5, Color32::WHITE));
    }
    if resp.drag_stopped()
        && let Some((dx, dy)) = state.drag.take()
    {
        let (cx, cy) = pan_centre(view.window, f64::from(dx), f64::from(dy));
        state.events.push(ZoomEvent::Pan {
            effect: view.effect,
            rel: view.rel,
            cx,
            cy,
        });
    }
    if view.resizable {
        corners(ui, rect, view, state);
        toolbar(ui, rect, view, state);
    }
}

const HANDLE: f32 = 14.0;

/// The scale after a corner was dragged from `start` to `now` (preview
/// points, `centre` the preview's): the picture grows with the pointer's
/// distance from the centre.
pub fn corner_scale(scale: f64, centre: egui::Pos2, start: egui::Pos2, now: egui::Pos2) -> f64 {
    let d0 = f64::from(start.distance(centre)).max(1.0);
    let d1 = f64::from(now.distance(centre)).max(1.0);
    (scale * d1 / d0).clamp(1.0, zoom::ZOOM_MAX)
}

/// Handles at the frame's corners: drag out to make the picture bigger, in
/// to make it smaller. While dragging, the outline shows what will be seen.
fn corners(ui: &mut Ui, rect: Rect, view: &ZoomView, state: &mut ZoomState) {
    let centre = rect.center();
    for (i, c) in [
        rect.left_top(),
        rect.right_top(),
        rect.left_bottom(),
        rect.right_bottom(),
    ]
    .into_iter()
    .enumerate()
    {
        let inward = (centre - c).normalized() * (HANDLE * 0.75);
        let hit = Rect::from_center_size(c + inward, egui::vec2(HANDLE, HANDLE));
        let resp = ui.interact(hit, Id::NULL.with(("zoom_corner", i)), Sense::drag());
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(if i == 0 || i == 3 {
                egui::CursorIcon::ResizeNwSe
            } else {
                egui::CursorIcon::ResizeNeSw
            });
        }
        let resp = resp.on_hover_text("Drag to make the picture bigger or smaller");
        if resp.dragged()
            && let Some(p) = resp.interact_pointer_pos()
        {
            let start = p - resp.total_drag_delta().unwrap_or_default();
            state.resize = Some(corner_scale(view.scale, centre, start, p));
        }
        if resp.drag_stopped()
            && let Some(scale) = state.resize.take()
        {
            state.events.push(ZoomEvent::Scale {
                effect: view.effect,
                rel: view.rel,
                scale,
            });
        }
        ui.painter().rect_filled(hit.shrink(2.0), 2, theme::ACCENT);
    }
    if let Some(s) = state.resize {
        // What stays in view: the window shrinks as the scale grows.
        let k = (view.scale / s) as f32;
        let seen = Rect::from_center_size(centre, rect.size() * k);
        ui.painter().rect_stroke(
            seen,
            0,
            Stroke::new(2.0, theme::ACCENT),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            centre,
            egui::Align2::CENTER_CENTER,
            format!("{s:.2}\u{00d7}"),
            egui::FontId::proportional(18.0),
            Color32::WHITE,
        );
    }
}

/// Fit, Fill and Centre over the preview's top-left corner, and the scale.
fn toolbar(ui: &mut Ui, rect: Rect, view: &ZoomView, state: &mut ZoomState) {
    let at = rect.left_top() + egui::vec2(HANDLE * 2.0, 6.0);
    egui::Area::new(Id::NULL.with(("zoom_bar", view.effect.0)))
        .fixed_pos(at)
        .order(egui::Order::Foreground)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("Video {:.2}\u{00d7}", view.scale))
                            .color(theme::TEXT_MUTED),
                    );
                    let mut set = |scale: f64| {
                        state.events.push(ZoomEvent::Scale {
                            effect: view.effect,
                            rel: view.rel,
                            scale,
                        });
                    };
                    if widgets::button(ui, "Fit")
                        .on_hover_text("The whole picture in the frame")
                        .clicked()
                    {
                        set(1.0);
                    }
                    if widgets::button(ui, "Fill")
                        .on_hover_text("The picture covers the frame")
                        .clicked()
                    {
                        let (l, _, w, _) = view.window;
                        state.events.push(ZoomEvent::Place {
                            effect: view.effect,
                            rel: view.rel,
                            scale: view.fill,
                            cx: l + w / 2.0,
                            cy: 0.5,
                        });
                    }
                    if widgets::button(ui, "Centre")
                        .on_hover_text("Look at the middle of the picture here")
                        .clicked()
                    {
                        state.events.push(ZoomEvent::Pan {
                            effect: view.effect,
                            rel: view.rel,
                            cx: 0.5,
                            cy: 0.5,
                        });
                    }
                });
            });
        });
}

/// What the Punch-ins panel is given.
pub struct Input<'a> {
    pub project: &'a Project,
    /// The suggestions proposed and still open, best first.
    pub suggestions: &'a [PunchInSuggestionItem],
    /// A Suggest run is in progress.
    pub suggesting: bool,
}

/// What the panel asked for.
#[derive(Default)]
pub struct Output {
    pub suggest: bool,
    pub accept: Vec<PunchInSuggestionItem>,
    pub reject: Vec<String>,
    pub seek: Option<Ns>,
}

impl ZoomState {
    /// Shows the outcome of a Suggest run (`None` clears it).
    pub fn report_suggest(&mut self, note: Option<String>) {
        self.note = note;
    }

    /// Shows why an Accept was refused (`None`: it went through).
    pub fn report(&mut self, error: Option<String>) {
        self.error = error;
    }

    pub fn forget_pan(&mut self) {
        self.drag = None;
        self.frame_rect = None;
    }

    pub fn show(&mut self, ctx: &egui::Context, input: &Input) -> Output {
        let mut out = Output::default();
        if !self.panel_open {
            return out;
        }
        // An agent can add suggestions at any time and nothing wakes the UI
        // for that (no project change), so look again soon.
        ctx.request_repaint_after(std::time::Duration::from_millis(400));
        let mut open = true;
        egui::Window::new("Punch-ins")
            .id(Id::NULL.with("punch-in-panel"))
            .open(&mut open)
            .default_width(420.0)
            .default_pos(ctx.content_rect().right_top() + egui::vec2(-450.0, 90.0))
            .show(ctx, |ui| self.contents(ui, input, &mut out));
        if !open {
            self.panel_open = false;
        }
        out
    }

    fn contents(&mut self, ui: &mut Ui, input: &Input, out: &mut Output) {
        ui.horizontal(|ui| {
            let busy = input.suggesting;
            if ui
                .add_enabled(!busy, egui::Button::new("Suggest punch-ins"))
                .on_hover_text("Find the peaks of the game log and the talk")
                .clicked()
            {
                self.note = None;
                out.suggest = true;
            }
            if busy {
                ui.spinner();
            }
            if ui
                .add_enabled(
                    !input.suggestions.is_empty(),
                    egui::Button::new("Accept all"),
                )
                .clicked()
            {
                self.error = None;
                out.accept = input.suggestions.to_vec();
            }
            if ui
                .add_enabled(
                    !input.suggestions.is_empty(),
                    egui::Button::new("Reject all"),
                )
                .clicked()
            {
                out.reject = input.suggestions.iter().map(|s| s.id.clone()).collect();
            }
        });
        ui.label(
            RichText::new("Or press Punch in under the preview to zoom at the playhead.")
                .color(theme::TEXT_MUTED),
        );
        if let Some(e) = &self.error {
            ui.colored_label(theme::EV_DEATH, e);
        }
        if let Some(n) = &self.note
            && input.suggestions.is_empty()
            && !n.is_empty()
        {
            ui.label(RichText::new(n).color(theme::TEXT_MUTED));
        }
        ui.separator();
        if input.suggestions.is_empty() {
            ui.label(RichText::new("No suggestions.").color(theme::TEXT_MUTED));
        }
        for s in input.suggestions {
            ui.push_id(&s.id, |ui| {
                ui.horizontal(|ui| {
                    ui.label(widgets::mono_text(format!(
                        "{} for {}",
                        s.at.to_clock(),
                        s.len.to_clock()
                    )));
                    ui.label(
                        RichText::new(format!("score {:.1}", s.score)).color(theme::TEXT_MUTED),
                    );
                    if s.revision != input.project.revision {
                        ui.colored_label(theme::EV_LEVEL, "stale")
                            .on_hover_text("The timeline changed since this was suggested");
                    }
                    if widgets::button(ui, "Go").clicked() {
                        out.seek = Some(s.at);
                    }
                    if widgets::button(ui, "Accept").clicked() {
                        self.error = None;
                        out.accept = vec![s.clone()];
                    }
                    if widgets::button(ui, "Reject").clicked() {
                        out.reject.push(s.id.clone());
                    }
                });
                ui.label(RichText::new(&s.reason).color(theme::TEXT_MUTED));
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::*;

    fn project() -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(10), secs(20))]);
        run(
            &mut p,
            EditCommand::PunchIn {
                clip: vodsmith_core::model::ClipId(10),
                at: secs(12),
                duration: secs(3),
                scale: 2.0,
                cx: 0.5,
                cy: 0.5,
            },
        );
        p
    }

    #[test]
    fn the_view_exists_only_where_the_picture_is_zoomed() {
        let p = project();
        assert!(view(&p, secs(5)).is_none(), "before the clip");
        assert!(view(&p, secs(11)).is_none(), "before the punch-in");
        assert!(view(&p, secs(16)).is_none(), "after it");
        let v = view(&p, secs(13)).expect("held");
        assert_eq!(v.rel, secs(3));
        assert_eq!(v.window, (0.25, 0.25, 0.5, 0.5));
        // Half way up the ease it is already zoomed a bit.
        let v = view(&p, secs(12) + Ns(125_000_000)).unwrap();
        assert!(v.window.2 < 1.0 && v.window.2 > 0.5);
    }

    #[test]
    fn dragging_the_picture_moves_the_window_the_other_way() {
        let w = (0.25, 0.25, 0.5, 0.5);
        // Drag the picture right by 20% of the preview: the window looks
        // 10% of the frame to the left.
        let (cx, cy) = pan_centre(w, 0.2, 0.0);
        assert!((cx - 0.4).abs() < 1e-9 && (cy - 0.5).abs() < 1e-9);
        let (cx, cy) = pan_centre(w, -0.4, 0.2);
        assert!((cx - 0.7).abs() < 1e-9 && (cy - 0.4).abs() < 1e-9);
        // Kept in the frame.
        assert_eq!(pan_centre(w, 5.0, -5.0), (0.0, 1.0));
        // No drag, no change: the centre of the window.
        assert_eq!(pan_centre(w, 0.0, 0.0), (0.5, 0.5));
    }

    #[test]
    fn panning_inside_a_punch_in_replaces_its_centre_keys_in_one_step() {
        let mut p = project();
        let id = p.effects[0].id;
        let cmd = pan_command(&p, id, secs(3), 0.2, 0.7).expect("a command");
        let EditCommand::Batch { commands } = &cmd else {
            panic!("{cmd:?}")
        };
        assert_eq!(commands.len(), 2);
        let after = assert_round_trip(&p, cmd.clone());
        let x = after.effects[0].keys_of(EffectParam::ZoomX).unwrap();
        assert_eq!(x.iter().map(|k| k.value).collect::<Vec<_>>(), [0.2, 0.2]);
        // Panning to where it already looks is nothing.
        run(&mut p, cmd);
        assert!(pan_command(&p, id, secs(3), 0.2, 0.7).is_none());
        // Outside a punch-in there is nothing to pan.
        assert!(pan_command(&p, id, secs(9), 0.2, 0.7).is_none());
    }

    #[test]
    fn a_constant_zoom_is_panned_through_its_params() {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(10), secs(20))]);
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: vodsmith_core::model::EffectOwner::Clip(vodsmith_core::model::ClipId(10)),
                params: EffectParams::Zoom(zoom::ZoomParams {
                    scale: 1.5,
                    ..zoom::ZoomParams::DEFAULT
                }),
                index: None,
            },
        );
        let id = p.effects[0].id;
        let cmd = pan_command(&p, id, secs(1), 0.3, 0.4).unwrap();
        assert!(matches!(
            cmd,
            EditCommand::EditEffect {
                params: Some(_),
                ..
            }
        ));
        let after = assert_round_trip(&p, cmd);
        let EffectParams::Zoom(z) = after.effects[0].params else {
            panic!()
        };
        assert_eq!((z.cx, z.cy), (0.3, 0.4));
    }

    /// A short's video: a constant 3x zoom whose x follows keys.
    fn short_video() -> (Project, EffectId) {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(10), secs(20))]);
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: vodsmith_core::model::EffectOwner::Clip(vodsmith_core::model::ClipId(10)),
                params: EffectParams::Zoom(zoom::ZoomParams {
                    scale: 3.0,
                    ..zoom::ZoomParams::DEFAULT
                }),
                index: None,
            },
        );
        let id = p.effects[0].id;
        let k = |s: i64, value| Key { at: secs(s), value };
        run(
            &mut p,
            EditCommand::SetEffectKeys {
                id,
                param: EffectParam::ZoomX,
                keys: vec![k(0, 0.3), k(5, 0.6), k(10, 0.6)],
            },
        );
        (p, id)
    }

    #[test]
    fn panning_a_short_keeps_its_crop_motion_and_keys_the_playhead() {
        let (p, id) = short_video();
        let after = assert_round_trip(&p, pan_command(&p, id, secs(2), 0.5, 0.4).unwrap());
        let e = &after.effects[0];
        let x: Vec<(Ns, f64)> = e
            .keys_of(EffectParam::ZoomX)
            .unwrap()
            .iter()
            .map(|k| (k.at, k.value))
            .collect();
        assert_eq!(
            x,
            [
                (secs(0), 0.3),
                (secs(2), 0.5),
                (secs(5), 0.6),
                (secs(10), 0.6)
            ]
        );
        let EffectParams::Zoom(z) = e.params else {
            panic!()
        };
        assert_eq!((z.scale, z.cy), (3.0, 0.4), "y has no keys: its value");
        // On a key: that key changes.
        let after = assert_round_trip(&p, pan_command(&p, id, secs(5), 0.7, 0.5).unwrap());
        let x = after.effects[0].keys_of(EffectParam::ZoomX).unwrap();
        assert_eq!(x.len(), 3);
        assert_eq!(x[1].value, 0.7);
    }

    #[test]
    fn resizing_sets_a_constant_scale_or_scales_the_punch_in() {
        let (p, id) = short_video();
        let v = view(&p, secs(12)).expect("a constant zoom shows");
        assert!(v.resizable && v.scale == 3.0);
        let after = assert_round_trip(&p, scale_command(&p, id, secs(2), 2.0).unwrap());
        let EffectParams::Zoom(z) = after.effects[0].params else {
            panic!()
        };
        assert_eq!(z.scale, 2.0);
        assert!(
            after.effects[0].keys_of(EffectParam::ZoomX).is_some(),
            "the crop stays"
        );
        // Fit (1x) still shows, so it can be made bigger again.
        let fitted = assert_round_trip(&p, scale_command(&p, id, secs(2), 1.0).unwrap());
        assert!(view(&fitted, secs(12)).is_some());
        // Fill: the scale and the centre in one command.
        let cmd = place_command(&p, id, secs(2), Some(2.5), 0.4, 0.5).unwrap();
        let after = assert_round_trip(&p, cmd);
        let EffectParams::Zoom(z) = after.effects[0].params else {
            panic!()
        };
        assert_eq!((z.scale, z.cy), (2.5, 0.5));
        // A punch-in: the held part doubles, the ease ends stay at 1.
        let p = project();
        let id = p.effects[0].id;
        let after = assert_round_trip(&p, scale_command(&p, id, secs(3), 3.0).unwrap());
        let s: Vec<f64> = after.effects[0]
            .keys_of(EffectParam::ZoomScale)
            .unwrap()
            .iter()
            .map(|k| k.value)
            .collect();
        assert_eq!(s, [1.0, 3.0, 3.0, 1.0]);
        assert!(
            scale_command(&p, id, secs(9), 3.0).is_none(),
            "between punch-ins"
        );
        assert!(view(&p, secs(9)).is_none());
    }

    #[test]
    fn a_corner_drag_scales_with_the_distance_from_the_centre() {
        let c = pos2(100.0, 100.0);
        let s = corner_scale(2.0, c, pos2(0.0, 0.0), pos2(-50.0, -50.0));
        assert!((s - 3.0).abs() < 1e-3, "{s}");
        assert_eq!(corner_scale(2.0, c, pos2(0.0, 0.0), pos2(90.0, 90.0)), 1.0);
        assert_eq!(
            corner_scale(3.0, c, pos2(0.0, 0.0), pos2(-500.0, 0.0)),
            zoom::ZOOM_MAX
        );
    }
}
