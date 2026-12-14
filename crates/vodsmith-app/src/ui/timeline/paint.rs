//! Timeline painting. Everything is drawn with `Painter` from the
//! geometry in `geometry.rs`. Performance rules: only visible clips
//! are drawn, text layouts are cached as galleys, and the draw path does not
//! allocate on its own (cache misses aside).

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use egui::text::LayoutJob;
use egui::{
    Color32, CornerRadius, FontId, Galley, Painter, Pos2, Rect, Stroke, StrokeKind, pos2, vec2,
};
use vodsmith_core::model::{AudioRole, ClipId, MarkerId, MarkerKind, Project, Track, TrackKind};
use vodsmith_core::time::{Ns, Range};

use super::drag::Ghost;
use super::fades::{self, Side};
use super::geometry::{LaneKind, TimelineView, visible_clips};
use super::selection::Selection;
use super::ticks::{tick_label, tick_spec};
use super::waves::{self, ClipWave, WaveStore};
use crate::ui::theme;

/// Galley cache entries beyond which the cache is flushed (once per frame).
const CACHE_LIMIT: usize = 2048;
/// Clips narrower than this get no label.
const MIN_LABEL_CLIP_W: f32 = 28.0;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    /// Hash of a clip or track name.
    Text(u64),
    /// A ruler tick time in ns.
    Tick(i64),
    /// Debug overlay numbers.
    Overlay(u64),
}

/// Text layouts cached by (what, width bucket). Entries are valid for one
/// `pixels_per_point`.
#[derive(Default)]
pub struct GalleyCache {
    map: HashMap<(Key, u32), Arc<Galley>>,
    ppp: f32,
}

impl GalleyCache {
    fn begin_frame(&mut self, ppp: f32) {
        if self.ppp != ppp || self.map.len() > CACHE_LIMIT {
            self.map.clear();
            self.ppp = ppp;
        }
    }

    fn get(
        &mut self,
        painter: &Painter,
        key: Key,
        bucket: u32,
        make: impl FnOnce() -> LayoutJob,
    ) -> Arc<Galley> {
        Arc::clone(
            self.map
                .entry((key, bucket))
                .or_insert_with(|| painter.layout_job(make())),
        )
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
}

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

/// One line of text that ends in an ellipsis instead of exceeding `width`.
fn ellipsized(text: String, font: FontId, color: Color32, width: f32) -> LayoutJob {
    let mut job = LayoutJob::simple(text, font, color, width);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    job
}

fn single_line(text: String, font: FontId, color: Color32) -> LayoutJob {
    LayoutJob::simple_singleline(text, font, color)
}

/// Everything the painter reads.
pub struct Scene<'a> {
    pub project: &'a Project,
    pub view: &'a TimelineView,
    pub selection: &'a Selection,
    pub playhead: Ns,
    pub marks: super::marks::Marks,
    pub snap_guide: Option<Ns>,
    /// The razor tool's line under the mouse.
    pub cut_line: Option<Ns>,
    /// Where a clip drag would put its clips.
    pub ghosts: &'a [Ghost],
    /// Alt-ripple trim in progress (ghost drawn in the playhead color).
    pub ghost_ripple: bool,
    /// Text on the ghosts (a slip's source range).
    pub ghost_label: Option<&'a str>,
    /// Where transcript keywords are said.
    pub keywords: &'a [vodsmith_media::keywords::KeywordHit],
    /// A marker being dragged and where it would land.
    pub marker_ghost: Option<(MarkerId, Ns)>,
    /// A fade handle being dragged and the fade length it would set.
    pub fade_ghost: Option<(ClipId, Side, Ns)>,
    /// A transition edge being dragged and the (clamped) duration it would
    /// set.
    pub transition_ghost: Option<(vodsmith_core::model::TransitionId, Ns)>,
    /// Game log lane content and the selected event.
    pub events: &'a super::events::EventSet,
    pub selected_event: Option<super::events::EventKey>,
    /// Ranges "Trim dead ends" would remove, tinted while the
    /// button is hovered.
    pub trim_preview: &'a [Range],
    /// Open short suggestions, best first: numbered bands on the ruler.
    pub suggestions: &'a [Range],
}

