//! Editing a censor box on the preview.
//!
//! A censor is a track effect with a timeline range and an animated box
//! (`x y w h`, fractions of the frame). Here:
//! - the box is drawn over the preview with eight handles; dragging or
//!   resizing it sets a key at the playhead (all four parameters in one
//!   `Batch`, so one undo step);
//! - a key strip under the preview is the Shorts crop strip
//!   (`crop_overlay::strip`) fed with the censor's key times, so it behaves
//!   the same: click to jump, click a diamond to select it, drag it to move
//!   it in time, Delete removes it;
//! - "Draw censor" in the transport row turns the preview into a drawing
//!   surface: a drag adds a censor at the playhead on the first video track.
//!
//! Drawing and pointer handling stay in [`overlay`] and [`CensorState`]; what
//! the pointer did leaves as [`CensorEvent`]s and [`CensorState::apply`]
//! turns them into commands, so the logic is plain functions the tests call.

use egui::{Color32, Id, Rect, Sense, Stroke, Ui, pos2, vec2};
use vodsmith_core::censor::{CensorParams, MIN_SIDE, RECT_PARAMS};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{Effect, EffectOwner, EffectParam, EffectParams, Key};
use vodsmith_core::model::{EffectId, Project, TrackKind};
use vodsmith_core::time::{FrameRate, Ns};

use super::crop_overlay::{CropEvent, CropState, CropView};
use super::theme;

/// `x y w h`, fractions of the frame.
pub type Rect4 = [f64; 4];

const HANDLE: f32 = 9.0;
/// How long a box drawn on the preview shows.
const NEW_LEN: Ns = Ns(5_000_000_000);

/// Which part of the box a drag holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Body,
    N,
    S,
    E,
    W,
    Ne,
    Nw,
    Se,
    Sw,
}

impl Handle {
    pub const ALL: [Handle; 9] = [
        Handle::Body,
        Handle::N,
        Handle::S,
        Handle::E,
        Handle::W,
        Handle::Ne,
        Handle::Nw,
        Handle::Se,
        Handle::Sw,
    ];

    fn sides(self) -> (bool, bool, bool, bool) {
        // (west, east, north, south)
        match self {
            Handle::Body => (false, false, false, false),
            Handle::N => (false, false, true, false),
            Handle::S => (false, false, false, true),
            Handle::E => (false, true, false, false),
            Handle::W => (true, false, false, false),
            Handle::Ne => (false, true, true, false),
            Handle::Nw => (true, false, true, false),
            Handle::Se => (false, true, false, true),
            Handle::Sw => (true, false, false, true),
        }
    }

    fn cursor(self) -> egui::CursorIcon {
        match self {
            Handle::Body => egui::CursorIcon::Grab,
            Handle::N | Handle::S => egui::CursorIcon::ResizeVertical,
            Handle::E | Handle::W => egui::CursorIcon::ResizeHorizontal,
            Handle::Ne | Handle::Sw => egui::CursorIcon::ResizeNeSw,
            Handle::Nw | Handle::Se => egui::CursorIcon::ResizeNwSe,
        }
    }

    /// Where the handle sits on the box rect.
    fn anchor(self, r: Rect) -> egui::Pos2 {
        let (w, e, n, s) = self.sides();
        let x = if w {
            r.left()
        } else if e {
            r.right()
        } else {
            r.center().x
        };
        let y = if n {
            r.top()
        } else if s {
            r.bottom()
        } else {
            r.center().y
        };
        pos2(x, y)
    }
}

