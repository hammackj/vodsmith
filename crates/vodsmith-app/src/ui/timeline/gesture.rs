//! Timeline input in the order `handle_input` runs it: the frame's input
//! sampled once, the wheel, the keys, the razor line, then the pointer
//! gesture in three phases. `press` hit tests a new press and starts a
//! `Gesture`, `update` turns a press past the slop into a drag and follows
//! the pointer, and `release` issues the gesture's one edit (or its click)
//! and clears the drag visuals. The last double-click handlers open the
//! marker rename and the inspectors.

use egui::{Key, Modifiers, Pos2, Rect, Ui, Vec2};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{ClipId, Project, TrackKind};
use vodsmith_core::time::Ns;
use vodsmith_engine::SeekMode;

use super::drag::Drag;
use super::fades::{self, Side};
use super::geometry::Hit;
use super::snap::SnapContext;
use super::{
    DRAG_SLOP_PX, Gesture, Rename, RenameTarget, TimelineState, clear_drag_visuals, cut_click,
    cuts, end_preview, in_cut_area, paint, scrub_to, snap_with, snapped_time, transitions, zoom,
};

/// The wheel, modifiers, primary button, pointer and shortcut keys, read
/// once at the start of the frame so every phase sees the same input.
pub(super) struct FrameInput {
    pub scroll: Vec2,
    pub zoom: f32,
    pub mods: Modifiers,
    pub pressed: bool,
    pub released: bool,
    pub down: bool,
    /// The pointer in screen coordinates.
    pub pos: Option<Pos2>,
    pub escape: bool,
    /// N without modifiers: toggle snapping.
    pub snap_key: bool,
    /// F3: toggle the draw-time overlay.
    pub overlay_key: bool,
}

impl FrameInput {
    pub fn sample(ui: &Ui) -> Self {
        ui.input(|i| FrameInput {
            scroll: i.smooth_scroll_delta,
            zoom: i.zoom_delta(),
            mods: i.modifiers,
            pressed: i.pointer.primary_pressed(),
            released: i.pointer.primary_released(),
            down: i.pointer.primary_down(),
            pos: i.pointer.latest_pos(),
            escape: i.key_pressed(Key::Escape),
            snap_key: i.key_pressed(Key::N) && !i.modifiers.any(),
            overlay_key: i.key_pressed(Key::F3),
        })
    }
}

/// Wheel (see `zoom::wheel_action`): Ctrl+wheel and pinch always zoom
/// around the pointer; the plain wheel zooms, or scrolls with the
/// Kdenlive-style setting; Shift scrolls; Alt or the headers scroll tracks.
pub(super) fn wheel(
    ui: &Ui,
    state: &mut TimelineState,
    project: &Project,
    rect: Rect,
    response: &egui::Response,
    input: &FrameInput,
) {
    let (scroll, zoom, mods) = (input.scroll, input.zoom, input.mods);
    let duration = project.timeline_duration();
    if let (true, Some(p)) = (response.hovered(), response.hover_pos()) {
        let x = p.x - rect.min.x;
        let over_headers = x < state.view.header_w;
        let kdenlive = zoom::kdenlive_wheel(ui.ctx());
        let wheel = zoom::wheel_action(kdenlive, over_headers, mods.alt, mods.shift);
        if zoom != 1.0 {
            state.view.zoom_at(x, f64::from(zoom), duration);
            state.touch_view();
        } else if mods.command && scroll.y != 0.0 && !over_headers {
            // (egui turns Ctrl+wheel into `zoom` itself; this is the fallback.)
            state
                .view
                .zoom_at(x, f64::from(scroll.y * 0.01).exp(), duration);
            state.touch_view();
        } else if scroll != Vec2::ZERO {
            match wheel {
                zoom::Wheel::ScrollTracks => {
                    state.view.scroll_tracks_by(-(scroll.y + scroll.x), project);
                }
                zoom::Wheel::ScrollTime => {
                    state.view.scroll_by_px(-(scroll.y + scroll.x), duration);
                    state.touch_view();
                }
                zoom::Wheel::ZoomAround => {
                    if scroll.x != 0.0 {
                        state.view.scroll_by_px(-scroll.x, duration);
                    }
                    if scroll.y != 0.0 {
                        state
                            .view
                            .zoom_at(x, f64::from(scroll.y * 0.01).exp(), duration);
                    }
                    state.touch_view();
                }
            }
        }
    }
}

