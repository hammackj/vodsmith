//! The gallery's cards: what each card shows (cover, badges, label and
//! detail) for a series, episode, short, video or outro, and how a card is
//! painted. The parent module lays cards out and acts on their responses;
//! the thumbnail cache stays with it and is lent to each paint.

use std::sync::Arc;
use std::time::SystemTime;

use egui::epaint::{CornerRadius, RectShape};
use egui::{
    Color32, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use vodsmith_media::gallery::{
    Cover, EpisodeEntry, EpisodeMedia, ImageRef, OutroEntry, SeriesEntry, VideoEntry, relative_time,
};

use super::QueueMark;
use crate::ui::textures::TextureCache;
use crate::ui::{fonts, theme};

/// The height of a card's name and detail lines, below its cover.
const TEXT_H: f32 = 54.0;

/// The cover's YouTube mark, bottom left: a play triangle and the view
/// count (drawn, not glyphs: the fonts may not have them), with an amber
/// dot when the project's text differs from the video's.
fn youtube_pill(
    ui: &Ui,
    p: &egui::Painter,
    img_rect: Rect,
    id: egui::Id,
    b: &vodsmith_media::ytlink::Badge,
) {
    let text = b
        .views
        .map_or_else(String::new, vodsmith_media::ytlink::short_count);
    let g = p.layout_no_wrap(text, FontId::proportional(11.5), Color32::WHITE);
    let tri = 9.0;
    let dot = if b.differs.any() { 10.0 } else { 0.0 };
    let gap = if g.size().x > 0.0 { 5.0 } else { 0.0 };
    let size = vec2(8.0 + tri + gap + g.size().x + dot + 8.0, 20.0);
    let r = Rect::from_min_size(
        pos2(img_rect.left() + 8.0, img_rect.bottom() - 8.0 - size.y),
        size,
    );
    p.rect_filled(r, CornerRadius::same(theme::R_SMALL), YOUTUBE_RED);
    let c = pos2(r.left() + 8.0 + tri / 2.0, r.center().y);
    p.add(egui::Shape::convex_polygon(
        vec![
            c + vec2(-tri / 2.0 + 1.0, -tri / 2.0),
            c + vec2(tri / 2.0 + 1.0, 0.0),
            c + vec2(-tri / 2.0 + 1.0, tri / 2.0),
        ],
        Color32::WHITE,
        egui::Stroke::NONE,
    ));
    let tx = r.left() + 8.0 + tri + gap;
    p.galley(
        pos2(tx, r.center().y - g.size().y / 2.0),
        g.clone(),
        Color32::WHITE,
    );
    if b.differs.any() {
        p.circle_filled(pos2(r.right() - 9.0, r.center().y), 4.0, theme::EV_LEVEL);
    }
    let mut tip = b.url();
    if let Some(pr) = &b.privacy {
        tip.push_str(&format!(" ({pr})"));
    }
    if let Some(v) = b.views {
        tip.push_str(&format!("\n{v} views"));
    }
    if b.differs.any() {
        tip.push_str(&format!(
            "\nThe {} here differs from YouTube's: File > YouTube uploads\u{2026} updates it",
            b.differs.names().join(" and ")
        ));
    }
    ui.interact(r, id.with("youtube"), Sense::hover())
        .on_hover_text(tip);
}

/// One card: cover, optional badge, name and detail lines, small logo
/// and status dot.
pub(super) fn paint(
    textures: &mut TextureCache,
    ui: &mut Ui,
    w: f32,
    spec: &CardSpec,
) -> egui::Response {
    let img_h = w * 9.0 / 16.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, img_h + TEXT_H), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, &spec.label));
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let p = ui.painter_at(rect);
    let radius = CornerRadius::same(theme::R_BUTTON);
    p.rect_filled(rect, radius, theme::SURFACE_2);

    let img_rect = Rect::from_min_size(rect.min, vec2(w, img_h));
    let top = CornerRadius {
        nw: theme::R_BUTTON,
        ne: theme::R_BUTTON,
        sw: 0,
        se: 0,
    };
    let mut cover = spec.cover.clone();
    let mut tex = cover.image().and_then(|i| textures.get(i));
    // A cover that cannot be read (deleted, corrupt) falls back to the
    // series logo before "No cover".
    if tex.is_none()
        && let (Some(img), Some(logo)) = (cover.image(), &spec.fallback_logo)
        && img != logo
        && !textures.loading(img)
    {
        cover = Cover::Logo(logo.clone());
        tex = textures.get(logo);
    }
    match (&cover, tex) {
        (Cover::Thumbnail(_) | Cover::Frame(_), Some(t)) => {
            let uv = cover_uv(t.size_vec2());
            p.add(RectShape::filled(img_rect, top, Color32::WHITE).with_texture(t.id(), uv));
        }
        (Cover::Logo(_), Some(t)) => {
            p.rect_filled(img_rect, top, theme::SURFACE_3);
            let fit = contain(img_rect.shrink(w * 0.1), t.size_vec2());
            p.image(
                t.id(),
                fit,
                Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        _ => {
            p.rect_filled(img_rect, top, theme::SURFACE_3);
            let text = if cover.image().is_some() {
                ""
            } else {
                "No cover"
            };
            p.text(
                img_rect.center(),
                egui::Align2::CENTER_CENTER,
                text,
                FontId::proportional(12.0),
                theme::TEXT_MUTED,
            );
        }
    }

    if let Some(b) = &spec.badge {
        let g = p.layout_no_wrap(b.clone(), theme::mono(), theme::ON_ACCENT);
        let size = g.size() + vec2(14.0, 6.0);
        let r = Rect::from_min_size(
            pos2(img_rect.right() - 8.0 - size.x, img_rect.top() + 8.0),
            size,
        );
        p.rect_filled(r, CornerRadius::same(theme::R_SMALL), theme::ACCENT);
        p.galley(r.center() - g.size() / 2.0, g, theme::ON_ACCENT);
    }

    if spec.drafts > 0 {
        // Episodes waiting to go up: a pencil (drawn, not a glyph: the
        // fonts may not have one) and the count, top left.
        let text = plural(spec.drafts, "draft");
        let g = p.layout_no_wrap(text, theme::mono(), Color32::WHITE);
        let icon = 12.0;
        let size = vec2(g.size().x + icon + 20.0, g.size().y + 6.0);
        let r = Rect::from_min_size(img_rect.min + vec2(8.0, 8.0), size);
        p.rect_filled(r, CornerRadius::same(theme::R_SMALL), theme::EV_LEVEL);
        let c = pos2(r.left() + 7.0 + icon / 2.0, r.center().y);
        let tip = c + vec2(-icon / 2.0 + 1.0, icon / 2.0 - 1.0);
        let end = c + vec2(icon / 2.0 - 1.0, -icon / 2.0 + 1.0);
        p.line_segment([tip, end], Stroke::new(3.0, Color32::WHITE));
        p.circle_filled(tip, 1.5, Color32::WHITE);
        p.galley(
            pos2(r.left() + icon + 12.0, r.center().y - g.size().y / 2.0),
            g,
            Color32::WHITE,
        );
    }

    if let Some(color) = spec.check {
        // Drawn, not a glyph: the fonts may not have one.
        let c = pos2(img_rect.left() + 20.0, img_rect.top() + 20.0);
        p.circle_filled(c, 11.0, color);
        p.circle_stroke(c, 11.0, egui::Stroke::new(1.5, theme::SURFACE_2));
        let tick = vec![
            c + vec2(-5.0, 0.5),
            c + vec2(-1.5, 4.0),
            c + vec2(5.5, -4.0),
        ];
        p.add(egui::Shape::line(
            tick,
            egui::Stroke::new(2.4, Color32::WHITE),
        ));
    }

    if let Some(b) = &spec.youtube {
        youtube_pill(ui, &p, img_rect, resp.id, b);
    }

    if let Some(q) = spec.queued {
        // Waiting or rendering in the render queue: bottom right, a
        // clock (drawn: the fonts may not have one) and where it is.
        let g = p.layout_no_wrap(q.text(), FontId::proportional(11.5), Color32::WHITE);
        let icon = 11.0;
        let size = vec2(8.0 + icon + 5.0 + g.size().x + 8.0, 20.0);
        let r = Rect::from_min_size(
            pos2(
                img_rect.right() - 8.0 - size.x,
                img_rect.bottom() - 8.0 - size.y,
            ),
            size,
        );
        let fill = match q {
            QueueMark::Rendering => theme::ACCENT,
            QueueMark::Waiting(_) => Color32::from_black_alpha(190),
        };
        p.rect_filled(r, CornerRadius::same(theme::R_SMALL), fill);
        let c = pos2(r.left() + 8.0 + icon / 2.0, r.center().y);
        let line = Stroke::new(1.5, Color32::WHITE);
        p.circle_stroke(c, icon / 2.0, line);
        p.line_segment([c, c + vec2(0.0, -icon / 2.0 + 2.0)], line);
        p.line_segment([c, c + vec2(icon / 2.0 - 2.0, 0.0)], line);
        p.galley(
            pos2(r.left() + 8.0 + icon + 5.0, r.center().y - g.size().y / 2.0),
            g,
            Color32::WHITE,
        );
    }

    // Name, detail, small logo and status dot.
    let left = rect.left() + 10.0;
    let mut right = rect.right() - 10.0;
    if let Some(l) = spec.small_logo.as_ref().and_then(|l| textures.get(l)) {
        let size = l.size_vec2();
        let h = 22.0;
        let lw = (size.x * h / size.y.max(1.0)).min(48.0);
        let r = Rect::from_min_size(pos2(right - lw, img_rect.bottom() + 8.0), vec2(lw, h));
        p.image(
            l.id(),
            r,
            Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        right -= lw + 8.0;
    }
    let text_w = (right - left).max(10.0);
    let name = elided(
        &p,
        &spec.title,
        FontId::new(13.5, fonts::semibold()),
        theme::TEXT,
        text_w,
    );
    p.galley(pos2(left, img_rect.bottom() + 8.0), name, theme::TEXT);
    let mut detail_w = rect.width() - 20.0;
    if let Some((_, _)) = spec.dot {
        detail_w -= 18.0;
    }
    let detail = elided(
        &p,
        &spec.detail,
        FontId::proportional(11.5),
        theme::TEXT_MUTED,
        detail_w,
    );
    let detail_pos = pos2(left, img_rect.bottom() + 30.0);
    let detail_h = detail.size().y;
    p.galley(detail_pos, detail, theme::TEXT_MUTED);
    if let Some((color, tip)) = spec.dot {
        let c = pos2(rect.right() - 16.0, detail_pos.y + detail_h / 2.0);
        p.circle_filled(c, 5.0, color);
        let hit = Rect::from_center_size(c, Vec2::splat(18.0));
        ui.interact(hit, resp.id.with("dot"), Sense::hover())
            .on_hover_text(tip);
    }

    let hovered = resp.hovered();
    let stroke = if resp.has_focus() {
        Stroke::new(2.0, theme::ACCENT)
    } else if hovered {
        Stroke::new(1.0, theme::ACCENT)
    } else {
        Stroke::new(1.0, theme::BORDER)
    };
    p.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    resp
}

pub(super) fn new_series_card(ui: &mut Ui, w: f32) -> egui::Response {
    new_card(ui, w, "New series\u{2026}")
}

/// A "New …" card: a plus and `label`.
pub(super) fn new_card(ui: &mut Ui, w: f32, label: &str) -> egui::Response {
    let img_h = w * 9.0 / 16.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, img_h + TEXT_H), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, label));
    let p = ui.painter_at(rect);
    let radius = CornerRadius::same(theme::R_BUTTON);
    p.rect_filled(rect, radius, theme::SURFACE);
    let c = rect.center() - vec2(0.0, 12.0);
    let color = if resp.hovered() || resp.has_focus() {
        theme::ACCENT
    } else {
        theme::TEXT_MUTED
    };
    p.line_segment(
        [c - vec2(14.0, 0.0), c + vec2(14.0, 0.0)],
        Stroke::new(2.0, color),
    );
    p.line_segment(
        [c - vec2(0.0, 14.0), c + vec2(0.0, 14.0)],
        Stroke::new(2.0, color),
    );
    p.text(
        c + vec2(0.0, 34.0),
        egui::Align2::CENTER_CENTER,
        label,
        FontId::new(13.5, fonts::semibold()),
        color,
    );
    let stroke = if resp.has_focus() {
        Stroke::new(2.0, theme::ACCENT)
    } else {
        Stroke::new(1.0, theme::BORDER)
    };
    p.rect_stroke(rect, radius, stroke, StrokeKind::Inside);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// UV rectangle that crops a texture to fill a 16:9 area.