/// `r` moved by `(dx, dy)` (fractions of the frame) by `handle`: the body
/// moves, an edge or corner resizes. The result stays inside the frame and
/// keeps at least [`MIN_SIDE`] on each side.
pub fn drag_rect(handle: Handle, r: Rect4, dx: f64, dy: f64) -> Rect4 {
    let [x, y, w, h] = r;
    let (mut l, mut t, mut rr, mut b) = (x, y, x + w, y + h);
    let (west, east, north, south) = handle.sides();
    if handle == Handle::Body {
        let dx = dx.clamp(-l, 1.0 - rr);
        let dy = dy.clamp(-t, 1.0 - b);
        (l, rr, t, b) = (l + dx, rr + dx, t + dy, b + dy);
    } else {
        if west {
            l = (l + dx).clamp(0.0, rr - MIN_SIDE);
        }
        if east {
            rr = (rr + dx).clamp(l + MIN_SIDE, 1.0);
        }
        if north {
            t = (t + dy).clamp(0.0, b - MIN_SIDE);
        }
        if south {
            b = (b + dy).clamp(t + MIN_SIDE, 1.0);
        }
    }
    [l, t, rr - l, b - t]
}

/// The rect spanned by two corner points of a drag, as fractions of the
/// preview, clipped to the frame.
pub fn rect_from_corners(a: egui::Pos2, b: egui::Pos2, frame: Rect) -> Rect4 {
    let f = |p: egui::Pos2| {
        (
            f64::from((p.x - frame.left()) / frame.width().max(1.0)).clamp(0.0, 1.0),
            f64::from((p.y - frame.top()) / frame.height().max(1.0)).clamp(0.0, 1.0),
        )
    };
    let ((ax, ay), (bx, by)) = (f(a), f(b));
    let (l, r) = (ax.min(bx), ax.max(bx));
    let (t, bt) = (ay.min(by), ay.max(by));
    [l, t, r - l, bt - t]
}

fn on_screen(r: Rect4, frame: Rect) -> Rect {
    Rect::from_min_size(
        pos2(
            frame.left() + frame.width() * r[0] as f32,
            frame.top() + frame.height() * r[1] as f32,
        ),
        vec2(frame.width() * r[2] as f32, frame.height() * r[3] as f32),
    )
}

// --- Selection (which censor the preview edits) --------------------------

fn selected_id() -> Id {
    Id::NULL.with("censor_selected")
}

/// The censor whose box the preview shows.
pub fn selected(ctx: &egui::Context) -> Option<EffectId> {
    ctx.data(|d| d.get_temp::<Option<EffectId>>(selected_id()))
        .flatten()
}

/// Shows (or, with `None`, hides) the box of a censor on the preview.
pub fn select(ctx: &egui::Context, id: Option<EffectId>) {
    ctx.data_mut(|d| d.insert_temp(selected_id(), id));
}

// --- Keys -----------------------------------------------------------------

fn near(a: Ns, b: Ns, frame: Ns) -> bool {
    (a.0 - b.0).abs() * 2 < frame.0.max(1)
}

/// The times (timeline) at which any of the box's four parameters has a key,
/// sorted. Keys of different parameters at the same time are one.
pub fn key_times(e: &Effect) -> Vec<Ns> {
    let mut v: Vec<Ns> = RECT_PARAMS
        .iter()
        .filter_map(|p| e.keys_of(*p))
        .flat_map(|k| k.iter().map(|k| k.at))
        .collect();
    v.sort();
    v.dedup();
    v
}

/// The box at timeline time `t`.
pub fn rect_at(e: &Effect, t: Ns) -> Option<Rect4> {
    let mut r = [0.0; 4];
    for (i, p) in RECT_PARAMS.iter().enumerate() {
        r[i] = e.value_at(*p, t)?;
    }
    Some(r)
}

fn params_of(e: &Effect) -> Option<CensorParams> {
    match e.params {
        EffectParams::Censor(c) => Some(c),
        _ => None,
    }
}

fn batch(mut commands: Vec<EditCommand>) -> Option<EditCommand> {
    match commands.len() {
        0 => None,
        1 => commands.pop(),
        _ => Some(EditCommand::Batch { commands }),
    }
}

