//! Pure timeline geometry: time <-> x mapping, zoom and scroll, lane
//! layout, hit testing and clip virtualization. No egui painting here, so it
//! is all unit-testable; `egui::Pos2` is used only as a plain point type.
//!
//! All x/y coordinates are relative to the top-left of the timeline canvas
//! (the header column starts at x = 0, the ruler lane at y = 0).

use std::collections::HashMap;

use egui::Pos2;
use vodsmith_core::model::{Clip, ClipId, MarkerId, Project, Track, TrackId, TrackKind};
use vodsmith_core::time::{FrameRate, Ns, Range};

/// Width of the track header column.
pub const HEADER_W: f32 = 120.0;
/// Clip edge grab zone, in px on each side of an edge.
pub const EDGE_ZONE_PX: f32 = 6.0;
/// Marker grab zone, in px on each side of its glyph.
pub const MARKER_HIT_PX: f32 = 6.0;
/// Zoom limit: at most this many px per frame.
pub const MAX_PX_PER_FRAME: f64 = 40.0;

// Lane heights (px). Chosen so ruler + game log + V1 + O1 + two audio lanes
// fit in the ~280 px timeline panel under the legend row (an audio lane holds
// the label row, the M/S/gain row and a waveform).
pub const RULER_H: f32 = 34.0;
pub const GAME_LOG_H: f32 = 30.0;
/// The transcript keywords lane, shown when there are hits.
pub const KEYWORDS_H: f32 = 26.0;
pub const VIDEO_H: f32 = 52.0;
pub const OVERLAY_H: f32 = 28.0;
pub const AUDIO_H: f32 = 52.0;

/// Smallest lane a drag can make: the label row only.
pub const MIN_LANE_H: f32 = 24.0;
/// Tallest lane a drag can make.
pub const MAX_LANE_H: f32 = 240.0;
/// Height of the grab band on a lane's bottom edge, centred on the edge.
pub const RESIZE_BAND_PX: f32 = 4.0;
/// An audio lane shorter than this hides its M/S/gain row (label row stays).
pub const MIX_ROW_MIN_H: f32 = 40.0;

/// The height a lane of `kind` starts with and resets to.
pub fn default_height(kind: TrackKind) -> f32 {
    match kind {
        TrackKind::Video => VIDEO_H,
        TrackKind::Overlay => OVERLAY_H,
        TrackKind::Audio => AUDIO_H,
    }
}

/// `h` limited to [`MIN_LANE_H`]..=[`MAX_LANE_H`] (NaN gives the minimum).
pub fn clamp_height(h: f32) -> f32 {
    if h.is_nan() {
        MIN_LANE_H
    } else {
        h.clamp(MIN_LANE_H, MAX_LANE_H)
    }
}

/// Whether an audio lane of height `h` has room for the M/S/gain row.
pub fn show_mix_row(h: f32) -> bool {
    h >= MIX_ROW_MIN_H
}

/// Narrowest the zoom scrollbar's thumb is drawn, so its ends stay grabbable.
pub const MIN_THUMB_W: f32 = 24.0;
/// Grab zone at each end of the thumb (shrinks on a thumb narrower than 3x).
pub const THUMB_END_PX: f32 = 6.0;

/// Which end of the zoom scrollbar's thumb.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbEnd {
    Start,
    End,
}

/// What is under a point on the zoom scrollbar's track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThumbHit {
    /// Left of the thumb (page back).
    Before,
    /// Right of the thumb (page forward).
    After,
    Start,
    End,
    Body,
}

/// The thumb's extent in track-relative x (0 = the left end of the track).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thumb {
    pub x0: f32,
    pub x1: f32,
}

impl Thumb {
    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }

    /// What `x` (track-relative) hits.
    pub fn hit(&self, x: f32) -> ThumbHit {
        let zone = THUMB_END_PX.min(self.width() / 3.0);
        if x < self.x0 {
            ThumbHit::Before
        } else if x >= self.x1 {
            ThumbHit::After
        } else if x < self.x0 + zone {
            ThumbHit::Start
        } else if x >= self.x1 - zone {
            ThumbHit::End
        } else {
            ThumbHit::Body
        }
    }
}

/// `In` is the clip's left edge, `Out` its right edge (the type `Trim` takes).
pub use vodsmith_core::edit::Edge;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaneKind {
    Ruler,
    GameLog,
    /// Where transcript keywords are said.
    Keywords,
    Track(TrackId),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LaneLayout {
    pub kind: LaneKind,
    /// Top edge, canvas-relative.
    pub top: f32,
    pub height: f32,
}

impl LaneKind {
    /// A hashable identity for widget ids.
    pub fn kind_key(self) -> (u8, u64) {
        match self {
            LaneKind::Ruler => (0, 0),
            LaneKind::GameLog => (1, 0),
            LaneKind::Track(t) => (2, t.0),
            LaneKind::Keywords => (3, 0),
        }
    }
}

impl LaneLayout {
    pub fn bottom(&self) -> f32 {
        self.top + self.height
    }
}

/// What is under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Ruler(Ns),
    ClipBody(ClipId),
    ClipEdge(ClipId, Edge),
    /// An empty part of a track lane.
    Lane(TrackId, Ns),
    /// Header column, game log lane or outside every lane.
    Empty,
}

#[derive(Clone, Debug)]
pub struct TimelineView {
    pub scroll_ns: Ns,
    pub ns_per_px: f64,
    pub header_w: f32,
    pub lanes: Vec<LaneLayout>,
    pub fps: FrameRate,
    /// Total canvas width in px, header included.
    pub width: f32,
    /// Canvas height in px (ruler and game log included).
    pub height: f32,
    /// How far the track lanes are scrolled up, in px. The ruler and the game
    /// log stay put; `layout_lanes` clamps it.
    pub scroll_y: f32,
    /// Sorted game event boundaries, snap targets.
    pub event_snaps: std::sync::Arc<[Ns]>,
    /// Lane heights the user dragged. A track missing here has its
    /// kind's default; ids of deleted tracks are never looked up.
    pub track_heights: HashMap<TrackId, f32>,
    /// Height of the game log lane.
    pub game_log_h: f32,
    /// Whether the keywords lane is shown (there are hits), and its height.
    pub show_keywords: bool,
    pub keywords_h: f32,
}

impl TimelineView {
    pub fn new(fps: FrameRate) -> TimelineView {
        TimelineView {
            scroll_ns: Ns::ZERO,
            ns_per_px: 10_000_000.0, // 100 px per second
            header_w: HEADER_W,
            lanes: Vec::new(),
            fps,
            width: 1000.0,
            height: 10_000.0,
            scroll_y: 0.0,
            event_snaps: std::sync::Arc::from([]),
            track_heights: HashMap::new(),
            game_log_h: GAME_LOG_H,
            show_keywords: false,
            keywords_h: KEYWORDS_H,
        }
    }