/// The clickable number at the start of a suggestion's band, in timeline
/// coordinates (no origin): under the tick labels, above the markers.
pub fn suggestion_chip(view: &TimelineView, start: Ns) -> Rect {
    let top = view.lanes.first().map_or(0.0, |l| l.top);
    Rect::from_min_size(pos2(view.x_for(start), top + 14.0), vec2(18.0, 12.0))
}

/// Short suggestions: a tinted band over the ruler for each range
/// with its number in a chip at the start, matching the Shorts panel's list.
fn draw_suggestions(
    body: &Painter,
    scene: &Scene<'_>,
    cache: &mut GalleyCache,
    origin: Pos2,
    ruler_top: f32,
    bottom: f32,
) {
    let view = scene.view;
    let vis = view.visible_range();
    let color = theme::EV_LOOT;
    for (i, r) in scene.suggestions.iter().enumerate() {
        if r.end < vis.start || r.start > vis.end {
            continue;
        }
        let (x0, x1) = (origin.x + view.x_for(r.start), origin.x + view.x_for(r.end));
        let x0c = x0.max(origin.x + view.header_w);
        if x1 <= x0c {
            continue;
        }
        body.rect_filled(
            Rect::from_min_max(pos2(x0c, origin.y + ruler_top), pos2(x1, bottom - 1.0)),
            0.0,
            color.gamma_multiply(0.14),
        );
        let chip = suggestion_chip(view, r.start).translate(origin.to_vec2());
        if chip.left() < origin.x + view.header_w {
            continue;
        }
        body.rect_filled(chip, 3, color);
        let n = (i + 1) as u64;
        let g = cache.get(body, Key::Overlay(1_000_000 + n), 0, || {
            single_line(
                format!("{}", i + 1),
                FontId::monospace(theme::LABEL_PX),
                theme::BG,
            )
        });
        body.galley(chip.center() - g.size() / 2.0, g, theme::BG);
    }
}

/// Counters from the last draw, for the debug overlay.
#[derive(Clone, Copy, Default)]
pub struct DrawCounts {
    pub clips_drawn: usize,
}

/// The track a lane shows. By id: the lanes above the tracks (ruler, game
/// log, keywords when there are hits) vary, so a lane's index is not a
/// track index.
fn lane_track<'a>(tracks: &'a [Track], lane: &super::geometry::LaneLayout) -> Option<&'a Track> {
    let LaneKind::Track(id) = lane.kind else {
        return None;
    };
    tracks.iter().find(|t| t.id == id)
}

/// Fill and border for a clip on `track`.
fn clip_colors(track: &Track) -> (Color32, Color32) {
    match (track.kind, track.role) {
        (TrackKind::Video, _) => (theme::CLIP_VIDEO_FILL, theme::CLIP_VIDEO_BORDER),
        (TrackKind::Audio, Some(AudioRole::Mic)) => (theme::CLIP_MIC_FILL, theme::WAVE_MIC),
        (TrackKind::Audio, Some(AudioRole::Game)) => (theme::CLIP_GAME_FILL, theme::WAVE_GAME),
        (TrackKind::Audio, Some(AudioRole::Music)) => (theme::CLIP_MUSIC_FILL, theme::WAVE_MUSIC),
        (TrackKind::Audio, Some(AudioRole::Other)) => {
            (theme::CLIP_OTHER_FILL_AMBER, theme::WAVE_OTHER)
        }
        (TrackKind::Audio, Some(AudioRole::Mix)) => (theme::CLIP_OTHER_FILL, theme::WAVE_MIX),
        _ => (theme::CLIP_OTHER_FILL, theme::TEXT_MUTED),
    }
}

