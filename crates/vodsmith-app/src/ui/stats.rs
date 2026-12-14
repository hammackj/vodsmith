//! YouTube numbers on the library and series pages: stat tiles,
//! columns per episode, bars per series and the views over time, drawn from
//! each linked video's last snapshot and its stats history
//! (`vodsmith_media::ytstats`). One series per chart, in the accent hue; the
//! values are in the tooltips and the tiles, so no chart is the only place
//! a number is.

use egui::{
    Align2, Color32, CornerRadius, FontId, Mesh, Pos2, Rect, RichText, Sense, Shape, Stroke, Ui,
    pos2, vec2,
};
use vodsmith_media::gallery::{EpisodeEntry, LibraryScan, SeriesEntry, VideoEntry};
use vodsmith_media::ytlink::{Badge, RemoteVideo};
use vodsmith_media::ytstats::{self, DAY, Sample};

use super::date_picker::{Day, civil_from_days, days_from_civil};
use super::{theme, widgets};

/// What a stats section asks the gallery to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatsAction {
    /// Open this series' page (its bar was clicked).
    OpenSeries(String),
    /// Read the linked videos from YouTube again.
    Refresh,
}

/// The single chart hue (one series per chart).
const MARK: Color32 = theme::ACCENT;
const MARK_HOVER: Color32 = theme::mix(theme::ACCENT, theme::TEXT, 70);
/// The shorts part of a series' bar: orange against the blue, apart for
/// every kind of colour vision.
const SHORTS_MARK: Color32 = theme::PLAYHEAD;
const SHORTS_HOVER: Color32 = theme::mix(theme::PLAYHEAD, theme::TEXT, 70);
const GRID: Color32 = theme::SURFACE_3;
const CHART_H: f32 = 150.0;
const COLUMN_MAX_W: f32 = 24.0;
const WEEK: i64 = 7 * DAY;

/// One linked video with its numbers.
#[derive(Clone, Debug)]
pub struct Linked {
    /// `#12` for an episode, the title otherwise.
    pub label: String,
    pub title: String,
    pub remote: RemoteVideo,
    pub history: Vec<Sample>,
}

impl Linked {
    fn of(label: String, b: &Badge) -> Option<Linked> {
        let remote = b.remote.clone()?;
        Some(Linked {
            label,
            title: remote.title.clone(),
            remote,
            history: b.history.clone(),
        })
    }

    pub fn public(&self) -> bool {
        self.remote.privacy == "public"
    }

    /// Whole days it has been public by `now` (at least 1).
    fn days_up(&self, now: i64) -> i64 {
        rfc3339_secs(&self.remote.published_at).map_or(1, |t| ((now - t) / DAY).max(1))
    }
}

/// The linked episodes of a series, oldest episode first.
pub fn series_videos(entry: &SeriesEntry) -> Vec<Linked> {
    let mut eps: Vec<&EpisodeEntry> = entry.episodes.iter().collect();
    eps.sort_by_key(|e| e.number);
    eps.into_iter()
        .filter_map(|e| Linked::of(format!("#{}", e.number), e.youtube.as_ref()?))
        .collect()
}

/// The linked standalone videos and shorts given.
pub fn other_videos<'a>(videos: impl IntoIterator<Item = &'a VideoEntry>) -> Vec<Linked> {
    videos
        .into_iter()
        .filter_map(|v| Linked::of(v.video.name.clone(), v.youtube.as_ref()?))
        .collect()
}

/// The totals of a set of videos (public ones only: a private video's
/// numbers are mostly the creator's own test plays).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub views: u64,
    pub likes: u64,
    pub comments: u64,
    pub public: usize,
    /// Private with a publish time set: they go public on their own.
    pub scheduled: usize,
    /// Private with no publish time.
    pub private: usize,
    pub unlisted: usize,
    /// Views gained in the last 7 days; `None` without a reading that old.
    pub week: Option<u64>,
}

