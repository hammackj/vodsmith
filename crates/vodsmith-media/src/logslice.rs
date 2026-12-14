//! Reading a time slice of a large game log.
//!
//! EverQuest logs are append-only text, one `[Fri Oct 23 11:46:23 2026] ...`
//! line per message, so lines are in time order and a binary search on the
//! line timestamps finds a byte offset without reading the file (a
//! long-played character's log runs to hundreds of MB). Lines without a timestamp (the client writes a few)
//! are skipped while probing and sit inside whatever slice contains them.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use crate::error::{MediaError, Result};
use crate::gamelog::{LogTime, split_line};

/// Stop bisecting once the range is this small and scan it linearly.
const CHUNK: u64 = 64 * 1024;
/// Untimestamped lines tolerated in a row while probing.
const PROBE_LINES: usize = 256;
/// How much of the file end is read to find the last timestamp.
const TAIL_BYTES: u64 = 64 * 1024;

fn stamp_of(line: &[u8]) -> Option<LogTime> {
    let head = &line[..line.len().min(48)];
    split_line(&String::from_utf8_lossy(head)).map(|(t, _)| t)
}

/// The first timestamped line that starts at or after `pos` (and before
/// `limit`): its start offset and time. A line `pos` falls inside of is
/// skipped, as it may be partial.
fn probe(f: &mut File, pos: u64, limit: u64) -> std::io::Result<Option<(u64, LogTime)>> {
    f.seek(SeekFrom::Start(pos))?;
    let mut r = BufReader::new(&mut *f);
    let mut at = pos;
    let mut buf = Vec::new();
    if pos > 0 {
        at += r.read_until(b'\n', &mut buf)? as u64;
    }
    for _ in 0..PROBE_LINES {
        if at >= limit {
            return Ok(None);
        }
        buf.clear();
        let n = r.read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Ok(None);
        }
        if let Some(t) = stamp_of(&buf) {
            return Ok(Some((at, t)));
        }
        at += n as u64;
    }
    Ok(None)
}

/// Byte offset of the first line (at or after the start) whose time is
/// `>= target`; the file length when there is none.
fn first_line_at_or_after(f: &mut File, len: u64, target: LogTime) -> std::io::Result<u64> {
    let (mut lo, mut hi) = (0u64, len);
    // Invariant: every timestamped line starting before `lo` is earlier than
    // `target`, `lo` is a line start, and the answer is at most `hi`.
    while hi - lo > CHUNK {
        let mid = lo + (hi - lo) / 2;
        match probe(f, mid, hi)? {
            Some((start, t)) if t < target => lo = start,
            Some((start, _)) => hi = start,
            None => hi = mid,
        }
    }
    f.seek(SeekFrom::Start(lo))?;
    let mut r = BufReader::new(&mut *f);
    let (mut at, mut buf) = (lo, Vec::new());
    loop {
        buf.clear();
        let n = r.read_until(b'\n', &mut buf)?;
        if n == 0 {
            return Ok(len);
        }
        if stamp_of(&buf).is_some_and(|t| t >= target) {
            return Ok(at);
        }
        at += n as u64;
    }
}

/// The byte range `start..end` of the lines timed within `from..=to`.
pub fn slice_range(path: &Path, from: LogTime, to: LogTime) -> Result<(u64, u64)> {
    let io = |e| MediaError::io(path, e);
    let mut f = File::open(path).map_err(io)?;
    let len = f.metadata().map_err(io)?.len();
    let start = first_line_at_or_after(&mut f, len, from).map_err(io)?;
    let end = first_line_at_or_after(&mut f, len, LogTime(to.0 + 1)).map_err(io)?;
    Ok((start, end.max(start)))
}

/// The text of the lines timed within `from..=to` (lossy UTF-8: the client
/// writes Windows-1252) and the byte range it was read from.
pub fn read_slice(path: &Path, from: LogTime, to: LogTime) -> Result<(String, (u64, u64))> {
    let io = |e| MediaError::io(path, e);
    let (start, end) = slice_range(path, from, to)?;
    let mut f = File::open(path).map_err(io)?;
    f.seek(SeekFrom::Start(start)).map_err(io)?;
    let mut bytes = Vec::with_capacity((end - start) as usize);
    f.take(end - start).read_to_end(&mut bytes).map_err(io)?;
    Ok((String::from_utf8_lossy(&bytes).into_owned(), (start, end)))
}

