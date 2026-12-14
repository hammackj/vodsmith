//! The game log support against a real log and real recordings on the
//! developer's machine. Read only, ignored by default: run with
//!
//! ```sh
//! VODSMITH_REAL_EQ_LOG=/path/to/Logs/eqlog_Name_server.txt \
//! VODSMITH_REAL_RECORDINGS="/path/to/a.mkv:/path/to/b.mkv" \
//! cargo test -p vodsmith-media --release --test real_log -- --ignored --nocapture
//! ```
//!
//! `VODSMITH_REAL_EQ_GAME` is the log's game, `eql` (the default) or `eq`.
//! `VODSMITH_REAL_RECORDINGS` is optional (a `:`-separated list, like `PATH`)
//! and should be recordings made while the log was written.

#![cfg(feature = "eq-logs")]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Instant, UNIX_EPOCH};

use vodsmith_core::time::Ns;
use vodsmith_media::eqlogs::character_from_log_path;
use vodsmith_media::gamelog::LogTime;
use vodsmith_media::logevents::{
    AnchorInputs, CachedEvents, estimate_anchor, map_events, new_parser, select_for_asset,
    slice_bounds, system_utc_offset,
};
use vodsmith_media::logfind::find_logs;
use vodsmith_media::logslice;

fn hms(ns: Ns) -> String {
    let s = ns.0 / 1_000_000_000;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[test]
#[ignore = "needs a real game log: set VODSMITH_REAL_EQ_LOG"]
fn real_recordings_against_the_real_log() {
    let log = PathBuf::from(
        std::env::var_os("VODSMITH_REAL_EQ_LOG")
            .expect("set VODSMITH_REAL_EQ_LOG to a real eqlog_*.txt"),
    );
    let log = log.as_path();
    assert!(log.is_file(), "{} is not a file", log.display());
    let game = std::env::var("VODSMITH_REAL_EQ_GAME").unwrap_or_else(|_| "eql".into());
    let character = character_from_log_path(log).expect("an eqlog_<name>_<server>.txt name");
    let recordings: Vec<PathBuf> = std::env::var_os("VODSMITH_REAL_RECORDINGS")
        .map(|v| std::env::split_paths(&v).collect())
        .unwrap_or_default();
    let size = std::fs::metadata(log).unwrap().len();
    eprintln!("log: {size} bytes");

    // Full-file parse once, for comparison with the slices.
    let t = Instant::now();
    let text = String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned();
    let read = t.elapsed();
    let mut p = new_parser(&game, &character).unwrap();
    let mut n = 0usize;
    for l in text.lines() {
        n += usize::from(p.parse_line(l).is_some());
    }
    n += p.finish().len();
    eprintln!(
        "full file: read {read:?}, read+parse {:?}, {n} events",
        t.elapsed()
    );
    drop(text);

    for path in &recordings {
        let path = path.as_path();
        assert!(path.is_file(), "{} is not a file", path.display());
        let prepared = vodsmith_media::ingest::prepare(path).unwrap();
        let duration = prepared.probe.duration;
        let mtime = std::fs::metadata(path)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let name = path.file_name().unwrap().to_str().unwrap();
        let anchor = estimate_anchor(
            &AnchorInputs {
                file_name: Some(name),
                recorded_at: prepared.probe.recorded_at.as_deref(),
                duration,
                mtime_utc_secs: Some(mtime),
            },
            &system_utc_offset,
        )
        .unwrap();

        let (from, to) = slice_bounds(anchor, duration);
        let found = find_logs(
            log.parent().unwrap(),
            LogTime(anchor.local_secs),
            LogTime(to.0 - 1800),
        )
        .unwrap();
        eprintln!("\n== {name}: auto-find -> {} candidate(s)", found.len());

        let t = Instant::now();
        let (text, (s, e)) = logslice::read_slice(log, from, to).unwrap();
        let read = t.elapsed();
        let mut parser = new_parser(&game, &character).unwrap();
        let mut events = Vec::new();
        for l in text.lines() {
            events.extend(parser.parse_line(l));
        }
        events.extend(parser.finish());
        eprintln!(
            "slice {s}..{e} ({} bytes, {:.2}% of the file): seek+read {read:?}, +parse {:?}",
            e - s,
            (e - s) as f64 * 100.0 / size as f64,
            t.elapsed()
        );

        let cached: CachedEvents = select_for_asset(events, anchor, duration);
        let mapped = map_events(&cached, Ns::ZERO, duration);
        let mut by_kind: BTreeMap<String, usize> = BTreeMap::new();
        for m in &mapped {
            *by_kind.entry(format!("{:?}", m.kind)).or_default() += 1;
        }
        eprintln!("{} events on the recording: {by_kind:?}", mapped.len());
        let step = (mapped.len() / 10).max(1);
        for m in mapped.iter().step_by(step).take(10) {
            let end = m.end.map(|e| format!("-{}", hms(e))).unwrap_or_default();
            eprintln!("  {}{end} {:?} {}", hms(m.start), m.kind, m.label);
        }
    }
}
