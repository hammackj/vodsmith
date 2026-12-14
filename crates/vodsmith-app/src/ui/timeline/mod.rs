//! The custom-drawn timeline (-006, -009, -010).
//!
//! - `geometry`: pure time/x mapping, zoom, lanes, hit testing, virtualization
//! - `ticks`: adaptive ruler ticks
//! - `selection`: the selection model (app state, read by edit actions)
//! - `snap`: snapping targets
//! - `paint`: `Painter` drawing with cached galleys
//!
//! - `drag`: pure clip trim/move drags and their translation to commands
//! - `headers`: track header controls (mute, solo, gain, add/remove)
//! - `waves`: waveform peaks drawn in audio clips
//! - `resize`: dragging lane edges; `viewstate`: what is saved per episode
//! - `zoom`, `zoombar`: wheel mapping, zoom keys, the zoom scrollbar
//! - `fades`: fade handles and envelope on clips
//! - `transitions`: transition boxes, their drag and menus
//!
//! This module wires them together: input handling and the legend row.
//! The timeline never mutates the project: gestures queue `EditCommand`s
//! (`take_edits`) and edit operations (`take_ops`) that the app executes.

pub mod censor_lane;
mod cuts;
mod drag;
mod duck_line;
pub mod events;
mod fades;
mod geometry;
mod headers;
mod jlcut;
mod keyword_lane;
pub mod marks;
mod paint;
mod resize;
mod selection;
mod snap;
mod ticks;
pub(crate) mod transitions;
mod viewstate;
mod waves;
mod zoom;
pub(crate) mod zoombar;

#[cfg(test)]
pub(crate) mod testing;

use std::time::Instant;

use egui::{Key, Pos2, Rect, RichText, Sense, Ui, Vec2, pos2, vec2};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::gain::GainTarget;
use vodsmith_core::model::{ClipId, CutId, MarkerId, Project, TrackId, TrackKind, TransitionId};
use vodsmith_core::time::Ns;
use vodsmith_engine::SeekMode;

pub use events::{EventKey, EventSet, TlEvent};
pub use geometry::TimelineView;
pub use selection::Selection;
#[cfg(test)]
pub use zoom::set_kdenlive_wheel;

use drag::{Drag, Ghost};
use fades::Side;
use geometry::Hit;
use paint::{GalleyCache, Scene};
use snap::{SNAP_TOLERANCE_PX, SnapContext, SnapTarget};
use waves::WaveStore;

use super::keymap::EditOp;
use super::{edit_ops, theme, widgets};

/// Pointer travel (px) before a press becomes a drag.
const DRAG_SLOP_PX: f32 = 3.0;
const STAT_FRAMES: usize = 120;

/// What an inline rename edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RenameTarget {
    Marker(MarkerId),
    Track(TrackId),
}

struct Rename {
    target: RenameTarget,
    text: String,
    /// Focus the field on its first frame.
    fresh: bool,
}

#[derive(Clone, Debug)]
enum Gesture {
    None,
    /// Dragging the playhead on the ruler.
    Scrub,
    /// Pressed on a clip (`edge`: on its edge); becomes a drag after the
    /// slop, else a click on release.
    ClipPress {
        id: ClipId,
        edge: Option<geometry::Edge>,
        additive: bool,
        origin: Pos2,
    },
    /// A trim or move in progress.
    Drag(Drag),
    /// Pressed on a ruler marker.
    MarkerPress {
        id: MarkerId,
        origin: Pos2,
    },
    /// Moving a marker; `to` is the snapped target.
    MarkerDrag {
        id: MarkerId,
        to: Ns,
    },
    /// Pressed on a transition box; `resize` on one of its edges. A press on
    /// an edge becomes a drag after the slop, else a click selects it.
    TransitionPress {
        id: TransitionId,
        resize: bool,
        origin: Pos2,
    },
    /// Dragging a transition edge; `to` is the clamped duration.
    TransitionDrag {
        id: TransitionId,
        to: Ns,
    },
    /// Dragging a fade handle of a clip; `to` is the fade length.
    FadeDrag {
        id: ClipId,
        side: Side,
        grab_dx: f32,
        to: Ns,
    },
    /// Pressed on a suggested cut; a click (no drag) selects it.
    CutPress {
        id: CutId,
        origin: Pos2,
        additive: bool,
    },
    /// Esc pressed mid-gesture: ignore the rest until release.
    Cancelled,
    /// Drag on an empty lane area: range selection.
    Marquee {
        start: Ns,
        origin: Pos2,
        moved: bool,
    },
}

/// Rolling timeline draw-time statistics (fixed ring, no allocation).
struct DrawStats {
    ring: [f32; STAT_FRAMES],
    next: usize,
    filled: usize,
    clips_drawn: usize,
}

impl DrawStats {
    fn record(&mut self, ms: f32, clips: usize) {
        self.ring[self.next] = ms;
        self.next = (self.next + 1) % STAT_FRAMES;
        self.filled = (self.filled + 1).min(STAT_FRAMES);
        self.clips_drawn = clips;
    }

    fn avg_max(&self) -> (f32, f32) {
        let s = &self.ring[..self.filled];
        if s.is_empty() {
            return (0.0, 0.0);
        }
        (
            s.iter().sum::<f32>() / s.len() as f32,
            s.iter().copied().fold(0.0, f32::max),
        )
    }
}

