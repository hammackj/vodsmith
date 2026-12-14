//! The daily YouTube quota, counted by VODsmith.
//!
//! A Google Cloud project gets two daily allowances (either can be raised
//! for a project): 100 `videos.insert` calls, which take nothing from the
//! units, and 10,000 units shared by the other methods. The day is the
//! API's: it starts at midnight Pacific time. An upload takes one insert
//! call, and its thumbnail (`thumbnails.set`) and playlist entry
//! (`playlistItems.insert`) 50 units each, so a fresh day holds 100 uploads
//! with thumbnails.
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

/// The default daily allowance of units, shared by every method but
/// `videos.insert`.
pub const DAILY_LIMIT: u32 = 10_000;
/// The default daily allowance of `videos.insert` calls.
pub const INSERT_LIMIT: u32 = 100;
/// `thumbnails.set`.
pub const THUMBNAIL_COST: u32 = 50;
/// `playlistItems.insert`.
pub const PLAYLIST_COST: u32 = 50;
/// A list call (`channels.list`, `videos.list`).
pub const LIST_COST: u32 = 1;
/// What a `videos.insert` cost in units before the insert calls were
/// counted apart, to read older ledgers.
const LEGACY_UPLOAD_COST: u32 = 1_600;

/// The allowance a call is charged to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pool {
    /// The units shared by every method but `videos.insert`.
    #[default]
    Units,
    /// `videos.insert` calls.
    Inserts,
}

/// One call that was charged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Charge {
    /// Unix seconds.
    pub at: i64,
    /// Units, or insert calls when `pool` is `Inserts`.
    pub units: u32,
    /// `upload soh/ep004`, `thumbnail`, `channel`.
    pub what: String,
    /// Missing in ledgers written before the insert allowance was counted
    /// apart; such a charge was in units.
    #[serde(default)]
    pub pool: Pool,
}

/// `youtube-quota.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ledger {
    /// The Pacific day the count is for (`2026-11-04`).
    pub day: String,
    /// Units used today.
    pub used: u32,
    /// The project's allowance of units when it is not 10,000.
    pub limit: Option<u32>,
    /// YouTube said `quotaExceeded` today to a call charged in units.
    pub exhausted: bool,
    /// `videos.insert` calls made today.
    pub inserts: u32,
    /// The project's allowance of `videos.insert` calls when it is not 100.
    pub insert_limit: Option<u32>,
    /// YouTube said `quotaExceeded` today to a `videos.insert`.
    pub inserts_exhausted: bool,
    /// Today's charges.
    pub log: Vec<Charge>,
}

/// What is left today, for the CLI, the editor and the MCP tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    pub day: String,
    /// Units used, of `limit`.
    pub used: u32,
    pub limit: u32,
    /// Units left.
    pub remaining: u32,
    /// `videos.insert` calls made, of `insert_limit`.
    pub inserts: u32,
    pub insert_limit: u32,
    /// `videos.insert` calls left.
    pub inserts_left: u32,
    /// Uploads with a thumbnail that still fit today: an insert call and
    /// `per_upload` units each.
    pub uploads_left: u32,
    /// Units one upload with its thumbnail takes (the insert call itself
    /// takes none).
    pub per_upload: u32,
    /// The units ran out by YouTube's count.
    pub exhausted: bool,
    /// The insert calls ran out by YouTube's count.
    pub inserts_exhausted: bool,
    /// Unix seconds of the next reset (midnight Pacific).
    pub resets_at: i64,
    /// The reset in local time, `Thu 00:00` style.
    pub resets_local: String,
}