    /// The height of `track`'s lane.
    pub fn lane_height(&self, track: &Track) -> f32 {
        self.track_heights
            .get(&track.id)
            .map_or_else(|| default_height(track.kind), |h| clamp_height(*h))
    }

    /// Sets the height of `lane` (clamped). With `all_of_kind` every track of
    /// the same kind follows. The ruler cannot be resized.
    pub fn set_lane_height(
        &mut self,
        project: &Project,
        lane: LaneKind,
        h: f32,
        all_of_kind: bool,
    ) {
        let h = clamp_height(h);
        match lane {
            LaneKind::Ruler => {}
            LaneKind::GameLog => self.game_log_h = h,
            LaneKind::Keywords => self.keywords_h = h,
            LaneKind::Track(id) => {
                let Some(kind) = project.track(id).map(|t| t.kind) else {
                    return;
                };
                for t in &project.tracks {
                    if t.id == id || (all_of_kind && t.kind == kind) {
                        self.track_heights.insert(t.id, h);
                    }
                }
            }
        }
    }

    /// Back to the default height for `lane` (and its kind with `all_of_kind`).
    pub fn reset_lane_height(&mut self, project: &Project, lane: LaneKind, all_of_kind: bool) {
        match lane {
            LaneKind::Ruler => {}
            LaneKind::GameLog => self.game_log_h = GAME_LOG_H,
            LaneKind::Keywords => self.keywords_h = KEYWORDS_H,
            LaneKind::Track(id) => {
                let Some(kind) = project.track(id).map(|t| t.kind) else {
                    return;
                };
                for t in &project.tracks {
                    if t.id == id || (all_of_kind && t.kind == kind) {
                        self.track_heights.remove(&t.id);
                    }
                }
            }
        }
    }

    /// Every lane back to its default height.
    pub fn reset_all_heights(&mut self) {
        self.track_heights.clear();
        self.game_log_h = GAME_LOG_H;
        self.keywords_h = KEYWORDS_H;
    }

    /// The lane whose bottom edge is under canvas `y` (within the
    /// [`RESIZE_BAND_PX`] band): the game log or a track lane, never the
    /// ruler. Track edges scrolled under the fixed lanes do not count.
    #[cfg(test)]
    pub fn edge_at(&self, y: f32) -> Option<LaneKind> {
        let half = RESIZE_BAND_PX / 2.0;
        let on_edge = |l: &LaneLayout| y >= l.bottom() - half && y < l.bottom() + half;
        let game = self.lanes.iter().find(|l| l.kind == LaneKind::GameLog)?;
        if on_edge(game) {
            return Some(LaneKind::GameLog);
        }
        if let Some(k) = self.lanes.iter().find(|l| l.kind == LaneKind::Keywords)
            && on_edge(k)
        {
            return Some(LaneKind::Keywords);
        }
        if y < self.fixed_h() {
            return None;
        }
        self.lanes
            .iter()
            .find(|l| matches!(l.kind, LaneKind::Track(_)) && on_edge(l))
            .map(|l| l.kind)
    }

    /// Width of the scrolling area (canvas minus header).
    pub fn content_w(&self) -> f32 {
        (self.width - self.header_w).max(1.0)
    }

    pub fn x_for(&self, t: Ns) -> f32 {
        self.header_w + ((t.0 - self.scroll_ns.0) as f64 / self.ns_per_px) as f32
    }

    /// Unsnapped time at `x`.
    pub fn t_for_raw(&self, x: f32) -> Ns {
        Ns(self.scroll_ns.0 + (f64::from(x - self.header_w) * self.ns_per_px).round() as i64)
    }

    /// Time at `x`, snapped to the nearest frame and clamped to >= 0.
    pub fn t_for(&self, x: f32) -> Ns {
        self.fps.snap(self.t_for_raw(x)).max(Ns::ZERO)
    }

    /// Time span currently shown in the scrolling area.
    pub fn visible_range(&self) -> Range {
        Range::new(
            self.scroll_ns,
            Ns(self.scroll_ns.0 + (f64::from(self.content_w()) * self.ns_per_px).ceil() as i64),
        )
    }

    /// Whether the whole of a `duration` long timeline is on screen (as after
    /// [`TimelineView::zoom_to_fit`]).
    pub fn shows_all(&self, duration: Ns) -> bool {
        let vis = self.visible_range();
        vis.start <= Ns::ZERO && vis.end >= duration
    }

    /// Smallest allowed `ns_per_px`: one frame per 40 px.
    pub fn min_ns_per_px(&self) -> f64 {
        let frame_ns = 1e9 * f64::from(self.fps.den) / f64::from(self.fps.num.max(1));
        frame_ns / MAX_PX_PER_FRAME
    }

    /// Largest allowed `ns_per_px`: the whole timeline fits in view (but never
    /// below the minimum, so a tiny or empty timeline stays zoomable).
    pub fn max_ns_per_px(&self, duration: Ns) -> f64 {
        (duration.0 as f64 / f64::from(self.content_w())).max(self.min_ns_per_px())
    }

    fn clamp_scroll(&mut self, duration: Ns) {
        self.scroll_ns = Ns(self.scroll_ns.0.clamp(0, duration.0.max(0)));
    }

    /// Re-applies the zoom and scroll limits (after a resize or an edit).
    pub fn clamp(&mut self, duration: Ns) {
        self.ns_per_px = self
            .ns_per_px
            .clamp(self.min_ns_per_px(), self.max_ns_per_px(duration));
        self.clamp_scroll(duration);
    }

    /// Zooms by `factor` (> 1 zooms in) keeping the time under `x` fixed.
    pub fn zoom_at(&mut self, x: f32, factor: f64, duration: Ns) {
        if !(factor.is_finite() && factor > 0.0) {
            return;
        }
        let anchor = f64::from(x - self.header_w);
        let t_anchor = self.scroll_ns.0 as f64 + anchor * self.ns_per_px;
        self.ns_per_px =
            (self.ns_per_px / factor).clamp(self.min_ns_per_px(), self.max_ns_per_px(duration));
        self.scroll_ns = Ns((t_anchor - anchor * self.ns_per_px).round() as i64);
        self.clamp_scroll(duration);
    }

    /// `ns_per_px` that shows the whole timeline: the zoomed-out limit, where
    /// the slider is at zero. ([`TimelineView::zoom_to_fit`] asks for a little
    /// air at the right, which the per-frame clamp trims to this.)
    pub fn fit_ns_per_px(&self, duration: Ns) -> f64 {
        self.max_ns_per_px(duration)
    }

    /// The zoom as 0 (everything fits) to 1 (`MAX_PX_PER_FRAME`), on a log
    /// scale: the zoom slider's value.
    pub fn zoom_fraction(&self, duration: Ns) -> f32 {
        let (fit, min) = (self.fit_ns_per_px(duration), self.min_ns_per_px());
        if fit <= min * (1.0 + 1e-9) {
            return 0.0;
        }
        ((fit / self.ns_per_px).ln() / (fit / min).ln()).clamp(0.0, 1.0) as f32
    }