/// Draws the whole timeline into `canvas` (screen coordinates).
pub fn draw(
    painter: &Painter,
    canvas: Rect,
    scene: &Scene<'_>,
    cache: &mut GalleyCache,
    waves: &mut WaveStore,
) -> DrawCounts {
    cache.begin_frame(painter.ctx().pixels_per_point());
    waves.begin_frame();
    let view = scene.view;
    let origin = canvas.min;
    let at = |x: f32, y: f32| pos2(origin.x + x, origin.y + y);
    let content = Rect::from_min_max(at(view.header_w, 0.0), canvas.max);
    let body = painter.with_clip_rect(content.intersect(painter.clip_rect()));
    // Track lanes scroll vertically under the ruler and game log.
    let tracks_area = Rect::from_min_max(at(view.header_w, view.fixed_h()), canvas.max);
    let tracks_body = painter.with_clip_rect(tracks_area.intersect(painter.clip_rect()));
    let mut counts = DrawCounts::default();

    // Lane backgrounds.
    for lane in view.lanes.iter().skip(1) {
        let r = Rect::from_min_max(
            at(view.header_w, lane.top + 1.0),
            at(view.width, lane.bottom() - 1.0),
        );
        let p = if matches!(lane.kind, LaneKind::GameLog | LaneKind::Keywords) {
            &body
        } else {
            &tracks_body
        };
        p.rect_filled(r, CornerRadius::same(theme::R_SMALL), theme::SURFACE);
    }

    draw_ruler(&body, scene, cache, origin);
    if let Some(lane) = view.lanes.iter().find(|l| l.kind == LaneKind::Keywords) {
        super::keyword_lane::draw(&body, view, scene.keywords, origin, lane);
    }
    if let Some(lane) = view.lanes.iter().find(|l| l.kind == LaneKind::GameLog) {
        super::events::draw(
            &body,
            view,
            scene.events,
            scene.selected_event,
            origin,
            lane,
        );
    }

    // Clips.
    let tracks = &scene.project.tracks;
    for (lane_i, clip) in visible_clips(scene.project, view) {
        let lane = &view.lanes[lane_i];
        let Some(track) = lane_track(tracks, lane) else {
            continue;
        };
        let x0 = view.x_for(clip.timeline_start).max(view.header_w - 4.0);
        let x1 = view.x_for(clip.timeline_end()).min(view.width + 4.0);
        if x1 <= x0 {
            continue;
        }
        let rect = Rect::from_min_max(
            at(x0, lane.top + 3.0),
            at(x1.max(x0 + 1.0), lane.bottom() - 3.0),
        );
        let (mut fill, border) = if clip.is_title() {
            // Titles are generated text: accent-tinted, not a media colour.
            (theme::mix(theme::SURFACE, theme::ACCENT, 80), theme::ACCENT)
        } else {
            clip_colors(track)
        };
        let selected = scene.selection.contains(clip.id);
        let stroke = if selected {
            fill = theme::mix(fill, theme::ACCENT, 70);
            Stroke::new(2.0, theme::ACCENT)
        } else if track.kind == TrackKind::Audio && !clip.is_title() {
            // The waveform is drawn in `border`; the edge is neutral so the
            // two do not run together.
            Stroke::new(1.0, theme::CLIP_AUDIO_EDGE)
        } else {
            Stroke::new(1.0, border)
        };
        tracks_body.rect(
            rect,
            CornerRadius::same(theme::R_CLIP),
            fill,
            stroke,
            StrokeKind::Inside,
        );
        counts.clips_drawn += 1;

        let w = x1 - x0;
        let mut analyzing = false;
        // Fade handles on every clip (audio, video and overlay); a dragged one shows the length it would set.
        let (mut fade_in, mut fade_out) = (clip.fade_in, clip.fade_out);
        let mut active = None;
        if let Some((id, side, len)) = scene.fade_ghost
            && id == clip.id
        {
            active = Some(side);
            match side {
                Side::In => fade_in = len,
                Side::Out => fade_out = len,
            }
        }
        if track.kind == TrackKind::Audio {
            let peaks = clip
                .stream_index
                .and_then(|s| waves.get(scene.project, clip.asset, s));
            match peaks {
                Some(peaks) => waves.draw_clip(
                    &tracks_body,
                    view,
                    &peaks,
                    &ClipWave {
                        clip,
                        fade_in,
                        fade_out,
                        rect: Rect::from_min_max(
                            at(view.x_for(clip.timeline_start), lane.top + 3.0),
                            at(view.x_for(clip.timeline_end()), lane.bottom() - 3.0),
                        ),
                        origin_x: origin.x,
                        color: border,
                    },
                ),
                None => {
                    analyzing = true;
                    waves::draw_flat(
                        &tracks_body,
                        view,
                        rect,
                        origin.x,
                        border.gamma_multiply(0.6),
                    );
                }
            }
        }
        fades::draw(
            &tracks_body,
            origin,
            view,
            clip,
            rect,
            (fade_in, fade_out),
            active,
        );
        if w >= MIN_LABEL_CLIP_W {
            let title_text = match &clip.content {
                vodsmith_core::model::ClipContent::Title { text, .. } => {
                    Some(text.lines().next().unwrap_or(""))
                }
                vodsmith_core::model::ClipContent::Image { image, .. } => {
                    std::path::Path::new(image)
                        .file_name()
                        .and_then(|n| n.to_str())
                }
                vodsmith_core::model::ClipContent::Media => None,
            };
            let name = title_text
                .or(clip.label.as_deref())
                .or_else(|| {
                    scene
                        .project
                        .asset(clip.asset)
                        .and_then(|a| a.path.file_name())
                        .and_then(|n| n.to_str())
                })
                .unwrap_or("");
            // Sticky label: stays visible while the clip start is scrolled off.
            let avail = w - 12.0 - if clip.link_group.is_some() { 14.0 } else { 0.0 };
            let bucket = ((avail.max(0.0) / 8.0).floor() as u32) * 8;
            if bucket >= 16 {
                let g = cache.get(&tracks_body, Key::Text(hash_str(name)), bucket, || {
                    ellipsized(
                        name.to_owned(),
                        FontId::proportional(theme::LABEL_PX),
                        theme::TEXT,
                        bucket as f32,
                    )
                });
                tracks_body.galley(rect.min + vec2(6.0, 4.0), g, theme::TEXT);
            }
            if analyzing && w >= 90.0 {
                let g = cache.get(&tracks_body, Key::Text(hash_str("analyzing")), 0, || {
                    single_line(
                        "analyzing\u{2026}".to_owned(),
                        FontId::proportional(theme::LABEL_PX),
                        theme::TEXT_MUTED,
                    )
                });
                tracks_body.galley(
                    rect.left_bottom() + vec2(6.0, -g.size().y - 3.0),
                    g,
                    theme::TEXT_MUTED,
                );
            }
            // The speed badge, bottom left.
            if let Some(badge) = crate::ui::speed::badge_text(clip)
                && w >= 56.0
            {
                let g = cache.get(&tracks_body, Key::Text(hash_str(&badge)), 0, || {
                    single_line(
                        badge.clone(),
                        FontId::proportional(theme::LABEL_PX),
                        theme::WARN,
                    )
                });
                tracks_body.galley(
                    rect.left_bottom() + vec2(6.0, -g.size().y - 3.0),
                    g,
                    theme::WARN,
                );
            }
            if clip.link_group.is_some() {
                draw_link_mark(&tracks_body, pos2(rect.max.x - 15.0, rect.min.y + 5.0));
            }
        }
        // The J/L marker at the cut and a tint on the early or late audio.
        super::jlcut::draw(&tracks_body, view, clip, rect, origin);
    }

    super::transitions::draw(
        &tracks_body,
        origin,
        view,
        scene.project,
        scene.selection,
        scene.transition_ghost,
    );
    super::cuts::draw(&tracks_body, view, scene.project, scene.selection, origin);
    draw_ghosts(&tracks_body, scene, origin);

    // Range selection overlay.
    if let Some(r) = scene.selection.range {
        let (xa, xb) = (view.x_for(r.start), view.x_for(r.end));
        let first = view.lanes.get(1).map_or(0.0, |l| l.top);
        let bottom = view.lanes.last().map_or(0.0, |l| l.bottom());
        let rect = Rect::from_min_max(
            at(xa.max(view.header_w - 2.0), first),
            at(xb.min(view.width + 2.0), bottom),
        );
        body.rect_filled(rect, 0, theme::ACCENT_TINT);
        let edge = Stroke::new(1.0, theme::ACCENT);
        for x in [xa, xb] {
            body.vline(origin.x + x, rect.y_range(), edge);
        }
    }

    // "Trim dead ends" preview: the ranges it would remove, in the
    // warning colour with a border so they read without color too.
    for r in scene.trim_preview {
        let (xa, xb) = (view.x_for(r.start), view.x_for(r.end));
        let first = view.lanes.get(1).map_or(0.0, |l| l.top);
        let bottom = view.lanes.last().map_or(0.0, |l| l.bottom());
        let rect = Rect::from_min_max(
            at(xa.max(view.header_w - 2.0), first),
            at(xb.min(view.width + 2.0).max(xa), bottom),
        );
        body.rect_filled(rect, 0, theme::EV_DEATH.gamma_multiply(0.28));
        body.rect_stroke(
            rect,
            0,
            Stroke::new(1.0, theme::EV_DEATH),
            egui::StrokeKind::Inside,
        );
    }

    // Ducking envelopes sit on top of the clips of their track.
    super::duck_line::draw(&tracks_body, view, scene.project, origin);

    let full_h = view.lanes.last().map_or(0.0, |l| l.bottom());
    if let Some(t) = scene.snap_guide {
        body.vline(
            origin.x + view.x_for(t),
            origin.y..=origin.y + full_h,
            Stroke::new(1.0, theme::TEXT_MUTED),
        );
    }
    if let Some(t) = scene.cut_line {
        let x = origin.x + view.x_for(t);
        body.vline(
            x,
            origin.y..=origin.y + full_h,
            Stroke::new(1.5, theme::ACCENT),
        );
        let label = t.to_clock();
        let galley = body.layout_no_wrap(label, theme::mono(), theme::TEXT);
        let pos = pos2(x + 4.0, origin.y + full_h - galley.size().y - 2.0);
        body.rect_filled(
            Rect::from_min_size(pos, galley.size()).expand(2.0),
            2,
            theme::BG.gamma_multiply(0.85),
        );
        body.galley(pos, galley, theme::TEXT);
    }
    draw_playhead(&body, view, scene.playhead, origin, full_h);

    draw_headers(painter, scene, cache, canvas);
    waves.end_frame(painter);
    counts
}

