//! Game log events on an asset's timeline (decision Q16).
//!
//! Log lines carry local wall-clock time ([`LogTime`]). To place them in an
//! asset's own time we need the wall-clock moment the recording started, the
//! *anchor*, estimated per asset, first match wins:
//!
//! 1. the OBS file name timestamp (`YYYY-MM-DD HH-MM-SS`), local time;
//! 2. the container creation time (`ProbeResult::recorded_at`, RFC 3339;
//!    converted to local time unless it has no zone);
//! 3. file mtime minus the asset duration (the file was last written when
//!    the recording ended).
//!
//! An event at log time `t` then sits at `t + offset - anchor` in source time,
//! where `offset` is the user-adjustable clock skew of the project's
//! `LogAttachment`.
//!
//! The expensive part (reading and parsing the log) is cached as artifact kind
//! `events`, holding events in **log time** together with the anchor they were
//! selected for. Changing the offset only re-runs [`map_events`] over the
//! cached events, never the parser. Only the slice of the log within
//! [`SLACK_SECS`] of the recording is read (a binary search on the line
//! timestamps, see [`crate::logslice`]; real logs are hundreds of MB), so
//! offsets of up to that size need no re-import.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use vodsmith_core::model::{Asset, RecordedSource, RecordedStart};
use vodsmith_core::time::Ns;

use crate::cache::{Artifact, ArtifactKind, CacheDb, params_hash};
#[cfg(feature = "eq-logs")]
use crate::eqlogs::{EqParser, character_from_log_path, game_for_id};
use crate::error::{MediaError, Result};
use crate::gamelog::{GameEvent, GameEventKind, LogParser, LogTime, days_from_civil};
use crate::jobs::{AssetKey, Job, JobCtx, JobError, JobKind, Resource};
use crate::logslice;

/// Log lines this far outside the recording (in log time) are still read and
/// cached, so the offset can move by this much without a re-import, and a
/// fight or zone that began before the recording is whole.
pub const SLACK_SECS: i64 = 30 * 60;

const NS_PER_SEC: i64 = 1_000_000_000;

// ------------------------------------------------------------------- anchor

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnchorSource {
    ObsFilename,
    CreationTime,
    MtimeMinusDuration,
}

/// Local wall-clock recording start, in the same pseudo-epoch as [`LogTime`]
/// (seconds since 1970-01-01 of the local calendar time).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    pub source: AnchorSource,
    pub local_secs: i64,
}

fn two(b: &[u8]) -> Option<i64> {
    match b {
        [a @ b'0'..=b'9', c @ b'0'..=b'9'] => Some(((a - b'0') * 10 + (c - b'0')) as i64),
        _ => None,
    }
}

fn four(b: &[u8]) -> Option<i64> {
    Some(two(&b[..2])? * 100 + two(&b[2..4])?)
}

/// Naive seconds for a validated civil date and time.
fn civil_secs(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> Option<i64> {
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s)
}

/// Finds an OBS style `YYYY-MM-DD HH-MM-SS` anywhere in a file name and
/// returns it as local wall-clock seconds.
pub fn parse_obs_filename(name: &str) -> Option<i64> {
    let b = name.as_bytes();
    const LEN: usize = 19;
    (0..b.len().saturating_sub(LEN - 1)).find_map(|i| {
        let w = &b[i..i + LEN];
        let seps = [(4, b'-'), (7, b'-'), (10, b' '), (13, b'-'), (16, b'-')];
        if seps.iter().any(|&(k, c)| w[k] != c) {
            return None;
        }
        civil_secs(
            four(&w[0..4])?,
            two(&w[5..7])?,
            two(&w[8..10])?,
            two(&w[11..13])?,
            two(&w[14..16])?,
            two(&w[17..19])?,
        )
    })
}

/// A parsed RFC 3339 / ISO 8601 stamp: naive seconds as written plus the UTC
/// offset in seconds when the stamp has one (`Z` is offset 0).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub naive_secs: i64,
    pub utc_offset: Option<i64>,
}

