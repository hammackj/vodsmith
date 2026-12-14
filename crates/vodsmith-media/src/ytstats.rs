//! The history of a linked video's numbers (`.vodsmith/youtube-stats.jsonl`):
//! each time VODsmith reads the video from YouTube it appends its views,
//! likes and comments, so the series page can draw them over time. YouTube
//! itself only gives the totals as they are now.

use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;

use crate::ytlink::RemoteVideo;

/// Inside the project's `.vodsmith` folder, one JSON sample per line.
pub const STATS_FILE: &str = "youtube-stats.jsonl";

/// Readings closer together than this replace each other, so refreshing
/// over and over keeps one sample an hour.
pub const MIN_GAP_SECS: i64 = 3600;

pub fn stats_path(dir: &Path) -> PathBuf {
    ProjectPaths::new(dir).state_dir().join(STATS_FILE)
}

/// The video's numbers at one time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sample {
    /// Unix seconds it was read.
    pub t: i64,
    pub views: u64,
    pub likes: u64,
    pub comments: u64,
}

impl Sample {
    pub fn of(v: &RemoteVideo) -> Sample {
        Sample {
            t: v.fetched_at,
            views: v.views,
            likes: v.likes,
            comments: v.comments,
        }
    }
}

/// The samples of the project in `dir`, oldest first; lines that do not
/// parse are skipped.
pub fn load(dir: &Path) -> Vec<Sample> {
    let Ok(text) = std::fs::read_to_string(stats_path(dir)) else {
        return Vec::new();
    };
    let mut out: Vec<Sample> = text
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    out.sort_by_key(|s| s.t);
    out
}

/// Adds the reading `v` to the history: appended, or in place of the last
/// sample when that one is less than [`MIN_GAP_SECS`] older. A reading
/// without a time is ignored.
pub fn record(dir: &Path, v: &RemoteVideo) -> std::io::Result<()> {
    let s = Sample::of(v);
    if s.t <= 0 {
        return Ok(());
    }
    let path = stats_path(dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut all = load(dir);
    match all.last() {
        Some(last) if s.t < last.t => Ok(()),
        Some(last) if s.t - last.t < MIN_GAP_SECS => {
            all.pop();
            all.push(s);
            let mut text = String::new();
            for x in &all {
                text.push_str(&serde_json::to_string(x).map_err(std::io::Error::other)?);
                text.push('\n');
            }
            let tmp = path.with_extension("jsonl.tmp");
            std::fs::write(&tmp, text)?;
            std::fs::rename(&tmp, &path)
        }
        _ => {
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            let line = serde_json::to_string(&s).map_err(std::io::Error::other)?;
            writeln!(f, "{line}")
        }
    }
}

/// Seconds in a day: the series chart has a point a day.
pub const DAY: i64 = 86_400;

/// The sum of the videos' views at the end of each day that has a reading
/// of any of them, oldest first, as `(day start in unix seconds, views)`.
/// A video counts with its latest reading up to that day, and 0 before its
/// first (a new episode starts near 0 anyway).
pub fn total_by_day(histories: &[&[Sample]]) -> Vec<(i64, u64)> {
    let mut days: Vec<i64> = histories
        .iter()
        .flat_map(|h| h.iter().map(|s| s.t.div_euclid(DAY)))
        .collect();
    days.sort_unstable();
    days.dedup();
    days.into_iter()
        .map(|d| {
            let end = (d + 1) * DAY;
            let total = histories
                .iter()
                .map(|h| {
                    h.iter()
                        .take_while(|s| s.t < end)
                        .last()
                        .map_or(0, |s| s.views)
                })
                .sum();
            (d * DAY, total)
        })
        .collect()
}

/// The history of a video for the charts: the saved samples, plus the
/// last snapshot `remote` when it is newer than them (read before the
/// history was kept).
pub fn with_snapshot(mut history: Vec<Sample>, remote: Option<&RemoteVideo>) -> Vec<Sample> {
    if let Some(r) = remote
        && r.fetched_at > 0
        && history.last().is_none_or(|l| l.t < r.fetched_at)
    {
        history.push(Sample::of(r));
    }
    history
}

/// How many views the videos gained over the last `secs` before `now`:
/// each video's latest reading minus its reading from `secs` ago (its
/// oldest one when it has none that old, 0 when it has only one).
pub fn gained(histories: &[&[Sample]], now: i64, secs: i64) -> u64 {
    let since = now - secs;
    histories
        .iter()
        .map(|h| {
            let Some(last) = h.last() else { return 0 };
            let base = h
                .iter()
                .take_while(|s| s.t <= since)
                .last()
                .or_else(|| h.first())
                .map_or(last.views, |s| s.views);
            last.views.saturating_sub(base)
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(t: i64, views: u64) -> RemoteVideo {
        RemoteVideo {
            id: "abc".into(),
            views,
            likes: views / 10,
            fetched_at: t,
            ..RemoteVideo::default()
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
    fn readings_are_kept_one_an_hour() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        assert!(load(dir).is_empty());
        record(dir, &read(1_000_000, 10)).unwrap();
        record(dir, &read(1_000_600, 12)).unwrap(); // replaces the first
        record(dir, &read(1_000_000 + 7200, 20)).unwrap();
        record(dir, &read(0, 99)).unwrap(); // never read: ignored
        record(dir, &read(900_000, 1)).unwrap(); // older than the last: ignored
        let all = load(dir);
        assert_eq!(
            all.iter().map(|s| (s.t, s.views)).collect::<Vec<_>>(),
            vec![(1_000_600, 12), (1_007_200, 20)]
        );
        assert_eq!(all[1].likes, 2);
    }

    #[test]
    fn the_series_total_carries_each_video_forward() {
        let a = [s(DAY, 10), s(2 * DAY + 5, 30), s(4 * DAY, 50)];
        let b = [s(2 * DAY, 100), s(3 * DAY + 10, 110)];
        let days = total_by_day(&[&a, &b]);
        assert_eq!(
            days,
            vec![(DAY, 10), (2 * DAY, 130), (3 * DAY, 140), (4 * DAY, 160)],
            "b counts 0 before its first reading"
        );
        assert!(total_by_day(&[]).is_empty());
    }

    #[test]
    fn the_last_snapshot_joins_an_older_history() {
        let r = read(5000, 7);
        assert_eq!(with_snapshot(vec![], Some(&r)), vec![Sample::of(&r)]);
        assert_eq!(with_snapshot(vec![s(5000, 7)], Some(&r)).len(), 1);
        assert_eq!(with_snapshot(vec![s(10, 1)], Some(&r)).len(), 2);
        assert_eq!(with_snapshot(vec![s(10, 1)], Some(&read(0, 9))).len(), 1);
    }

    #[test]
    fn views_gained_compare_with_the_reading_from_that_long_ago() {
        let a = [s(0, 10), s(5 * DAY, 40), s(8 * DAY, 70)];
        let b = [s(7 * DAY, 5), s(8 * DAY, 25)];
        let lone = [s(8 * DAY, 1000)];
        // A week before day 8 is day 1: a's reading then is day 0's (10);
        // b has nothing that old, so its oldest counts.
        assert_eq!(gained(&[&a, &b, &lone], 8 * DAY, 7 * DAY), 60 + 20);
    }
}