/// Translucent outline of the result of a clip drag.
fn draw_ghosts(body: &Painter, scene: &Scene<'_>, origin: Pos2) {
    let view = scene.view;
    let color = if scene.ghost_ripple {
        theme::PLAYHEAD
    } else {
        theme::ACCENT
    };
    for g in scene.ghosts {
        let Some(lane) = view.lane_for_track(g.track) else {
            continue;
        };
        let x0 = origin.x + view.x_for(g.start);
        let x1 = origin.x + view.x_for(g.end);
        let rect = Rect::from_min_max(
            pos2(x0, origin.y + lane.top + 3.0),
            pos2(x1.max(x0 + 1.0), origin.y + lane.bottom() - 3.0),
        );
        body.rect(
            rect,
            CornerRadius::same(theme::R_CLIP),
            color.gamma_multiply(0.25),
            Stroke::new(2.0, color),
            StrokeKind::Inside,
        );
        if let Some(label) = scene.ghost_label {
            body.text(
                rect.left_top() + vec2(6.0, 4.0),
                egui::Align2::LEFT_TOP,
                label,
                FontId::proportional(theme::LABEL_PX),
                theme::TEXT,
            );
        } else if scene.ghost_ripple && rect.width() > 60.0 {
            body.text(
                rect.left_top() + vec2(6.0, 4.0),
                egui::Align2::LEFT_TOP,
                "RIPPLE",
                FontId::proportional(theme::LABEL_PX),
                color,
            );
        }
    }
}