pub fn totals(videos: &[Linked], now: i64) -> Totals {
    let mut t = Totals::default();
    let mut histories: Vec<&[Sample]> = Vec::new();
    for v in videos {
        if !v.public() {
            match v.remote.privacy.as_str() {
                "unlisted" => t.unlisted += 1,
                _ if v.remote.publish_at.is_some() => t.scheduled += 1,
                _ => t.private += 1,
            }
            continue;
        }
        t.public += 1;
        t.views += v.remote.views;
        t.likes += v.remote.likes;
        t.comments += v.remote.comments;
        histories.push(&v.history);
    }
    let old_enough = histories
        .iter()
        .any(|h| h.first().is_some_and(|s| s.t <= now - WEEK + DAY / 2));
    t.week = old_enough.then(|| ytstats::gained(&histories, now, WEEK));
    t
}

/// The public videos' views at the end of each day the stats were read.
pub fn over_time(videos: &[Linked]) -> Vec<(i64, u64)> {
    let histories: Vec<&[Sample]> = videos
        .iter()
        .filter(|v| v.public())
        .map(|v| v.history.as_slice())
        .collect();
    ytstats::total_by_day(&histories)
}

/// When the stats were last read (the newest snapshot), unix seconds.
pub fn last_read(videos: &[Linked]) -> Option<i64> {
    videos
        .iter()
        .map(|v| v.remote.fetched_at)
        .max()
        .filter(|t| *t > 0)
}

/// The library page's section: the channel's totals, views per series and
/// the views over time. Nothing when no video is linked.
pub fn library_section(ui: &mut Ui, scan: &LibraryScan, now: i64) -> Option<StatsAction> {
    // Per series: its episodes, then its shorts.
    let mut rows: Vec<(String, String, Vec<Linked>, Vec<Linked>)> = scan
        .series
        .iter()
        .map(|s| {
            let shorts = other_videos(scan.videos.iter().filter(|x| {
                x.video
                    .short
                    .as_ref()
                    .is_some_and(|sh| sh.series.as_deref() == Some(s.series.id.as_str()))
            }));
            (
                s.series.id.clone(),
                s.series.name.clone(),
                series_videos(s),
                shorts,
            )
        })
        .collect();
    let others = other_videos(scan.videos.iter().filter(|x| x.video.short.is_none()));
    let other_shorts = other_videos(
        scan.videos
            .iter()
            .filter(|x| x.video.short.as_ref().is_some_and(|sh| sh.series.is_none())),
    );
    if !others.is_empty() || !other_shorts.is_empty() {
        rows.push((String::new(), "Other videos".into(), others, other_shorts));
    }
    let all: Vec<Linked> = rows
        .iter()
        .flat_map(|r| r.2.iter().chain(&r.3).cloned())
        .collect();
    if all.is_empty() {
        return None;
    }
    let mut action = header(ui, "Channel", last_read(&all), now);
    let t = totals(&all, now);
    tiles(ui, &channel_tiles(&t));
    ui.add_space(theme::SP_12);

    let mut bars: Vec<Bar> = rows
        .iter()
        .filter_map(|(id, name, v, sh)| {
            let t = totals(v, now);
            let st = totals(sh, now);
            (t.public + st.public > 0).then(|| Bar {
                label: name.clone(),
                value: (t.views + st.views) as f64,
                shorts: st.views as f64,
                tip: series_tip(name, &t, &st),
                key: id.clone(),
            })
        })
        .collect();
    bars.sort_by(|a, b| b.value.total_cmp(&a.value));
    let points = over_time(&all);
    let w = ui.available_width();
    let two = w >= 760.0;
    let half = if two { (w - theme::SP_16) / 2.0 } else { w };
    ui.horizontal_top(|ui| {
        ui.vertical(|ui| {
            ui.set_width(half);
            chart_title(ui, "Views by series");
            split_legend(ui, &bars);
            if let Some(key) = bar_chart(ui, "Views by series", &bars, half)
                && !key.is_empty()
            {
                action = Some(StatsAction::OpenSeries(key));
            }
        });
        if two {
            ui.add_space(theme::SP_16);
            ui.vertical(|ui| {
                ui.set_width(half);
                chart_title(ui, "Channel views over time");
                line_chart(ui, "Channel views over time", &points, half);
            });
        }
    });
    if !two {
        ui.add_space(theme::SP_8);
        chart_title(ui, "Channel views over time");
        line_chart(ui, "Channel views over time", &points, w);
    }
    ui.add_space(theme::SP_16);
    action
}