/// `keys` with the key at `at` (within half a frame) set to `value`, or one
/// added there.
fn with_key(keys: &[Key], at: Ns, value: f64, frame: Ns) -> Vec<Key> {
    let mut out = keys.to_vec();
    match out.iter_mut().find(|k| near(k.at, at, frame)) {
        Some(k) => k.value = value,
        None => {
            out.push(Key { at, value });
            out.sort_by_key(|k| k.at);
        }
    }
    out
}

fn set_keys(e: &Effect, p: EffectParam, keys: Vec<Key>) -> Option<EditCommand> {
    let same = e.keys_of(p).unwrap_or(&[]) == keys.as_slice();
    (!same).then_some(EditCommand::SetEffectKeys {
        id: e.id,
        param: p,
        keys,
    })
}

/// The command that sets the box to `rect` at timeline time `at`: a key on
/// each of the four parameters (replacing one within half a frame), in one
/// `Batch`. `None` if nothing would change.
pub fn set_rect_command(e: &Effect, at: Ns, rect: Rect4, frame: Ns) -> Option<EditCommand> {
    let mut cmds = Vec::new();
    for (i, p) in RECT_PARAMS.iter().enumerate() {
        let keys = with_key(e.keys_of(*p).unwrap_or(&[]), at, rect[i], frame);
        cmds.extend(set_keys(e, *p, keys));
    }
    batch(cmds)
}

/// The key at `index` of [`key_times`], moved to `to` (kept a frame from its
/// neighbours and inside the range). Returns the command and the key's time.
pub fn move_key_command(e: &Effect, index: usize, to: Ns, frame: Ns) -> Option<(EditCommand, Ns)> {
    let c = params_of(e)?;
    let times = key_times(e);
    let from = *times.get(index)?;
    let lo = index
        .checked_sub(1)
        .map_or(c.start, |i| times[i] + frame)
        .max(c.start);
    let hi = times
        .get(index + 1)
        .map_or(c.end, |t| *t - frame)
        .min(c.end);
    let at = if hi < lo { from } else { to.max(lo).min(hi) };
    if at == from {
        return None;
    }
    let mut cmds = Vec::new();
    for p in RECT_PARAMS {
        let Some(keys) = e.keys_of(p) else { continue };
        let moved: Vec<Key> = keys
            .iter()
            .map(|k| {
                if near(k.at, from, frame) {
                    Key { at, value: k.value }
                } else {
                    *k
                }
            })
            .collect();
        cmds.extend(set_keys(e, p, moved));
    }
    Some((batch(cmds)?, at))
}

/// Removes the key at `index` of [`key_times`] from the four parameters. A
/// parameter left without keys keeps the value of the removed key as its
/// static value, so the box stays where it was.
pub fn delete_key_command(e: &Effect, index: usize, frame: Ns) -> Option<EditCommand> {
    let mut c = params_of(e)?;
    let at = *key_times(e).get(index)?;
    let mut cmds = Vec::new();
    for p in RECT_PARAMS {
        let Some(keys) = e.keys_of(p) else { continue };
        let Some(gone) = keys.iter().find(|k| near(k.at, at, frame)) else {
            continue;
        };
        let rest: Vec<Key> = keys.iter().filter(|k| *k != gone).copied().collect();
        if rest.is_empty() {
            c = c.with_rect_value(p, gone.value)?;
        }
        cmds.extend(set_keys(e, p, rest));
    }
    if c != params_of(e)? {
        cmds.insert(
            0,
            EditCommand::EditEffect {
                id: e.id,
                enabled: None,
                params: Some(EffectParams::Censor(c)),
            },
        );
    }
    batch(cmds)
}

/// The index in [`key_times`] of the `n`th key inside the range (what the
/// strip lists).
fn full_index(e: &Effect, n: usize) -> Option<usize> {
    let c = params_of(e)?;
    key_times(e)
        .iter()
        .enumerate()
        .filter(|(_, t)| **t >= c.start && **t <= c.end)
        .nth(n)
        .map(|(i, _)| i)
}

