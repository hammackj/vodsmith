//! The preview's level meter: playing measures the master mix at
//! the times being played, and a seek back starts it over.

use std::time::Duration;

use vodsmith_core::time::Ns;
use vodsmith_engine::{Cmd, Event, SeekMode};
use vodsmith_media::require_fixtures;

mod common;
use common::*;

#[test]
fn playing_fills_the_meter_at_the_playhead() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());
    let meter = r.h.meter().clone();
    r.h.send(Cmd::Seek {
        to: Ns::ZERO,
        mode: SeekMode::Accurate,
    });
    r.h.send(Cmd::Play);
    let Event::Position(at) = r.wait_event(
        Duration::from_secs(10),
        |e| matches!(e, Event::Position(p) if p.0 >= 2_500_000_000),
    ) else {
        unreachable!()
    };
    r.h.send(Cmd::Pause);
    let level = meter
        .at(at)
        .unwrap_or_else(|| panic!("a level at {at:?} ({} kept)", meter.len()));
    assert!(!level.peak_db.is_empty(), "{level:?}");
    assert!((at.0 - level.at.0) <= 250_000_000, "{level:?} at {at:?}");
    for (peak, rms) in level.peak_db.iter().zip(&level.rms_db) {
        assert!(*peak <= 0.5 && rms <= peak, "{level:?}");
    }

    let first_latest = meter.latest().unwrap();

    // Back to the start: what was measured later is from another stretch.
    // (Position events of the first play may still be queued: wait for the
    // seek to land before playing.)
    r.h.send(Cmd::Seek {
        to: Ns::ZERO,
        mode: SeekMode::Accurate,
    });
    r.wait_event(
        Duration::from_secs(10),
        |e| matches!(e, Event::Position(p) if p.0 < 100_000_000),
    );
    r.h.send(Cmd::Play);
    r.wait_event(
        Duration::from_secs(10),
        |e| matches!(e, Event::Position(p) if (200_000_000..900_000_000).contains(&p.0)),
    );
    r.h.send(Cmd::Pause);
    // The pipeline decodes ahead of the playhead, but the second play has
    // not got as far as the first: anything that late is left over.
    let latest = meter.latest().unwrap();
    assert!(
        latest < first_latest,
        "levels of the first play are left: {latest:?} >= {first_latest:?}"
    );
}