/// The series page's section: its totals, views per episode, views a day
/// and its views over time. A note when no episode is linked.
pub fn series_section(
    ui: &mut Ui,
    entry: &SeriesEntry,
    shorts: &[&VideoEntry],
    now: i64,
) -> Option<StatsAction> {
    let episodes = series_videos(entry);
    let shorts = other_videos(shorts.iter().copied());
    let mut both = episodes.clone();
    both.extend(shorts.iter().cloned());
    if both.is_empty() {
        widgets::section_header(ui, "Stats");
        ui.add_space(theme::SP_6);
        ui.label(
            RichText::new(
                "No episode is linked to a YouTube video yet. Upload one, or link the \
                 published ones in the YouTube window, and its views show up here.",
            )
            .color(theme::TEXT_MUTED),
        );
        ui.add_space(theme::SP_16);
        return None;
    }
    let action = header(ui, "Stats", last_read(&both), now);
    let t = totals(&episodes, now);
    let mut cells = channel_tiles(&t);
    if t.public > 0 {
        cells.insert(2, ("Average per episode", group(t.views / t.public as u64)));
    }
    let st = totals(&shorts, now);
    if st.public > 0 {
        cells.push(("Shorts views", group(st.views)));
    }
    tiles(ui, &cells);
    ui.add_space(theme::SP_12);

    let public: Vec<&Linked> = episodes.iter().filter(|v| v.public()).collect();
    let w = ui.available_width();
    let two = w >= 760.0;
    let half = if two { (w - theme::SP_16) / 2.0 } else { w };
    let views: Vec<Bar> = public
        .iter()
        .map(|v| Bar {
            label: v.label.clone(),
            value: v.remote.views as f64,
            shorts: 0.0,
            tip: episode_tip(v, now),
            key: v.label.clone(),
        })
        .collect();
    let per_day: Vec<Bar> = public
        .iter()
        .map(|v| {
            let d = v.days_up(now);
            Bar {
                label: v.label.clone(),
                value: v.remote.views as f64 / d as f64,
                shorts: 0.0,
                tip: format!(
                    "{}\n{:.1} views a day over {}",
                    v.title,
                    v.remote.views as f64 / d as f64,
                    count(d as u64, "day")
                ),
                key: v.label.clone(),
            }
        })
        .collect();
    if views.is_empty() {
        ui.label(
            RichText::new("No episode is public yet: the charts start with the first one.")
                .color(theme::TEXT_MUTED),
        );
    } else {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(half);
                chart_title(ui, "Views per episode");
                column_chart(ui, "Views per episode", &views, half);
            });
            if two {
                ui.add_space(theme::SP_16);
                ui.vertical(|ui| {
                    ui.set_width(half);
                    chart_title(ui, "Views a day since it went public");
                    column_chart(ui, "Views a day since it went public", &per_day, half);
                });
            }
        });
        if !two {
            ui.add_space(theme::SP_8);
            chart_title(ui, "Views a day since it went public");
            column_chart(ui, "Views a day since it went public", &per_day, w);
        }
        ui.add_space(theme::SP_8);
        chart_title(ui, "Series views over time");
        line_chart(ui, "Series views over time", &over_time(&episodes), w);
    }
    ui.add_space(theme::SP_16);
    action
}

fn episode_tip(v: &Linked, now: i64) -> String {
    let mut s = format!(
        "{} {}\n{} · {} · {}",
        v.label,
        v.title,
        count(v.remote.views, "view"),
        count(v.remote.likes, "like"),
        count(v.remote.comments, "comment")
    );
    if let Some(day) = rfc3339_secs(&v.remote.published_at) {
        s.push_str(&format!(
            "\nPublic since {} ({} ago)",
            date(day),
            count(v.days_up(now) as u64, "day")
        ));
    }
    s
}

