//! Game log import: the [`LogParser`] trait, [`GameEvent`]
//! and the log line timestamp.
//!
//! The only parser so far is the adapter over Norrlog's `norrlog-core` for
//! EverQuest and EverQuest Legends (module `eqlogs`, behind the off-by-default
//! `eq-logs` feature); this module is only the generic contract they implement, so
//! another game's parser fits the same shape.

use serde::{Deserialize, Serialize};

use crate::error::{MediaError, Result};

/// Wall-clock time from a log line, in whole seconds since 1970-01-01 treating
/// the timestamp as UTC (logs carry no zone). Mapping to source time is a
/// later ticket's job (needs a recording start anchor).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct LogTime(pub i64);

impl LogTime {
    pub fn secs(self) -> i64 {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GameEventKind {
    Fight,
    Death,
    LevelUp,
    Loot,
    Zone,
    Custom(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameEvent {
    pub kind: GameEventKind,
    pub start: LogTime,
    /// Last line of a span (fights); `None` for instants.
    pub end: Option<LogTime>,
    pub label: String,
    /// The first raw log line the event came from.
    pub raw: String,
}

/// What `parse_line` yields; the ticket's `RawEvent` is the same type.
pub type RawEvent = GameEvent;

pub trait LogParser {
    fn id(&self) -> &str;
    /// Feeds one line. Returns a completed event, if any: instants as soon as
    /// they are seen, a fight once a later line shows it has ended. At most
    /// one event is returned per call; extras are held until the next call or
    /// `finish`. Events are not in start order: sort by `start` if needed.
    fn parse_line(&mut self, line: &str) -> Option<RawEvent>;
    /// Flushes everything still held or open (call after the last line).
    fn finish(&mut self) -> Vec<RawEvent>;
}

/// Parses a whole log text and returns events sorted by start time.
pub fn parse_text(parser: &mut dyn LogParser, text: &str) -> Vec<GameEvent> {
    let mut out: Vec<GameEvent> = text.lines().filter_map(|l| parser.parse_line(l)).collect();
    out.extend(parser.finish());
    out.sort_by_key(|e| e.start);
    out
}

/// Parses a log file (lossy UTF-8: EQ logs are Windows-1252 in practice).
pub fn parse_file(parser: &mut dyn LogParser, path: &std::path::Path) -> Result<Vec<GameEvent>> {
    let bytes = std::fs::read(path).map_err(|e| MediaError::io(path, e))?;
    Ok(parse_text(parser, &String::from_utf8_lossy(&bytes)))
}

// ---------------------------------------------------------------- timestamps

fn month(s: &str) -> Option<i64> {
    const M: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    M.iter().position(|m| *m == s).map(|i| i as i64 + 1)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Hinnant's algorithm).
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Splits `[Wed Oct 22 21:14:03 2026] message` into time and message.
pub fn split_line(line: &str) -> Option<(LogTime, &str)> {
    let rest = line.strip_prefix('[')?;
    let (stamp, msg) = rest.split_once(']')?;
    let mut it = stamp.split_whitespace();
    let (_dow, mon, day, hms, year) = (it.next()?, it.next()?, it.next()?, it.next()?, it.next()?);
    if it.next().is_some() {
        return None;
    }
    let mut t = hms.split(':');
    let (h, mi, s): (i64, i64, i64) = (
        t.next()?.parse().ok()?,
        t.next()?.parse().ok()?,
        t.next()?.parse().ok()?,
    );
    let (day, year): (i64, i64) = (day.parse().ok()?, year.parse().ok()?);
    let days = days_from_civil(year, month(mon)?, day);
    Some((
        LogTime(days * 86_400 + h * 3600 + mi * 60 + s),
        msg.strip_prefix(' ').unwrap_or(msg),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_parsing() {
        let (t, m) = split_line("[Thu Jan 01 00:00:00 1970] hello").unwrap();
        assert_eq!((t, m), (LogTime(0), "hello"));
        let (a, _) = split_line("[Wed Oct 22 21:14:03 2026] x").unwrap();
        let (b, _) = split_line("[Wed Oct 22 21:14:05 2026] x").unwrap();
        assert_eq!(b.0 - a.0, 2);
        // 2026-10-22 is topic_days() days after the epoch.
        assert_eq!(a.0, topic_days() * 86_400 + 21 * 3600 + 14 * 60 + 3);
        // Leap day handling.
        let (feb, _) = split_line("[Thu Feb 29 12:00:00 2024] x").unwrap();
        let (mar, _) = split_line("[Fri Mar 01 12:00:00 2024] x").unwrap();
        assert_eq!(mar.0 - feb.0, 86_400);
        // Space-padded day, junk lines.
        assert!(split_line("[Sun Oct  5 01:02:03 2025] x").is_some());
        assert!(split_line("no timestamp").is_none());
        assert!(split_line("[garbage] x").is_none());
    }

    fn topic_days() -> i64 {
        20_748
    }

    /// Emits a `Custom("line")` event for every line that has a timestamp and
    /// holds the last one back until `finish`, like a fight does.
    struct Echo(Option<GameEvent>);

    impl LogParser for Echo {
        fn id(&self) -> &str {
            "echo"
        }
        fn parse_line(&mut self, line: &str) -> Option<RawEvent> {
            let (t, msg) = split_line(line)?;
            let ev = GameEvent {
                kind: GameEventKind::Custom("line".into()),
                start: t,
                end: None,
                label: msg.to_string(),
                raw: line.to_string(),
            };
            self.0.replace(ev)
        }
        fn finish(&mut self) -> Vec<RawEvent> {
            self.0.take().into_iter().collect()
        }
    }

    #[test]
    fn parse_text_flushes_and_sorts() {
        let ev = parse_text(
            &mut Echo(None),
            "[Wed Oct 22 21:00:02 2026] b\nnoise\n[Wed Oct 22 21:00:01 2026] a\n[Wed Oct 22 21:00:03 2026] c\n",
        );
        let labels: Vec<&str> = ev.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, ["a", "b", "c"]);
    }
}