/// Esc, N and F3 (the caller skips this while a text field has focus). Esc
/// cancels a drag in progress, else leaves the razor tool, else clears the
/// selection.
pub(super) fn keys(state: &mut TimelineState, g: &mut Gesture, input: &FrameInput) {
    if input.escape {
        if matches!(
            g,
            Gesture::Drag(_)
                | Gesture::FadeDrag { .. }
                | Gesture::TransitionPress { .. }
                | Gesture::TransitionDrag { .. }
                | Gesture::MarkerDrag { .. }
                | Gesture::MarkerPress { .. }
                | Gesture::ClipPress { .. }
        ) {
            // Esc cancels the drag: nothing is issued on release.
            clear_drag_visuals(state);
            end_preview(state);
            *g = Gesture::Cancelled;
        } else if state.cut_tool {
            state.cut_tool = false;
            state.cut_line = None;
        } else if !matches!(g, Gesture::Cancelled) {
            state.selection.clear();
        }
    }
    if input.snap_key {
        state.snap_enabled = !state.snap_enabled;
    }
    if input.overlay_key {
        state.show_overlay = !state.show_overlay;
    }
}

/// The razor line follows the mouse over the lanes while no gesture runs.
/// `at` is the pointer in canvas coordinates.
pub(super) fn razor_line(
    state: &mut TimelineState,
    project: &Project,
    response: &egui::Response,
    g: &Gesture,
    at: Option<Pos2>,
    cut_snap: bool,
) {
    state.cut_line = None;
    if state.cut_tool
        && matches!(g, Gesture::None)
        && response.hovered()
        && let Some(p) = at
        && in_cut_area(state, project, p)
    {
        let (t, _) = snapped_time(state, project, p.x, cut_snap, true);
        state.cut_line = Some(state.view.fps.snap(t));
    }
}

/// A primary press at canvas point `p`: hit test, front to back, the razor
/// tool, fade handles, transition boxes, suggested cuts, then the ruler,
/// clips and empty lanes, and start the matching gesture. A press that hits
/// nothing leaves `g` as it was.
pub(super) fn press(
    state: &mut TimelineState,
    project: &Project,
    g: &mut Gesture,
    p: Pos2,
    mods: Modifiers,
    snap_on: bool,
    cut_snap: bool,
) {
    if state.cut_tool && in_cut_area(state, project, p) {
        cut_click(state, project, p, mods.shift, cut_snap);
        *g = Gesture::Cancelled;
    } else if let Some((id, side, center)) = fades::handle_at(project, &state.view, p) {
        *g = Gesture::FadeDrag {
            id,
            side,
            grab_dx: p.x - center.x,
            to: project.clip(id).map_or(Ns::ZERO, |c| match side {
                Side::In => c.fade_in,
                Side::Out => c.fade_out,
            }),
        };
    } else if let Some((id, part)) = transitions::hit(project, &state.view, p) {
        state.selection.select_transition(id);
        *g = Gesture::TransitionPress {
            id,
            resize: part == transitions::BoxHit::Edge,
            origin: p,
        };
    } else if let Some(id) = cuts::hit(project, &state.view, p) {
        *g = Gesture::CutPress {
            id,
            origin: p,
            additive: mods.shift,
        };
    } else {
        press_view(state, project, g, p, mods, snap_on);
    }
}

/// A press on what `TimelineView::hit` finds: the ruler, a clip body or
/// edge, or an empty lane right of the headers.
fn press_view(
    state: &mut TimelineState,
    project: &Project,
    g: &mut Gesture,
    p: Pos2,
    mods: Modifiers,
    snap_on: bool,
) {
    match state.view.hit(project, p) {
        Hit::Ruler(_) => press_ruler(state, project, g, p, snap_on),
        Hit::ClipBody(id) => {
            // Pressing an unselected clip selects it now, so a drag moves it.
            if !state.selection.contains(id) {
                state.selection.select_clip(project, id, mods.shift);
            }
            *g = Gesture::ClipPress {
                id,
                edge: None,
                additive: mods.shift,
                origin: p,
            };
        }
        Hit::ClipEdge(id, edge) => {
            *g = Gesture::ClipPress {
                id,
                edge: Some(edge),
                additive: mods.shift,
                origin: p,
            };
        }
        Hit::Lane(..) | Hit::Empty if p.x >= state.view.header_w => {
            let (start, _) = snapped_time(state, project, p.x, snap_on, true);
            *g = Gesture::Marquee {
                start,
                origin: p,
                moved: false,
            };
        }
        _ => {}
    }
}