/// The section's header: its name, when the numbers were read, and the
/// button that reads them again.
fn header(ui: &mut Ui, name: &str, read: Option<i64>, now: i64) -> Option<StatsAction> {
    let mut out = None;
    ui.horizontal(|ui| {
        widgets::section_header(ui, name);
        if let Some(t) = read {
            ui.label(
                RichText::new(format!("· read from YouTube {}", ago(now - t)))
                    .text_style(theme::label_style())
                    .color(theme::TEXT_MUTED),
            );
        }
        if ui
            .small_button("Read again")
            .on_hover_text(
                "Read the linked videos' views, likes and comments from YouTube now \
                 (1 quota unit per 50 videos). Each reading is kept, so the lines over \
                 time grow a point a day.",
            )
            .clicked()
        {
            out = Some(StatsAction::Refresh);
        }
    });
    ui.add_space(theme::SP_6);
    out
}

fn channel_tiles(t: &Totals) -> Vec<(&'static str, String)> {
    let mut cells = vec![
        ("Views", group(t.views)),
        (
            "Last 7 days",
            t.week
                .map_or_else(|| "—".to_string(), |w| format!("+{}", group(w))),
        ),
        ("Likes", group(t.likes)),
        ("Comments", group(t.comments)),
        ("Public videos", group(t.public as u64)),
    ];
    for (label, n) in [
        ("Scheduled", t.scheduled),
        ("Private", t.private),
        ("Unlisted", t.unlisted),
    ] {
        if n > 0 {
            cells.push((label, group(n as u64)));
        }
    }
    cells
}

/// A row of stat tiles: label over value.
fn tiles(ui: &mut Ui, cells: &[(&str, String)]) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(theme::SP_8, theme::SP_8);
        for (label, value) in cells {
            egui::Frame::new()
                .fill(theme::SURFACE)
                .stroke(Stroke::new(1.0, theme::BORDER))
                .corner_radius(CornerRadius::same(theme::R_BUTTON))
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.set_min_width(110.0);
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new(*label)
                                .text_style(theme::label_style())
                                .color(theme::TEXT_MUTED),
                        );
                        ui.label(RichText::new(value).size(20.0).strong().color(theme::TEXT));
                    })
                    .response
                    .widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::Role::Label,
                            true,
                            format!("{label}: {value}"),
                        )
                    });
                });
        }
    });
}

fn chart_title(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).color(theme::TEXT));
    ui.add_space(theme::SP_4);
}

/// One mark: its axis label, value and tooltip; `key` comes back on click.
#[derive(Clone, Debug)]
pub struct Bar {
    pub label: String,
    /// The whole bar.
    pub value: f64,
    /// The part of `value` from shorts, drawn as a second segment at the
    /// tip in [`SHORTS_MARK`] (horizontal bars only).
    pub shorts: f64,
    pub tip: String,
    pub key: String,
}

/// The tooltip of a series' bar: its videos and shorts apart.
fn series_tip(name: &str, t: &Totals, st: &Totals) -> String {
    let mut tip = format!(
        "{name}\n{} · {}\nVideos: {} ({} public)",
        count(t.views + st.views, "view"),
        count(t.likes + st.likes, "like"),
        count(t.views, "view"),
        t.public
    );
    if st.public > 0 {
        tip.push_str(&format!(
            "\nShorts: {} ({} public)",
            count(st.views, "view"),
            st.public
        ));
    }
    tip
}

/// A key for the two segments, shown when any bar has shorts.
fn split_legend(ui: &mut Ui, bars: &[Bar]) {
    if !bars.iter().any(|b| b.shorts > 0.0) {
        return;
    }
    ui.horizontal(|ui| {
        for (name, color) in [("Videos", MARK), ("Shorts", SHORTS_MARK)] {
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().rect_filled(r, CornerRadius::same(2), color);
            ui.label(
                RichText::new(name)
                    .color(theme::TEXT_MUTED)
                    .size(theme::LABEL_PX),
            );
            ui.add_space(theme::SP_8);
        }
    });
    ui.add_space(theme::SP_4);
}

/// Clean axis steps (1, 2 or 5 times a power of ten) from 0 to at least
/// `max`, two to four steps.
pub fn ticks(max: f64) -> Vec<f64> {
    if max <= 0.0 || !max.is_finite() {
        return vec![0.0, 1.0];
    }
    let raw = max / 4.0;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw)
        .unwrap_or(10.0 * mag);
    let n = (max / step).ceil() as usize;
    (0..=n).map(|i| i as f64 * step).collect()
}