fn draw_link_mark(painter: &Painter, p: Pos2) {
    let s = Stroke::new(1.0, theme::TEXT_MUTED);
    let r = CornerRadius::same(2);
    painter.rect_stroke(
        Rect::from_min_size(p, vec2(7.0, 5.0)),
        r,
        s,
        StrokeKind::Inside,
    );
    painter.rect_stroke(
        Rect::from_min_size(p + vec2(4.0, 2.0), vec2(7.0, 5.0)),
        r,
        s,
        StrokeKind::Inside,
    );
}

fn draw_playhead(body: &Painter, view: &TimelineView, t: Ns, origin: Pos2, full_h: f32) {
    let x = origin.x + view.x_for(t);
    if x < origin.x + view.header_w - 6.0 || x > origin.x + view.width + 6.0 {
        return;
    }
    body.vline(
        x,
        origin.y..=origin.y + full_h,
        Stroke::new(2.0, theme::PLAYHEAD),
    );
    body.rect_filled(
        Rect::from_center_size(pos2(x, origin.y + 7.0), vec2(10.0, 10.0)),
        CornerRadius::same(2),
        theme::PLAYHEAD,
    );
}

/// The In / Out range: a shaded span on the ruler with a bracket at each
/// end (`[` for In, `]` for Out), so the marks read without color.
fn draw_marks(body: &Painter, scene: &Scene<'_>, origin: Pos2, ruler_top: f32, bottom: f32) {
    let view = scene.view;
    let top = origin.y + ruler_top;
    let m = scene.marks;
    let color = theme::ACCENT;
    if let Some(r) = m.range() {
        let (x0, x1) = (origin.x + view.x_for(r.start), origin.x + view.x_for(r.end));
        body.rect_filled(
            Rect::from_min_max(pos2(x0, top), pos2(x1, bottom - 1.0)),
            0.0,
            color.gamma_multiply(0.22),
        );
    }
    let stroke = Stroke::new(2.0, color);
    let arm = 5.0;
    if let Some(t) = m.start {
        let x = origin.x + view.x_for(t) + 1.0;
        body.vline(x, top..=bottom - 1.0, stroke);
        body.hline(x..=x + arm, top + 1.0, stroke);
        body.hline(x..=x + arm, bottom - 2.0, stroke);
    }
    if let Some(t) = m.end {
        let x = origin.x + view.x_for(t) - 1.0;
        body.vline(x, top..=bottom - 1.0, stroke);
        body.hline(x - arm..=x, top + 1.0, stroke);
        body.hline(x - arm..=x, bottom - 2.0, stroke);
    }
}