pub fn parse_rfc3339(s: &str) -> Option<Stamp> {
    let b = s.trim().as_bytes();
    if b.len() < 19 || !matches!(b[10], b'T' | b't' | b' ') || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let naive_secs = civil_secs(
        four(&b[0..4])?,
        two(&b[5..7])?,
        two(&b[8..10])?,
        two(&b[11..13])?,
        two(&b[14..16])?,
        two(&b[17..19])?,
    )?;
    let mut rest = &b[19..];
    if let [b'.', tail @ ..] = rest {
        let n = tail.iter().take_while(|c| c.is_ascii_digit()).count();
        rest = &tail[n..];
    }
    let utc_offset = match rest {
        [] => None,
        [b'Z' | b'z'] => Some(0),
        [sign @ (b'+' | b'-'), tz @ ..] => {
            let (h, m) = match tz {
                [h1, h2, b':', m1, m2] | [h1, h2, m1, m2] => (two(&[*h1, *h2])?, two(&[*m1, *m2])?),
                [h1, h2] => (two(&[*h1, *h2])?, 0),
                _ => return None,
            };
            let o = h * 3600 + m * 60;
            Some(if *sign == b'-' { -o } else { o })
        }
        _ => return None,
    };
    Some(Stamp {
        naive_secs,
        utc_offset,
    })
}

/// The machine's UTC offset (seconds east) at the given UTC instant: the
/// local time zone (`$TZ`, else `/etc/localtime`) through jiff. Falls back
/// to 0 (UTC) with a warning for an instant jiff cannot represent.
pub fn system_utc_offset(utc_secs: i64) -> i64 {
    match jiff::Timestamp::from_second(utc_secs) {
        Ok(t) => i64::from(jiff::tz::TimeZone::system().to_offset(t).seconds()),
        Err(_) => {
            tracing::warn!("could not determine the local UTC offset; assuming UTC");
            0
        }
    }
}

fn utc_to_local(utc_secs: i64, tz: &dyn Fn(i64) -> i64) -> i64 {
    utc_secs + tz(utc_secs)
}

/// Everything the anchor estimate looks at, so it can be tested without files.
#[derive(Clone, Debug)]
pub struct AnchorInputs<'a> {
    pub file_name: Option<&'a str>,
    pub recorded_at: Option<&'a str>,
    pub duration: Ns,
    /// File modification time as seconds since the Unix epoch (UTC).
    pub mtime_utc_secs: Option<i64>,
}

/// First match wins: OBS file name, creation time, mtime minus duration.
/// `tz` maps a UTC instant to the local UTC offset ([`system_utc_offset`]).
pub fn estimate_anchor(inputs: &AnchorInputs<'_>, tz: &dyn Fn(i64) -> i64) -> Option<Anchor> {
    if let Some(local_secs) = inputs.file_name.and_then(parse_obs_filename) {
        return Some(Anchor {
            source: AnchorSource::ObsFilename,
            local_secs,
        });
    }
    if let Some(st) = inputs.recorded_at.and_then(parse_rfc3339) {
        let local_secs = match st.utc_offset {
            Some(off) => utc_to_local(st.naive_secs - off, tz),
            None => st.naive_secs,
        };
        return Some(Anchor {
            source: AnchorSource::CreationTime,
            local_secs,
        });
    }
    let mtime = inputs.mtime_utc_secs?;
    let start_utc = mtime - inputs.duration.0 / NS_PER_SEC;
    Some(Anchor {
        source: AnchorSource::MtimeMinusDuration,
        local_secs: utc_to_local(start_utc, tz),
    })
}

impl From<Anchor> for RecordedStart {
    fn from(a: Anchor) -> RecordedStart {
        RecordedStart {
            local_secs: a.local_secs,
            source: match a.source {
                AnchorSource::ObsFilename => RecordedSource::ObsFilename,
                AnchorSource::CreationTime => RecordedSource::CreationTime,
                AnchorSource::MtimeMinusDuration => RecordedSource::MtimeMinusDuration,
            },
        }
    }
}

