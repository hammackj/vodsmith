//! The daily YouTube quota, counted by VODsmith.
//!
//! A Google Cloud project gets 10,000 units a day (more on request). The day
//! is the API's: it starts at midnight Pacific time. An upload costs 1,600
//! units (`videos.insert`) and its thumbnail 50 (`thumbnails.set`), so a
//! fresh day holds six uploads with thumbnails.
//!
//! The API cannot be asked what is left, so the ledger counts each call
//! VODsmith makes. Uploads made elsewhere (YouTube Studio's own upload costs
//! nothing here) do not show; when YouTube answers `quotaExceeded` the day is
//! marked used up whatever the count says.

use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use jiff::Timestamp;
use jiff::civil::{Date, Weekday};
use jiff::tz::{self, TimeZone};
use serde::{Deserialize, Serialize};

use super::{YtError, write_private};

/// The default daily allowance.
pub const DAILY_LIMIT: u32 = 10_000;
/// `videos.insert`.
pub const UPLOAD_COST: u32 = 1_600;
/// `thumbnails.set`.
pub const THUMBNAIL_COST: u32 = 50;
/// `playlistItems.insert`.
pub const PLAYLIST_COST: u32 = 50;
/// A list call (`channels.list`, `videos.list`).
pub const LIST_COST: u32 = 1;

/// One call that was charged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Charge {
    /// Unix seconds.
    pub at: i64,
    pub units: u32,
    /// `upload soh/ep004`, `thumbnail`, `channel`.
    pub what: String,
}

/// `youtube-quota.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ledger {
    /// The Pacific day the count is for (`2026-11-04`).
    pub day: String,
    pub used: u32,
    /// The project's allowance when it is not 10,000.
    pub limit: Option<u32>,
    /// YouTube said `quotaExceeded` today.
    pub exhausted: bool,
    /// Today's charges.
    pub log: Vec<Charge>,
}

/// What is left today, for the CLI, the editor and the MCP tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    pub day: String,
    pub used: u32,
    pub limit: u32,
    pub remaining: u32,
    /// Uploads with a thumbnail that still fit today.
    pub uploads_left: u32,
    /// Units one upload with its thumbnail takes.
    pub per_upload: u32,
    pub exhausted: bool,
    /// Unix seconds of the next reset (midnight Pacific).
    pub resets_at: i64,
    /// The reset in local time, `Thu 00:00` style.
    pub resets_local: String,
}

impl Status {
    /// "4 uploads left today (6,750 of 10,000 units), resets 03:00".
    pub fn line(&self) -> String {
        let n = self.uploads_left;
        format!(
            "{n} upload{} left today ({} of {} units left), resets {}",
            if n == 1 { "" } else { "s" },
            thousands(self.remaining),
            thousands(self.limit),
            self.resets_local
        )
    }
}