/// The command for a box drawn on the preview: a blur over `rect` from the
/// playhead for five seconds (cut to the timeline's end) on the first video
/// track (else the first overlay track).
pub fn add_command(project: &Project, rect: Rect4, playhead: Ns) -> Result<EditCommand, String> {
    let track = [TrackKind::Video, TrackKind::Overlay]
        .iter()
        .find_map(|k| project.tracks.iter().find(|t| t.kind == *k))
        .ok_or("There is no video track to censor")?;
    let start = project.settings.fps.snap(playhead);
    let end = (start + NEW_LEN).min(project.timeline_duration());
    if end <= start {
        return Err("Move the playhead onto the timeline to add a censor".to_string());
    }
    let [x, y, w, h] = rect;
    Ok(EditCommand::AddEffect {
        owner: EffectOwner::Track(track.id),
        params: EffectParams::Censor(CensorParams {
            start,
            end,
            x,
            y,
            w,
            h,
            ..CensorParams::DEFAULT
        }),
        index: None,
    })
}

// --- What the preview shows ---------------------------------------------

/// What the preview and strip show of the selected censor.
#[derive(Clone, Debug, PartialEq)]
pub struct CensorView {
    pub id: EffectId,
    /// The box at the playhead; `None` when the playhead is outside the range.
    pub rect: Option<Rect4>,
    /// The range, to say where the box shows.
    pub start: Ns,
    pub end: Ns,
    /// Key times relative to `start`, for the strip.
    pub keys: Vec<Ns>,
    /// The playhead relative to `start`, when inside the range.
    pub at: Option<Ns>,
    pub selected_key: Option<usize>,
}

impl CensorView {
    /// The strip's view: the Shorts strip with this censor's keys.
    fn strip_view(&self) -> CropView {
        CropView {
            x: 0.5,
            window: 1.0,
            bounds: (0.0, 1.0),
            preview: false,
            keys: self.keys.clone(),
            len: self.end - self.start,
            at: self.at,
            selected_key: self.selected_key,
        }
    }
}

/// The view of the censor `id`, if it exists, in a project with a box of its
/// own (a stale selection shows nothing).
pub fn view(
    project: &Project,
    id: Option<EffectId>,
    playhead: Ns,
    selected_key: Option<usize>,
) -> Option<CensorView> {
    let e = project.effect(id?)?;
    let c = params_of(e)?;
    let inside = playhead >= c.start && playhead <= c.end;
    let times = key_times(e);
    let keys: Vec<Ns> = times
        .iter()
        .filter(|t| **t >= c.start && **t <= c.end)
        .map(|t| *t - c.start)
        .collect();
    Some(CensorView {
        id: e.id,
        rect: inside.then(|| rect_at(e, playhead)).flatten(),
        start: c.start,
        end: c.end,
        at: inside.then(|| playhead - c.start),
        selected_key: selected_key.filter(|i| *i < keys.len()),
        keys,
    })
}

// --- Pointer state and events ----------------------------------------------

/// What the user did on the preview.
#[derive(Clone, Debug, PartialEq)]
pub enum CensorEvent {
    /// The box was dragged or resized to this rect.
    SetRect(Rect4),
    /// A box was drawn on the preview.
    Draw(Rect4),
}

struct Drag {
    handle: Handle,
    from: Rect4,
    /// Pointer travel since the press, fractions of the frame.
    delta: (f64, f64),
}

/// Pointer state between frames, and where things were drawn (the UI tests
/// aim at these).
#[derive(Default)]
pub struct CensorState {
    /// "Censor box" is on: a drag on the preview draws a new box.
    pub draw_mode: bool,
    drag: Option<Drag>,
    drawing: Option<(egui::Pos2, egui::Pos2)>,
    pub events: Vec<CensorEvent>,
    /// The strip is the Shorts one; it fills this state with its events.
    pub strip: CropState,
    pub sel_key: Option<usize>,
    delete_key: bool,
    /// Select the newest censor next frame (one was just added).
    pub select_newest: bool,
    pub box_rect: Option<Rect>,
    /// The preview rect while "Censor box" is on.
    pub frame_rect: Option<Rect>,
    pub handle_rects: Vec<(Handle, Rect)>,
}