/// All timeline UI state, owned by the app. `selection` and `playhead` are
/// public for the edit actions and the transport.
pub struct TimelineState {
    pub view: TimelineView,
    pub selection: Selection,
    pub playhead: Ns,
    /// In / Out marks (view state, saved in `.vodsmith/view.json`).
    pub marks: marks::Marks,
    /// The N toggle; Shift disables snapping while held.
    pub snap_enabled: bool,
    /// The razor tool is active (C, the "Cut" toggle).
    pub cut_tool: bool,
    /// Where the razor line is drawn this frame.
    cut_line: Option<Ns>,
    /// Short messages for the app's toasts.
    toasts: Vec<String>,
    /// Time of the last right-click, for "Split here".
    menu_time: Option<Ns>,
    /// Debug overlay with timeline draw time (F3).
    pub show_overlay: bool,
    /// Dev only: advance the playhead continuously (perf check).
    pub dev_play: bool,
    /// Seek the engine should perform, set by ruler clicks and scrubs and
    /// taken by the app each frame.
    seek_request: Option<(Ns, SeekMode)>,
    /// Frame of the last scrub seek, so a drag asks the engine for a new
    /// frame only when the target frame changes.
    scrub_frame: Option<i64>,
    /// Edits queued by gestures and header controls, for the app to run.
    edits: Vec<EditCommand>,
    /// Edit operations chosen from context menus.
    ops: Vec<EditOp>,
    /// The "Trim dead ends" button was clicked.
    trim_request: bool,
    /// The pointer is on that button: the app fills `trim_preview`.
    pub trim_hover: bool,
    /// The two ranges the button would remove, tinted on the timeline.
    pub trim_preview: Vec<vodsmith_core::time::Range>,
    /// The open short suggestions, best first: numbered bands on the ruler
    /// (the app fills it from the Shorts panel's list).
    pub suggestions: Vec<vodsmith_core::time::Range>,
    /// The number of suggestion `i` was clicked on the ruler.
    suggestion_click: Option<usize>,
    gesture: Gesture,
    snap_guide: Option<Ns>,
    ghosts: Vec<Ghost>,
    ghost_ripple: bool,
    /// What a slip drag would play (drawn on its ghost).
    ghost_label: Option<String>,
    marker_ghost: Option<(MarkerId, Ns)>,
    /// Time the preview was last moved to while an edge is dragged.
    preview_at: Option<Ns>,
    rename: Option<Rename>,
    /// Gain (dB) being dragged on a track header.
    gain_edit: Option<(TrackId, f64)>,
    /// The zoom scrollbar drag in progress.
    bar_drag: Option<zoombar::BarDrag>,
    /// The user zoomed or scrolled since the last `take_ui_dirty`.
    view_touched: bool,
    /// When that last happened; the zoom is saved once it has settled.
    view_changed_at: Option<Instant>,
    /// The zoom is the user's (or restored): it is written to the UI state.
    view_persist: bool,
    /// Zoom and scroll restored from the UI state, applied at the first sync.
    pending_view: Option<(f64, Ns)>,
    /// A lane edge being dragged.
    resize: Option<resize::ResizeDrag>,
    /// Lane heights changed: the app saves the episode's UI state.
    ui_dirty: bool,
    /// Which part of the timeline a right-click landed on.
    menu_hit: Option<Hit>,
    /// Screen position of that right-click.
    menu_pos: Option<Pos2>,
    /// The audio inspector was asked for: clip and screen position.
    audio_request: Option<(ClipId, Pos2)>,
    /// "Learn sound here" was asked for.
    learn_request: Option<LearnSound>,
    /// The cut and the transition a right-click landed on.
    menu_cut: Option<transitions::Cut>,
    menu_transition: Option<TransitionId>,
    /// The transition inspector was asked for.
    transition_request: Option<(TransitionId, Pos2)>,
    waves: WaveStore,
    cache: GalleyCache,
    stats: DrawStats,
    seen_revision: Option<u64>,
    /// The timeline length at that revision: a view that showed all of it
    /// refits when it changes (the outro added, a trim).
    seen_duration: Ns,
    /// Game events on the timeline, set by the app.
    pub events: std::sync::Arc<EventSet>,
    /// The selected game event (clicked in the lane, or reached by Prev /
    /// Next event); the Logs tab aligns on it.
    pub selected_event: Option<EventKey>,
    /// Where the transcript keywords are said, set by the app.
    pub keywords: std::sync::Arc<Vec<vodsmith_media::keywords::KeywordHit>>,
}

impl TimelineState {
    pub fn new(dev: bool) -> Self {
        // VODSMITH_DEV_TLPERF: overlay plus a moving playhead that logs draw times.
        let dev = dev || crate::ui::dev_flag("VODSMITH_DEV_TLPERF");
        TimelineState {
            view: TimelineView::new(vodsmith_core::time::FrameRate::new(30, 1)),
            selection: Selection::default(),
            playhead: Ns::ZERO,
            marks: marks::Marks::default(),
            snap_enabled: true,
            cut_tool: false,
            cut_line: None,
            toasts: Vec::new(),
            menu_time: None,
            show_overlay: dev || crate::ui::dev_flag("VODSMITH_DEV_OVERLAY"),
            dev_play: dev,
            seek_request: None,
            scrub_frame: None,
            edits: Vec::new(),
            ops: Vec::new(),
            trim_request: false,
            trim_hover: false,
            trim_preview: Vec::new(),
            suggestions: Vec::new(),
            suggestion_click: None,
            gesture: Gesture::None,
            snap_guide: None,
            ghosts: Vec::new(),
            ghost_ripple: false,
            ghost_label: None,
            marker_ghost: None,
            preview_at: None,
            rename: None,
            gain_edit: None,
            bar_drag: None,
            view_touched: false,
            view_changed_at: None,
            view_persist: false,
            pending_view: None,
            resize: None,
            ui_dirty: false,
            menu_hit: None,
            menu_pos: None,
            audio_request: None,
            learn_request: None,
            menu_cut: None,
            menu_transition: None,
            transition_request: None,
            waves: WaveStore::default(),
            cache: GalleyCache::default(),
            stats: DrawStats {
                ring: [0.0; STAT_FRAMES],
                next: 0,
                filled: 0,
                clips_drawn: 0,
            },
            seen_revision: None,
            seen_duration: Ns::ZERO,
            events: Default::default(),
            selected_event: None,
            keywords: Default::default(),
        }
    }

    /// Called when the shown project changes: refit on first sight, and on
    /// every revision drop selected ids that vanished and re-clamp the view.
    fn sync(&mut self, project: &Project) {
        let first = self.seen_revision.is_none();
        if self.seen_revision != Some(project.revision) {
            self.seen_revision = Some(project.revision);
            self.view.fps = project.settings.fps;
            self.selection.retain_existing(project);
            let dur = project.timeline_duration();
            if first {
                self.view.zoom_to_fit(dur);
                if let Some((ns_per_px, scroll)) = self.pending_view.take() {
                    self.view.ns_per_px = ns_per_px;
                    self.view.scroll_ns = scroll;
                    self.view.clamp(dur);
                }
            } else if dur != self.seen_duration && self.view.shows_all(self.seen_duration) {
                self.view.zoom_to_fit(dur);
            } else {
                self.view.clamp(dur);
            }
            self.seen_duration = dur;
        }
    }

    /// The engine seek requested by the user this frame, if any.
    pub fn take_seek(&mut self) -> Option<(Ns, SeekMode)> {
        self.seek_request.take()
    }

    /// The edits gestures and header controls produced this frame.
    pub fn take_edits(&mut self) -> Vec<EditCommand> {
        std::mem::take(&mut self.edits)
    }