impl Status {
    /// "98 uploads left today (98 of 100 video inserts and 9,900 of 10,000
    /// units left), resets Thu 00:00".
    pub fn line(&self) -> String {
        let n = self.uploads_left;
        format!(
            "{n} upload{} left today ({} of {} video inserts and {} of {} units left), resets {}",
            if n == 1 { "" } else { "s" },
            thousands(self.inserts_left),
            thousands(self.insert_limit),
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
            .and_then(|b| Ledger::parse(&b).ok())
            .unwrap_or_default()
    }

    /// Reads a ledger, also one written before the insert calls were
    /// counted apart: an upload there was charged 1,600 units, which now
    /// count as one insert call instead.
    fn parse(bytes: &[u8]) -> Result<Ledger, serde_json::Error> {
        let mut l: Ledger = serde_json::from_slice(bytes)?;
        let v: serde_json::Value = serde_json::from_slice(bytes)?;
        let has_pool = |c: &serde_json::Value| c.get("pool").is_some();
        let old = v["log"].as_array().map_or(&[][..], Vec::as_slice);
        for (c, raw) in l.log.iter_mut().zip(old) {
            if !has_pool(raw) && c.units == LEGACY_UPLOAD_COST && c.what.starts_with("upload") {
                l.used = l.used.saturating_sub(LEGACY_UPLOAD_COST);
                l.inserts = l.inserts.saturating_add(1);
                c.units = 1;
                c.pool = Pool::Inserts;
            }
        }
        Ok(l)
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
            self.inserts = 0;
            self.inserts_exhausted = false;
            self.log.clear();
        }
    }

    pub fn limit(&self) -> u32 {
        self.limit.unwrap_or(DAILY_LIMIT)
    }

    pub fn insert_limit(&self) -> u32 {
        self.insert_limit.unwrap_or(INSERT_LIMIT)
    }

    /// Charges `units` shared units.
    pub fn charge(&mut self, unix: i64, units: u32, what: &str) {
        self.charge_to(unix, Pool::Units, units, what);
    }

    /// Charges one `videos.insert` call.
    pub fn charge_insert(&mut self, unix: i64, what: &str) {
        self.charge_to(unix, Pool::Inserts, 1, what);
    }

    fn charge_to(&mut self, unix: i64, pool: Pool, n: u32, what: &str) {
        self.roll(unix);
        let count = match pool {
            Pool::Units => &mut self.used,
            Pool::Inserts => &mut self.inserts,
        };
        *count = count.saturating_add(n);
        self.log.push(Charge {
            at: unix,
            units: n,
            what: what.to_string(),
            pool,
        });
    }