/// The result of [`CensorState::apply`].
#[derive(Default)]
pub struct Output {
    pub edits: Vec<EditCommand>,
    pub seek: Option<Ns>,
    pub error: Option<String>,
}

impl CensorState {
    /// No censor is shown: forget where its box and keys were drawn.
    pub fn forget_drawn(&mut self) {
        self.box_rect = None;
        self.handle_rects.clear();
        self.strip.key_rects.clear();
    }

    /// Claims Delete for the selected key before the keymap sees it.
    pub fn claim_delete(&mut self, ctx: &egui::Context, shown: bool) {
        if !shown || self.sel_key.is_none() || ctx.egui_wants_keyboard_input() {
            return;
        }
        let hit = ctx.input_mut(|i| {
            let a = i.consume_key(egui::Modifiers::NONE, egui::Key::Delete);
            let b = i.consume_key(egui::Modifiers::NONE, egui::Key::Backspace);
            a || b
        });
        self.delete_key |= hit;
    }

    /// Turns what the pointer did (and a claimed Delete) into commands.
    pub fn apply(
        &mut self,
        project: &Project,
        id: Option<EffectId>,
        playhead: Ns,
        select: &mut Option<Option<EffectId>>,
    ) -> Output {
        let mut out = Output::default();
        let events = std::mem::take(&mut self.events);
        let strip = std::mem::take(&mut self.strip.events);
        let fps: FrameRate = project.settings.fps;
        let frame = fps.frame_duration_approx();
        let effect = id.and_then(|i| project.effect(i));
        let range = effect.and_then(params_of).map(|c| (c.start, c.end));
        for ev in events {
            match ev {
                CensorEvent::SetRect(rect) => {
                    let (Some(e), Some((s, en))) = (effect, range) else {
                        continue;
                    };
                    if playhead < s || playhead > en {
                        out.error = Some(
                            "Move the playhead into the censor's range to edit its box".into(),
                        );
                        continue;
                    }
                    out.edits
                        .extend(set_rect_command(e, fps.snap(playhead), rect, frame));
                }
                CensorEvent::Draw(rect) => match add_command(project, rect, playhead) {
                    Ok(cmd) => {
                        out.edits.push(cmd);
                        self.select_newest = true;
                    }
                    Err(m) => out.error = Some(m),
                },
            }
        }
        for ev in strip {
            let (Some(e), Some((s, _))) = (effect, range) else {
                continue;
            };
            match ev {
                CropEvent::Select(i) => self.sel_key = i,
                CropEvent::Seek(rel) => out.seek = Some(s + rel),
                CropEvent::MoveKey { index, to } => {
                    if let Some(i) = full_index(e, index)
                        && let Some((cmd, _)) = move_key_command(e, i, s + to, frame)
                    {
                        out.edits.push(cmd);
                    }
                }
                CropEvent::SetX(_) => {}
            }
        }
        if std::mem::take(&mut self.delete_key)
            && let (Some(e), Some(i)) = (effect, self.sel_key)
        {
            if let Some(idx) = full_index(e, i) {
                out.edits.extend(delete_key_command(e, idx, frame));
            }
            self.sel_key = None;
        }
        if self.select_newest
            && let Some(newest) = project
                .effects
                .iter()
                .filter(|e| e.kind() == vodsmith_core::effect::EffectKind::Censor)
                .map(|e| e.id)
                .max()
            && Some(newest) != id
        {
            // The effect appears after the edit has run: the next frame.
            *select = Some(Some(newest));
            self.select_newest = false;
        }
        out
    }
}

// --- Drawing -----------------------------------------------------------------