    /// Inverse of [`TimelineView::zoom_fraction`].
    pub fn ns_per_px_for_fraction(&self, fraction: f32, duration: Ns) -> f64 {
        let (fit, min) = (self.fit_ns_per_px(duration), self.min_ns_per_px());
        let f = f64::from(fraction.clamp(0.0, 1.0));
        (fit * (min / fit).powf(f)).clamp(min, fit.max(min))
    }

    /// Sets the zoom from the slider (`fraction`, see `zoom_fraction`),
    /// keeping the time under canvas `x` fixed. Zero shows everything.
    pub fn set_zoom_fraction(&mut self, x: f32, fraction: f32, duration: Ns) {
        if fraction <= 0.0 {
            self.zoom_to_fit(duration);
            return;
        }
        let target = self.ns_per_px_for_fraction(fraction, duration);
        self.zoom_at(x, self.ns_per_px / target, duration);
    }

    /// The canvas x a keyboard or slider zoom is centred on: the playhead
    /// when it is in view (so it stays there), else the middle.
    pub fn zoom_anchor_x(&self, playhead: Ns) -> f32 {
        let x = self.x_for(playhead);
        if x >= self.header_w && x <= self.width {
            x
        } else {
            self.header_w + self.content_w() / 2.0
        }
    }

    /// Fills the view with `range` (3 % air on each side), as far as the zoom
    /// limits allow. An empty range only centres on its start.
    pub fn zoom_to_range(&mut self, range: Range, duration: Ns) {
        let len = (range.end.0 - range.start.0).max(0) as f64;
        let w = f64::from(self.content_w());
        let fit = self.fit_ns_per_px(duration).max(self.min_ns_per_px());
        let ns_per_px = if len > 0.0 {
            (len / (w * 0.94)).clamp(self.min_ns_per_px(), fit)
        } else {
            self.ns_per_px
        };
        self.ns_per_px = ns_per_px;
        let mid = range.start.0 as f64 + len / 2.0;
        self.scroll_ns = Ns((mid - w * ns_per_px / 2.0).round() as i64);
        self.clamp_scroll(duration);
    }

    /// The zoom scrollbar's thumb for a track `track_w` px wide: the visible
    /// part of the timeline, at least [`MIN_THUMB_W`] wide, inside the track.
    pub fn scrollbar_thumb(&self, track_w: f32, duration: Ns) -> Thumb {
        let total = duration.0.max(1) as f64;
        let w = f64::from(track_w);
        let vis = f64::from(self.content_w()) * self.ns_per_px;
        let x0 = (self.scroll_ns.0 as f64 / total * w).clamp(0.0, w);
        let x1 = ((self.scroll_ns.0 as f64 + vis) / total * w).clamp(x0, w);
        let (mut x0, mut x1) = (x0 as f32, x1 as f32);
        let min_w = MIN_THUMB_W.min(track_w);
        if x1 - x0 < min_w {
            let c = (x0 + x1) / 2.0;
            x0 = (c - min_w / 2.0).clamp(0.0, track_w - min_w);
            x1 = x0 + min_w;
        }
        Thumb { x0, x1 }
    }

    /// Pans by dragging the thumb's body `dx` px along a `track_w` track.
    pub fn pan_by_thumb(&mut self, dx: f32, track_w: f32, duration: Ns) {
        let per_px = duration.0.max(1) as f64 / f64::from(track_w.max(1.0));
        self.scroll_ns = Ns(self.scroll_ns.0 + (f64::from(dx) * per_px).round() as i64);
        self.clamp_scroll(duration);
    }

    /// Zooms by dragging one end of the thumb to track-relative `x`; the other
    /// end (a time) stays where it is. Limited by the zoom range.
    pub fn zoom_by_thumb_end(&mut self, end: ThumbEnd, x: f32, track_w: f32, duration: Ns) {
        let total = duration.0.max(1) as f64;
        let t = (f64::from(x) / f64::from(track_w.max(1.0))).clamp(0.0, 1.0) * total;
        let w = f64::from(self.content_w());
        let vis_now = w * self.ns_per_px;
        let (min, max) = (self.min_ns_per_px(), self.max_ns_per_px(duration));
        match end {
            ThumbEnd::End => {
                let vis = t - self.scroll_ns.0 as f64;
                self.ns_per_px = (vis / w).clamp(min, max);
            }
            ThumbEnd::Start => {
                let fixed = self.scroll_ns.0 as f64 + vis_now;
                self.ns_per_px = ((fixed - t) / w).clamp(min, max);
                self.scroll_ns = Ns((fixed - w * self.ns_per_px).round() as i64);
            }
        }
        self.clamp_scroll(duration);
    }

    /// Scrolls the least needed to bring `t` into view, a twentieth of the
    /// view in from the edge it was beyond; nothing when it is visible.
    /// Seeks off screen (Home, End, jumps) would otherwise move the playhead
    /// where it cannot be seen.
    pub fn reveal(&mut self, t: Ns, duration: Ns) {
        let vis = self.visible_range();
        if vis.start <= t && t < vis.end {
            return;
        }
        let span = vis.end.0 - vis.start.0;
        let margin = span / 20;
        self.scroll_ns = if t < vis.start {
            Ns(t.0 - margin)
        } else {
            Ns(t.0 + margin - span)
        };
        self.clamp_scroll(duration);
    }

    /// Scrolls one view span back (`forward` false) or ahead.
    pub fn page(&mut self, forward: bool, duration: Ns) {
        let span = (f64::from(self.content_w()) * self.ns_per_px).round() as i64;
        self.scroll_ns = Ns(self.scroll_ns.0 + if forward { span } else { -span });
        self.clamp_scroll(duration);
    }

    /// Scrolls by `dx` px (positive moves later in time).
    pub fn scroll_by_px(&mut self, dx: f32, duration: Ns) {
        self.scroll_ns = Ns(self.scroll_ns.0 + (f64::from(dx) * self.ns_per_px).round() as i64);
        self.clamp_scroll(duration);
    }

    /// Shows the whole timeline, with a little air at the right.
    pub fn zoom_to_fit(&mut self, duration: Ns) {
        self.scroll_ns = Ns::ZERO;
        let usable = f64::from(self.content_w()) * 0.97;
        self.ns_per_px = (duration.0 as f64 / usable).clamp(
            self.min_ns_per_px(),
            self.max_ns_per_px(duration).max(f64::MIN_POSITIVE),
        );
        // Fit may need slightly more than the "whole timeline" max because of
        // the air; allow it.
        if duration.0 > 0 {
            self.ns_per_px = (duration.0 as f64 / usable).max(self.min_ns_per_px());
        }
    }