fn draw_ruler(body: &Painter, scene: &Scene<'_>, cache: &mut GalleyCache, origin: Pos2) {
    let view = scene.view;
    let Some(ruler) = view.lanes.first() else {
        return;
    };
    let bottom = origin.y + ruler.bottom();
    body.hline(
        (origin.x + view.header_w)..=(origin.x + view.width),
        bottom - 0.5,
        Stroke::new(1.0, theme::BORDER),
    );

    let spec = tick_spec(view.ns_per_px, view.fps);
    let vis = view.visible_range();
    let step = spec.step().0.max(1);
    let mut i = vis.start.0.div_euclid(step);
    let tick_stroke = Stroke::new(1.0, theme::TEXT_MUTED);
    let minor_stroke = Stroke::new(1.0, theme::BORDER);
    loop {
        let t = spec.time(i);
        if t > vis.end {
            break;
        }
        let x = origin.x + view.x_for(t);
        if i.rem_euclid(spec.subdivisions) == 0 {
            body.vline(x, (bottom - 9.0)..=bottom, tick_stroke);
            let g = cache.get(body, Key::Tick(t.0), 0, || {
                single_line(
                    tick_label(t, spec, view.fps),
                    FontId::monospace(theme::LABEL_PX),
                    theme::TEXT_MUTED,
                )
            });
            body.galley(pos2(x + 4.0, origin.y + 3.0), g, theme::TEXT_MUTED);
        } else {
            body.vline(x, (bottom - 4.0)..=bottom, minor_stroke);
        }
        i += 1;
    }

    draw_suggestions(body, scene, cache, origin, ruler.top, bottom);
    draw_marks(body, scene, origin, ruler.top, bottom);

    // Markers: circle for notes, diamond with a label for chapters (shape
    // and text, not only color). The selected one is accent-colored.
    let pad = Ns((12.0 * view.ns_per_px) as i64);
    let first = scene
        .project
        .markers
        .partition_point(|m| m.at < vis.start - pad);
    for m in scene.project.markers[first..]
        .iter()
        .take_while(|m| m.at <= vis.end + pad)
    {
        let selected = scene.selection.marker == Some(m.id);
        let color = if selected { theme::ACCENT } else { theme::TEXT };
        let c = pos2(origin.x + view.x_for(m.at), bottom - 7.0);
        draw_marker_glyph(body, m.kind, c, color);
        if m.kind == MarkerKind::Chapter || selected {
            let name = m.name.as_str();
            if !name.is_empty() {
                let g = cache.get(body, Key::Text(hash_str(name)), 1 << 22, || {
                    single_line(
                        name.to_owned(),
                        FontId::proportional(theme::LABEL_PX),
                        color,
                    )
                });
                let r = Rect::from_min_size(
                    pos2(c.x + 7.0, bottom - g.size().y - 3.0),
                    g.size() + vec2(6.0, 2.0),
                );
                body.rect_filled(r, 2, theme::HEADER);
                body.galley(r.min + vec2(3.0, 1.0), g, color);
            }
        }
    }
    if let Some((id, at)) = scene.marker_ghost
        && let Some(m) = scene.project.markers.iter().find(|m| m.id == id)
    {
        let c = pos2(origin.x + view.x_for(at), bottom - 7.0);
        draw_marker_glyph(body, m.kind, c, theme::ACCENT);
    }
}