pub fn thousands(n: u32) -> String {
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

/// Unix seconds of `hour`:00 UTC on `d`.
fn utc_hour(d: Date, hour: i8) -> i64 {
    d.at(hour, 0, 0, 0)
        .to_zoned_datetime(TimeZone::UTC)
        .map(|z| z.timestamp().as_second())
        .unwrap_or_default()
}

/// Pacific time's offset from UTC in hours at `unix`: -7 in daylight time
/// (2 am on the second Sunday of March to 2 am on the first Sunday of
/// November), else -8.
pub fn pacific_offset(unix: i64) -> i8 {
    let y = Timestamp::from_second(unix)
        .unwrap_or_default()
        .to_zoned_datetime(TimeZone::UTC)
        .year();
    let sunday = |month: i8, n: i8| {
        Date::new(y, month, 1)
            .and_then(|d| d.nth_weekday_of_month(n, Weekday::Sunday))
            .unwrap_or_default()
    };
    // 2 am PST is 10:00 UTC; 2 am PDT is 09:00 UTC.
    let start = utc_hour(sunday(3, 2), 10);
    let end = utc_hour(sunday(11, 1), 9);
    if unix >= start && unix < end { -7 } else { -8 }
}

/// The Pacific date at `unix`.
pub fn pacific_day(unix: i64) -> Date {
    Timestamp::from_second(unix)
        .unwrap_or_default()
        .to_zoned_datetime(TimeZone::fixed(tz::offset(pacific_offset(unix))))
        .date()
}

/// Unix seconds of the next midnight Pacific after `unix`.
pub fn next_reset(unix: i64) -> i64 {
    let tomorrow = pacific_day(unix).tomorrow().unwrap_or_default();
    let midnight = utc_hour(tomorrow, 0);
    // Midnight is never inside a DST switch (they are at 2 am): try both.
    for off in [-8, -7] {
        let utc = midnight - i64::from(off) * 3600;
        if pacific_offset(utc) == off {
            return utc;
        }
    }
    midnight + 8 * 3600
}

pub(crate) fn local_text(unix: i64) -> String {
    Timestamp::from_second(unix)
        .map(|t| {
            t.to_zoned_datetime(TimeZone::system())
                .strftime("%a %H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

impl Ledger {
    pub fn load(path: &Path) -> Ledger {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), YtError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| YtError::Invalid(e.to_string()))?;
        write_private(path, &bytes)
    }

    /// Starts a new day's count when the Pacific day changed.
    pub fn roll(&mut self, unix: i64) {
        let today = pacific_day(unix).to_string();
        if self.day != today {
            self.day = today;
            self.used = 0;
            self.exhausted = false;
            self.log.clear();
        }
    }

    pub fn limit(&self) -> u32 {
        self.limit.unwrap_or(DAILY_LIMIT)
    }

    pub fn charge(&mut self, unix: i64, units: u32, what: &str) {
        self.roll(unix);
        self.used = self.used.saturating_add(units);
        self.log.push(Charge {
            at: unix,
            units,
            what: what.to_string(),
        });
    }

    pub fn status(&self, unix: i64) -> Status {
        let mut l = self.clone();
        l.roll(unix);
        let limit = l.limit();
        let remaining = if l.exhausted {
            0
        } else {
            limit.saturating_sub(l.used)
        };
        let per_upload = UPLOAD_COST + THUMBNAIL_COST;
        let resets_at = next_reset(unix);
        Status {
            day: l.day.clone(),
            used: l.used,
            limit,
            remaining,
            uploads_left: remaining / per_upload,
            per_upload,
            exhausted: l.exhausted,
            resets_at,
            resets_local: local_text(resets_at),
        }
    }

    /// `Quota` unless `units` fit in what is left today.
    pub fn ensure(&self, unix: i64, units: u32) -> Result<(), YtError> {
        let s = self.status(unix);
        if s.remaining >= units {
            Ok(())
        } else {
            Err(YtError::Quota {
                remaining: s.remaining,
                limit: s.limit,
                needed: units,
                resets: s.resets_local,
            })
        }
    }
}

/// The lock file beside the ledger, `youtube-quota.json.lock`. The ledger
/// itself is replaced on every save, so a lock on it would not outlive the
/// save; this file is never replaced.
fn lock_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    path.with_file_name(name)
}

/// Loads the ledger, applies `f` and saves it. The CLI and the editor may
/// both be charging, so the read, `f` and the save happen under an
/// exclusive lock on the sibling lock file; a second caller, in this
/// process or another, waits for the first to finish. A ledger that cannot
/// be read or parsed, or a save that fails, is an error, and the ledger is
/// left as it was.
pub fn update<T>(path: &Path, f: impl FnOnce(&mut Ledger) -> T) -> Result<T, YtError> {
    let err = |e: std::io::Error, p: &Path| YtError::Invalid(format!("{}: {e}", p.display()));
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        crate::private_fs::create_private_dir_all(dir).map_err(|e| err(e, dir))?;
    }
    let lock = lock_path(path);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock)
        .map_err(|e| err(e, &lock))?;
    // Released when `file` is dropped, after the save.
    file.lock().map_err(|e| err(e, &lock))?;
    let mut l = match std::fs::read(path) {
        Ok(b) => serde_json::from_slice(&b)
            .map_err(|e| YtError::Invalid(format!("{}: {e}", path.display())))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ledger::default(),
        Err(e) => return Err(err(e, path)),
    };
    l.roll(super::now());
    let out = f(&mut l);
    l.save(path)?;
    drop(file);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unix(s: &str) -> i64 {
        s.parse::<Timestamp>().unwrap().as_second()
    }

    #[test]
    fn the_day_is_pacific_with_daylight_time() {
        // 2026: PDT from 8 March to 1 November.
        assert_eq!(pacific_offset(unix("2026-07-01T12:00:00Z")), -7);
        assert_eq!(pacific_offset(unix("2026-11-04T12:00:00Z")), -8);
        assert_eq!(pacific_offset(unix("2026-03-08T09:59:00Z")), -8);
        assert_eq!(pacific_offset(unix("2026-03-08T10:00:00Z")), -7);
        assert_eq!(pacific_offset(unix("2026-11-01T08:59:00Z")), -7);
        assert_eq!(pacific_offset(unix("2026-11-01T09:00:00Z")), -8);
        // 07:59 UTC on the 5th is still the 4th in Pacific (PST).
        assert_eq!(
            pacific_day(unix("2026-11-05T07:59:00Z")).to_string(),
            "2026-11-04"
        );
        assert_eq!(
            pacific_day(unix("2026-11-05T08:00:00Z")).to_string(),
            "2026-11-05"
        );
        assert_eq!(
            next_reset(unix("2026-11-04T15:00:00Z")),
            unix("2026-11-05T08:00:00Z")
        );
        assert_eq!(
            next_reset(unix("2026-07-01T15:00:00Z")),
            unix("2026-07-02T07:00:00Z")
        );
    }

    #[test]
    fn charges_count_against_the_day_and_a_new_day_starts_over() {
        let t = unix("2026-11-04T15:00:00Z");
        let mut l = Ledger::default();
        assert_eq!(l.status(t).uploads_left, 6, "10,000 / 1,650");
        for _ in 0..2 {
            l.charge(t, UPLOAD_COST, "upload");
            l.charge(t, THUMBNAIL_COST, "thumbnail");
        }
        let s = l.status(t);
        assert_eq!((s.used, s.remaining, s.uploads_left), (3_300, 6_700, 4));
        assert!(
            s.line()
                .starts_with("4 uploads left today (6,700 of 10,000 units left)")
        );
        assert!(l.ensure(t, 1_650).is_ok());
        // The next Pacific day.
        let s = l.status(unix("2026-11-05T08:00:01Z"));
        assert_eq!((s.used, s.uploads_left), (0, 6));
    }

    #[test]
    fn quota_exceeded_empties_the_day_and_a_higher_limit_counts() {
        let t = unix("2026-11-04T15:00:00Z");
        let mut l = Ledger::default();
        l.roll(t);
        l.exhausted = true;
        assert_eq!(l.status(t).uploads_left, 0);
        assert!(matches!(
            l.ensure(t, 1),
            Err(YtError::Quota { remaining: 0, .. })
        ));
        let mut l = Ledger {
            limit: Some(50_000),
            ..Ledger::default()
        };
        l.charge(t, UPLOAD_COST, "upload");
        assert_eq!(l.status(t).uploads_left, 29);
    }

    /// Two parties meeting inside `update`'s closure. Each waits up to a
    /// second for the other, so with the lock held the first gives up and
    /// carries on alone instead of waiting forever for the second, which
    /// is still waiting for the lock.
    struct Meet {
        arrived: std::sync::Mutex<u32>,
        cv: std::sync::Condvar,
    }

    impl Meet {
        fn new() -> Meet {
            Meet {
                arrived: std::sync::Mutex::new(0),
                cv: std::sync::Condvar::new(),
            }
        }

        fn wait(&self) {
            let mut n = self.arrived.lock().unwrap();
            *n += 1;
            self.cv.notify_all();
            let _ = self
                .cv
                .wait_timeout_while(n, std::time::Duration::from_secs(1), |n| *n < 2)
                .unwrap();
        }
    }

    /// Runs `a` and `b` through `update` on the same ledger at once, both
    /// reaching the meeting point after reading the ledger.
    fn race(path: &Path, a: fn(&mut Ledger), b: fn(&mut Ledger)) {
        let meet = std::sync::Arc::new(Meet::new());
        let handles: Vec<_> = [a, b]
            .into_iter()
            .map(|f| {
                let meet = meet.clone();
                let path = path.to_path_buf();
                std::thread::spawn(move || {
                    update(&path, |l| {
                        meet.wait();
                        f(l);
                    })
                    .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
    }

    #[test]
    fn concurrent_charges_are_both_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("youtube-quota.json");
        let charge = |l: &mut Ledger| l.charge(super::super::now(), LIST_COST, "channel");
        race(&path, charge, charge);
        let l = Ledger::load(&path);
        assert_eq!(l.used, 2);
        assert_eq!(l.log.len(), 2);
    }

    #[test]
    fn a_concurrent_charge_keeps_the_exhausted_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("youtube-quota.json");
        race(
            &path,
            |l| l.exhausted = true,
            |l| l.charge(super::super::now(), UPLOAD_COST, "upload"),
        );
        let l = Ledger::load(&path);
        assert!(l.exhausted);
        assert_eq!(l.used, UPLOAD_COST);
    }

    #[test]
    fn an_unreadable_ledger_is_reported_and_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("youtube-quota.json");
        std::fs::write(&path, b"{not json").unwrap();
        assert!(update(&path, |l| l.charge(0, 1, "x")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");
    }
}