    /// Where waveform peaks are read from (the open project's cache).
    pub fn attach_cache(&mut self, db: vodsmith_media::cache::CacheDb, ctx: egui::Context) {
        self.waves.attach(db, ctx);
    }

    /// The clip whose audio inspector was requested (double-click, "Audio..."
    /// menu item) and where to show it.
    pub fn take_audio_request(&mut self) -> Option<(ClipId, Pos2)> {
        self.audio_request.take()
    }

    /// A sound to learn from an audio clip ("Learn sound here").
    pub fn take_learn_request(&mut self) -> Option<LearnSound> {
        self.learn_request.take()
    }

    /// The transition whose inspector was requested (double-click,
    /// "Properties..." menu item) and where to show it.
    pub fn take_transition_request(&mut self) -> Option<(TransitionId, Pos2)> {
        self.transition_request.take()
    }

    /// The "Trim dead ends" button was clicked since the last call.
    pub fn take_trim_request(&mut self) -> bool {
        std::mem::take(&mut self.trim_request)
    }

    /// The suggestion whose number was clicked on the ruler, once.
    pub fn take_suggestion_click(&mut self) -> Option<usize> {
        self.suggestion_click.take()
    }

    /// Messages to show as toasts (a cut that found nothing to cut).
    pub fn take_toasts(&mut self) -> Vec<String> {
        std::mem::take(&mut self.toasts)
    }

    /// C and the "Cut" toggle: the razor tool on or off.
    pub fn toggle_cut_tool(&mut self) {
        self.cut_tool = !self.cut_tool;
        self.cut_line = None;
    }

    /// Edit operations picked from context menus this frame.
    pub fn take_ops(&mut self) -> Vec<EditOp> {
        std::mem::take(&mut self.ops)
    }

    /// True while the playhead is dragged on the ruler or an edge trim shows
    /// the frame at the edge: engine position events must not move it.
    pub fn is_scrubbing(&self) -> bool {
        match &self.gesture {
            Gesture::Scrub => true,
            Gesture::Drag(d) => d.is_trim(),
            _ => false,
        }
    }

    fn snap_ctx_enabled(&self, shift: bool) -> bool {
        snap::effective(self.snap_enabled, shift)
    }
}

/// Legend + zoom row and the canvas.
pub fn show(ui: &mut Ui, state: &mut TimelineState, project: Option<&Project>) {
    let Some(project) = project else {
        ui.centered_and_justified(|ui| {
            ui.label(RichText::new("No project open").color(theme::TEXT_MUTED));
        });
        return;
    };
    state.sync(project);
    let duration = project.timeline_duration();
    legend_row(ui, state, duration);

    let avail = ui.available_size_before_wrap();
    // The zoom scrollbar takes the bottom strip.
    let size = vec2(avail.x, (avail.y - zoombar::BAR_H).max(0.0));
    let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());
    state.view.width = rect.width();
    state.view.height = rect.height();
    state.view.show_keywords = !state.keywords.is_empty();
    state.view.layout_lanes(project);
    state.view.clamp(duration);

    if state.dev_play && duration > Ns::ZERO {
        let dt = ui.input(|i| i.stable_dt);
        let next = state.playhead.0 + (f64::from(dt) * 1e9) as i64;
        state.playhead = state.view.fps.snap(Ns(next % duration.0.max(1)));
        ui.ctx().request_repaint();
    }

    handle_input(ui, state, project, rect, &response);

    let painter = ui.painter_at(rect);
    let scene = Scene {
        project,
        view: &state.view,
        selection: &state.selection,
        playhead: state.playhead,
        marks: state.marks,
        snap_guide: state.snap_guide,
        cut_line: state.cut_line,
        ghosts: &state.ghosts,
        ghost_ripple: state.ghost_ripple,
        ghost_label: state.ghost_label.as_deref(),
        marker_ghost: state.marker_ghost,
        fade_ghost: match &state.gesture {
            Gesture::FadeDrag { id, side, to, .. } => Some((*id, *side, *to)),
            _ => None,
        },
        transition_ghost: match &state.gesture {
            Gesture::TransitionDrag { id, to } => Some((*id, *to)),
            _ => None,
        },
        events: &state.events,
        keywords: &state.keywords,
        selected_event: state.selected_event,
        trim_preview: &state.trim_preview,
        suggestions: &state.suggestions,
    };
    let started = Instant::now();
    let counts = paint::draw(&painter, rect, &scene, &mut state.cache, &mut state.waves);
    let ms = started.elapsed().as_secs_f32() * 1000.0;
    state.stats.record(ms, counts.clips_drawn);
    if state.dev_play && state.stats.next == 0 {
        let (avg, max) = state.stats.avg_max();
        tracing::info!(
            target: "vodsmith::timeline",
            avg_ms = avg, max_ms = max, clips_drawn = counts.clips_drawn,
            galleys = state.cache.len(), "timeline draw time"
        );
    }
    if state.show_overlay {
        let (avg, max) = state.stats.avg_max();
        paint::draw_overlay(
            &painter,
            rect,
            &mut state.cache,
            (avg * 1000.0) as u32,
            (max * 1000.0) as u32,
            counts.clips_drawn,
        );
    }
    cuts_hover(ui, state, project, rect, &response);
    headers::show(ui, state, project, rect);
    vertical_scrollbar(ui, state, project, rect);
    events_interact(ui, state, rect);
    keywords_interact(ui, state, rect);
    resize::show(ui, state, project, rect);
    censor_lane::show(ui, state, project, rect);
    zoombar::show(ui, state, project, rect);
    if state.view_save_pending() {
        // Come back to save the zoom once it has settled.
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(450));
    }
    context_menu(&response, state, project);
}

/// Thin scrollbar at the right edge while the tracks do not all fit.
fn vertical_scrollbar(ui: &mut Ui, state: &mut TimelineState, project: &Project, canvas: Rect) {
    let max = state.view.max_scroll_y(project);
    if max <= 0.0 {
        return;
    }
    let top = canvas.min.y + state.view.fixed_h();
    let track = Rect::from_min_max(pos2(canvas.max.x - 8.0, top), canvas.max);
    let total = state.view.tracks_h(project);
    let visible = total - max;
    let thumb_h = (track.height() * visible / total).max(20.0);
    let travel = (track.height() - thumb_h).max(1.0);
    let resp = ui.interact(
        track,
        egui::Id::NULL.with("tl_vscroll"),
        Sense::click_and_drag(),
    );
    if resp.dragged() {
        let dy = resp.drag_delta().y * max / travel;
        state.view.scroll_tracks_by(dy, project);
    }
    let thumb_top = track.min.y + travel * state.view.scroll_y / max;
    let thumb = Rect::from_min_size(pos2(track.min.x, thumb_top), vec2(8.0, thumb_h));
    let color = if resp.hovered() || resp.dragged() {
        theme::TEXT_MUTED
    } else {
        theme::BORDER
    };
    ui.painter()
        .rect_filled(thumb.shrink2(vec2(2.0, 0.0)), 3, color);
}