/// Draws the box of `view` over the preview rect `frame` with its handles and
/// handles the pointer on it.
pub fn overlay(ui: &mut Ui, frame: Rect, view: &CensorView, state: &mut CensorState) {
    state.box_rect = None;
    state.handle_rects.clear();
    let Some(base) = view.rect else {
        let p = ui.painter();
        p.text(
            pos2(frame.center().x, frame.top() + 18.0),
            egui::Align2::CENTER_CENTER,
            "Move the playhead into the censor's range to edit its box",
            egui::FontId::proportional(theme::BASE_PX),
            theme::TEXT,
        );
        return;
    };
    let live = state
        .drag
        .as_ref()
        .map_or(base, |d| drag_rect(d.handle, d.from, d.delta.0, d.delta.1));
    let r = on_screen(live, frame);
    state.box_rect = Some(r);
    ui.painter()
        .rect_filled(r, 0, theme::ACCENT.gamma_multiply(0.18));
    ui.painter().rect_stroke(
        r,
        0,
        Stroke::new(2.0, theme::ACCENT),
        egui::StrokeKind::Inside,
    );
    for h in Handle::ALL {
        let hit = if h == Handle::Body {
            r.shrink(HANDLE / 2.0)
        } else {
            Rect::from_center_size(h.anchor(r), vec2(HANDLE * 1.6, HANDLE * 1.6))
        };
        if hit.width() <= 0.0 || hit.height() <= 0.0 {
            continue;
        }
        state.handle_rects.push((h, hit));
        let id = ui.make_persistent_id(("censor_handle", h as u8));
        let resp = ui.interact(hit, id, Sense::drag());
        if resp.hovered() || resp.dragged() {
            ui.ctx().set_cursor_icon(h.cursor());
        }
        if resp.drag_started() {
            state.drag = Some(Drag {
                handle: h,
                from: base,
                delta: (0.0, 0.0),
            });
        }
        if resp.dragged()
            && let Some(d) = state.drag.as_mut()
            && d.handle == h
        {
            let dd = resp.drag_delta();
            d.delta.0 += f64::from(dd.x / frame.width().max(1.0));
            d.delta.1 += f64::from(dd.y / frame.height().max(1.0));
        }
        if resp.drag_stopped()
            && let Some(d) = state.drag.take()
        {
            state.events.push(CensorEvent::SetRect(drag_rect(
                d.handle, d.from, d.delta.0, d.delta.1,
            )));
        }
        if h != Handle::Body {
            ui.painter()
                .rect_filled(hit.shrink(HANDLE * 0.3), 1, theme::ACCENT);
        }
    }
}

/// The drawing surface of "Censor box": a drag over the preview makes a box.
pub fn draw_layer(ui: &mut Ui, frame: Rect, state: &mut CensorState) {
    state.frame_rect = Some(frame);
    let id = ui.make_persistent_id("censor_draw_layer");
    let resp = ui.interact(frame, id, Sense::drag());
    ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    if resp.drag_started()
        && let Some(p) = ui.input(|i| i.pointer.press_origin())
    {
        state.drawing = Some((p, p));
    }
    if resp.dragged()
        && let (Some((a, _)), Some(now)) = (state.drawing, resp.interact_pointer_pos())
    {
        state.drawing = Some((a, now));
    }
    if let Some((a, b)) = state.drawing {
        let r = on_screen(rect_from_corners(a, b, frame), frame);
        ui.painter()
            .rect_filled(r, 0, Color32::from_black_alpha(90));
        ui.painter().rect_stroke(
            r,
            0,
            Stroke::new(2.0, theme::ACCENT),
            egui::StrokeKind::Inside,
        );
    }
    if resp.drag_stopped()
        && let Some((a, b)) = state.drawing.take()
    {
        let rect = rect_from_corners(a, b, frame);
        if rect[2] >= MIN_SIDE && rect[3] >= MIN_SIDE {
            state.events.push(CensorEvent::Draw(rect));
        }
        state.draw_mode = false;
    }
}