impl From<RecordedStart> for Anchor {
    fn from(r: RecordedStart) -> Anchor {
        Anchor {
            local_secs: r.local_secs,
            source: match r.source {
                RecordedSource::ObsFilename => AnchorSource::ObsFilename,
                RecordedSource::CreationTime => AnchorSource::CreationTime,
                RecordedSource::MtimeMinusDuration => AnchorSource::MtimeMinusDuration,
            },
        }
    }
}

/// Estimates the anchor from the file at `path` (its name and mtime), the
/// container creation time and the duration, in the system time zone. Used
/// once, when an asset is added (or filled in); afterwards the stored
/// [`RecordedStart`] wins.
pub fn estimate_anchor_for_file(
    path: &Path,
    recorded_at: Option<&str>,
    duration: Ns,
) -> Option<Anchor> {
    let mtime_utc_secs = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64);
    let name = path.file_name().and_then(|n| n.to_str());
    estimate_anchor(
        &AnchorInputs {
            file_name: name,
            recorded_at,
            duration,
            mtime_utc_secs,
        },
        &system_utc_offset,
    )
}

/// The anchor for a project asset: the stored recording start when it has
/// one (a moved or copied file has a different mtime), else an estimate from
/// its file.
pub fn anchor_for_asset(asset: &Asset) -> Option<Anchor> {
    if let Some(stored) = asset.recorded_start {
        return Some(stored.into());
    }
    estimate_anchor_for_file(&asset.path, asset.recorded_at.as_deref(), asset.duration)
}

// ------------------------------------------------------------------ mapping

/// What the cache holds for one asset and one log: events in log time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CachedEvents {
    pub anchor: Anchor,
    /// Sorted by start; log time (seconds), not yet shifted by any offset.
    pub events: Vec<GameEvent>,
}

/// An event in an asset's own time.
#[derive(Clone, Debug, PartialEq)]
pub struct MappedEvent {
    pub kind: GameEventKind,
    pub start: Ns,
    pub end: Option<Ns>,
    pub label: String,
    pub raw: String,
}

/// Maps cached events to source time: `t + offset - anchor`, keeping events
/// that overlap `0..duration` and clamping spans to it. Cheap, no parsing.
pub fn map_events(cached: &CachedEvents, offset: Ns, duration: Ns) -> Vec<MappedEvent> {
    let shift = |t: crate::gamelog::LogTime| -> i64 {
        (t.0 - cached.anchor.local_secs) * NS_PER_SEC + offset.0
    };
    cached
        .events
        .iter()
        .filter_map(|e| {
            let start = shift(e.start);
            let end = e.end.map(shift);
            if end.unwrap_or(start) < 0 || start > duration.0 {
                return None;
            }
            Some(MappedEvent {
                kind: e.kind.clone(),
                start: Ns(start.max(0)),
                end: end.map(|v| Ns(v.min(duration.0))),
                label: e.label.clone(),
                raw: e.raw.clone(),
            })
        })
        .collect()
}

/// The log times a parse reads for a recording: [`SLACK_SECS`] either side.
pub fn slice_bounds(anchor: Anchor, duration: Ns) -> (LogTime, LogTime) {
    (
        LogTime(anchor.local_secs - SLACK_SECS),
        LogTime(anchor.local_secs + duration.0 / NS_PER_SEC + SLACK_SECS),
    )
}

/// Keeps the parsed events within [`SLACK_SECS`] of the recording.
pub fn select_for_asset(events: Vec<GameEvent>, anchor: Anchor, duration: Ns) -> CachedEvents {
    let lo = anchor.local_secs - SLACK_SECS;
    let hi = anchor.local_secs + duration.0 / NS_PER_SEC + SLACK_SECS;
    let mut events: Vec<GameEvent> = events
        .into_iter()
        .filter(|e| e.end.unwrap_or(e.start).0 >= lo && e.start.0 <= hi)
        .collect();
    events.sort_by_key(|e| e.start);
    CachedEvents { anchor, events }
}

// -------------------------------------------------------------------- cache