/// Tooltip (reason and confidence) and hand cursor over a suggested cut.
fn cuts_hover(
    ui: &Ui,
    state: &TimelineState,
    project: &Project,
    canvas: Rect,
    response: &egui::Response,
) {
    if !matches!(state.gesture, Gesture::None) || !response.hovered() {
        return;
    }
    let Some(p) = response.hover_pos() else {
        return;
    };
    let rel = pos2(p.x - canvas.min.x, p.y - canvas.min.y);
    if let Some(text) = cuts::tooltip_at(project, &state.view, rel) {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        response.clone().on_hover_text_at_pointer(text);
    }
}

fn legend_row(ui: &mut Ui, state: &mut TimelineState, duration: Ns) {
    state.trim_hover = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = theme::SP_12;
        for (color, name) in [
            (theme::CLIP_VIDEO_BORDER, "Video"),
            (theme::WAVE_MIC, "Mic"),
            (theme::WAVE_GAME, "Game"),
            (theme::WAVE_MUSIC, "Music"),
            (theme::WAVE_OTHER, "Other"),
            (theme::WAVE_MIX, "Mix"),
        ] {
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().rect_filled(r, 2, color);
            ui.add_space(-theme::SP_6);
            ui.label(
                RichText::new(name)
                    .text_style(theme::label_style())
                    .color(theme::TEXT_MUTED),
            );
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let center = state.view.header_w + state.view.content_w() / 2.0;
            if widgets::button(ui, "Fit").clicked() {
                state.view.zoom_to_fit(duration);
                state.touch_view();
            }
            if widgets::button(ui, "+").clicked() {
                state.view.zoom_at(center, zoom::STEP, duration);
                state.touch_view();
            }
            if widgets::button(ui, "\u{2212}").clicked() {
                state.view.zoom_at(center, 1.0 / zoom::STEP, duration);
                state.touch_view();
            }
            zoom_slider(ui, state, duration);
            let ctx = ui.ctx().clone();
            let kdenlive = zoom::kdenlive_wheel(&ctx);
            if ui
                .selectable_label(kdenlive, "Kdenlive wheel")
                .on_hover_text(
                    "Off: the wheel zooms the timeline. On (like Kdenlive): the wheel scrolls it. \
                     Ctrl+wheel and pinch zoom either way.",
                )
                .clicked()
            {
                zoom::set_kdenlive_wheel(&ctx, !kdenlive);
            }
            if ui
                .selectable_label(state.snap_enabled, "Snap")
                .on_hover_text("Toggle snapping (N); hold Shift to disable while dragging")
                .clicked()
            {
                state.snap_enabled = !state.snap_enabled;
            }
            let tip = "Split at the playhead (S): the selected clips, else every clip under it";
            if widgets::button(ui, "Split").on_hover_text(tip).clicked() {
                state.ops.push(EditOp::Split);
            }
            if widgets::button(ui, "Ripple delete")
                .on_hover_text("Delete the selected clips or range and close the gap (Shift+Del)")
                .clicked()
            {
                state.ops.push(EditOp::RippleDelete);
            }
            if widgets::scissors_toggle(ui, state.cut_tool, "Cut")
                .on_hover_text(
                    "Cut tool (C): click a clip to split it where the line is, Shift+click \
                     to split every track. Alt: no snap. Esc or C goes back to selecting.",
                )
                .clicked()
            {
                state.toggle_cut_tool();
            }
            let trim = widgets::button(ui, "Trim dead ends").on_hover_text(
                "Remove the silence before the first word and after the last, on every track (E). Hover to preview.",
            );
            state.trim_hover = trim.hovered();
            if trim.clicked() {
                state.trim_request = true;
            }
        });
    });
}