/// The times of a log's first and last timestamped lines, without reading the
/// middle. `None` for a file with no timestamped line.
pub fn time_span(path: &Path) -> Result<Option<(LogTime, LogTime)>> {
    let io = |e| MediaError::io(path, e);
    let mut f = File::open(path).map_err(io)?;
    let len = f.metadata().map_err(io)?.len();
    let Some((_, first)) = probe(&mut f, 0, len).map_err(io)? else {
        return Ok(None);
    };
    let tail_from = len.saturating_sub(TAIL_BYTES);
    f.seek(SeekFrom::Start(tail_from)).map_err(io)?;
    let mut bytes = Vec::new();
    f.take(TAIL_BYTES).read_to_end(&mut bytes).map_err(io)?;
    let last = bytes
        .split(|b| *b == b'\n')
        .rev()
        .find_map(stamp_of)
        .unwrap_or(first);
    Ok(Some((first, last)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn stamp(secs: i64) -> String {
        let (h, m, s) = (secs / 3600 % 24, secs / 60 % 60, secs % 60);
        format!("[Fri Oct 23 {h:02}:{m:02}:{s:02} 2026]")
    }

    /// One line per `step` seconds from `t0`, with a few untimestamped lines.
    fn log(n: usize, t0: i64, step: i64) -> (tempfile::TempDir, std::path::PathBuf, Vec<i64>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("eqlog_Test_srv.txt");
        let mut f = File::create(&path).unwrap();
        let mut times = Vec::new();
        for i in 0..n {
            let t = t0 + i as i64 * step;
            times.push(t);
            writeln!(f, "{} message number {i} with some padding text", stamp(t)).unwrap();
            if i % 997 == 0 {
                writeln!(f, "Welcome to EverQuest! (no timestamp)").unwrap();
            }
        }
        (dir, path, times)
    }

    fn count(text: &str) -> usize {
        text.lines().filter(|l| l.starts_with('[')).count()
    }

    #[test]
    fn slice_holds_exactly_the_lines_in_range() {
        // 20k lines, 2 s apart: ~1.2 MB, well over the bisect chunk.
        let t0 = 3600;
        let (_d, path, times) = log(20_000, t0, 2);
        let (from, to) = (times[5_000], times[5_999]);
        let (text, (s, e)) = read_slice(
            &path,
            LogTime(from + 86_400 * 20_749),
            LogTime(to + 86_400 * 20_749),
        )
        .unwrap();
        assert_eq!(count(&text), 1000, "{s}..{e}");
        assert!(text.starts_with(&stamp(from)));
        assert!(
            text.trim_end()
                .lines()
                .last()
                .unwrap()
                .starts_with(&stamp(to))
        );
        assert!(e - s < std::fs::metadata(&path).unwrap().len() / 10);
    }

    #[test]
    fn ranges_outside_and_around_the_log() {
        let (_d, path, times) = log(3_000, 3600, 1);
        let day = 86_400 * 20_749;
        let len = std::fs::metadata(&path).unwrap().len();
        // Before everything, after everything, and covering everything.
        let (t, _) = read_slice(&path, LogTime(day), LogTime(day + 10)).unwrap();
        assert_eq!(count(&t), 0);
        let (t, r) = read_slice(&path, LogTime(day + 90_000), LogTime(day + 95_000)).unwrap();
        assert_eq!((count(&t), r), (0, (len, len)));
        let (t, _) = read_slice(&path, LogTime(day), LogTime(day + 86_399)).unwrap();
        assert_eq!(count(&t), times.len());
        // A single second.
        let (t, _) = read_slice(&path, LogTime(day + times[7]), LogTime(day + times[7])).unwrap();
        assert_eq!(count(&t), 1);
    }

    #[test]
    fn span_of_a_log() {
        let (_d, path, times) = log(500, 3600, 3);
        let day = 86_400 * 20_749;
        let (a, b) = time_span(&path).unwrap().unwrap();
        assert_eq!((a.0, b.0), (day + times[0], day + times[499]));
        let empty = path.with_file_name("empty.txt");
        std::fs::write(&empty, "no stamps here\n").unwrap();
        assert!(time_span(&empty).unwrap().is_none());
    }
}