/// Parser registry: `LogAttachment::parser_id` to a parser for the log of
/// `character` (the parsers need it to tell "you" from everyone else).
/// `None` for an id this build has no parser for: the EverQuest parsers
/// (`eq`, `eql`) need the `eq-logs` feature.
pub fn new_parser(id: &str, character: &str) -> Option<Box<dyn LogParser + Send>> {
    #[cfg(feature = "eq-logs")]
    if let Some(game) = game_for_id(id) {
        return Some(Box::new(EqParser::new(game, character)));
    }
    let _ = (id, character);
    None
}

/// The logging character, from the log's file name, for the parsers that
/// need one (empty when unknown).
fn log_character(log: &Path) -> String {
    #[cfg(feature = "eq-logs")]
    return character_from_log_path(log).unwrap_or_default();
    #[cfg(not(feature = "eq-logs"))]
    {
        let _ = log;
        String::new()
    }
}

/// Cache parameters: the parser, the log file's size and mtime, and the
/// anchor. The offset is deliberately not part of it.
pub fn events_params_hash(parser_id: &str, log: &Path, anchor: Anchor) -> Result<String> {
    let meta = std::fs::metadata(log).map_err(|e| MediaError::io(log, e))?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Ok(params_hash(&[
        "events-v2",
        parser_id,
        &meta.len().to_string(),
        &mtime_ns.to_string(),
        &anchor.local_secs.to_string(),
        &SLACK_SECS.to_string(),
    ]))
}

/// Reads the cached events for `key` and maps them. `None` when not cached
/// (run an [`EventsJob`]).
pub fn load_events(
    db: &CacheDb,
    key: &str,
    params_hash: &str,
    offset: Ns,
    duration: Ns,
) -> Result<Option<Vec<MappedEvent>>> {
    let Some(a) = db.get_artifact(key, ArtifactKind::Events, params_hash)? else {
        return Ok(None);
    };
    let Some(data) = a.data else { return Ok(None) };
    let cached: CachedEvents = serde_json::from_slice(&data)?;
    Ok(Some(map_events(&cached, offset, duration)))
}

/// What a saved events job keeps.
#[derive(Serialize, Deserialize)]
pub struct EventsSpec {
    pub log: PathBuf,
    pub parser_id: String,
    pub anchor: Anchor,
    pub duration: Ns,
}

/// Queue job: parse a log for one asset and cache its events in log time.
pub struct EventsJob {
    pub key: AssetKey,
    pub log: PathBuf,
    pub parser_id: String,
    pub anchor: Anchor,
    pub duration: Ns,
    pub db: CacheDb,
}

impl EventsJob {
    pub fn new(
        db: CacheDb,
        key: &str,
        log: impl Into<PathBuf>,
        parser_id: &str,
        anchor: Anchor,
        duration: Ns,
    ) -> EventsJob {
        EventsJob {
            key: key.to_string(),
            log: log.into(),
            parser_id: parser_id.to_string(),
            anchor,
            duration,
            db,
        }
    }

    fn hash(&self) -> std::result::Result<String, JobError> {
        Ok(events_params_hash(&self.parser_id, &self.log, self.anchor)?)
    }
}