/// "Showing 2:30" for a visible span: m:ss, or h:mm:ss from an hour.
pub(crate) fn format_span(span: Ns) -> String {
    let s = (span.0.max(0) as f64 / 1e9).round() as i64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// The logarithmic zoom slider: left shows everything, right is
/// `MAX_PX_PER_FRAME`. It follows the view, so the buttons, the wheel and
/// the scrollbar keep it in sync.
fn zoom_slider(ui: &mut Ui, state: &mut TimelineState, duration: Ns) {
    let mut f = state.view.zoom_fraction(duration);
    ui.spacing_mut().slider_width = 110.0;
    let resp = ui.add(egui::Slider::new(&mut f, 0.0..=1.0).show_value(false));
    let span = state.view.visible_range();
    let showing = format_span(Ns(span.end.0 - span.start.0));
    resp.clone().on_hover_text(format!("Showing {showing}"));
    if resp.changed() {
        let x = state.view.zoom_anchor_x(state.playhead);
        state.view.set_zoom_fraction(x, f, duration);
        state.touch_view();
    }
}

fn handle_input(
    ui: &Ui,
    state: &mut TimelineState,
    project: &Project,
    rect: Rect,
    response: &egui::Response,
) {
    let (scroll, zoom, mods, pressed, released, down, pos, dt_keys) = ui.input(|i| {
        (
            i.smooth_scroll_delta,
            i.zoom_delta(),
            i.modifiers,
            i.pointer.primary_pressed(),
            i.pointer.primary_released(),
            i.pointer.primary_down(),
            i.pointer.latest_pos(),
            (
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::N) && !i.modifiers.any(),
                i.key_pressed(Key::F3),
            ),
        )
    });
    let duration = project.timeline_duration();

    // Wheel (see `zoom::wheel_action`): Ctrl+wheel and pinch always zoom
    // around the pointer; the plain wheel zooms, or scrolls with the
    // Kdenlive-style setting; Shift scrolls; Alt or the headers scroll tracks.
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

    let mut g = std::mem::replace(&mut state.gesture, Gesture::None);

    // Keys (not while a text field has focus).
    if !ui.ctx().egui_wants_keyboard_input() {
        if dt_keys.0 {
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
                g = Gesture::Cancelled;
            } else if state.cut_tool {
                state.cut_tool = false;
                state.cut_line = None;
            } else if !matches!(g, Gesture::Cancelled) {
                state.selection.clear();
            }
        }
        if dt_keys.1 {
            state.snap_enabled = !state.snap_enabled;
        }
        if dt_keys.2 {
            state.show_overlay = !state.show_overlay;
        }
    }

    let snap_on = state.snap_ctx_enabled(mods.shift);
    let rel = |p: Pos2| pos2(p.x - rect.min.x, p.y - rect.min.y);

    // The razor tool snaps unless Alt is held; Shift means every track.
    let cut_snap = state.snap_enabled && !mods.alt;
    // The razor line follows the mouse over the lanes.
    state.cut_line = None;
    if state.cut_tool
        && matches!(g, Gesture::None)
        && response.hovered()
        && let Some(p) = pos.map(rel)
        && in_cut_area(state, project, p)
    {
        let (t, _) = snapped_time(state, project, p.x, cut_snap, true);
        state.cut_line = Some(state.view.fps.snap(t));
    }

    if pressed
        && response.hovered()
        && let Some(p) = pos.map(rel)
    {
        if state.cut_tool && in_cut_area(state, project, p) {
            cut_click(state, project, p, mods.shift, cut_snap);
            g = Gesture::Cancelled;
        } else if let Some((id, side, center)) = fades::handle_at(project, &state.view, p) {
            g = Gesture::FadeDrag {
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
            g = Gesture::TransitionPress {
                id,
                resize: part == transitions::BoxHit::Edge,
                origin: p,
            };
        } else if let Some(id) = cuts::hit(project, &state.view, p) {
            g = Gesture::CutPress {
                id,
                origin: p,
                additive: mods.shift,
            };
        } else {
            match state.view.hit(project, p) {
                Hit::Ruler(_) => {
                    let chip = state
                        .suggestions
                        .iter()
                        .position(|r| paint::suggestion_chip(&state.view, r.start).contains(p));
                    if let Some(i) = chip {
                        state.suggestion_click = Some(i);
                    } else if let Some(id) = state.view.marker_at(project, p.x) {
                        state.selection.select_marker(id);
                        g = Gesture::MarkerPress { id, origin: p };
                    } else {
                        g = Gesture::Scrub;
                        scrub_to(state, project, p.x, snap_on);
                        state.scrub_frame =
                            Some(project.settings.fps.ns_to_frame_floor(state.playhead));
                        state.seek_request = Some((state.playhead, SeekMode::Accurate));
                    }
                }
                Hit::ClipBody(id) => {
                    // Pressing an unselected clip selects it now, so a drag moves it.
                    if !state.selection.contains(id) {
                        state.selection.select_clip(project, id, mods.shift);
                    }
                    g = Gesture::ClipPress {
                        id,
                        edge: None,
                        additive: mods.shift,
                        origin: p,
                    };
                }
                Hit::ClipEdge(id, edge) => {
                    g = Gesture::ClipPress {
                        id,
                        edge: Some(edge),
                        additive: mods.shift,
                        origin: p,
                    };
                }
                Hit::Lane(..) | Hit::Empty if p.x >= state.view.header_w => {
                    let (start, _) = snapped_time(state, project, p.x, snap_on, true);
                    g = Gesture::Marquee {
                        start,
                        origin: p,
                        moved: false,
                    };
                }
                _ => {}
            }
        }
    }

    if (down || released)
        && !pressed
        && let Some(p) = pos.map(rel)
    {
        // A press that travelled past the slop becomes a drag.
        match g {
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
                g = drag.map_or(Gesture::Cancelled, Gesture::Drag);
            }
            Gesture::CutPress { origin, .. } if (p - origin).length() > DRAG_SLOP_PX => {
                g = Gesture::Cancelled;
            }
            Gesture::TransitionPress {
                id,
                resize: true,
                origin,
            } if (p - origin).length() > DRAG_SLOP_PX => {
                let to = project.transition(id).map_or(Ns::ZERO, |t| t.duration);
                g = Gesture::TransitionDrag { id, to };
            }
            Gesture::MarkerPress { id, origin } if (p - origin).length() > DRAG_SLOP_PX => {
                let at = project
                    .markers
                    .iter()
                    .find(|m| m.id == id)
                    .map_or(Ns::ZERO, |m| m.at);
                g = Gesture::MarkerDrag { id, to: at };
            }
            _ => {}
        }

        let t = state.view.t_for(p.x);
        match &mut g {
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
            Gesture::Drag(d) => {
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
                    *to = transitions::duration_for_drag(
                        project,
                        &state.view,
                        t,
                        p.x,
                        state.view.fps,
                    );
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

    if released {
        match std::mem::replace(&mut g, Gesture::None) {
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
                // The one command of the whole drag.
                if let Some(c) = project.clip(id) {
                    let current = match side {
                        Side::In => c.fade_in,
                        Side::Out => c.fade_out,
                    };
                    if current != to {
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
                            // Picture and linked audio in one step; Alt: the
                            // picture only.
                            state.edits.extend(
                                vodsmith_api::transitions::build_set_clip_fades(
                                    project, id, fade_in, fade_out, mods.alt,
                                )
                                .ok(),
                            );
                        }
                    }
                }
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
    state.gesture = g;

    // Double-click a marker to rename it.
    if response.double_clicked()
        && let Some(p) = pos.map(rel)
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
    let on_transition = if response.double_clicked()
        && let (Some(screen), Some(p)) = (pos, pos.map(rel))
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
        && response.double_clicked()
        && let (Some(screen), Some(p)) = (pos, pos.map(rel))
        && let Hit::ClipBody(id) | Hit::ClipEdge(id, _) = state.view.hit(project, p)
    {
        state.audio_request = Some((id, screen));
    }

    set_cursor(ui, state, project, response, pos.map(rel));
}

/// True over the lanes' content (not the ruler, the headers or below the
/// last lane): where the razor tool acts.
fn in_cut_area(state: &TimelineState, project: &Project, p: Pos2) -> bool {
    let view = &state.view;
    let bottom = view.lanes.last().map_or(0.0, |l| l.bottom());
    p.x >= view.header_w
        && p.x <= view.width
        && p.y < bottom
        && !matches!(view.hit(project, p), Hit::Ruler(_))
}

/// A click with the razor tool: split the clip under the mouse and its
/// linked clips at the snapped frame, or every track with Shift. A
/// transition box is ignored; a gap says so.
fn cut_click(state: &mut TimelineState, project: &Project, p: Pos2, all: bool, snap_on: bool) {
    if transitions::hit(project, &state.view, p).is_some() {
        return;
    }
    let (t, _) = snapped_time(state, project, p.x, snap_on, true);
    let at = state.view.fps.snap(t);
    if all {
        state.edits.push(EditCommand::Split { at, clips: None });
        return;
    }
    match state.view.hit(project, p) {
        Hit::ClipBody(id) | Hit::ClipEdge(id, _) => state.edits.push(EditCommand::Split {
            at,
            clips: Some(vec![id]),
        }),
        _ => state.toasts.push("No clip under the mouse to cut".into()),
    }
}

fn clear_drag_visuals(state: &mut TimelineState) {
    state.snap_guide = None;
    state.ghosts.clear();
    state.ghost_ripple = false;
    state.ghost_label = None;
    state.marker_ghost = None;
}

/// After an edge drag showed frames at the edge, go back to the playhead.
fn end_preview(state: &mut TimelineState) {
    if state.preview_at.take().is_some() {
        state.seek_request = Some((state.playhead, SeekMode::Accurate));
    }
}

fn set_cursor(
    ui: &Ui,
    state: &TimelineState,
    project: &Project,
    response: &egui::Response,
    pos: Option<Pos2>,
) {
    use egui::CursorIcon;
    if state.cut_tool && state.cut_line.is_some() && matches!(state.gesture, Gesture::None) {
        ui.ctx().set_cursor_icon(CursorIcon::Crosshair);
        return;
    }
    let icon = match &state.gesture {
        Gesture::Drag(d) if d.is_trim() => Some(CursorIcon::ResizeHorizontal),
        Gesture::TransitionDrag { .. } => Some(CursorIcon::ResizeHorizontal),
        Gesture::Drag(_) | Gesture::MarkerDrag { .. } | Gesture::FadeDrag { .. } => {
            Some(CursorIcon::Grabbing)
        }
        Gesture::None if response.hovered() => pos.and_then(|p| match state.view.hit(project, p) {
            _ if fades::handle_at(project, &state.view, p).is_some() => Some(CursorIcon::Grab),
            _ if matches!(
                transitions::hit(project, &state.view, p),
                Some((_, transitions::BoxHit::Edge))
            ) =>
            {
                Some(CursorIcon::ResizeHorizontal)
            }
            Hit::ClipEdge(..) => Some(CursorIcon::ResizeHorizontal),
            Hit::Ruler(_) => state
                .view
                .marker_at(project, p.x)
                .map(|_| CursorIcon::PointingHand),
            _ => None,
        }),
        _ => None,
    };
    if let Some(icon) = icon {
        ui.ctx().set_cursor_icon(icon);
    }
}

/// Right-click menu on clips and empty lane space (the same operations as
/// the keyboard, via the app's single edit path).
fn context_menu(response: &egui::Response, state: &mut TimelineState, project: &Project) {
    if response.secondary_clicked()
        && let Some(p) = response.interact_pointer_pos()
    {
        let hit = state.view.hit(
            project,
            pos2(p.x - response.rect.min.x, p.y - response.rect.min.y),
        );
        if let Hit::ClipBody(id) | Hit::ClipEdge(id, _) = hit
            && !state.selection.contains(id)
        {
            state.selection.select_clip(project, id, false);
        }
        state.menu_hit = Some(hit);
        state.menu_pos = Some(p);
        state.menu_time = Some(
            state
                .view
                .fps
                .snap(state.view.t_for(p.x - response.rect.min.x)),
        );
        // A cut or transition under the pointer gets its own menu.
        let rel = pos2(p.x - response.rect.min.x, p.y - response.rect.min.y);
        state.menu_cut = transitions::cut_at(project, &state.view, rel);
        state.menu_transition = transitions::hit(project, &state.view, rel)
            .map(|(id, _)| id)
            .or_else(|| {
                let cut = state.menu_cut.as_ref()?;
                transitions::at_cut(project, cut).map(|t| t.id)
            });
        if let Some(id) = state.menu_transition {
            state.selection.select_transition(id);
        }
    }
    if state.menu_transition.is_some() || state.menu_cut.is_some() {
        transition_context_menu(response, state, project);
        return;
    }
    let on_clip = matches!(state.menu_hit, Some(Hit::ClipBody(_) | Hit::ClipEdge(..)));
    let items: &[EditOp] = if on_clip {
        &[
            EditOp::Split,
            EditOp::RippleDelete,
            EditOp::Lift,
            EditOp::Duplicate,
            EditOp::Link,
            EditOp::Unlink,
        ]
    } else {
        &[
            EditOp::Split,
            EditOp::RippleDelete,
            EditOp::AddMarker,
            EditOp::AddChapter,
            EditOp::AddTitle,
        ]
    };
    let audio_clip = match state.menu_hit {
        Some(Hit::ClipBody(id) | Hit::ClipEdge(id, _))
            if project
                .clip(id)
                .and_then(|c| project.track(c.track))
                .is_some_and(|t| t.kind == TrackKind::Audio) =>
        {
            Some(id)
        }
        _ => None,
    };
    // Double-click and this item reach the app through `audio_request`, which
    // opens the title editor for a title clip.
    let title_clip = match state.menu_hit {
        Some(Hit::ClipBody(id) | Hit::ClipEdge(id, _))
            if project.clip(id).is_some_and(|c| c.is_title()) =>
        {
            Some(id)
        }
        _ => None,
    };
    let split_here = match (state.menu_hit, state.menu_time) {
        (Some(Hit::ClipBody(id) | Hit::ClipEdge(id, _)), Some(at)) => Some((id, at)),
        _ => None,
    };
    let (sel, playhead, ops) = (&state.selection, state.playhead, &mut state.ops);
    let edits = &mut state.edits;
    let (audio_request, menu_pos) = (&mut state.audio_request, state.menu_pos);
    let learn_request = &mut state.learn_request;
    let menu_time = state.menu_time;
    response.context_menu(|ui| {
        if let Some((id, at)) = split_here
            && ui.button("Split here").clicked()
        {
            edits.push(EditCommand::Split {
                at,
                clips: Some(vec![id]),
            });
            ui.close();
        }
        for op in items {
            let ok = edit_ops::command_for(*op, project, sel, playhead).is_ok();
            let item = egui::Button::new(op.label()).shortcut_text(op.shortcut());
            if ui.add_enabled(ok, item).clicked() {
                ops.push(*op);
                ui.close();
            }
        }
        if let Some(id) = title_clip {
            ui.separator();
            if ui.button("Edit title\u{2026}").clicked() {
                *audio_request = Some((id, menu_pos.unwrap_or(ui.min_rect().min)));
                ui.close();
            }
        }
        if let Some(id) = audio_clip {
            ui.separator();
            if ui.button("Audio\u{2026}").clicked() {
                *audio_request = Some((id, menu_pos.unwrap_or(ui.min_rect().min)));
                ui.close();
            }
            // The selected audio clips, else the one under the pointer.
            let picked: Vec<ClipId> = sel
                .clips
                .iter()
                .copied()
                .filter(|c| {
                    project
                        .clip(*c)
                        .and_then(|c| project.track(c.track))
                        .is_some_and(|t| t.kind == TrackKind::Audio)
                })
                .collect();
            let picked = if picked.contains(&id) {
                picked
            } else {
                vec![id]
            };
            crate::ui::gain_presets::preset_submenu(ui, project, GainTarget::Clips(&picked), edits);
            if let Some(at) = menu_time {
                learn_sound_submenu(ui, id, at, learn_request);
            }
        }
        // Speed for the picked non-title clips, else the range.
        let hit = split_here.map(|(id, _)| id);
        let speed_clips: Vec<ClipId> = match hit {
            Some(id) if !sel.clips.contains(&id) => vec![id],
            _ => sel.clips.iter().copied().collect(),
        };
        let speed_clips: Vec<ClipId> = speed_clips
            .into_iter()
            .filter(|c| project.clip(*c).is_some_and(|c| !c.is_title()))
            .collect();
        if !speed_clips.is_empty() || sel.range.is_some() {
            ui.separator();
            crate::ui::speed::speed_submenu(ui, project, &speed_clips, sel.range, edits);
        }
        // Where in its source the clip starts (a slip).
        if let Some(c) = hit
            .and_then(|id| project.clip(id))
            .filter(|c| !c.is_title())
        {
            source_start_submenu(ui, project, c, edits);
        }
    });
}

/// A sound to learn from an audio clip's own track, at a timeline time
/// (where the right-click was; the app moves it to where the sound starts).
#[derive(Clone, Debug, PartialEq)]
pub struct LearnSound {
    pub clip: ClipId,
    pub at: Ns,
    pub id: String,
    pub label: String,
    pub secs: f64,
}

/// "Learn sound here": name the sound under the pointer (a level-up ding)
/// so it is found in every recording.
fn learn_sound_submenu(ui: &mut egui::Ui, clip: ClipId, at: Ns, out: &mut Option<LearnSound>) {
    let key = egui::Id::NULL.with("learn_sound_fields");
    ui.menu_button("Learn sound here\u{2026}", |ui| {
        let (mut id, mut label, mut secs) = ui
            .data_mut(|d| d.get_temp::<(String, String, f64)>(key))
            .unwrap_or_else(|| ("ding".into(), "Ding!".into(), 1.5));
        ui.label(
            egui::RichText::new(
                "Found in every recording and shown on the Keywords lane; \
                 the rough cut leaves it in. Right-click just before it starts.",
            )
            .weak(),
        );
        egui::Grid::new("learn_sound_grid")
            .num_columns(2)
            .show(ui, |ui| {
                ui.label("Name");
                ui.add(
                    egui::TextEdit::singleline(&mut id)
                        .desired_width(120.0)
                        .hint_text("ding"),
                );
                ui.end_row();
                ui.label("Label");
                ui.add(
                    egui::TextEdit::singleline(&mut label)
                        .desired_width(120.0)
                        .hint_text("Ding!"),
                );
                ui.end_row();
                ui.label("Length");
                ui.add(
                    egui::DragValue::new(&mut secs)
                        .range(0.2..=5.0)
                        .speed(0.05)
                        .suffix(" s"),
                );
                ui.end_row();
            });
        let bad = vodsmith_media::sounds::check_id(id.trim());
        if let Some(why) = bad
            && !id.trim().is_empty()
        {
            ui.label(egui::RichText::new(why).weak());
        }
        if ui
            .add_enabled(bad.is_none(), egui::Button::new("Learn"))
            .clicked()
        {
            *out = Some(LearnSound {
                clip,
                at,
                id: id.trim().to_string(),
                label: label.trim().to_string(),
                secs,
            });
            ui.close();
        }
        ui.data_mut(|d| d.insert_temp(key, (id, label, secs)));
    });
}

/// "Source start": type where in its file the clip starts; the clip stays
/// where it is on the timeline and its source slides (one undo step, like
/// an Alt-drag).
fn source_start_submenu(
    ui: &mut egui::Ui,
    project: &Project,
    c: &vodsmith_core::model::Clip,
    edits: &mut Vec<EditCommand>,
) {
    let id = egui::Id::NULL.with(("source_start", c.id));
    ui.menu_button("Source start", |ui| {
        let mut text = ui
            .data_mut(|d| d.get_temp::<String>(id))
            .unwrap_or_else(|| format!("{:.3}s", c.source_in.0 as f64 / 1e9));
        let field = ui.add(
            egui::TextEdit::singleline(&mut text)
                .desired_width(110.0)
                .hint_text("e.g. 5.083s"),
        );
        let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let fps = project.settings.fps;
        let plain = text.trim().parse::<f64>().is_ok();
        let parsed = vodsmith_core::time::parse_time(
            &if plain {
                format!("{}s", text.trim())
            } else {
                text.trim().to_string()
            },
            fps,
        );
        match &parsed {
            Ok(t) => {
                let end = *t + c.source_len();
                ui.label(
                    egui::RichText::new(format!(
                        "plays {:.2} s \u{2013} {:.2} s of the file",
                        t.0 as f64 / 1e9,
                        end.0 as f64 / 1e9
                    ))
                    .weak(),
                );
            }
            Err(e) => {
                ui.label(egui::RichText::new(e.reason).weak());
            }
        }
        let apply = ui.add_enabled(parsed.is_ok(), egui::Button::new("Apply"));
        if (apply.clicked() || entered)
            && let Ok(t) = parsed
        {
            let delta = fps.snap(t) - c.source_in;
            if delta != Ns::ZERO {
                edits.push(EditCommand::Slip { clip: c.id, delta });
            }
            ui.data_mut(|d| d.remove::<String>(id));
            ui.close();
        } else {
            ui.data_mut(|d| d.insert_temp(id, text));
        }
    });
}

/// The right-click menu on a cut or a transition.
fn transition_context_menu(
    response: &egui::Response,
    state: &mut TimelineState,
    project: &Project,
) {
    let cut = state.menu_cut;
    let transition = state
        .menu_transition
        .and_then(|id| project.transition(id).cloned());
    let mut out = transitions::MenuOut::default();
    response.context_menu(|ui| match (&transition, &cut) {
        (Some(t), _) => transitions::transition_menu(ui, project, t, &mut out),
        (None, Some(cut)) => transitions::cut_menu(ui, project, cut, &mut out),
        (None, None) => {}
    });
    state.edits.append(&mut out.edits);
    if let Some(id) = out.open {
        state.transition_request = Some((id, state.menu_pos.unwrap_or_default()));
    }
}

/// Hover tooltips and click-to-select on the game log lane. Each
/// visible event gets its own small widget, so empty lane space keeps its
/// normal behaviour.
fn events_interact(ui: &mut Ui, state: &mut TimelineState, canvas: Rect) {
    let Some(lane) = state
        .view
        .lanes
        .iter()
        .find(|l| l.kind == geometry::LaneKind::GameLog)
        .copied()
    else {
        return;
    };
    let fps = state.view.fps;
    let content = Rect::from_min_max(
        pos2(canvas.min.x + state.view.header_w, canvas.min.y),
        canvas.max,
    );
    let set = state.events.clone();
    let mut clicked = None;
    // Events at the same moment share one mark: one hover target for them
    // all (two widgets on one rect is an egui id clash), the first clicked.
    let mut marks: Vec<(Rect, EventKey, Vec<String>)> = Vec::new();
    for e in events::visible(&set, &state.view) {
        let r = events::hit_rect(&state.view, &set, e, canvas.min, &lane).intersect(content);
        if r.width() <= 0.0 || !ui.is_rect_visible(r) {
            continue;
        }
        match marks.iter_mut().find(|(m, _, _)| *m == r) {
            Some((_, _, tips)) => tips.push(events::tooltip(e, fps)),
            None => marks.push((r, e.key, vec![events::tooltip(e, fps)])),
        }
    }
    for (r, key, tips) in marks {
        let id = egui::Id::NULL.with(("tl_event", key));
        let resp = ui.interact(r, id, Sense::click());
        if resp.clicked() {
            clicked = Some(key);
        }
        resp.on_hover_text(tips.join("\n\n"));
    }
    if let Some(key) = clicked {
        state.selected_event = Some(key);
        if let Some(e) = set.get(key) {
            state.playhead = e.start;
            state.seek_request = Some((e.start, SeekMode::Accurate));
        }
    }
}

/// Clicking a keyword tag moves the playhead there.
fn keywords_interact(ui: &mut Ui, state: &mut TimelineState, canvas: Rect) {
    let Some(lane) = state
        .view
        .lanes
        .iter()
        .find(|l| l.kind == geometry::LaneKind::Keywords)
        .copied()
    else {
        return;
    };
    let content = Rect::from_min_max(
        pos2(canvas.min.x + state.view.header_w, canvas.min.y),
        canvas.max,
    );
    let hits = state.keywords.clone();
    let mut go = None;
    for (r, at, tip) in keyword_lane::hit_rects(&state.view, &hits, canvas.min, &lane) {
        let r = r.intersect(content);
        if r.width() <= 0.0 || !ui.is_rect_visible(r) {
            continue;
        }
        let resp = ui.interact(r, egui::Id::NULL.with(("tl_keyword", at.0)), Sense::click());
        if resp.clicked() {
            go = Some(at);
        }
        resp.on_hover_text(tip);
    }
    if let Some(at) = go {
        state.playhead = at;
        state.seek_request = Some((at, SeekMode::Accurate));
    }
}

/// Time at canvas x, snapped to targets when `snap_on`. The playhead is a
/// target when `playhead_is_target` (not while it is the thing dragged).
fn snapped_time(
    state: &TimelineState,
    project: &Project,
    x: f32,
    snap_on: bool,
    playhead_is_target: bool,
) -> (Ns, Option<SnapTarget>) {
    let ctx = SnapContext {
        playhead: playhead_is_target.then_some(state.playhead),
        ..Default::default()
    };
    snap_with(state, project, x, snap_on, ctx)
}

fn snap_with(
    state: &TimelineState,
    project: &Project,
    x: f32,
    snap_on: bool,
    ctx: SnapContext<'_>,
) -> (Ns, Option<SnapTarget>) {
    let t = state.view.t_for(x);
    if !snap_on {
        return (t, None);
    }
    snap::snap(project, &state.view, t, ctx, SNAP_TOLERANCE_PX)
}

fn scrub_to(state: &mut TimelineState, project: &Project, x: f32, snap_on: bool) {
    let (t, target) = snapped_time(state, project, x, snap_on, false);
    state.playhead = t;
    state.snap_guide = target.map(|_| t);
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::{V1, clip, insert, project_with_assets, secs};

    #[test]
    fn a_fitted_timeline_refits_when_the_outro_is_added() {
        let mut state = TimelineState::new(false);
        state.view.width = 1000.0;
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, Ns::ZERO, secs(60))]);
        p.revision = 1;
        state.sync(&p);
        assert!(state.view.shows_all(secs(60)));
        // The outro goes on the end: the whole of it is shown.
        insert(&mut p, vec![clip(11, V1, secs(60), secs(10))]);
        p.revision = 2;
        state.sync(&p);
        assert!(state.view.shows_all(secs(70)));
        // Zoomed in, the view is the user's and is left alone.
        state.view.ns_per_px = state.view.min_ns_per_px() * 4.0;
        let before = state.view.ns_per_px;
        insert(&mut p, vec![clip(12, V1, secs(70), secs(10))]);
        p.revision = 3;
        state.sync(&p);
        assert_eq!(state.view.ns_per_px, before);
    }

    #[test]
    fn draw_stats_ring() {
        let mut s = DrawStats {
            ring: [0.0; STAT_FRAMES],
            next: 0,
            filled: 0,
            clips_drawn: 0,
        };
        assert_eq!(s.avg_max(), (0.0, 0.0));
        s.record(1.0, 3);
        s.record(3.0, 4);
        assert_eq!(s.avg_max(), (2.0, 3.0));
        for _ in 0..STAT_FRAMES {
            s.record(0.5, 1);
        }
        assert_eq!(s.avg_max(), (0.5, 0.5));
    }
}