/// The strip under the preview for `view`.
pub fn strip(ui: &mut Ui, rect: Rect, view: &CensorView, state: &mut CensorState) {
    super::crop_overlay::strip(ui, rect, &view.strip_view(), &mut state.strip);
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::{EffectId, TrackId};
    use vodsmith_core::testutil::*;

    const FRAME: Ns = Ns(16_666_666);

    fn same(a: Rect4, b: Rect4) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-9)
    }

    fn effect_with(keys: &[(EffectParam, &[(i64, f64)])]) -> Effect {
        let mut e = Effect {
            id: EffectId(5),
            owner: EffectOwner::Track(TrackId(1)),
            enabled: true,
            params: EffectParams::Censor(CensorParams {
                start: secs(1),
                end: secs(9),
                ..CensorParams::DEFAULT
            }),
            keys: Vec::new(),
        };
        for (p, k) in keys {
            e.set_keys(
                *p,
                k.iter()
                    .map(|(t, v)| Key {
                        at: secs(*t),
                        value: *v,
                    })
                    .collect(),
            );
        }
        e
    }

    #[test]
    fn dragging_the_body_keeps_the_box_inside_the_frame() {
        let r = [0.4, 0.4, 0.2, 0.2];
        assert!(same(
            drag_rect(Handle::Body, r, 0.1, -0.1),
            [0.5, 0.3, 0.2, 0.2]
        ));
        let r = drag_rect(Handle::Body, r, 5.0, 5.0);
        assert!((r[0] + r[2] - 1.0).abs() < 1e-9 && (r[1] + r[3] - 1.0).abs() < 1e-9);
        assert!((r[2] - 0.2).abs() < 1e-9 && (r[3] - 0.2).abs() < 1e-9);
    }

    #[test]
    fn handles_resize_and_keep_a_minimum_side() {
        let r = [0.4, 0.4, 0.2, 0.2];
        let e = drag_rect(Handle::E, r, 0.1, 9.0);
        assert!(same(e, [0.4, 0.4, 0.3, 0.2]), "{e:?}");
        let nw = drag_rect(Handle::Nw, r, -0.1, -0.1);
        assert!((nw[0] - 0.3).abs() < 1e-9 && (nw[2] - 0.3).abs() < 1e-9);
        assert!((nw[1] - 0.3).abs() < 1e-9 && (nw[3] - 0.3).abs() < 1e-9);
        let squeezed = drag_rect(Handle::W, r, 1.0, 0.0);
        assert!((squeezed[2] - MIN_SIDE).abs() < 1e-9);
        assert!(
            (squeezed[0] + squeezed[2] - 0.6).abs() < 1e-9,
            "right edge stays"
        );
    }

    #[test]
    fn a_drawn_rect_is_the_two_corners_in_any_order() {
        let frame = Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 200.0));
        let r = rect_from_corners(pos2(300.0, 150.0), pos2(200.0, 100.0), frame);
        assert_eq!(r, [0.25, 0.25, 0.25, 0.25]);
        let out = rect_from_corners(pos2(0.0, 0.0), pos2(1000.0, 1000.0), frame);
        assert_eq!(out, [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn setting_the_box_keys_all_four_parameters_in_one_batch() {
        let e = effect_with(&[]);
        let cmd = set_rect_command(&e, secs(3), [0.1, 0.2, 0.3, 0.4], FRAME).unwrap();
        let EditCommand::Batch { commands } = cmd else {
            panic!("one batch");
        };
        assert_eq!(commands.len(), 4);
        // Again with the same values: nothing to do.
        let mut after = e.clone();
        for (i, p) in RECT_PARAMS.iter().enumerate() {
            after.set_keys(
                *p,
                vec![Key {
                    at: secs(3),
                    value: [0.1, 0.2, 0.3, 0.4][i],
                }],
            );
        }
        assert!(set_rect_command(&after, secs(3), [0.1, 0.2, 0.3, 0.4], FRAME).is_none());
        // A key within half a frame is moved, not added.
        let near =
            set_rect_command(&after, secs(3) + Ns(1000), [0.5, 0.2, 0.3, 0.4], FRAME).unwrap();
        let EditCommand::SetEffectKeys { keys, .. } = near else {
            panic!("only x changed");
        };
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].value, 0.5);
    }

    #[test]
    fn moving_a_key_moves_the_keys_of_every_parameter_at_that_time() {
        let both: &[(i64, f64)] = &[(2, 0.1), (6, 0.5)];
        let e = effect_with(&[(EffectParam::CensorX, both), (EffectParam::CensorY, both)]);
        let (cmd, at) = move_key_command(&e, 1, secs(7), FRAME).unwrap();
        assert_eq!(at, secs(7));
        let EditCommand::Batch { commands } = cmd else {
            panic!()
        };
        assert_eq!(commands.len(), 2);
        // Not past the range end or onto its neighbour.
        let (_, at) = move_key_command(&e, 1, secs(50), FRAME).unwrap();
        assert_eq!(at, secs(9));
        let (_, at) = move_key_command(&e, 1, secs(0), FRAME).unwrap();
        assert_eq!(at, secs(2) + FRAME);
    }

    #[test]
    fn deleting_the_last_key_leaves_the_static_box_where_it_was() {
        let e = effect_with(&[(EffectParam::CensorX, &[(2, 0.7)])]);
        let cmd = delete_key_command(&e, 0, FRAME).unwrap();
        let EditCommand::Batch { commands } = cmd else {
            panic!()
        };
        assert!(matches!(
            &commands[0],
            EditCommand::EditEffect {
                params: Some(EffectParams::Censor(c)), ..
            } if c.x == 0.7
        ));
        assert!(matches!(
            &commands[1],
            EditCommand::SetEffectKeys { keys, .. } if keys.is_empty()
        ));
        // With two keys, the other stays and the statics do not change.
        let e = effect_with(&[(EffectParam::CensorX, &[(2, 0.7), (4, 0.2)])]);
        let cmd = delete_key_command(&e, 0, FRAME).unwrap();
        assert!(matches!(cmd, EditCommand::SetEffectKeys { ref keys, .. } if keys.len() == 1));
    }

    #[test]
    fn a_box_drawn_becomes_five_seconds_of_blur_on_the_first_video_track() {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(20))]);
        let cmd = add_command(&p, [0.1, 0.1, 0.3, 0.3], secs(4)).unwrap();
        let EditCommand::AddEffect {
            owner,
            params: EffectParams::Censor(c),
            ..
        } = cmd
        else {
            panic!()
        };
        assert_eq!(owner, EffectOwner::Track(V1));
        assert_eq!((c.start, c.end), (secs(4), secs(9)));
        assert_eq!((c.x, c.w), (0.1, 0.3));
        // Near the end the range is cut to the timeline.
        let EditCommand::AddEffect {
            params: EffectParams::Censor(c),
            ..
        } = add_command(&p, [0.1, 0.1, 0.3, 0.3], secs(18)).unwrap()
        else {
            panic!()
        };
        assert_eq!(c.end, secs(20));
        assert!(add_command(&p, [0.1, 0.1, 0.3, 0.3], secs(30)).is_err());
    }

    #[test]
    fn the_view_has_the_box_at_the_playhead_and_keys_relative_to_the_range() {
        let e = effect_with(&[(EffectParam::CensorX, &[(2, 0.2), (6, 0.6)])]);
        let mut p = project_with_assets();
        p.effects.push(e);
        let v = view(&p, Some(EffectId(5)), secs(4), Some(1)).unwrap();
        assert_eq!(v.keys, vec![secs(1), secs(5)]);
        assert_eq!(v.at, Some(secs(3)));
        assert!((v.rect.unwrap()[0] - 0.4).abs() < 1e-9);
        assert_eq!(v.selected_key, Some(1));
        let outside = view(&p, Some(EffectId(5)), secs(0), None).unwrap();
        assert!(outside.rect.is_none() && outside.at.is_none());
        assert!(view(&p, Some(EffectId(99)), secs(4), None).is_none());
    }
}
