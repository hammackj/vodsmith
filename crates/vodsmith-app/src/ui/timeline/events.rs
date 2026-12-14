//! Game log lane: event data on the timeline, row stacking, the lane
//! painter and hit testing. Fights are spans (bars with a label), the rest are
//! ticks with a distinct shape each, so kinds never rely on color alone.

use std::sync::Arc;

use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Shape, Stroke, pos2, vec2};
use vodsmith_core::model::LogId;
use vodsmith_core::time::Ns;
use vodsmith_media::gamelog::GameEventKind;

use super::geometry::{LaneLayout, TimelineView};
use crate::ui::theme;

/// Spans that overlap stack in at most this many rows.
pub const MAX_ROWS: u8 = 2;
/// A tick counts as "current" for the preview badge this long after it.
pub const BADGE_TICK_NS: i64 = 3_000_000_000;
const TICK_R: f32 = 4.5;
const SPAN_TOP: f32 = 3.0;
const SPAN_BAND_H: f32 = 12.0;
const TICK_Y: f32 = 23.0;

/// Identifies an event across offset changes and remaps: the log and a hash
/// of its first raw line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EventKey(pub LogId, pub u64);

/// A game event on the timeline.
#[derive(Clone, Debug, PartialEq)]
pub struct TlEvent {
    pub key: EventKey,
    pub kind: GameEventKind,
    pub start: Ns,
    /// Spans only.
    pub end: Option<Ns>,
    pub label: String,
    pub raw: String,
    /// Stacking row for spans.
    pub row: u8,
}

impl TlEvent {
    pub fn is_span(&self) -> bool {
        self.end.is_some_and(|e| e > self.start)
    }

    pub fn end_or_start(&self) -> Ns {
        self.end.unwrap_or(self.start)
    }
}

pub fn kind_word(kind: &GameEventKind) -> &str {
    match kind {
        GameEventKind::Fight => "Fight",
        GameEventKind::Death => "Death",
        GameEventKind::LevelUp => "Level up",
        GameEventKind::Loot => "Loot",
        GameEventKind::Zone => "Zone",
        GameEventKind::Custom(s) => s,
    }
}

pub fn kind_color(kind: &GameEventKind) -> Color32 {
    match kind {
        GameEventKind::Fight => theme::EV_FIGHT,
        GameEventKind::Death => theme::EV_DEATH,
        GameEventKind::LevelUp => theme::EV_LEVEL,
        GameEventKind::Loot => theme::EV_LOOT,
        GameEventKind::Zone | GameEventKind::Custom(_) => theme::TEXT_MUTED,
    }
}

/// All events of the open project in timeline time, sorted by start.
#[derive(Debug, Default, PartialEq)]
pub struct EventSet {
    pub list: Vec<TlEvent>,
    /// Sorted starts (navigation targets).
    pub starts: Vec<Ns>,
    /// Sorted starts and span ends (snap targets).
    pub bounds: Arc<[Ns]>,
    /// Rows in use (1 or 2).
    pub rows: u8,
    max_span: Ns,
}