/// A press on the ruler: a suggestion's number chip, a marker, or else the
/// start of a scrub with an accurate seek to the pressed frame.
fn press_ruler(
    state: &mut TimelineState,
    project: &Project,
    g: &mut Gesture,
    p: Pos2,
    snap_on: bool,
) {
    let chip = state
        .suggestions
        .iter()
        .position(|r| paint::suggestion_chip(&state.view, r.start).contains(p));
    if let Some(i) = chip {
        state.suggestion_click = Some(i);
    } else if let Some(id) = state.view.marker_at(project, p.x) {
        state.selection.select_marker(id);
        *g = Gesture::MarkerPress { id, origin: p };
    } else {
        *g = Gesture::Scrub;
        scrub_to(state, project, p.x, snap_on);
        state.scrub_frame = Some(project.settings.fps.ns_to_frame_floor(state.playhead));
        state.seek_request = Some((state.playhead, SeekMode::Accurate));
    }
}

/// The pointer at canvas point `p` while the button is held or on the frame
/// it is released (not the press frame): promote a press past the slop to a
/// drag, then move the gesture to `p`. On release this runs before
/// `release`, so the edit uses the final position.
pub(super) fn update(
    state: &mut TimelineState,
    project: &Project,
    g: &mut Gesture,
    p: Pos2,
    down: bool,
    mods: Modifiers,
    snap_on: bool,
) {
    promote(state, project, g, p, mods);
    follow(state, project, g, p, down, mods, snap_on);
}

/// A press that travelled past the slop becomes a drag.
fn promote(state: &TimelineState, project: &Project, g: &mut Gesture, p: Pos2, mods: Modifiers) {
    match *g {
        Gesture::ClipPress {
            id, edge, origin, ..
        } if (p - origin).length() > DRAG_SLOP_PX => {
            let drag = match edge {
                // Ctrl on a linked audio clip's edge: a J or L cut.
                Some(e) if mods.command => {
                    Drag::audio_edge(project, id, e).or_else(|| Drag::trim(project, id, e))
                }
                Some(e) => Drag::trim(project, id, e),
                // Alt on a clip's body: slip its source.
                None if mods.alt => Drag::slip(project, id, state.view.t_for(origin.x)),
                None => {
                    let ids: Vec<ClipId> = if state.selection.contains(id) {
                        state.selection.clips.iter().copied().collect()
                    } else {
                        project.linked(id)
                    };
                    Some(Drag::moving(ids, id, state.view.t_for(origin.x)))
                }
            };
            *g = drag.map_or(Gesture::Cancelled, Gesture::Drag);
        }
        Gesture::CutPress { origin, .. } if (p - origin).length() > DRAG_SLOP_PX => {
            *g = Gesture::Cancelled;
        }
        Gesture::TransitionPress {
            id,
            resize: true,
            origin,
        } if (p - origin).length() > DRAG_SLOP_PX => {
            let to = project.transition(id).map_or(Ns::ZERO, |t| t.duration);
            *g = Gesture::TransitionDrag { id, to };
        }
        Gesture::MarkerPress { id, origin } if (p - origin).length() > DRAG_SLOP_PX => {
            let at = project
                .markers
                .iter()
                .find(|m| m.id == id)
                .map_or(Ns::ZERO, |m| m.at);
            *g = Gesture::MarkerDrag { id, to: at };
        }
        _ => {}
    }
}