    /// Marks `pool` used up today: YouTube said `quotaExceeded`.
    pub fn exhaust(&mut self, pool: Pool) {
        match pool {
            Pool::Units => self.exhausted = true,
            Pool::Inserts => self.inserts_exhausted = true,
        }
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
        let insert_limit = l.insert_limit();
        let inserts_left = if l.inserts_exhausted {
            0
        } else {
            insert_limit.saturating_sub(l.inserts)
        };
        let per_upload = THUMBNAIL_COST;
        let resets_at = next_reset(unix);
        Status {
            day: l.day.clone(),
            used: l.used,
            limit,
            remaining,
            inserts: l.inserts,
            insert_limit,
            inserts_left,
            uploads_left: inserts_left.min(remaining / per_upload),
            per_upload,
            exhausted: l.exhausted,
            inserts_exhausted: l.inserts_exhausted,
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

    /// `UploadQuota` unless an insert call is left today, then `Quota`
    /// unless `units` (the upload's thumbnail and playlist entry) fit.
    pub fn ensure_upload(&self, unix: i64, units: u32) -> Result<(), YtError> {
        let s = self.status(unix);
        if s.inserts_left == 0 {
            return Err(YtError::UploadQuota {
                limit: s.insert_limit,
                resets: s.resets_local,
            });
        }
        self.ensure(unix, units)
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
        Ok(b) => {
            Ledger::parse(&b).map_err(|e| YtError::Invalid(format!("{}: {e}", path.display())))?
        }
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
        assert_eq!(l.status(t).uploads_left, 100, "100 inserts, 10,000 / 50");
        for _ in 0..2 {
            l.charge_insert(t, "upload");
            l.charge(t, THUMBNAIL_COST, "thumbnail");
        }
        let s = l.status(t);
        assert_eq!(
            (
                s.used,
                s.remaining,
                s.inserts,
                s.inserts_left,
                s.uploads_left
            ),
            (100, 9_900, 2, 98, 98)
        );
        assert!(s.line().starts_with(
            "98 uploads left today (98 of 100 video inserts and 9,900 of 10,000 units left)"
        ));
        assert!(l.ensure_upload(t, THUMBNAIL_COST).is_ok());
        // The next Pacific day.
        let s = l.status(unix("2026-11-05T08:00:01Z"));
        assert_eq!((s.used, s.inserts, s.uploads_left), (0, 0, 100));
    }

    #[test]
    fn each_allowance_runs_out_on_its_own() {
        let t = unix("2026-11-04T15:00:00Z");
        // The inserts used up, the units untouched.
        let mut l = Ledger::default();
        for _ in 0..INSERT_LIMIT {
            l.charge_insert(t, "upload");
        }
        let s = l.status(t);
        assert_eq!(
            (s.inserts_left, s.remaining, s.uploads_left),
            (0, 10_000, 0)
        );
        assert!(matches!(
            l.ensure_upload(t, THUMBNAIL_COST),
            Err(YtError::UploadQuota { limit: 100, .. })
        ));
        assert!(l.ensure(t, PLAYLIST_COST).is_ok(), "other calls still fit");
        // The units used up, the inserts untouched.
        let mut l = Ledger::default();
        l.charge(t, DAILY_LIMIT, "videos");
        let s = l.status(t);
        assert_eq!((s.inserts_left, s.remaining, s.uploads_left), (100, 0, 0));
        assert!(
            l.ensure_upload(t, 0).is_ok(),
            "an upload without a thumbnail"
        );
        assert!(matches!(
            l.ensure_upload(t, THUMBNAIL_COST),
            Err(YtError::Quota { remaining: 0, .. })
        ));
        // YouTube's own word on either.
        let mut l = Ledger::default();
        l.roll(t);
        l.exhaust(Pool::Inserts);
        let s = l.status(t);
        assert_eq!((s.inserts_left, s.remaining), (0, 10_000));
        let mut l = Ledger::default();
        l.roll(t);
        l.exhaust(Pool::Units);
        let s = l.status(t);
        assert_eq!((s.inserts_left, s.remaining), (100, 0));
    }

    #[test]
    fn custom_limits_count_for_each_allowance() {
        let t = unix("2026-11-04T15:00:00Z");
        let mut l = Ledger {
            limit: Some(500),
            insert_limit: Some(3),
            ..Ledger::default()
        };
        let s = l.status(t);
        assert_eq!((s.insert_limit, s.limit, s.uploads_left), (3, 500, 3));
        l.charge(t, 450, "videos");
        assert_eq!(l.status(t).uploads_left, 1, "50 units: one thumbnail");
    }

    #[test]
    fn an_older_ledger_loads_with_its_uploads_as_insert_calls() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("youtube-quota.json");
        let today = pacific_day(super::super::now());
        let old = r#"{"day":"DAY","used":3351,"limit":null,"exhausted":false,"log":[
                {"at":1,"units":1600,"what":"upload soh/ep004"},
                {"at":2,"units":50,"what":"thumbnail"},
                {"at":3,"units":1600,"what":"upload soh/ep005"},
                {"at":4,"units":50,"what":"thumbnail"},
                {"at":5,"units":1,"what":"channel"}]}"#;
        std::fs::write(&path, old.replace("DAY", &today.to_string())).unwrap();
        let l = Ledger::load(&path);
        assert_eq!((l.used, l.inserts), (151, 2));
        assert_eq!(l.log[0].pool, Pool::Inserts);
        assert_eq!(l.log[1].pool, Pool::Units);
        // Saved and read again, nothing moves twice.
        update(&path, |_| ()).unwrap();
        let again = Ledger::load(&path);
        if again.day == l.day {
            assert_eq!((again.used, again.inserts), (151, 2));
        }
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
        l.charge(t, 1_650, "videos");
        assert_eq!(l.status(t).uploads_left, 100, "the inserts are the limit");
        l.charge(t, 46_000, "videos");
        assert_eq!(l.status(t).uploads_left, 47, "2,350 units: 47 thumbnails");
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
            |l| l.charge(super::super::now(), THUMBNAIL_COST, "thumbnail"),
        );
        let l = Ledger::load(&path);
        assert!(l.exhausted);
        assert_eq!(l.used, THUMBNAIL_COST);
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