impl EventSet {
    /// Sorts `list`, stacks overlapping spans and builds the lookup tables.
    pub fn new(mut list: Vec<TlEvent>) -> EventSet {
        list.sort_by_key(|e| (e.start, e.key.1));
        let rows = assign_rows(&mut list);
        let starts = list.iter().map(|e| e.start).collect();
        let mut bounds: Vec<Ns> = list
            .iter()
            .flat_map(|e| [Some(e.start), e.end.filter(|_| e.is_span())])
            .flatten()
            .collect();
        bounds.sort();
        bounds.dedup();
        let max_span = list
            .iter()
            .map(|e| e.end_or_start() - e.start)
            .max()
            .unwrap_or(Ns::ZERO);
        EventSet {
            list,
            starts,
            bounds: bounds.into(),
            rows,
            max_span,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn get(&self, key: EventKey) -> Option<&TlEvent> {
        self.list.iter().find(|e| e.key == key)
    }

    /// The event shown in the preview badge at `pos`: the latest event that
    /// starts at or before it and either still runs or just happened.
    pub fn current(&self, pos: Ns) -> Option<&TlEvent> {
        let n = self.list.partition_point(|e| e.start <= pos);
        self.list[..n]
            .iter()
            .rev()
            .take(64)
            .find(|e| pos <= e.end_or_start() || pos.0 - e.start.0 < BADGE_TICK_NS)
    }

    /// Events that may touch `from..=to`.
    fn visible(&self, from: Ns, to: Ns) -> &[TlEvent] {
        let lo = self
            .list
            .partition_point(|e| e.start < from - self.max_span);
        let hi = self.list.partition_point(|e| e.start <= to);
        &self.list[lo..hi.max(lo)]
    }
}

/// Greedy row assignment for spans (ticks stay in row 0). Overflow beyond
/// [`MAX_ROWS`] shares the last row. Returns the number of rows in use.
fn assign_rows(list: &mut [TlEvent]) -> u8 {
    let mut ends: Vec<Ns> = Vec::new();
    for e in list.iter_mut().filter(|e| e.is_span()) {
        let end = e.end_or_start();
        let row = match ends.iter().position(|&x| x <= e.start) {
            Some(r) => r,
            None if ends.len() < MAX_ROWS as usize => {
                ends.push(Ns::ZERO);
                ends.len() - 1
            }
            None => ends.len() - 1,
        };
        ends[row] = ends[row].max(end);
        e.row = row as u8;
    }
    ends.len().max(1) as u8
}

fn span_rect(
    view: &TimelineView,
    set: &EventSet,
    e: &TlEvent,
    origin: Pos2,
    lane: &LaneLayout,
) -> Rect {
    let x0 = origin.x + view.x_for(e.start);
    let x1 = origin.x + view.x_for(e.end_or_start());
    let h = SPAN_BAND_H / f32::from(set.rows);
    let y = origin.y + lane.top + SPAN_TOP + f32::from(e.row) * h;
    Rect::from_min_max(pos2(x0, y), pos2(x1.max(x0 + 2.0), y + h - 1.0))
}

fn tick_center(view: &TimelineView, e: &TlEvent, origin: Pos2, lane: &LaneLayout) -> Pos2 {
    pos2(origin.x + view.x_for(e.start), origin.y + lane.top + TICK_Y)
}

/// The screen rectangle that hovers/clicks on `e`.
pub fn hit_rect(
    view: &TimelineView,
    set: &EventSet,
    e: &TlEvent,
    origin: Pos2,
    lane: &LaneLayout,
) -> Rect {
    if e.is_span() {
        span_rect(view, set, e, origin, lane)
    } else {
        Rect::from_center_size(
            tick_center(view, e, origin, lane),
            vec2(TICK_R * 2.4, TICK_R * 2.4),
        )
    }
}

/// Events that may be visible in the lane, for drawing and interaction.
pub fn visible<'a>(set: &'a EventSet, view: &TimelineView) -> &'a [TlEvent] {
    let r = view.visible_range();
    set.visible(r.start, r.end)
}

/// Draws the tick shape for `kind` at `c`.
fn tick_shape(painter: &Painter, kind: &GameEventKind, c: Pos2, color: Color32, selected: bool) {
    let outline = Stroke::new(1.0, theme::BG);
    let r = TICK_R;
    match kind {
        GameEventKind::LevelUp => {
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(c.x, c.y - r - 1.0),
                    pos2(c.x - r - 1.0, c.y + r),
                    pos2(c.x + r + 1.0, c.y + r),
                ],
                color,
                outline,
            ));
        }
        GameEventKind::Loot => {
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(c.x, c.y - r - 1.0),
                    pos2(c.x + r + 1.0, c.y),
                    pos2(c.x, c.y + r + 1.0),
                    pos2(c.x - r - 1.0, c.y),
                ],
                color,
                outline,
            ));
        }
        GameEventKind::Death => {
            let s = Stroke::new(2.5, color);
            painter.line_segment([c + vec2(-r, -r), c + vec2(r, r)], s);
            painter.line_segment([c + vec2(-r, r), c + vec2(r, -r)], s);
        }
        GameEventKind::Zone => {
            painter.rect(
                Rect::from_center_size(c, vec2(r * 1.8, r * 1.8)),
                1,
                color,
                outline,
                egui::StrokeKind::Outside,
            );
        }
        _ => {
            painter.circle(c, r, color, outline);
        }
    }
    if selected {
        painter.circle_stroke(c, r + 4.0, Stroke::new(1.5, theme::TEXT));
    }
}