/// Move the gesture in progress to `p`: scrub the playhead (only while
/// held), update a clip drag and its ghosts, or the fade, transition,
/// marker or marquee being dragged.
fn follow(
    state: &mut TimelineState,
    project: &Project,
    g: &mut Gesture,
    p: Pos2,
    down: bool,
    mods: Modifiers,
    snap_on: bool,
) {
    let t = state.view.t_for(p.x);
    match g {
        Gesture::Scrub if down => {
            let before = state.playhead;
            scrub_to(state, project, p.x, snap_on);
            // One Fast seek per displayed frame: moves within a frame (or
            // a pixel) add nothing, and the engine coalesces the rest.
            let frame = project.settings.fps.ns_to_frame_floor(state.playhead);
            if state.playhead != before && state.scrub_frame != Some(frame) {
                state.scrub_frame = Some(frame);
                state.seek_request = Some((state.playhead, SeekMode::Fast));
            }
        }
        Gesture::Drag(d) => follow_drag(state, project, d, t, p, mods, snap_on),
        Gesture::FadeDrag {
            id,
            side,
            grab_dx,
            to,
        } => {
            if let Some(c) = project.clip(*id) {
                let other = match side {
                    Side::In => c.fade_out,
                    Side::Out => c.fade_in,
                };
                *to = fades::fade_for_drag(
                    &state.view,
                    c,
                    *side,
                    p.x,
                    *grab_dx,
                    other,
                    state.view.fps,
                );
            }
        }
        Gesture::TransitionDrag { id, to } => {
            if let Some(t) = project.transition(*id) {
                *to = transitions::duration_for_drag(project, &state.view, t, p.x, state.view.fps);
            }
        }
        Gesture::MarkerDrag { id, to } => {
            let ctx = SnapContext {
                playhead: Some(state.playhead),
                exclude_marker: Some(*id),
                ..Default::default()
            };
            let (at, target) = snap_with(state, project, p.x, snap_on, ctx);
            *to = at;
            state.snap_guide = target.map(|_| at);
            state.marker_ghost = Some((*id, at));
        }
        Gesture::Marquee {
            start,
            origin,
            moved,
        } if *moved || (p - *origin).length() > DRAG_SLOP_PX => {
            *moved = true;
            let start = *start;
            let (end, target) = snapped_time(state, project, p.x, snap_on, true);
            state.selection.set_range(start, end);
            state.snap_guide = target.map(|_| end);
        }
        _ => {}
    }
}

/// A slip, trim or move at time `t`: update the drag, show the frame at a
/// trimmed edge, and refresh the snap guide and ghosts.
fn follow_drag(
    state: &mut TimelineState,
    project: &Project,
    d: &mut Drag,
    t: Ns,
    p: Pos2,
    mods: Modifiers,
    snap_on: bool,
) {
    let guide = if d.is_slip() {
        d.update_slip(&state.view, t);
        None
    } else if d.is_trim() {
        d.ripple = mods.alt;
        let guide = d.update_trim(project, &state.view, t, snap_on, state.playhead);
        // Show the frame at the edge while it is dragged.
        if let Some(pt) = d.preview_time(&state.view)
            && state.preview_at != Some(pt)
        {
            state.preview_at = Some(pt);
            state.seek_request = Some((pt, SeekMode::Fast));
        }
        guide
    } else {
        let lane_track = state.view.track_at_y(p.y);
        d.update_move(project, &state.view, t, lane_track, snap_on, state.playhead)
    };
    state.snap_guide = guide;
    state.ghosts = d.ghosts(project);
    state.ghost_ripple = d.ripple;
    state.ghost_label = d.slip_label(project);
}

/// The button was released: a press without a drag is a click, a drag
/// issues its one command, a scrub ends with an accurate seek. A cancelled
/// gesture issues nothing. The gesture ends and the drag visuals go.
pub(super) fn release(
    state: &mut TimelineState,
    project: &Project,
    g: &mut Gesture,
    mods: Modifiers,
) {
    match std::mem::replace(g, Gesture::None) {
        // A click without a drag.
        Gesture::ClipPress { id, additive, .. } => {
            state.selection.select_clip(project, id, additive);
        }
        Gesture::CutPress { id, additive, .. } => {
            state.selection.select_cut(id, additive);
        }
        Gesture::Drag(d) => {
            // The one command of the whole drag.
            state.edits.extend(d.command());
            end_preview(state);
        }
        Gesture::FadeDrag { id, side, to, .. } => {
            release_fade(state, project, id, side, to, mods.alt);
        }
        Gesture::TransitionDrag { id, to } => {
            state
                .edits
                .extend(transitions::drag_command(project, id, to));
        }
        Gesture::MarkerDrag { id, to } => {
            if project.markers.iter().any(|m| m.id == id && m.at != to) {
                state.edits.push(EditCommand::MoveMarker { id, to });
            }
        }
        Gesture::Scrub => {
            state.seek_request = Some((state.playhead, SeekMode::Accurate));
        }
        Gesture::Marquee { moved: false, .. } if !mods.shift => state.selection.clear(),
        _ => {}
    }
    clear_drag_visuals(state);
}