/// An axis value: in full under 10,000, compact on an axis that reaches it.
fn tick_text(v: f64, top: f64) -> String {
    if top >= 10_000.0 {
        vodsmith_media::ytlink::short_count(v.round() as u64)
    } else if v.fract().abs() > 1e-9 {
        format!("{v:.1}")
    } else {
        group(v as u64)
    }
}

/// The plot area right of the y axis and the y scale, gridlines drawn.
fn axes(ui: &Ui, rect: Rect, max: f64) -> (Rect, f64) {
    let ticks = ticks(max);
    let top = *ticks.last().unwrap_or(&1.0);
    let font = FontId::proportional(theme::LABEL_PX);
    let label_w = ticks
        .iter()
        .map(|t| {
            ui.fonts_mut(|f| {
                f.layout_no_wrap(tick_text(*t, top), font.clone(), theme::TEXT_MUTED)
                    .size()
                    .x
            })
        })
        .fold(0.0, f32::max);
    let plot = Rect::from_min_max(
        pos2(
            rect.left() + label_w + theme::SP_8,
            rect.top() + theme::SP_6,
        ),
        pos2(rect.right(), rect.bottom() - 18.0),
    );
    let p = ui.painter();
    for t in &ticks {
        let y = plot.bottom() - (*t / top) as f32 * plot.height();
        p.hline(plot.x_range(), y, Stroke::new(1.0, GRID));
        p.text(
            pos2(plot.left() - theme::SP_6, y),
            Align2::RIGHT_CENTER,
            tick_text(*t, top),
            font.clone(),
            theme::TEXT_MUTED,
        );
    }
    (plot, top)
}

/// Vertical columns, one per bar, from a shared baseline; the hovered one
/// lifts and shows its tooltip. Returns the key of a clicked column.
fn column_chart(ui: &mut Ui, id: &str, bars: &[Bar], width: f32) -> Option<String> {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, CHART_H), Sense::click());
    let max = bars.iter().map(|b| b.value).fold(0.0, f64::max);
    let (plot, top) = axes(ui, rect, max);
    let n = bars.len().max(1);
    let slot = plot.width() / n as f32;
    let w = (slot - 2.0).clamp(1.0, COLUMN_MAX_W);
    let hovered = resp
        .hover_pos()
        .filter(|p| plot.x_range().contains(p.x))
        .map(|p| (((p.x - plot.left()) / slot) as usize).min(n - 1));
    let font = FontId::proportional(theme::LABEL_PX);
    // Label every k-th column so they do not collide.
    let every = ((44.0 / slot).ceil() as usize).max(1);
    let p = ui.painter();
    for (i, b) in bars.iter().enumerate() {
        let cx = plot.left() + slot * (i as f32 + 0.5);
        let h = ((b.value / top) as f32 * plot.height()).max(if b.value > 0.0 { 2.0 } else { 0.0 });
        let r = Rect::from_min_max(
            pos2(cx - w / 2.0, plot.bottom() - h),
            pos2(cx + w / 2.0, plot.bottom()),
        );
        let fill = if hovered == Some(i) { MARK_HOVER } else { MARK };
        p.rect_filled(
            r,
            CornerRadius {
                nw: 4,
                ne: 4,
                sw: 0,
                se: 0,
            },
            fill,
        );
        if i % every == 0 || hovered == Some(i) {
            p.text(
                pos2(cx, plot.bottom() + 3.0),
                Align2::CENTER_TOP,
                &b.label,
                font.clone(),
                theme::TEXT_MUTED,
            );
        }
    }
    // The best one gets its value on the cap.
    if let Some((i, b)) = bars
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.value.total_cmp(&b.1.value))
        .filter(|(_, b)| b.value > 0.0)
    {
        let cx = plot.left() + slot * (i as f32 + 0.5);
        let y = plot.bottom() - (b.value / top) as f32 * plot.height();
        p.text(
            pos2(cx, y - 2.0),
            Align2::CENTER_BOTTOM,
            tick_text(b.value.round(), 0.0),
            font,
            theme::TEXT,
        );
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::Default);
    let text = bars
        .iter()
        .map(|b| format!("{}: {}", b.label, tick_text(b.value.round(), 0.0)))
        .collect::<Vec<_>>()
        .join(", ");
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Image, true, format!("{id}: {text}"))
    });
    let clicked = resp.clicked();
    if let Some(i) = hovered {
        resp.on_hover_ui_at_pointer(|ui| {
            ui.label(&bars[i].tip);
        });
        if clicked {
            return Some(bars[i].key.clone());
        }
    }
    None
}