fn draw_marker_glyph(p: &Painter, kind: MarkerKind, c: Pos2, color: Color32) {
    match kind {
        MarkerKind::Note => {
            p.circle_filled(c, 3.5, color);
        }
        MarkerKind::Chapter => {
            let r = 5.0;
            p.add(egui::Shape::convex_polygon(
                vec![
                    pos2(c.x, c.y - r),
                    pos2(c.x + r, c.y),
                    pos2(c.x, c.y + r),
                    pos2(c.x - r, c.y),
                ],
                color,
                Stroke::NONE,
            ));
        }
        MarkerKind::Thumbnail => {
            let r = 4.0;
            p.rect_filled(
                egui::Rect::from_center_size(c, egui::vec2(2.0 * r, 1.5 * r)),
                1.0,
                color,
            );
        }
    }
}

fn draw_headers(painter: &Painter, scene: &Scene<'_>, cache: &mut GalleyCache, canvas: Rect) {
    let view = scene.view;
    let origin = canvas.min;
    let head = painter.with_clip_rect(
        Rect::from_min_size(origin, vec2(view.header_w, canvas.height()))
            .intersect(painter.clip_rect()),
    );
    head.rect_filled(head.clip_rect(), 0, theme::HEADER);
    // Track headers scroll under the game log header.
    let scrolling = head.with_clip_rect(
        Rect::from_min_max(
            pos2(origin.x, origin.y + view.fixed_h()),
            pos2(origin.x + view.header_w, canvas.max.y),
        )
        .intersect(head.clip_rect()),
    );
    for lane in view.lanes.iter().skip(1) {
        let head = if matches!(lane.kind, LaneKind::GameLog | LaneKind::Keywords) {
            &head
        } else {
            &scrolling
        };
        let r = Rect::from_min_max(
            pos2(origin.x, origin.y + lane.top + 1.0),
            pos2(
                origin.x + view.header_w - 4.0,
                origin.y + lane.bottom() - 1.0,
            ),
        );
        head.rect_filled(r, CornerRadius::same(theme::R_SMALL), theme::SURFACE_2);
        let (name, kind): (&str, Option<TrackKind>) = match lane.kind {
            LaneKind::GameLog => ("Game log", None),
            LaneKind::Keywords => ("Keywords", None),
            LaneKind::Track(id) => scene
                .project
                .track(id)
                .map_or(("", None), |t| (t.name.as_str(), Some(t.kind))),
            LaneKind::Ruler => continue,
        };
        // Audio lanes carry M/S/gain controls on the lower row (headers.rs).
        let mid_y = if kind == Some(TrackKind::Audio) && super::geometry::show_mix_row(lane.height)
        {
            r.min.y + 10.0
        } else {
            r.center().y
        };
        draw_icon(head, kind, pos2(r.min.x + 12.0, mid_y));
        let bucket = ((r.width() - 30.0).max(0.0) / 8.0).floor() as u32 * 8;
        if bucket >= 16 {
            let g = cache.get(head, Key::Text(hash_str(name)), bucket | 1 << 20, || {
                ellipsized(
                    name.to_owned(),
                    FontId::proportional(theme::LABEL_PX + 1.0),
                    theme::TEXT,
                    bucket as f32,
                )
            });
            let y = mid_y - g.size().y / 2.0;
            head.galley(pos2(r.min.x + 24.0, y), g, theme::TEXT);
        }
    }
    head.vline(
        origin.x + view.header_w - 0.5,
        canvas.y_range(),
        Stroke::new(1.0, theme::BORDER),
    );
}