/// The one command of a whole fade drag, if the length changed: the audio
/// fade of an audio clip, else the picture fade with its linked audio in
/// the same step (`picture_only` with Alt).
fn release_fade(
    state: &mut TimelineState,
    project: &Project,
    id: ClipId,
    side: Side,
    to: Ns,
    picture_only: bool,
) {
    let Some(c) = project.clip(id) else {
        return;
    };
    let current = match side {
        Side::In => c.fade_in,
        Side::Out => c.fade_out,
    };
    if current == to {
        return;
    }
    let (fade_in, fade_out) = match side {
        Side::In => (Some(to), None),
        Side::Out => (None, Some(to)),
    };
    let audio = project
        .track(c.track)
        .is_some_and(|t| t.kind == TrackKind::Audio);
    if audio {
        state.edits.push(EditCommand::SetClipAudio {
            ids: vec![id],
            gain: None,
            fade_in,
            fade_out,
        });
    } else {
        // Picture and linked audio in one step; Alt: the picture only.
        state.edits.extend(
            vodsmith_api::transitions::build_set_clip_fades(
                project,
                id,
                fade_in,
                fade_out,
                picture_only,
            )
            .ok(),
        );
    }
}

/// A double-click at `screen` (canvas point `at`): rename a marker on the
/// ruler, else open the inspector of a transition, else of a clip (audio
/// and fades, or the title editor).
pub(super) fn double_click(
    state: &mut TimelineState,
    project: &Project,
    screen: Option<Pos2>,
    at: Option<Pos2>,
) {
    // Double-click a marker to rename it.
    if let Some(p) = at
        && matches!(state.view.hit(project, p), Hit::Ruler(_))
        && let Some(id) = state.view.marker_at(project, p.x)
        && let Some(m) = project.markers.iter().find(|m| m.id == id)
    {
        state.rename = Some(Rename {
            target: RenameTarget::Marker(id),
            text: m.name.clone(),
            fresh: true,
        });
    }

    // Double-click a transition to open its inspector.
    let on_transition = if let (Some(screen), Some(p)) = (screen, at)
        && let Some((id, _)) = transitions::hit(project, &state.view, p)
    {
        state.transition_request = Some((id, screen));
        true
    } else {
        false
    };

    // Double-click a clip to open its inspector (audio and fades, or the
    // title editor).
    if !on_transition
        && let (Some(screen), Some(p)) = (screen, at)
        && let Hit::ClipBody(id) | Hit::ClipEdge(id, _) = state.view.hit(project, p)
    {
        state.audio_request = Some((id, screen));
    }
}

#[cfg(test)]
mod tests {
    use egui::{Event, PointerButton, Rect, Sense, pos2, vec2};
    use vodsmith_core::model::{ClipId, Project};
    use vodsmith_core::testutil::{V1, secs};
    use vodsmith_core::time::Ns;
    use vodsmith_engine::SeekMode;

    use super::super::testing::project_with_clips;
    use super::super::{Gesture, TimelineState, handle_input};

    /// The timeline canvas on a bare `egui::Context`, driven one frame at a
    /// time with raw events: only `handle_input` runs, not the painting.
    struct Canvas {
        ctx: egui::Context,
        state: TimelineState,
        project: Project,
        rect: Rect,
    }

    impl Canvas {
        fn new() -> Canvas {
            let mut state = TimelineState::new(false);
            state.view.ns_per_px = 10_000_000.0; // 100 px per second
            let mut c = Canvas {
                ctx: egui::Context::default(),
                state,
                project: project_with_clips(3),
                rect: Rect::NOTHING,
            };
            c.frame(Vec::new());
            c
        }