    /// Height of the part that does not scroll vertically (ruler + game log).
    pub fn fixed_h(&self) -> f32 {
        RULER_H
            + self.game_log_h
            + if self.show_keywords {
                self.keywords_h
            } else {
                0.0
            }
    }

    /// Total height of the track lanes, scrolled or not.
    pub fn tracks_h(&self, project: &Project) -> f32 {
        project.tracks.iter().map(|t| self.lane_height(t)).sum()
    }

    /// The most the track lanes can be scrolled up in a canvas of `self.height`.
    pub fn max_scroll_y(&self, project: &Project) -> f32 {
        (self.tracks_h(project) - (self.height - self.fixed_h())).max(0.0)
    }

    /// Scrolls the track lanes by `dy` px (positive: further down the list).
    pub fn scroll_tracks_by(&mut self, dy: f32, project: &Project) {
        self.scroll_y = (self.scroll_y + dy).clamp(0.0, self.max_scroll_y(project));
    }

    /// Rebuilds the lane list: ruler, game log, then every project track in
    /// project order, shifted up by `scroll_y`. Reuses the vector's capacity.
    pub fn layout_lanes(&mut self, project: &Project) {
        self.lanes.clear();
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y(project));
        let mut y = 0.0;
        let keywords = self
            .show_keywords
            .then_some((LaneKind::Keywords, self.keywords_h));
        for (kind, height) in [
            (LaneKind::Ruler, RULER_H),
            (LaneKind::GameLog, self.game_log_h),
        ]
        .into_iter()
        .chain(keywords)
        {
            self.lanes.push(LaneLayout {
                kind,
                top: y,
                height,
            });
            y += height;
        }
        y -= self.scroll_y;
        for t in &project.tracks {
            let height = self.lane_height(t);
            self.lanes.push(LaneLayout {
                kind: LaneKind::Track(t.id),
                top: y,
                height,
            });
            y += height;
        }
    }

    /// The track whose lane contains canvas y, if any.
    pub fn track_at_y(&self, y: f32) -> Option<TrackId> {
        match self.lane_at(y)?.kind {
            LaneKind::Track(t) => Some(t),
            _ => None,
        }
    }

    /// The marker whose ruler glyph is within [`MARKER_HIT_PX`] of canvas x
    /// (the nearest one).
    pub fn marker_at(&self, project: &Project, x: f32) -> Option<MarkerId> {
        project
            .markers
            .iter()
            .map(|m| (m.id, (self.x_for(m.at) - x).abs()))
            .filter(|(_, d)| *d <= MARKER_HIT_PX)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(id, _)| id)
    }

    pub fn lane_for_track(&self, track: TrackId) -> Option<&LaneLayout> {
        self.lanes.iter().find(|l| l.kind == LaneKind::Track(track))
    }

    pub fn lane_at(&self, y: f32) -> Option<&LaneLayout> {
        self.lanes.iter().find(|l| y >= l.top && y < l.bottom())
    }

    /// What is at `pos` (canvas-relative).
    pub fn hit(&self, project: &Project, pos: Pos2) -> Hit {
        if pos.x < self.header_w || pos.x > self.width {
            return Hit::Empty;
        }
        let Some(lane) = self.lane_at(pos.y) else {
            return Hit::Empty;
        };
        let t = self.t_for(pos.x);
        match lane.kind {
            LaneKind::Ruler => Hit::Ruler(t),
            LaneKind::GameLog | LaneKind::Keywords => Hit::Empty,
            LaneKind::Track(track) => self.hit_track(project, track, pos.x, t),
        }
    }

    fn hit_track(&self, project: &Project, track: TrackId, x: f32, t: Ns) -> Hit {
        // Clips within the edge zone (plus margin) of x.
        let slack = Ns((f64::from(EDGE_ZONE_PX + 1.0) * self.ns_per_px).ceil() as i64);
        let around = Range::new(self.t_for_raw(x) - slack, self.t_for_raw(x) + slack);
        // (distance, 1 if x is outside the clip, id, edge): on a shared edge the
        // clip under the pointer wins.
        let mut best_edge: Option<(f32, u8, ClipId, Edge)> = None;
        let mut body = None;
        for c in clips_touching(project.clips_on_track(track), around) {
            let (xs, xe) = (self.x_for(c.timeline_start), self.x_for(c.timeline_end()));
            // Tiny clips keep a body: edge zones shrink to a third of the width.
            let zone = EDGE_ZONE_PX.min((xe - xs) / 3.0);
            let outside = u8::from(!(x >= xs && x < xe));
            for (ex, edge) in [(xs, Edge::In), (xe, Edge::Out)] {
                let d = (x - ex).abs();
                if d <= zone && best_edge.is_none_or(|(bd, bo, ..)| (d, outside) < (bd, bo)) {
                    best_edge = Some((d, outside, c.id, edge));
                }
            }
            if x >= xs && x < xe {
                body = Some(c.id);
            }
        }
        match (best_edge, body) {
            (Some((_, _, id, edge)), _) => Hit::ClipEdge(id, edge),
            (None, Some(id)) => Hit::ClipBody(id),
            _ => Hit::Lane(track, t),
        }
    }
}

/// The clips of one track (sorted, non-overlapping) that intersect `range`,
/// inclusive of touching ends. O(log n) to find, then a slice.
pub fn clips_touching(track_clips: &[Clip], range: Range) -> &[Clip] {
    let first = track_clips.partition_point(|c| c.timeline_end() < range.start);
    let n = track_clips[first..].partition_point(|c| c.timeline_start <= range.end);
    &track_clips[first..first + n]
}

