//! A small calendar for picking a day (the episode's release date): a
//! "Pick…" button opening a month grid, Monday first, with the previous and
//! next month, Today and Clear. Plain civil-date arithmetic, no time zone
//! crate: "today" is the UTC day.

use egui::{RichText, Ui};

use super::{theme, widgets};

/// A calendar day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl Day {
    /// `YYYY-MM-DD`.
    pub fn iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    /// The day at the start of `s` (`YYYY-MM-DD`, maybe followed by a time).
    pub fn parse(s: &str) -> Option<Day> {
        let s = s.trim();
        let (y, m, d) = (s.get(..4)?, s.get(5..7)?, s.get(8..10)?);
        if s.get(4..5)? != "-" || s.get(7..8)? != "-" {
            return None;
        }
        let day = Day {
            year: y.parse().ok()?,
            month: m.parse().ok()?,
            day: d.parse().ok()?,
        };
        ((1..=12).contains(&day.month)
            && (1..=days_in_month(day.year, day.month)).contains(&day.day))
        .then_some(day)
    }
}

fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

pub fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's `days_from_civil`).
pub fn days_from_civil(d: Day) -> i64 {
    let y = i64::from(d.year) - i64::from(d.month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(d.month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d.day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The day `z` days after 1970-01-01.
pub fn civil_from_days(z: i64) -> Day {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
    Day { year, month, day }
}

/// 0 for Monday ... 6 for Sunday.
pub fn weekday(d: Day) -> u32 {
    // 1970-01-01 was a Thursday.
    (days_from_civil(d) + 3).rem_euclid(7) as u32
}

/// Today (UTC).
pub fn today() -> Day {
    civil_from_days(vodsmith_core::time::unix_secs_i64().div_euclid(86_400))
}

/// The month after `(y, m)` by `delta` months.
fn shift_month(y: i32, m: u32, delta: i32) -> (i32, u32) {
    let i = y * 12 + m as i32 - 1 + delta;
    (i.div_euclid(12), i.rem_euclid(12) as u32 + 1)
}

/// What the picker did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picked {
    Day(Day),
    Clear,
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// A "Pick…" button that opens the calendar on `current`'s month (else this
/// month); the day clicked, or Clear.
pub fn button(ui: &mut Ui, id: &str, current: Option<Day>) -> Option<Picked> {
    let mut out = None;
    let shown_id = egui::Id::unique(id).with("shown_month");
    let r = ui.menu_button("Pick\u{2026}", |ui| {
        let now = today();
        let (mut y, mut m) = ui
            .data(|d| d.get_temp::<(i32, u32)>(shown_id))
            .unwrap_or_else(|| current.map_or((now.year, now.month), |c| (c.year, c.month)));
        ui.horizontal(|ui| {
            if widgets::button(ui, "\u{2039}")
                .on_hover_text("Previous month")
                .clicked()
            {
                (y, m) = shift_month(y, m, -1);
            }
            ui.label(RichText::new(format!("{} {y}", MONTHS[m as usize - 1])).strong());
            if widgets::button(ui, "\u{203a}")
                .on_hover_text("Next month")
                .clicked()
            {
                (y, m) = shift_month(y, m, 1);
            }
        });
        egui::Grid::new((id, "days"))
            .spacing([2.0, 2.0])
            .show(ui, |ui| {
                for name in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"] {
                    ui.label(RichText::new(name).color(theme::TEXT_MUTED));
                }
                ui.end_row();
                let first = weekday(Day {
                    year: y,
                    month: m,
                    day: 1,
                });
                for _ in 0..first {
                    ui.label("");
                }
                for d in 1..=days_in_month(y, m) {
                    let day = Day {
                        year: y,
                        month: m,
                        day: d,
                    };
                    let mut text = RichText::new(format!("{d:>2}"));
                    if day == now {
                        text = text.strong();
                    }
                    let b = egui::Button::selectable(current == Some(day), text)
                        .min_size(egui::vec2(28.0, 22.0));
                    let r = ui.add(b);
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::Role::Button, true, day.iso())
                    });
                    if r.clicked() {
                        out = Some(Picked::Day(day));
                    }
                    if (first + d).is_multiple_of(7) {
                        ui.end_row();
                    }
                }
            });
        ui.horizontal(|ui| {
            if widgets::button(ui, "Today").clicked() {
                out = Some(Picked::Day(now));
            }
            if current.is_some() && widgets::button(ui, "Clear").clicked() {
                out = Some(Picked::Clear);
            }
        });
        ui.data_mut(|d| d.insert_temp(shown_id, (y, m)));
        if out.is_some() {
            ui.close();
        }
    });
    if r.inner.is_none() {
        // Closed: open on the date's own month next time.
        ui.data_mut(|d| d.remove::<(i32, u32)>(shown_id));
    }
    out
}

/// The release date text after picking `day` in `current`: the day, with the
/// time `current` had (`YYYY-MM-DD HH:MM`) kept.
pub fn with_day(current: &str, day: Day) -> String {
    match current
        .trim()
        .get(10..)
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        Some(time) if Day::parse(current).is_some() => format!("{} {time}", day.iso()),
        _ => day.iso(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(year: i32, month: u32, day: u32) -> Day {
        Day { year, month, day }
    }

    #[test]
    fn calendar_maths() {
        assert_eq!(weekday(d(1970, 1, 1)), 3, "a Thursday");
        assert_eq!(weekday(d(2026, 10, 28)), 2, "a Wednesday");
        assert_eq!(weekday(d(2000, 2, 29)), 1, "a Tuesday");
        assert_eq!(days_in_month(2028, 2), 29);
        assert_eq!(days_in_month(2100, 2), 28);
        for day in [
            d(1970, 1, 1),
            d(2026, 12, 31),
            d(2000, 2, 29),
            d(1969, 7, 20),
        ] {
            assert_eq!(civil_from_days(days_from_civil(day)), day);
        }
        assert_eq!(shift_month(2026, 1, -1), (2025, 12));
        assert_eq!(shift_month(2026, 12, 1), (2027, 1));
    }

    #[test]
    fn parsing_and_keeping_the_time() {
        assert_eq!(Day::parse("2026-10-29"), Some(d(2026, 10, 29)));
        assert_eq!(Day::parse("2026-10-29 18:00"), Some(d(2026, 10, 29)));
        assert_eq!(Day::parse("2026-02-30"), None);
        assert_eq!(Day::parse("soon"), None);
        assert_eq!(with_day("", d(2026, 11, 2)), "2026-11-02");
        assert_eq!(
            with_day("2026-10-29 18:00", d(2026, 11, 2)),
            "2026-11-02 18:00"
        );
        assert_eq!(with_day("2026-10-29", d(2026, 11, 2)), "2026-11-02");
    }
}