/// Horizontal bars with the name left and the value at the tip; a clicked
/// bar returns its key.
fn bar_chart(ui: &mut Ui, id: &str, bars: &[Bar], width: f32) -> Option<String> {
    let row_h = 22.0;
    let height = (bars.len() as f32 * row_h).max(row_h);
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    let font = FontId::proportional(theme::LABEL_PX + 1.0);
    let label_w = bars
        .iter()
        .map(|b| {
            ui.fonts_mut(|f| {
                f.layout_no_wrap(b.label.clone(), font.clone(), theme::TEXT)
                    .size()
                    .x
            })
        })
        .fold(0.0, f32::max)
        .min(width * 0.4);
    let max = bars.iter().map(|b| b.value).fold(0.0, f64::max).max(1.0);
    let value_w = 56.0;
    let left = rect.left() + label_w + theme::SP_8;
    let span = (rect.right() - value_w - left).max(10.0);
    let hovered = resp
        .hover_pos()
        .map(|p| ((p.y - rect.top()) / row_h) as usize)
        .filter(|i| *i < bars.len());
    let p = ui.painter();
    for (i, b) in bars.iter().enumerate() {
        let y = rect.top() + row_h * (i as f32 + 0.5);
        let galley =
            ui.fonts_mut(|f| f.layout(b.label.clone(), font.clone(), theme::TEXT, label_w));
        p.galley(
            pos2(rect.left(), y - galley.size().y / 2.0),
            galley,
            theme::TEXT,
        );
        let len = ((b.value / max) as f32 * span).max(if b.value > 0.0 { 2.0 } else { 0.0 });
        let r = Rect::from_min_size(pos2(left, y - 7.0), vec2(len, 14.0));
        let hot = hovered == Some(i);
        let tip_round = CornerRadius {
            nw: 0,
            sw: 0,
            ne: 4,
            se: 4,
        };
        let short_len = if b.value > 0.0 {
            (b.shorts.clamp(0.0, b.value) / b.value) as f32 * len
        } else {
            0.0
        };
        if short_len <= 0.0 {
            p.rect_filled(r, tip_round, if hot { MARK_HOVER } else { MARK });
        } else {
            // Videos from the baseline, a 2px gap, then the shorts at the tip;
            // a sliver of shorts still shows.
            let short_len = short_len.max(3.0).min(len);
            let split = r.right() - short_len;
            if split - 2.0 > r.left() {
                p.rect_filled(
                    Rect::from_min_max(r.min, pos2(split - 2.0, r.bottom())),
                    CornerRadius::ZERO,
                    if hot { MARK_HOVER } else { MARK },
                );
            }
            p.rect_filled(
                Rect::from_min_max(pos2(split, r.top()), r.max),
                tip_round,
                if hot { SHORTS_HOVER } else { SHORTS_MARK },
            );
        }
        p.text(
            pos2(r.right() + theme::SP_6, y),
            Align2::LEFT_CENTER,
            tick_text(b.value, 0.0),
            font.clone(),
            theme::TEXT_MUTED,
        );
    }
    let text = bars
        .iter()
        .map(|b| {
            if b.shorts > 0.0 {
                format!(
                    "{}: {} ({} from shorts)",
                    b.label,
                    tick_text(b.value, 0.0),
                    tick_text(b.shorts, 0.0)
                )
            } else {
                format!("{}: {}", b.label, tick_text(b.value, 0.0))
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Image, true, format!("{id}: {text}"))
    });
    let clicked = resp.clicked();
    if let Some(i) = hovered {
        resp.on_hover_ui_at_pointer(|ui| {
            ui.label(&bars[i].tip);
        });
        if clicked {
            return Some(bars[i].key.clone());
        }
    }
    None
}