impl Job for EventsJob {
    fn kind(&self) -> JobKind {
        JobKind::Events
    }
    fn asset(&self) -> AssetKey {
        self.key.clone()
    }
    fn resource(&self) -> Resource {
        Resource::Cpu
    }
    fn artifact(&self) -> Option<(ArtifactKind, String)> {
        self.hash().ok().map(|h| (ArtifactKind::Events, h))
    }
    fn params(&self) -> Option<serde_json::Value> {
        serde_json::to_value(EventsSpec {
            log: self.log.clone(),
            parser_id: self.parser_id.clone(),
            anchor: self.anchor,
            duration: self.duration,
        })
        .ok()
    }
    fn run(&mut self, ctx: &JobCtx) -> std::result::Result<(), JobError> {
        let hash = self.hash()?;
        let character = log_character(&self.log);
        let mut parser = new_parser(&self.parser_id, &character)
            .ok_or_else(|| JobError::Failed(format!("unknown log parser {:?}", self.parser_id)))?;
        // Only the lines around the recording; see `SLACK_SECS`.
        let (from, to) = slice_bounds(self.anchor, self.duration);
        let (text, _) = logslice::read_slice(&self.log, from, to)?;
        let total = text.lines().count().max(1);
        let mut events = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if i % 2048 == 0 {
                if ctx.is_cancelled() {
                    return Err(JobError::Cancelled);
                }
                ctx.progress(i as f32 / total as f32, "events");
            }
            events.extend(parser.parse_line(line));
        }
        events.extend(parser.finish());
        let cached = select_for_asset(events, self.anchor, self.duration);
        let data = serde_json::to_vec(&cached).map_err(MediaError::from)?;
        self.db.put_artifact(&Artifact::ready(
            &self.key,
            ArtifactKind::Events,
            &hash,
            None,
            Some(data),
        ))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamelog::{LogTime, split_line};

    fn t(s: &str) -> i64 {
        // Helper: parse a log stamp such as "Wed Oct 22 21:14:03 2026".
        split_line(&format!("[{s}] x")).unwrap().0.0
    }

    #[test]
    fn obs_filename() {
        let want = civil_secs(2026, 10, 22, 21, 14, 3).unwrap();
        assert_eq!(parse_obs_filename("2026-10-22 21-14-03.mkv"), Some(want));
        assert_eq!(
            parse_obs_filename("EQ 2026-10-22 21-14-03 raid.mkv"),
            Some(want)
        );
        assert_eq!(parse_obs_filename("2026-13-22 21-14-03.mkv"), None);
        assert_eq!(parse_obs_filename("2026-10-22_21-14-03.mkv"), None);
        assert_eq!(parse_obs_filename("gameplay.mkv"), None);
        assert_eq!(parse_obs_filename(""), None);
        assert_eq!(want, t("Thu Oct 22 21:14:03 2026"));
    }

    #[test]
    fn rfc3339_forms() {
        let n = civil_secs(2026, 10, 21, 20, 0, 0).unwrap();
        let p = |s| parse_rfc3339(s).unwrap();
        assert_eq!(
            p("2026-10-21T20:00:00Z"),
            Stamp {
                naive_secs: n,
                utc_offset: Some(0)
            }
        );
        assert_eq!(
            p("2026-10-21T20:00:00.123-05:00"),
            Stamp {
                naive_secs: n,
                utc_offset: Some(-5 * 3600)
            }
        );
        assert_eq!(
            p("2026-10-21T20:00:00+0530").utc_offset,
            Some(5 * 3600 + 1800)
        );
        assert_eq!(p("2026-10-21T20:00:00").utc_offset, None);
        assert!(parse_rfc3339("yesterday").is_none());
        assert!(parse_rfc3339("2026-10-21T20:00:00+5").is_none());
    }

    /// A fake zone: UTC-5 always.
    fn est(utc: i64) -> i64 {
        let _ = utc;
        -5 * 3600
    }