/// Small shape icons (no icon font is bundled). Video: screen; overlay:
/// stacked frames; audio: level bars; game log: ticks on a line.
fn draw_icon(p: &Painter, kind: Option<TrackKind>, c: Pos2) {
    let s = Stroke::new(1.2, theme::TEXT_MUTED);
    let r = CornerRadius::same(2);
    match kind {
        Some(TrackKind::Video) => {
            p.rect_stroke(
                Rect::from_center_size(c, vec2(12.0, 9.0)),
                r,
                s,
                StrokeKind::Inside,
            );
            p.circle_filled(c, 1.5, theme::TEXT_MUTED);
        }
        Some(TrackKind::Overlay) => {
            p.rect_stroke(
                Rect::from_center_size(c + vec2(-1.5, 1.5), vec2(9.0, 7.0)),
                r,
                s,
                StrokeKind::Inside,
            );
            p.rect_stroke(
                Rect::from_center_size(c + vec2(1.5, -1.5), vec2(9.0, 7.0)),
                r,
                s,
                StrokeKind::Inside,
            );
        }
        Some(TrackKind::Audio) => {
            for (dx, h) in [(-4.5, 3.0), (-1.5, 6.0), (1.5, 4.0), (4.5, 2.0)] {
                p.vline(c.x + dx, (c.y - h)..=(c.y + h), s);
            }
        }
        None => {
            p.hline((c.x - 6.0)..=(c.x + 6.0), c.y, s);
            for dx in [-4.0, 0.0, 4.0] {
                p.vline(c.x + dx, (c.y - 3.0)..=(c.y + 3.0), s);
            }
        }
    }
}

/// Draws the debug overlay text (top right of the content area).
pub fn draw_overlay(
    painter: &Painter,
    canvas: Rect,
    cache: &mut GalleyCache,
    avg_us: u32,
    max_us: u32,
    clips: usize,
) {
    // Quantized to 0.1 ms so the cached galley is reused.
    let (avg_us, max_us) = (avg_us / 100 * 100, max_us / 100 * 100);
    let key =
        Key::Overlay(u64::from(avg_us) << 40 | u64::from(max_us) << 16 | clips as u64 & 0xffff);
    let g = cache.get(painter, key, 0, || {
        single_line(
            format!(
                "timeline {:.2} ms avg  {:.2} ms max  {clips} clips",
                f64::from(avg_us) / 1000.0,
                f64::from(max_us) / 1000.0
            ),
            FontId::monospace(theme::LABEL_PX),
            theme::TEXT,
        )
    });
    let size = g.size() + vec2(12.0, 6.0);
    let r = Rect::from_min_size(pos2(canvas.max.x - size.x - 8.0, canvas.min.y + 4.0), size);
    painter.rect_filled(r, CornerRadius::same(theme::R_SMALL), theme::BG);
    painter.galley(r.min + vec2(6.0, 3.0), g, theme::TEXT);
}

#[cfg(test)]
mod lane_colour_tests {
    use super::*;
    use vodsmith_core::testutil::{A1, A2, V1, project_with_assets};

    /// With the keywords lane showing, each clip still takes its own
    /// track's colour (it used to take the track above's).
    #[test]
    fn clips_take_their_own_tracks_colour_under_the_keywords_lane() {
        let mut p = project_with_assets();
        for t in &mut p.tracks {
            if t.id == A1 {
                t.role = Some(AudioRole::Mic);
            } else if t.id == A2 {
                t.role = Some(AudioRole::Game);
            }
        }
        for keywords in [false, true] {
            let mut view = TimelineView::new(p.settings.fps);
            view.show_keywords = keywords;
            view.layout_lanes(&p);
            for lane in &view.lanes {
                let LaneKind::Track(id) = lane.kind else {
                    continue;
                };
                let track = lane_track(&p.tracks, lane).expect("its track");
                assert_eq!(track.id, id);
                let want = match id {
                    V1 => theme::CLIP_VIDEO_FILL,
                    A1 => theme::CLIP_MIC_FILL,
                    A2 => theme::CLIP_GAME_FILL,
                    _ => continue,
                };
                assert_eq!(clip_colors(track).0, want, "keywords lane {keywords}");
            }
        }
    }
}