/// Paints the lane. `body` is the clipped canvas painter, `origin` the canvas
/// origin.
pub fn draw(
    body: &Painter,
    view: &TimelineView,
    set: &EventSet,
    selected: Option<EventKey>,
    origin: Pos2,
    lane: &LaneLayout,
) {
    let evs = visible(set, view);
    for e in evs.iter().filter(|e| e.is_span()) {
        let r = span_rect(view, set, e, origin, lane);
        if r.max.x < origin.x + view.header_w || r.min.x > origin.x + view.width {
            continue;
        }
        let color = kind_color(&e.kind);
        let sel = selected == Some(e.key);
        body.rect(
            r,
            2,
            color.gamma_multiply(0.45),
            Stroke::new(
                if sel { 2.0 } else { 1.0 },
                if sel { theme::TEXT } else { color },
            ),
            egui::StrokeKind::Inside,
        );
        if r.width() > 46.0 && r.height() >= 10.0 {
            body.with_clip_rect(r.shrink(1.0)).text(
                r.left_center() + vec2(4.0, 0.0),
                Align2::LEFT_CENTER,
                &e.label,
                FontId::proportional(9.0),
                theme::TEXT,
            );
        }
    }
    let ticks: Vec<&TlEvent> = evs.iter().filter(|e| !e.is_span()).collect();
    for (i, e) in ticks.iter().enumerate() {
        let c = tick_center(view, e, origin, lane);
        if c.x < origin.x + view.header_w - TICK_R || c.x > origin.x + view.width + TICK_R {
            continue;
        }
        tick_shape(
            body,
            &e.kind,
            c,
            kind_color(&e.kind),
            selected == Some(e.key),
        );
        // A word next to the tick when the next one leaves room for it.
        let room = ticks
            .get(i + 1)
            .map_or(f32::MAX, |n| tick_center(view, n, origin, lane).x - c.x);
        if room > 70.0 {
            body.text(
                c + vec2(TICK_R + 4.0, 0.0),
                Align2::LEFT_CENTER,
                kind_word(&e.kind),
                FontId::proportional(9.0),
                theme::TEXT_MUTED,
            );
        }
    }
}

/// Tooltip text: kind, label, time, the raw log line.
pub fn tooltip(e: &TlEvent, fps: vodsmith_core::time::FrameRate) -> String {
    format!(
        "{}: {}\nat {}\n{}",
        kind_word(&e.kind),
        e.label,
        e.start.to_timecode(fps),
        e.raw
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::secs;

    fn ev(n: u64, kind: GameEventKind, start: i64, end: Option<i64>) -> TlEvent {
        TlEvent {
            key: EventKey(LogId(1), n),
            kind,
            start: secs(start),
            end: end.map(secs),
            label: format!("e{n}"),
            raw: String::new(),
            row: 0,
        }
    }

    fn row_of(set: &EventSet, n: u64) -> u8 {
        set.list.iter().find(|e| e.key.1 == n).unwrap().row
    }

    #[test]
    fn overlapping_spans_stack_and_disjoint_ones_share_a_row() {
        let set = EventSet::new(vec![
            ev(1, GameEventKind::Fight, 0, Some(10)),
            ev(2, GameEventKind::Fight, 5, Some(15)),
            ev(3, GameEventKind::Fight, 12, Some(20)),
            ev(4, GameEventKind::Loot, 6, None),
        ]);
        assert_eq!(row_of(&set, 1), 0);
        assert_eq!(row_of(&set, 2), 1);
        assert_eq!(row_of(&set, 3), 0);
        assert_eq!(row_of(&set, 4), 0);
        assert_eq!(set.rows, 2);
    }

    #[test]
    fn a_third_overlapping_span_shares_the_last_row() {
        let set = EventSet::new(vec![
            ev(1, GameEventKind::Fight, 0, Some(10)),
            ev(2, GameEventKind::Fight, 1, Some(10)),
            ev(3, GameEventKind::Fight, 2, Some(10)),
        ]);
        assert_eq!(row_of(&set, 3), MAX_ROWS - 1);
    }

    #[test]
    fn bounds_and_starts_are_sorted() {
        let set = EventSet::new(vec![
            ev(1, GameEventKind::Fight, 10, Some(20)),
            ev(2, GameEventKind::Death, 5, None),
        ]);
        assert_eq!(set.starts, [secs(5), secs(10)]);
        assert_eq!(&*set.bounds, [secs(5), secs(10), secs(20)]);
    }

    #[test]
    fn current_event_is_the_running_span_or_a_recent_tick() {
        let set = EventSet::new(vec![
            ev(1, GameEventKind::Fight, 10, Some(20)),
            ev(2, GameEventKind::Loot, 21, None),
        ]);
        assert!(set.current(secs(5)).is_none());
        assert_eq!(set.current(secs(15)).unwrap().key.1, 1);
        assert_eq!(set.current(secs(22)).unwrap().key.1, 2);
        assert!(set.current(secs(30)).is_none());
    }
}