    fn inputs<'a>(
        file_name: Option<&'a str>,
        recorded_at: Option<&'a str>,
        mtime: Option<i64>,
    ) -> AnchorInputs<'a> {
        AnchorInputs {
            file_name,
            recorded_at,
            duration: Ns(600 * NS_PER_SEC),
            mtime_utc_secs: mtime,
        }
    }

    #[test]
    fn stored_recorded_start_beats_the_file() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("clip.mkv");
        std::fs::write(&path, b"x").unwrap();
        let mut asset = Asset {
            id: vodsmith_core::model::AssetId(1),
            path: path.clone(),
            cache_key: "k".into(),
            duration: Ns(60 * NS_PER_SEC),
            video: None,
            audio: vec![],
            recorded_at: None,
            content_key: None,
            size: None,
            recorded_start: None,
        };
        // No stored value: estimated from the mtime.
        let est = anchor_for_asset(&asset).unwrap();
        assert_eq!(est.source, AnchorSource::MtimeMinusDuration);
        let stored = RecordedStart {
            local_secs: 1_234_567,
            source: RecordedSource::ObsFilename,
        };
        asset.recorded_start = Some(stored);
        let a = anchor_for_asset(&asset).unwrap();
        assert_eq!(a.local_secs, 1_234_567);
        assert_eq!(a.source, AnchorSource::ObsFilename);
        // A touch changes the estimate but not the stored value.
        let f = std::fs::File::options().write(true).open(&path).unwrap();
        f.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
            .unwrap();
        assert_eq!(anchor_for_asset(&asset).unwrap(), a);
        asset.recorded_start = None;
        assert_ne!(anchor_for_asset(&asset).unwrap().local_secs, est.local_secs);
    }

    #[test]
    fn anchor_prefers_filename() {
        let a = estimate_anchor(
            &inputs(
                Some("2026-10-22 21-14-03.mkv"),
                Some("2026-10-22T00:00:00Z"),
                Some(5),
            ),
            &est,
        )
        .unwrap();
        assert_eq!(a.source, AnchorSource::ObsFilename);
        assert_eq!(a.local_secs, civil_secs(2026, 10, 22, 21, 14, 3).unwrap());
    }

    #[test]
    fn anchor_from_creation_time_converts_to_local() {
        // 02:14:03Z is 21:14:03 at UTC-5.
        let a = estimate_anchor(
            &inputs(Some("clip.mkv"), Some("2026-10-23T02:14:03Z"), Some(5)),
            &est,
        )
        .unwrap();
        assert_eq!(a.source, AnchorSource::CreationTime);
        assert_eq!(a.local_secs, civil_secs(2026, 10, 22, 21, 14, 3).unwrap());
        // An explicit offset is honoured; no zone is taken as local already.
        let b = estimate_anchor(&inputs(None, Some("2026-10-23T03:14:03+01:00"), None), &est);
        assert_eq!(b.unwrap().local_secs, a.local_secs);
        let c = estimate_anchor(&inputs(None, Some("2026-10-22T21:14:03"), None), &est);
        assert_eq!(c.unwrap().local_secs, a.local_secs);
    }

    #[test]
    fn anchor_from_mtime_minus_duration() {
        // File finished at 02:24:03Z, ten minutes long: started 02:14:03Z.
        let mtime = civil_secs(2026, 10, 23, 2, 24, 3).unwrap();
        let a = estimate_anchor(
            &inputs(Some("clip.mkv"), Some("garbage"), Some(mtime)),
            &est,
        )
        .unwrap();
        assert_eq!(a.source, AnchorSource::MtimeMinusDuration);
        assert_eq!(a.local_secs, civil_secs(2026, 10, 22, 21, 14, 3).unwrap());
        assert!(estimate_anchor(&inputs(None, None, None), &est).is_none());
    }

    fn ev(kind: GameEventKind, start: i64, end: Option<i64>) -> GameEvent {
        GameEvent {
            kind,
            start: LogTime(start),
            end: end.map(LogTime),
            label: "x".into(),
            raw: "raw".into(),
        }
    }

    #[test]
    fn mapping_and_offset_change_without_reparse() {
        let a0 = civil_secs(2026, 10, 22, 21, 0, 0).unwrap();
        let anchor = Anchor {
            source: AnchorSource::ObsFilename,
            local_secs: a0,
        };
        let dur = Ns(600 * NS_PER_SEC);
        let events = vec![
            ev(GameEventKind::Death, a0 - 100, None), // before the recording
            ev(GameEventKind::LevelUp, a0 + 30, None),
            ev(GameEventKind::Fight, a0 + 590, Some(a0 + 620)), // spans the end
            ev(GameEventKind::Loot, a0 + 1200, None),           // after, within slack
            ev(GameEventKind::Zone, a0 + 3 * 3600, None),       // outside slack
        ];
        let cached = select_for_asset(events, anchor, dur);
        assert_eq!(cached.events.len(), 4, "the far event is not cached");

        let m = map_events(&cached, Ns::ZERO, dur);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].start, Ns(30 * NS_PER_SEC));
        assert_eq!(m[1].start, Ns(590 * NS_PER_SEC));
        assert_eq!(m[1].end, Some(dur), "span clamped to the asset");

        // The game clock runs 20 s behind the recording: +20 s shifts events
        // later and the pre-roll death comes into range.
        let m = map_events(&cached, Ns(120 * NS_PER_SEC), dur);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].start, Ns(20 * NS_PER_SEC), "death at -100 + 120");
        assert_eq!(m[1].start, Ns(150 * NS_PER_SEC));
        // Negative offsets work too; the same cached data is reused.
        let m = map_events(&cached, Ns(-40 * NS_PER_SEC), dur);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].start, Ns(550 * NS_PER_SEC));
        assert_eq!(m[0].end, Some(Ns(580 * NS_PER_SEC)));
    }

    #[cfg(feature = "eq-logs")]
    const LOG: &str = "\
[Thu Oct 22 15:00:00 2026] You have gained a level! Welcome to level 41!
[Thu Oct 22 21:00:10 2026] You have gained a level! Welcome to level 42!
[Thu Oct 22 21:05:00 2026] You have been slain by a lesser mummy!
[Fri Oct 23 03:00:00 2026] You have been slain by a lesser mummy!
";

    #[cfg(feature = "eq-logs")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn job_caches_in_log_time_and_offset_remaps() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("eqlog_Bob_srv.txt");
        std::fs::write(&log, LOG).unwrap();
        let db = CacheDb::open_in_memory().unwrap();
        let anchor = Anchor {
            source: AnchorSource::ObsFilename,
            local_secs: t("Thu Oct 22 21:00:00 2026"),
        };
        let dur = Ns(600 * NS_PER_SEC);
        let hash = events_params_hash("eq", &log, anchor).unwrap();
        assert!(
            load_events(&db, "k", &hash, Ns::ZERO, dur)
                .unwrap()
                .is_none()
        );

        let q = crate::jobs::JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
        let job = EventsJob::new(db.clone(), "k", &log, "eq", anchor, dur);
        assert_eq!(job.artifact(), Some((ArtifactKind::Events, hash.clone())));
        let id = q.submit(job);
        assert_eq!(q.wait(id).await.unwrap().state, crate::jobs::JobState::Done);
        // A second submission is skipped: same log, same anchor.
        let job = EventsJob::new(db.clone(), "k", &log, "eq", anchor, dur);
        let id = q.submit(job);
        assert_eq!(
            q.wait(id).await.unwrap().state,
            crate::jobs::JobState::Skipped
        );

        let m = load_events(&db, "k", &hash, Ns::ZERO, dur)
            .unwrap()
            .unwrap();
        let starts: Vec<i64> = m.iter().map(|e| e.start.0 / NS_PER_SEC).collect();
        assert_eq!(
            starts,
            [10, 300],
            "level up, then the death; the lines hours away are not read"
        );
        // Delete the log: remapping must not need it.
        std::fs::remove_file(&log).unwrap();
        let m = load_events(&db, "k", &hash, Ns(5 * NS_PER_SEC), dur)
            .unwrap()
            .unwrap();
        let starts: Vec<i64> = m.iter().map(|e| e.start.0 / NS_PER_SEC).collect();
        assert_eq!(starts, [15, 305]);
    }

    #[test]
    fn system_offset_is_plausible() {
        assert!((-14 * 3600..=14 * 3600).contains(&system_utc_offset(1_792_700_000)));
    }

    #[test]
    fn unknown_parser_fails_the_job() {
        assert!(new_parser("nope", "Bob").is_none());
        #[cfg(feature = "eq-logs")]
        {
            assert!(new_parser("eq", "Bob").is_some());
            assert!(new_parser("eql", "Bob").is_some());
            assert_eq!(new_parser("eql", "Bob").unwrap().id(), "eql");
        }
        #[cfg(not(feature = "eq-logs"))]
        assert!(new_parser("eq", "Bob").is_none());
    }
}