fn cover_uv(size: Vec2) -> Rect {
    let (ia, ta) = (size.x / size.y.max(1.0), 16.0 / 9.0);
    if ia > ta {
        let f = ta / ia;
        Rect::from_min_max(pos2((1.0 - f) / 2.0, 0.0), pos2((1.0 + f) / 2.0, 1.0))
    } else {
        let f = ia / ta;
        Rect::from_min_max(pos2(0.0, (1.0 - f) / 2.0), pos2(1.0, (1.0 + f) / 2.0))
    }
}

/// The largest rect with `size`'s aspect that fits in `area`, centred.
fn contain(area: Rect, size: Vec2) -> Rect {
    let s = (area.width() / size.x.max(1.0)).min(area.height() / size.y.max(1.0));
    Rect::from_center_size(area.center(), size * s)
}

fn elided(
    p: &egui::Painter,
    text: &str,
    font: FontId,
    color: Color32,
    width: f32,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_string(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    p.layout_job(job)
}

/// YouTube's red, for the cover mark of a linked video.
const YOUTUBE_RED: Color32 = Color32::from_rgb(0xD9, 0x1E, 0x1E);

pub(super) struct CardSpec {
    label: String,
    title: String,
    detail: String,
    cover: Cover,
    badge: Option<String>,
    small_logo: Option<ImageRef>,
    /// Shown when `cover` cannot be read.
    fallback_logo: Option<ImageRef>,
    dot: Option<(Color32, &'static str)>,
    /// A check on the cover: rendered (green), or rendered before the last
    /// edits (grey).
    check: Option<Color32>,
    /// Its video on YouTube: a view count on the cover, marked when the
    /// project's text differs from the video's.
    youtube: Option<vodsmith_media::ytlink::Badge>,
    /// A series' episodes not on YouTube yet: a pill on the cover's top
    /// left ("2 drafts").
    drafts: usize,
    /// In the render queue: a pill on the cover's bottom right.
    queued: Option<QueueMark>,
}

/// The words a card's label gets for its YouTube video.
fn youtube_words(b: &Option<vodsmith_media::ytlink::Badge>) -> String {
    let Some(b) = b else { return String::new() };
    let views = b.views.map_or(String::new(), |v| {
        format!(", {} views", vodsmith_media::ytlink::short_count(v))
    });
    let differs = if b.differs.any() {
        format!(", {} differs from YouTube", b.differs.names().join(" and "))
    } else {
        String::new()
    };
    format!(", on YouTube{views}{differs}")
}

/// The cover check for a project's render state, and the words for its
/// label.
fn render_check(r: vodsmith_media::gallery::Rendered) -> (Option<Color32>, &'static str) {
    use vodsmith_media::gallery::Rendered;
    match r {
        Rendered::Current => (Some(theme::EV_LOOT), ", rendered"),
        Rendered::Changed => (Some(theme::TEXT_MUTED), ", rendered before the last edits"),
        Rendered::No => (None, ""),
    }
}

fn edited(at: Option<SystemTime>, now: SystemTime) -> String {
    at.map_or("never".to_string(), |t| {
        format!("edited {}", relative_time(now, t))
    })
}

pub(super) fn series_card(e: &SeriesEntry, now: SystemTime) -> CardSpec {
    let name = e.series.name.clone();
    let (label, detail) = match e.latest_episode() {
        Some(n) => {
            let when = edited(e.activity, now);
            (
                format!("{name}, episode {n}, {when}"),
                format!("{} · {when}", plural(e.episodes.len(), "episode")),
            )
        }
        None => (format!("{name}, no episodes yet"), "No episodes yet".into()),
    };
    let drafts = e.drafts();
    let label = match drafts {
        0 => label,
        n => format!("{label}, {} not on YouTube yet", plural(n, "draft")),
    };
    CardSpec {
        label,
        title: name,
        detail,
        cover: e.cover.clone(),
        badge: e.latest_episode().map(|n| format!("#{n}")),
        small_logo: e.game_logo.clone(),
        fallback_logo: e.series_logo.clone(),
        dot: None,
        check: None,
        youtube: None,
        drafts,
        queued: None,
    }
}

/// A standalone video's card.
/// A short's video on its series page: the name, which episode, when.
pub(super) fn short_card(e: &VideoEntry, now: SystemTime) -> CardSpec {
    let when = edited(e.edited, now);
    let from = e
        .video
        .short
        .as_ref()
        .and_then(|s| s.episode)
        .map_or("short".to_string(), |n| format!("short of episode {n}"));
    let (check, words) = render_check(e.rendered);
    CardSpec {
        label: format!(
            "{}, {from}, {when}{words}{}",
            e.video.name,
            youtube_words(&e.youtube)
        ),
        title: e.video.name.clone(),
        detail: format!("{from} \u{b7} {when}"),
        cover: e.cover.clone(),
        badge: None,
        small_logo: None,
        fallback_logo: None,
        dot: None,
        check,
        youtube: e.youtube.clone(),
        drafts: 0,
        queued: None,
    }
}

pub(super) fn video_card(e: &VideoEntry, now: SystemTime) -> CardSpec {
    let when = edited(e.edited, now);
    let (check, words) = render_check(e.rendered);
    CardSpec {
        label: format!(
            "{}, video, {when}{words}{}",
            e.video.name,
            youtube_words(&e.youtube)
        ),
        title: e.video.name.clone(),
        detail: when,
        cover: e.cover.clone(),
        badge: None,
        small_logo: None,
        fallback_logo: None,
        dot: None,
        check,
        youtube: e.youtube.clone(),
        drafts: 0,
        queued: None,
    }
}

pub(super) fn outro_card(e: &OutroEntry, now: SystemTime) -> CardSpec {
    let rendered = e.rendered.map_or("not rendered yet".to_string(), |t| {
        format!("rendered {}", relative_time(now, t))
    });
    CardSpec {
        label: format!("Outro {}, {}, {rendered}", e.outro.name, e.serves),
        title: e.outro.name.clone(),
        detail: format!("{} \u{b7} {rendered}", e.serves),
        cover: e.cover.clone(),
        badge: None,
        small_logo: None,
        fallback_logo: None,
        dot: None,
        check: None,
        youtube: None,
        drafts: 0,
        queued: None,
    }
}

const DUPLICATE_TIP: &str = "another episode in this series has the same number";

/// The dot's tip on an episode whose copies another process is making.
const PREPARING_TIP: &str = "Its editing copies are being made in the background";

pub(super) fn episode_card(s: &SeriesEntry, e: &EpisodeEntry, now: SystemTime) -> CardSpec {
    let when = if e.preparing {
        "preparing editing copies\u{2026}".to_string()
    } else {
        edited(e.edited, now)
    };
    let (check, words) = render_check(e.rendered);
    let color = match e.media {
        EpisodeMedia::Online => theme::EV_LOOT,
        EpisodeMedia::OfflineWithProxies => theme::EV_LEVEL,
        EpisodeMedia::Missing => theme::EV_DEATH,
        EpisodeMedia::Unknown => theme::TEXT_MUTED,
    };
    CardSpec {
        label: format!(
            "{}, episode {}, {when}, {}{words}{}",
            s.series.name,
            e.number,
            e.media.label(),
            youtube_words(&e.youtube)
        ),
        title: e.label(),
        detail: when,
        cover: e.cover.clone(),
        badge: Some(format!("#{}", e.number)),
        small_logo: None,
        fallback_logo: s.series_logo.clone(),
        dot: if e.duplicate {
            Some((theme::WARN, DUPLICATE_TIP))
        } else if e.preparing {
            Some((theme::ACCENT, PREPARING_TIP))
        } else {
            Some((color, e.media.label()))
        },
        check,
        youtube: e.youtube.clone(),
        drafts: 0,
        queued: None,
    }
}

/// `spec` with its place in the render queue, if any.
pub(super) fn queued(mut spec: CardSpec, mark: Option<QueueMark>) -> CardSpec {
    if let Some(m) = mark {
        spec.label.push_str(&m.words());
        spec.queued = Some(m);
    }
    spec
}

fn plural(n: usize, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crop_fills_16_by_9() {
        // Wider than 16:9: crop the sides.
        let uv = cover_uv(vec2(1000.0, 400.0));
        assert!(uv.width() < 1.0 && (uv.height() - 1.0).abs() < 1e-6);
        assert!((uv.center().x - 0.5).abs() < 1e-6);
        // Taller: crop top and bottom.
        let uv = cover_uv(vec2(400.0, 400.0));
        assert!(uv.height() < 1.0 && (uv.width() - 1.0).abs() < 1e-6);
        // Exactly 16:9 is not cropped.
        let uv = cover_uv(vec2(480.0, 270.0));
        assert!((uv.width() - 1.0).abs() < 1e-5 && (uv.height() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn contain_keeps_aspect() {
        let r = contain(
            Rect::from_min_size(Pos2::ZERO, vec2(100.0, 100.0)),
            vec2(200.0, 100.0),
        );
        assert_eq!((r.width(), r.height()), (100.0, 50.0));
    }
}