        fn frame(&mut self, events: Vec<Event>) {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1200.0, 600.0))),
                events,
                ..Default::default()
            };
            let (state, project, rect) = (&mut self.state, &self.project, &mut self.rect);
            let mut out = self.ctx.run_ui(raw, |ui| {
                let (r, response) =
                    ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
                *rect = r;
                state.view.width = r.width();
                state.view.height = r.height();
                state.view.layout_lanes(project);
                handle_input(ui, state, project, r, &response);
            });
            // Nothing is rendered: drop the font texture upload.
            out.textures_delta.clear();
        }

        /// Screen point at time `t`, `dy` below the top of the lane `top`.
        fn at(&self, t: Ns, top: f32, dy: f32) -> egui::Pos2 {
            self.rect.min + vec2(self.state.view.x_for(t), top + dy)
        }

        fn on_v1(&self, t: Ns) -> egui::Pos2 {
            let top = self.state.view.lane_for_track(V1).expect("V1 lane").top;
            self.at(t, top, 20.0)
        }

        fn on_ruler(&self, t: Ns) -> egui::Pos2 {
            self.at(t, 0.0, 5.0)
        }

        fn move_to(&mut self, p: egui::Pos2) {
            self.frame(vec![Event::PointerMoved(p)]);
        }

        fn button(&mut self, p: egui::Pos2, pressed: bool) {
            self.frame(vec![Event::PointerButton {
                pos: p,
                button: PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }

        fn escape(&mut self) {
            self.frame(vec![Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
    }

    fn ms(n: i64) -> Ns {
        Ns(n * 1_000_000)
    }

    #[test]
    fn a_completed_drag_emits_one_edit() {
        let mut c = Canvas::new();
        let from = c.on_v1(ms(500));
        c.move_to(from);
        c.button(from, true);
        assert!(matches!(c.state.gesture, Gesture::ClipPress { .. }));
        for dx in [10.0, 20.0, 30.0, 40.0] {
            c.move_to(from + vec2(dx, 0.0));
        }
        assert!(matches!(c.state.gesture, Gesture::Drag(_)));
        assert!(c.state.take_edits().is_empty(), "nothing before release");
        assert!(!c.state.ghosts.is_empty(), "ghosts follow the drag");
        // The release moves a little further: the edit uses that position.
        c.button(from + vec2(50.0, 0.0), false);
        let edits = c.state.take_edits();
        assert_eq!(edits.len(), 1, "{edits:?}");
        assert!(matches!(c.state.gesture, Gesture::None));
        assert!(c.state.ghosts.is_empty(), "visuals cleared");
    }

    #[test]
    fn escape_cancels_a_drag_and_the_release_emits_nothing() {
        let mut c = Canvas::new();
        let from = c.on_v1(ms(500));
        c.move_to(from);
        c.button(from, true);
        c.move_to(from + vec2(40.0, 0.0));
        assert!(matches!(c.state.gesture, Gesture::Drag(_)));
        c.escape();
        assert!(matches!(c.state.gesture, Gesture::Cancelled));
        assert!(c.state.ghosts.is_empty());
        c.move_to(from + vec2(60.0, 0.0));
        c.button(from + vec2(60.0, 0.0), false);
        assert!(c.state.take_edits().is_empty());
        assert!(matches!(c.state.gesture, Gesture::None));
        assert_eq!(c.project.clips[0].timeline_start, Ns::ZERO);
    }

    #[test]
    fn scrubbing_seeks_once_per_frame_and_accurately_on_release() {
        let mut c = Canvas::new();
        // Halfway between clip edges, so nothing snaps.
        let from = c.on_ruler(ms(1500));
        c.move_to(from);
        c.button(from, true);
        assert!(matches!(c.state.gesture, Gesture::Scrub));
        assert_eq!(
            c.state.take_seek(),
            Some((c.state.playhead, SeekMode::Accurate))
        );
        let start = c.state.playhead;
        // 10 ms later is still the same 30 fps frame: no seek.
        let p = c.on_ruler(ms(1510));
        c.move_to(p);
        assert_eq!(c.state.playhead, start);
        assert_eq!(c.state.take_seek(), None, "same frame, no seek");
        // The next frame: one Fast seek.
        let p = c.on_ruler(ms(1533));
        c.move_to(p);
        assert!(c.state.playhead > start);
        let fast = c.state.take_seek();
        assert_eq!(fast, Some((c.state.playhead, SeekMode::Fast)));
        let p = c.on_ruler(ms(1543));
        c.move_to(p);
        assert_eq!(c.state.take_seek(), None, "still that frame");
        // Several moves in one UI frame: one seek, to where the pointer ended.
        let moves = [1600, 1700, 1800].map(|t| Event::PointerMoved(c.on_ruler(ms(t))));
        c.frame(moves.to_vec());
        assert_eq!(c.state.playhead, ms(1800));
        assert_eq!(c.state.take_seek(), Some((ms(1800), SeekMode::Fast)));
        c.button(c.on_ruler(ms(1800)), false);
        assert_eq!(
            c.state.take_seek(),
            Some((c.state.playhead, SeekMode::Accurate))
        );
        assert!(matches!(c.state.gesture, Gesture::None));
        assert!(c.state.playhead < secs(2));
    }

    #[test]
    fn a_click_without_a_drag_selects_and_emits_nothing() {
        let mut c = Canvas::new();
        let p = c.on_v1(ms(1500));
        c.move_to(p);
        c.button(p, true);
        c.button(p, false);
        assert!(c.state.take_edits().is_empty());
        assert!(c.state.selection.contains(ClipId(101)));
    }
}