/// Virtualization: `(lane index, clip)` for every clip visible in `view`,
/// found by binary search per track. Yields nothing for tracks without a lane.
pub fn visible_clips<'a>(
    project: &'a Project,
    view: &'a TimelineView,
) -> impl Iterator<Item = (usize, &'a Clip)> + 'a {
    let vis = view.visible_range();
    view.lanes
        .iter()
        .enumerate()
        .filter_map(|(i, l)| match l.kind {
            LaneKind::Track(t) => Some((i, t)),
            _ => None,
        })
        .flat_map(move |(i, t)| {
            clips_touching(project.clips_on_track(t), vis)
                .iter()
                .map(move |c| (i, c))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::timeline::testing::project_with_clips;
    use vodsmith_core::testutil::{A1, FPS, O1, V1, frames, project_with_assets, secs};

    fn view() -> TimelineView {
        let mut v = TimelineView::new(FPS);
        v.width = 1120.0; // 1000 px of content
        v.ns_per_px = 10_000_000.0;
        v
    }

    #[test]
    fn x_and_t_round_trip() {
        let mut v = view();
        v.scroll_ns = secs(2);
        let t = secs(5);
        let x = v.x_for(t);
        assert!((x - (120.0 + 300.0)).abs() < 1e-3);
        assert_eq!(v.t_for(x), t);
        // Snapped to a frame (30 fps): 1.001 s -> frame 30 = 1.0 s.
        assert_eq!(v.t_for(v.x_for(secs(1)) + 0.1), secs(1));
        assert!(FPS.is_aligned(v.t_for(333.3)));
    }

    #[test]
    fn marker_hit_picks_the_nearest_within_the_zone() {
        use vodsmith_core::model::{Marker, MarkerKind};
        let mut p = project_with_assets();
        for (id, at) in [(1, secs(1)), (2, secs(1) + frames(1))] {
            p.markers.push(Marker {
                id: MarkerId(id),
                at,
                name: String::new(),
                kind: MarkerKind::Note,
            });
        }
        let v = view();
        let x = v.x_for(secs(1));
        assert_eq!(v.marker_at(&p, x), Some(MarkerId(1)));
        assert_eq!(
            v.marker_at(&p, v.x_for(secs(1) + frames(1))),
            Some(MarkerId(2))
        );
        assert_eq!(v.marker_at(&p, x - MARKER_HIT_PX - 1.0), None);
    }

    #[test]
    fn t_for_clamps_negative() {
        assert_eq!(view().t_for(0.0), Ns::ZERO);
    }

    #[test]
    fn visible_range_spans_content() {
        let mut v = view();
        v.scroll_ns = secs(1);
        let r = v.visible_range();
        assert_eq!(r.start, secs(1));
        assert_eq!(r.end, secs(11));
    }

    #[test]
    fn zoom_keeps_pointer_time_fixed() {
        let dur = secs(120);
        for (x, factor) in [(120.0, 2.0), (500.0, 1.3), (900.0, 0.7), (1100.0, 4.0)] {
            let mut v = view();
            v.scroll_ns = secs(20);
            let before = v.t_for_raw(x);
            v.zoom_at(x, factor, dur);
            let after = v.t_for_raw(x);
            let err_px = ((after.0 - before.0) as f64 / v.ns_per_px).abs();
            assert!(err_px <= 1.0, "x={x} factor={factor} err={err_px}px");
        }
    }

    #[test]
    fn zoom_is_clamped() {
        let dur = secs(60);
        let mut v = view();
        for _ in 0..50 {
            v.zoom_at(500.0, 2.0, dur);
        }
        // One frame per 40 px.
        let frame_px = frames(1).0 as f64 / v.ns_per_px;
        assert!((frame_px - 40.0).abs() < 1e-6, "{frame_px}");
        for _ in 0..50 {
            v.zoom_at(500.0, 0.5, dur);
        }
        // Whole timeline in view.
        assert!((v.ns_per_px * 1000.0 - dur.0 as f64).abs() < 1.0);
        assert_eq!(v.scroll_ns, Ns::ZERO);
    }

    #[test]
    fn zoom_ignores_bad_factor() {
        let mut v = view();
        let before = v.ns_per_px;
        v.zoom_at(300.0, f64::NAN, secs(10));
        v.zoom_at(300.0, 0.0, secs(10));
        assert_eq!(v.ns_per_px, before);
    }

    #[test]
    fn empty_timeline_stays_zoomable() {
        let mut v = view();
        v.zoom_at(300.0, 2.0, Ns::ZERO);
        assert!(v.ns_per_px >= v.min_ns_per_px());
        v.zoom_to_fit(Ns::ZERO);
        assert!(v.ns_per_px >= v.min_ns_per_px());
    }

    #[test]
    fn scroll_clamps_to_timeline() {
        let mut v = view();
        v.scroll_by_px(-500.0, secs(30));
        assert_eq!(v.scroll_ns, Ns::ZERO);
        v.scroll_by_px(100.0, secs(30));
        assert_eq!(v.scroll_ns, secs(1));
        v.scroll_by_px(1e6, secs(30));
        assert_eq!(v.scroll_ns, secs(30));
    }

    #[test]
    fn tracks_scroll_under_the_fixed_lanes() {
        let mut v = view();
        let mut p = project_with_assets();
        for _ in 0..4 {
            p.tracks.push(p.tracks[2].clone());
        }
        // Everything fits: no scrolling.
        v.height = 1000.0;
        v.scroll_tracks_by(50.0, &p);
        v.layout_lanes(&p);
        assert_eq!(v.scroll_y, 0.0);
        // A short canvas: scrolls to the end and no further.
        v.height = v.fixed_h() + 100.0;
        let max = v.max_scroll_y(&p);
        assert_eq!(max, v.tracks_h(&p) - 100.0);
        v.scroll_tracks_by(1e6, &p);
        v.layout_lanes(&p);
        assert_eq!(v.scroll_y, max);
        let last = v.lanes.last().unwrap();
        assert_eq!(last.bottom(), v.height);
        // Ruler and game log stay put and win hit tests over scrolled lanes.
        assert_eq!(v.lanes[0].top, 0.0);
        assert_eq!(v.lanes[1].top, RULER_H);
        assert_eq!(v.lane_at(RULER_H + 1.0).unwrap().kind, LaneKind::GameLog);
        v.scroll_tracks_by(-1e6, &p);
        assert_eq!(v.scroll_y, 0.0);
    }

    #[test]
    fn zoom_to_fit_shows_everything() {
        let mut v = view();
        v.scroll_ns = secs(5);
        v.zoom_to_fit(secs(60));
        assert_eq!(v.scroll_ns, Ns::ZERO);
        let vis = v.visible_range();
        assert!(vis.end >= secs(60));
        assert!(vis.end < secs(65));
    }

    #[test]
    fn reveal_scrolls_an_off_screen_time_into_view() {
        let mut v = TimelineView::new(FrameRate::new(60, 1));
        v.width = 1000.0;
        let duration = Ns(3_600_000_000_000);
        // Zoomed in to a few seconds, scrolled to the middle.
        v.ns_per_px = v.min_ns_per_px() * 4.0;
        v.scroll_ns = Ns(1_800_000_000_000);
        let vis = v.visible_range();
        v.reveal(Ns(vis.start.0 + 10), duration);
        assert_eq!(v.visible_range(), vis, "a visible time does not scroll");
        v.reveal(Ns::ZERO, duration);
        assert_eq!(v.scroll_ns, Ns::ZERO, "Home: the start");
        let end = Ns(duration.0 - 16_666_667);
        v.reveal(end, duration);
        let vis = v.visible_range();
        assert!(vis.start <= end && end < vis.end, "End: {vis:?}");
    }

    #[test]
    fn lanes_follow_project_tracks() {
        let p = project_with_assets();
        let mut v = view();
        v.layout_lanes(&p);
        let kinds: Vec<_> = v.lanes.iter().map(|l| l.kind).collect();
        assert_eq!(kinds[0], LaneKind::Ruler);
        assert_eq!(kinds[1], LaneKind::GameLog);
        // The keywords lane, when shown, sits under the game log.
        let mut k = v.clone();
        k.show_keywords = true;
        k.layout_lanes(&p);
        assert_eq!(k.lanes[2].kind, LaneKind::Keywords);
        assert_eq!(k.fixed_h(), v.fixed_h() + KEYWORDS_H);
        assert_eq!(k.lanes[3].top, v.lanes[2].top + KEYWORDS_H);
        assert_eq!(kinds.len(), 2 + p.tracks.len());
        assert_eq!(kinds[2], LaneKind::Track(V1));
        // Contiguous.
        for w in v.lanes.windows(2) {
            assert_eq!(w[0].bottom(), w[1].top);
        }
        assert_eq!(v.lanes[0].top, 0.0);
        assert_eq!(v.lane_for_track(A1).unwrap().height, AUDIO_H);
    }

    #[test]
    fn hit_ruler_lane_and_empty() {
        let p = project_with_clips(2);
        let mut v = view();
        v.layout_lanes(&p);
        let v1 = *v.lane_for_track(V1).unwrap();
        let o1 = *v.lane_for_track(O1).unwrap();
        assert_eq!(v.hit(&p, Pos2::new(220.0, 5.0)), Hit::Ruler(secs(1)));
        assert_eq!(v.hit(&p, Pos2::new(10.0, v1.top + 5.0)), Hit::Empty);
        assert_eq!(v.hit(&p, Pos2::new(220.0, RULER_H + 5.0)), Hit::Empty); // game log
        assert_eq!(v.hit(&p, Pos2::new(220.0, 9999.0)), Hit::Empty);
        assert_eq!(
            v.hit(&p, Pos2::new(220.0, o1.top + 5.0)),
            Hit::Lane(O1, secs(1))
        );
        // Past the last clip on V1.
        assert!(matches!(
            v.hit(&p, Pos2::new(600.0, v1.top + 5.0)),
            Hit::Lane(V1, _)
        ));
    }

    #[test]
    fn hit_clip_body_and_edges() {
        let p = project_with_clips(2); // clips at 0-1 s, 1-2 s => x 120..220..320
        let mut v = view();
        v.layout_lanes(&p);
        let y = v.lane_for_track(V1).unwrap().top + 10.0;
        let id0 = p.clips_on_track(V1)[0].id;
        let id1 = p.clips_on_track(V1)[1].id;
        assert_eq!(v.hit(&p, Pos2::new(170.0, y)), Hit::ClipBody(id0));
        assert_eq!(v.hit(&p, Pos2::new(270.0, y)), Hit::ClipBody(id1));
        // 6 px zones.
        assert_eq!(v.hit(&p, Pos2::new(121.0, y)), Hit::ClipEdge(id0, Edge::In));
        assert_eq!(
            v.hit(&p, Pos2::new(214.5, y)),
            Hit::ClipEdge(id0, Edge::Out)
        );
        assert_eq!(v.hit(&p, Pos2::new(223.0, y)), Hit::ClipEdge(id1, Edge::In));
        assert_eq!(v.hit(&p, Pos2::new(226.5, y)), Hit::ClipBody(id1));
        // The end edge also reaches past the last clip.
        assert_eq!(
            v.hit(&p, Pos2::new(323.0, y)),
            Hit::ClipEdge(id1, Edge::Out)
        );
    }

    #[test]
    fn hit_tiny_clip_keeps_a_body() {
        let p = project_with_clips(1);
        let mut v = view();
        v.ns_per_px = 1e9 / 6.0; // 1 s = 6 px
        v.layout_lanes(&p);
        let y = v.lane_for_track(V1).unwrap().top + 10.0;
        let id = p.clips_on_track(V1)[0].id;
        assert_eq!(v.hit(&p, Pos2::new(123.0, y)), Hit::ClipBody(id));
    }

    #[test]
    fn clips_touching_binary_search() {
        let p = project_with_clips(100);
        let track = p.clips_on_track(V1);
        let r = Range::new(secs(10) + frames(1), secs(13));
        let got = clips_touching(track, r);
        let ids: Vec<_> = got.iter().map(|c| c.timeline_start).collect();
        assert_eq!(ids, [secs(10), secs(11), secs(12), secs(13)]);
        assert!(clips_touching(track, Range::new(secs(500), secs(600))).is_empty());
        assert!(clips_touching(&[], Range::new(secs(0), secs(1))).is_empty());
    }

    #[test]
    fn visible_clips_only_in_view() {
        let p = project_with_clips(100);
        let mut v = view();
        v.layout_lanes(&p);
        v.scroll_ns = secs(50);
        let got: Vec<_> = visible_clips(&p, &v).collect();
        assert!(!got.is_empty());
        let vis = v.visible_range();
        for (lane, c) in &got {
            assert_eq!(v.lanes[*lane].kind, LaneKind::Track(c.track));
            assert!(c.timeline_end() >= vis.start && c.timeline_start <= vis.end);
        }
        // 10 s window => about 11 clips, not 100.
        assert!(got.len() <= 12, "{}", got.len());
    }

    // Custom lane heights.

    #[test]
    fn custom_heights_drive_layout_and_stay_contiguous() {
        let p = project_with_assets();
        let mut v = view();
        v.set_lane_height(&p, LaneKind::Track(A1), 120.0, false);
        v.set_lane_height(&p, LaneKind::GameLog, 40.0, false);
        v.layout_lanes(&p);
        assert_eq!(v.lane_for_track(A1).unwrap().height, 120.0);
        assert_eq!(v.lane_for_track(V1).unwrap().height, VIDEO_H);
        assert_eq!(v.lanes[1].height, 40.0);
        assert_eq!(v.lanes[2].top, RULER_H + 40.0);
        for w in v.lanes.windows(2) {
            assert_eq!(w[0].bottom(), w[1].top);
        }
        assert_eq!(v.fixed_h(), RULER_H + 40.0);
    }

    #[test]
    fn heights_clamp_to_the_limits() {
        let p = project_with_assets();
        let mut v = view();
        v.set_lane_height(&p, LaneKind::Track(A1), 5.0, false);
        assert_eq!(v.lane_height(p.track(A1).unwrap()), MIN_LANE_H);
        v.set_lane_height(&p, LaneKind::Track(A1), 9999.0, false);
        assert_eq!(v.lane_height(p.track(A1).unwrap()), MAX_LANE_H);
        v.set_lane_height(&p, LaneKind::Track(A1), f32::NAN, false);
        assert_eq!(v.lane_height(p.track(A1).unwrap()), MIN_LANE_H);
        // A stored out-of-range value (hand-edited state file) is clamped too.
        v.track_heights.insert(A1, 1e6);
        assert_eq!(v.lane_height(p.track(A1).unwrap()), MAX_LANE_H);
        // The ruler never changes.
        v.set_lane_height(&p, LaneKind::Ruler, 100.0, false);
        v.layout_lanes(&p);
        assert_eq!(v.lanes[0].height, RULER_H);
    }

    #[test]
    fn shift_resizes_every_lane_of_the_kind() {
        let mut p = project_with_assets();
        let mut extra = p.tracks.iter().find(|t| t.id == A1).unwrap().clone();
        extra.id = TrackId(77);
        p.tracks.push(extra);
        let mut v = view();
        v.set_lane_height(&p, LaneKind::Track(A1), 100.0, true);
        assert_eq!(v.lane_height(p.track(A1).unwrap()), 100.0);
        assert_eq!(v.lane_height(p.track(TrackId(77)).unwrap()), 100.0);
        assert_eq!(v.lane_height(p.track(V1).unwrap()), VIDEO_H);
        v.reset_lane_height(&p, LaneKind::Track(A1), true);
        assert!(v.track_heights.is_empty());
        v.set_lane_height(&p, LaneKind::Track(A1), 100.0, false);
        v.set_lane_height(&p, LaneKind::Track(V1), 90.0, false);
        v.reset_lane_height(&p, LaneKind::Track(A1), false);
        assert_eq!(v.lane_height(p.track(A1).unwrap()), AUDIO_H);
        assert_eq!(v.lane_height(p.track(V1).unwrap()), 90.0);
        v.set_lane_height(&p, LaneKind::GameLog, 60.0, false);
        v.reset_all_heights();
        assert!(v.track_heights.is_empty());
        assert_eq!(v.game_log_h, GAME_LOG_H);
    }

    #[test]
    fn edge_band_finds_the_lane_bottom() {
        let p = project_with_assets();
        let mut v = view();
        v.set_lane_height(&p, LaneKind::Track(V1), 80.0, false);
        v.layout_lanes(&p);
        let v1 = *v.lane_for_track(V1).unwrap();
        assert_eq!(v.edge_at(v1.bottom()), Some(LaneKind::Track(V1)));
        assert_eq!(v.edge_at(v1.bottom() - 2.0), Some(LaneKind::Track(V1)));
        assert_eq!(v.edge_at(v1.bottom() + 1.9), Some(LaneKind::Track(V1)));
        assert_eq!(v.edge_at(v1.bottom() + 2.0), None);
        assert_eq!(v.edge_at(v1.bottom() - 2.1), None);
        // The game log edge, not the ruler's.
        assert_eq!(v.edge_at(RULER_H + GAME_LOG_H), Some(LaneKind::GameLog));
        assert_eq!(v.edge_at(RULER_H), None);
    }

    #[test]
    fn scrolled_track_edges_under_the_fixed_lanes_are_not_grabbable() {
        let mut p = project_with_assets();
        for _ in 0..4 {
            p.tracks.push(p.tracks[2].clone());
        }
        let mut v = view();
        v.height = v.fixed_h() + 100.0;
        v.scroll_tracks_by(VIDEO_H + 10.0, &p);
        v.layout_lanes(&p);
        let v1 = *v.lane_for_track(V1).unwrap();
        assert!(v1.bottom() < v.fixed_h());
        assert_eq!(v.edge_at(v1.bottom()), None);
    }

    #[test]
    fn mixed_heights_scroll_and_hit_test_correctly() {
        let p = project_with_clips(3);
        let mut v = view();
        v.set_lane_height(&p, LaneKind::Track(V1), 200.0, false);
        v.set_lane_height(&p, LaneKind::Track(A1), 30.0, false);
        v.height = v.fixed_h() + 150.0;
        let total = v.tracks_h(&p);
        assert_eq!(
            total,
            200.0
                + 30.0
                + p.tracks
                    .iter()
                    .filter(|t| t.id != V1 && t.id != A1)
                    .map(|t| default_height(t.kind))
                    .sum::<f32>()
        );
        assert_eq!(v.max_scroll_y(&p), total - 150.0);
        v.scroll_tracks_by(1e6, &p);
        v.layout_lanes(&p);
        assert_eq!(v.lanes.last().unwrap().bottom(), v.height);
        // V1 is now partly scrolled away; a point inside its visible part
        // hits V1's lane at the scrolled position.
        let v1 = *v.lane_for_track(V1).unwrap();
        let y = v1.top.max(v.fixed_h()) + 1.0;
        if y < v1.bottom() {
            assert_eq!(v.track_at_y(y), Some(V1));
        }
        // Back at the top, V1's clips hit-test inside the tall lane.
        v.scroll_tracks_by(-1e6, &p);
        v.layout_lanes(&p);
        let v1 = *v.lane_for_track(V1).unwrap();
        let id0 = p.clips_on_track(V1)[0].id;
        assert_eq!(
            v.hit(&p, Pos2::new(170.0, v1.top + 150.0)),
            Hit::ClipBody(id0)
        );
        assert_eq!(v.track_at_y(v1.bottom() + 1.0), Some(p.tracks[1].id));
    }

    #[test]
    fn mix_row_needs_room() {
        assert!(!show_mix_row(MIN_LANE_H));
        assert!(show_mix_row(AUDIO_H));
        assert!(show_mix_row(MAX_LANE_H));
    }

    // Zoom controls and the zoom scrollbar.

    #[test]
    fn zoom_fraction_is_log_and_round_trips() {
        let dur = secs(600);
        let mut v = view();
        v.zoom_to_fit(dur);
        assert_eq!(v.zoom_fraction(dur), 0.0);
        v.ns_per_px = v.min_ns_per_px();
        assert!((v.zoom_fraction(dur) - 1.0).abs() < 1e-6);
        // Halfway on the slider is the geometric mean of the two limits.
        let mid = v.ns_per_px_for_fraction(0.5, dur);
        let (fit, min) = (v.fit_ns_per_px(dur), v.min_ns_per_px());
        assert!((mid - (fit * min).sqrt()).abs() / mid < 1e-9);
        for f in [0.1, 0.33, 0.5, 0.9] {
            v.ns_per_px = v.ns_per_px_for_fraction(f, dur);
            assert!((v.zoom_fraction(dur) - f).abs() < 1e-4, "{f}");
        }
        // Zoom in/out steps move the slider the right way.
        v.zoom_to_fit(dur);
        v.zoom_at(500.0, 1.5, dur);
        assert!(v.zoom_fraction(dur) > 0.0);
    }

    #[test]
    fn slider_zero_fits_and_keeps_the_anchor_otherwise() {
        let dur = secs(600);
        let mut v = view();
        v.scroll_ns = secs(100);
        v.set_zoom_fraction(500.0, 0.0, dur);
        assert_eq!(v.scroll_ns, Ns::ZERO);
        assert_eq!(v.zoom_fraction(dur), 0.0);
        v.set_zoom_fraction(500.0, 0.6, dur);
        assert!((v.zoom_fraction(dur) - 0.6).abs() < 1e-3);
        let before = v.t_for_raw(700.0);
        v.set_zoom_fraction(700.0, 0.8, dur);
        let err = (v.t_for_raw(700.0).0 - before.0) as f64 / v.ns_per_px;
        assert!(err.abs() <= 1.0, "{err}");
    }

    #[test]
    fn anchor_is_the_playhead_when_visible_else_the_middle() {
        let mut v = view();
        v.scroll_ns = secs(10);
        assert_eq!(v.zoom_anchor_x(secs(15)), v.x_for(secs(15)));
        assert_eq!(v.zoom_anchor_x(secs(2)), 120.0 + 500.0);
        assert_eq!(v.zoom_anchor_x(secs(100)), 120.0 + 500.0);
    }

    #[test]
    fn zoom_to_range_fills_the_view() {
        let dur = secs(600);
        let mut v = view();
        v.zoom_to_range(Range::new(secs(100), secs(110)), dur);
        let vis = v.visible_range();
        assert!(vis.start < secs(100) && vis.end > secs(110));
        let shown = (vis.end.0 - vis.start.0) as f64;
        assert!((shown / 10e9 - 1.0 / 0.94).abs() < 0.01, "{shown}");
        // Too short for the zoom limit: capped at one frame per 40 px.
        v.zoom_to_range(Range::new(secs(100), secs(100) + Ns(1000)), dur);
        assert!((v.ns_per_px - v.min_ns_per_px()).abs() < 1e-9);
        // Near the start: the scroll clamps at zero.
        v.zoom_to_range(Range::new(Ns::ZERO, secs(10)), dur);
        assert_eq!(v.scroll_ns, Ns::ZERO);
        // An empty range only centres.
        let z = v.ns_per_px;
        v.zoom_to_range(Range::new(secs(300), secs(300)), dur);
        assert_eq!(v.ns_per_px, z);
        let mid = v.scroll_ns.0 as f64 + 500.0 * v.ns_per_px;
        assert!((mid - 300e9).abs() < 1e6);
    }

    #[test]
    fn thumb_maps_the_view_and_has_a_minimum_width() {
        let dur = secs(100);
        let mut v = view(); // 1000 px content
        v.ns_per_px = 1e9 / 10.0; // 100 s visible... 1000 px * 0.1 s = 100 s
        v.zoom_to_fit(dur);
        let t = v.scrollbar_thumb(1000.0, dur);
        assert!(t.x0 == 0.0 && t.x1 > 970.0, "{t:?}");
        // 10 s visible of 100 s in a 1000 px track: 100 px, at 30 s -> 300.
        v.ns_per_px = 1e7;
        v.scroll_ns = secs(30);
        let t = v.scrollbar_thumb(1000.0, dur);
        assert!(
            (t.x0 - 300.0).abs() < 1e-3 && (t.x1 - 400.0).abs() < 1e-3,
            "{t:?}"
        );
        // Fully zoomed in: a hair of the timeline, still 24 px, inside the track.
        v.ns_per_px = v.min_ns_per_px();
        let t = v.scrollbar_thumb(1000.0, dur);
        assert!((t.width() - MIN_THUMB_W).abs() < 1e-3);
        v.scroll_ns = dur;
        let t = v.scrollbar_thumb(1000.0, dur);
        assert!((t.x1 - 1000.0).abs() < 1e-3 && t.x0 >= 0.0);
    }

    #[test]
    fn thumb_hit_zones() {
        let t = Thumb {
            x0: 100.0,
            x1: 200.0,
        };
        assert_eq!(t.hit(50.0), ThumbHit::Before);
        assert_eq!(t.hit(200.0), ThumbHit::After);
        assert_eq!(t.hit(100.0), ThumbHit::Start);
        assert_eq!(t.hit(105.9), ThumbHit::Start);
        assert_eq!(t.hit(150.0), ThumbHit::Body);
        assert_eq!(t.hit(194.5), ThumbHit::End);
        // A minimum-width thumb keeps a body between its ends.
        let t = Thumb { x0: 0.0, x1: 24.0 };
        assert_eq!(t.hit(2.0), ThumbHit::Start);
        assert_eq!(t.hit(12.0), ThumbHit::Body);
        assert_eq!(t.hit(22.0), ThumbHit::End);
    }

    #[test]
    fn dragging_the_thumb_pans_and_clamps() {
        let dur = secs(100);
        let mut v = view();
        v.ns_per_px = 1e7;
        v.pan_by_thumb(100.0, 1000.0, dur); // 10 s
        assert_eq!(v.scroll_ns, secs(10));
        v.pan_by_thumb(-5000.0, 1000.0, dur);
        assert_eq!(v.scroll_ns, Ns::ZERO);
        v.pan_by_thumb(1e6, 1000.0, dur);
        assert_eq!(v.scroll_ns, dur);
    }

    #[test]
    fn dragging_a_thumb_end_zooms_with_the_other_end_fixed() {
        let dur = secs(100);
        let mut v = view();
        v.ns_per_px = 1e7; // 10 s visible
        v.scroll_ns = secs(30);
        // Right end 400 -> 600: 30 s .. 60 s.
        v.zoom_by_thumb_end(ThumbEnd::End, 600.0, 1000.0, dur);
        assert_eq!(v.scroll_ns, secs(30));
        assert!((v.visible_range().end.0 - secs(60).0).abs() < 2_000_000);
        // Left end 300 -> 500: 50 s .. 60 s.
        v.zoom_by_thumb_end(ThumbEnd::Start, 500.0, 1000.0, dur);
        assert!(
            (v.scroll_ns.0 - secs(50).0).abs() < 2_000_000,
            "{:?}",
            v.scroll_ns
        );
        assert!((v.visible_range().end.0 - secs(60).0).abs() < 2_000_000);
        // Dragging an end past the other end stops at the zoom limit.
        v.zoom_by_thumb_end(ThumbEnd::End, 0.0, 1000.0, dur);
        assert!((v.ns_per_px - v.min_ns_per_px()).abs() < 1e-9);
        assert_eq!(v.scroll_ns, secs(50));
        // And the other way: no further out than the whole timeline.
        v.zoom_by_thumb_end(ThumbEnd::End, 1000.0, 1000.0, dur);
        v.zoom_by_thumb_end(ThumbEnd::Start, 0.0, 1000.0, dur);
        assert!(v.ns_per_px <= v.max_ns_per_px(dur) + 1e-6);
        assert_eq!(v.scroll_ns, Ns::ZERO);
    }

    #[test]
    fn paging_moves_one_view_and_clamps() {
        let dur = secs(100);
        let mut v = view();
        v.ns_per_px = 1e7; // 10 s per page
        v.page(true, dur);
        assert_eq!(v.scroll_ns, secs(10));
        v.page(false, dur);
        v.page(false, dur);
        assert_eq!(v.scroll_ns, Ns::ZERO);
        for _ in 0..20 {
            v.page(true, dur);
        }
        assert_eq!(v.scroll_ns, dur);
    }
}
