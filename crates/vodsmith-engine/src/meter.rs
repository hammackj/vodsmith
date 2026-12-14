//! The preview's audio levels: a `level` element in the preview
//! audio sink measures the master mix as it is played, and its messages land
//! here, keyed by timeline time. The editor's meters look up the level at the
//! playhead, so they match what is heard rather than what was decoded ahead
//! of the speakers. Nothing of this reaches a render.

use std::collections::VecDeque;
use std::sync::Mutex;

use vodsmith_core::time::Ns;

/// One measurement: the loudest sample and the RMS of each channel over
/// [`INTERVAL`], in dBFS (0 is full scale; silence is a large negative).
#[derive(Clone, Debug, PartialEq)]
pub struct Level {
    /// Timeline time at the start of the measured stretch.
    pub at: Ns,
    pub peak_db: Vec<f32>,
    pub rms_db: Vec<f32>,
}

/// How often the `level` element measures.
pub const INTERVAL: Ns = Ns(20_000_000);
/// A level older than this at the playhead is not shown (a gap, or the
/// stream stopped).
const STALE: Ns = Ns(250_000_000);
/// How far behind the newest level the history reaches.
const KEEP: Ns = Ns(3_000_000_000);

/// The levels measured so far, oldest first.
#[derive(Debug, Default)]
pub struct Meter {
    levels: Mutex<VecDeque<Level>>,
}

impl Meter {
    /// An empty meter.
    pub fn new() -> Meter {
        Meter::default()
    }

    /// The levels, even if a panic poisoned the lock (a level list is
    /// always valid; at worst it misses the measurement being pushed).
    fn lock(&self) -> std::sync::MutexGuard<'_, VecDeque<Level>> {
        self.levels.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds a measurement. One earlier than the newest means a seek went
    /// back: what came before is from another stretch of the timeline, so it
    /// is dropped.
    pub fn push(&self, level: Level) {
        let mut v = self.lock();
        if v.back().is_some_and(|l| l.at > level.at) {
            v.clear();
        }
        let oldest = Ns(level.at.0 - KEEP.0);
        while v.front().is_some_and(|l| l.at < oldest) {
            v.pop_front();
        }
        v.push_back(level);
    }

    /// Forgets everything (a new project was loaded).
    pub fn clear(&self) {
        self.lock().clear();
    }

    /// The level being heard at timeline time `t`: the newest measurement
    /// that starts at or before it, unless that is older than a quarter
    /// second.
    pub fn at(&self, t: Ns) -> Option<Level> {
        let v = self.lock();
        let i = v.partition_point(|l| l.at <= t);
        let l = v.get(i.checked_sub(1)?)?;
        (t.0 - l.at.0 <= STALE.0).then(|| l.clone())
    }

    /// The latest time measured so far (how far ahead of the playhead the
    /// pipeline has decoded).
    pub fn latest(&self) -> Option<Ns> {
        let v = self.lock();
        v.iter().map(|l| l.at).max()
    }

    /// How many measurements are kept (tests).
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The measurement in a `level` element message, if it is one.
pub(crate) fn from_message(s: &gst::StructureRef) -> Option<Level> {
    if s.name() != "level" {
        return None;
    }
    let at = s.get::<u64>("stream-time").ok()?;
    let values = |name: &str| -> Option<Vec<f32>> {
        let a = s.get::<gst::glib::ValueArray>(name).ok()?;
        Some(
            a.as_slice()
                .iter()
                .map(|v| v.get::<f64>().map_or(f32::NEG_INFINITY, |d| d as f32))
                .collect(),
        )
    };
    Some(Level {
        at: Ns(i64::try_from(at).ok()?),
        peak_db: values("peak")?,
        rms_db: values("rms")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(ms: i64, db: f32) -> Level {
        Level {
            at: Ns(ms * 1_000_000),
            peak_db: vec![db, db],
            rms_db: vec![db - 3.0, db - 3.0],
        }
    }

    #[test]
    fn the_level_at_the_playhead_is_the_one_being_heard() {
        let m = Meter::new();
        assert_eq!(m.at(Ns::ZERO), None);
        m.push(level(0, -20.0));
        m.push(level(20, -10.0));
        m.push(level(40, -6.0));
        assert_eq!(m.at(Ns(25_000_000)).unwrap().peak_db[0], -10.0);
        assert_eq!(m.at(Ns(40_000_000)).unwrap().peak_db[0], -6.0);
        // Long after the last one: nothing (the stream stopped).
        assert_eq!(m.at(Ns(1_000_000_000)), None);
    }

    #[test]
    fn a_seek_back_starts_over_and_old_levels_are_dropped() {
        let m = Meter::new();
        for i in 0..400 {
            m.push(level(i * 20, -12.0));
        }
        assert!(m.len() <= 151, "only about 3 s are kept: {}", m.len());
        m.push(level(100, -30.0));
        assert_eq!(m.len(), 1);
        assert_eq!(m.at(Ns(110_000_000)).unwrap().peak_db[0], -30.0);
    }
}