/// The total over time: a 2 px line with a light wash under it, a dot and
/// the value at the end, and a crosshair that snaps to the nearest day.
fn line_chart(ui: &mut Ui, id: &str, points: &[(i64, u64)], width: f32) {
    if points.len() < 2 {
        let note = match points.first() {
            Some((_, v)) => format!(
                "{} so far. The line grows a point each day VODsmith reads the numbers \
                 from YouTube (the YouTube window and \"Read again\" do).",
                count(*v, "view")
            ),
            None => "No public video yet.".to_string(),
        };
        ui.label(RichText::new(note).color(theme::TEXT_MUTED));
        return;
    }
    let (rect, resp) = ui.allocate_exact_size(vec2(width, CHART_H), Sense::hover());
    let max = points.iter().map(|p| p.1).max().unwrap_or(0) as f64;
    let (plot, top) = axes(ui, rect, max);
    let (t0, t1) = (points[0].0, points[points.len() - 1].0);
    let span = (t1 - t0).max(1) as f32;
    let at = |(t, v): (i64, u64)| -> Pos2 {
        pos2(
            plot.left() + (t - t0) as f32 / span * plot.width(),
            plot.bottom() - (v as f64 / top) as f32 * plot.height(),
        )
    };
    let pts: Vec<Pos2> = points.iter().map(|p| at(*p)).collect();
    let p = ui.painter();
    // The wash: a quad per segment down to the baseline.
    let wash = MARK.gamma_multiply(0.10);
    let mut mesh = Mesh::default();
    for w in pts.windows(2) {
        let i = mesh.vertices.len() as u32;
        mesh.colored_vertex(w[0], wash);
        mesh.colored_vertex(w[1], wash);
        mesh.colored_vertex(pos2(w[1].x, plot.bottom()), wash);
        mesh.colored_vertex(pos2(w[0].x, plot.bottom()), wash);
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i, i + 2, i + 3);
    }
    p.add(Shape::mesh(mesh));
    p.add(Shape::line(pts.clone(), Stroke::new(2.0, MARK)));
    let font = FontId::proportional(theme::LABEL_PX);
    let end = *pts.last().unwrap();
    p.circle(end, 4.0, MARK, Stroke::new(2.0, theme::BG));
    p.text(
        end + vec2(-6.0, -8.0),
        Align2::RIGHT_BOTTOM,
        group(points[points.len() - 1].1),
        font.clone(),
        theme::TEXT,
    );
    p.text(
        pos2(plot.left(), plot.bottom() + 3.0),
        Align2::LEFT_TOP,
        date(t0),
        font.clone(),
        theme::TEXT_MUTED,
    );
    p.text(
        pos2(plot.right(), plot.bottom() + 3.0),
        Align2::RIGHT_TOP,
        date(t1),
        font,
        theme::TEXT_MUTED,
    );
    let text = points
        .iter()
        .map(|(t, v)| format!("{}: {}", date(*t), group(*v)))
        .collect::<Vec<_>>()
        .join(", ");
    resp.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Image, true, format!("{id}: {text}"))
    });
    if let Some(hp) = resp.hover_pos() {
        let (i, pt) = pts
            .iter()
            .enumerate()
            .min_by(|a, b| (a.1.x - hp.x).abs().total_cmp(&(b.1.x - hp.x).abs()))
            .map(|(i, p)| (i, *p))
            .unwrap();
        let p = ui.painter();
        p.vline(pt.x, plot.y_range(), Stroke::new(1.0, theme::TEXT_MUTED));
        p.circle(pt, 4.0, MARK, Stroke::new(2.0, theme::BG));
        let (t, v) = points[i];
        resp.on_hover_ui_at_pointer(|ui| {
            ui.label(RichText::new(group(v)).strong().color(theme::TEXT));
            ui.label(
                RichText::new(format!("views by the end of {}", date(t))).color(theme::TEXT_MUTED),
            );
        });
    }
}

/// `1,234,567`.
pub fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `1 view`, `2,345 views`.
fn count(n: u64, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{} {what}s", group(n))
    }
}

/// `Nov 17, 2026`.
pub fn date(t: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let d = civil_from_days(t.div_euclid(DAY));
    format!("{} {}, {}", MONTHS[(d.month - 1) as usize], d.day, d.year)
}

/// `just now`, `3 h ago`, `2 days ago`.
fn ago(secs: i64) -> String {
    match secs.max(0) {
        0..120 => "just now".into(),
        s @ 120..3600 => format!("{} min ago", s / 60),
        s @ 3600..DAY => format!("{} h ago", s / 3600),
        s => count((s / DAY) as u64, "day") + " ago",
    }
}

/// Unix seconds of an RFC 3339 time like `2026-11-17T02:28:13Z` (UTC only,
/// as YouTube sends them).
pub fn rfc3339_secs(s: &str) -> Option<i64> {
    let (d, t) = s.split_once('T')?;
    let mut d = d.split('-').map(str::parse::<i64>);
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let t = t.trim_end_matches('Z');
    let t = t.split(['.', '+']).next()?;
    let mut t = t.split(':').map(str::parse::<i64>);
    let (h, mi, sec) = (t.next()?.ok()?, t.next()?.ok()?, t.next()?.ok()?);
    let days = days_from_civil(Day {
        year: y as i32,
        month: m as u32,
        day: day as u32,
    });
    Some(days * DAY + h * 3600 + mi * 60 + sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linked(views: u64, privacy: &str, history: Vec<Sample>) -> Linked {
        Linked {
            label: "#1".into(),
            title: "T".into(),
            remote: RemoteVideo {
                views,
                likes: views / 10,
                comments: 1,
                privacy: privacy.into(),
                fetched_at: history.last().map_or(0, |s| s.t),
                ..RemoteVideo::default()
            },
            history,
        }
    }

    fn s(t: i64, views: u64) -> Sample {
        Sample {
            t,
            views,
            ..Sample::default()
        }
    }

    #[test]
    fn totals_count_public_videos_and_the_last_week_once_old_enough() {
        let now = 20 * DAY;
        let a = linked(100, "public", vec![s(10 * DAY, 40), s(now, 100)]);
        let b = linked(50, "public", vec![s(now, 50)]);
        let p = linked(7, "private", vec![s(now, 7)]);
        let mut sch = linked(3, "private", vec![s(now, 3)]);
        sch.remote.publish_at = Some("2026-12-10T16:00:00Z".into());
        let u = linked(2, "unlisted", vec![s(now, 2)]);
        let t = totals(&[a.clone(), b.clone(), p, sch, u], now);
        assert_eq!((t.views, t.likes, t.comments), (150, 15, 2));
        assert_eq!((t.public, t.scheduled, t.private, t.unlisted), (2, 1, 1, 1));
        let labels: Vec<_> = channel_tiles(&t).into_iter().map(|(l, _)| l).collect();
        assert!(
            labels.ends_with(&["Scheduled", "Private", "Unlisted"]),
            "{labels:?}"
        );
        assert_eq!(t.week, Some(60), "a gained 60; b has one reading");
        let t = totals(&[b], now);
        assert_eq!(t.week, None, "no reading a week old yet");
    }

    #[test]
    fn numbers_dates_and_ticks_read_cleanly() {
        assert_eq!(group(0), "0");
        assert_eq!(group(1234567), "1,234,567");
        assert_eq!(count(1, "view"), "1 view");
        assert_eq!(rfc3339_secs("1970-01-02T00:00:10Z"), Some(DAY + 10));
        assert_eq!(
            rfc3339_secs("2026-11-17T02:28:13.5Z").map(date),
            Some("Nov 17, 2026".into())
        );
        assert_eq!(rfc3339_secs(""), None);
        assert_eq!(ticks(950.0), vec![0.0, 500.0, 1000.0]);
        assert_eq!(ticks(1500.0), vec![0.0, 500.0, 1000.0, 1500.0]);
        assert_eq!(ticks(0.0), vec![0.0, 1.0]);
        assert_eq!(ago(30), "just now");
        assert_eq!(ago(3 * 3600 + 5), "3 h ago");
        assert_eq!(ago(2 * DAY), "2 days ago");
    }
}
