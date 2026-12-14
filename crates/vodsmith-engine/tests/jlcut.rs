//! J and L cuts through the real GES pipeline: the audio of the
//! outgoing clip keeps playing past the cut (L), or the incoming clip's audio
//! starts before it (J), at the time the model says. A's game stream is a
//! steady 220 Hz tone and B's a 330 Hz one, so the Goertzel amplitudes say
//! which clip is audible when. Skipped without fixtures.

use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ClipId, Project};
use vodsmith_core::testutil::secs;
use vodsmith_engine::{Mode, build, proxy_resolver};
use vodsmith_media::require_fixtures;
use vodsmith_media::testsupport::AudioAnalyzer;

mod common;
use common::*;

fn run(p: &mut Project, cmd: EditCommand) {
    vodsmith_core::edit::Executor::execute(p, cmd, Author::User).expect("command");
}

/// A (0..3 s) then B (3..6 s), the game streams (c24, c25) linked to their
/// video (c20, c21).
fn linked() -> Project {
    let mut p = project((0, 0), (0, 2), 3, 3);
    run(
        &mut p,
        EditCommand::Link {
            ids: vec![ClipId(20), ClipId(24)],
        },
    );
    run(
        &mut p,
        EditCommand::Link {
            ids: vec![ClipId(21), ClipId(25)],
        },
    );
    p
}

/// Peak (220 Hz, 330 Hz) amplitude between `from` and `to` milliseconds.
fn levels(a: &AudioAnalyzer, from: u64, to: u64) -> (f32, f32) {
    a.game_blocks
        .iter()
        .filter(|(t, ..)| *t >= from * 1_000_000 && *t < to * 1_000_000)
        .fold((0.0, 0.0), |(m, n), (_, x, y)| {
            (f32::max(m, *x), f32::max(n, *y))
        })
}

fn capture(fixtures: &std::path::Path, p: &Project) -> AudioAnalyzer {
    let gt = build(p, proxy_resolver(proxies(fixtures)), Mode::Preview).expect("build");
    capture_audio(&gt)
}

#[test]
fn an_l_cut_keeps_the_outgoing_audio_playing_past_the_cut() {
    let fixtures = require_fixtures!();
    let _g = serial();
    // Baseline: the switch from A's tone to B's happens at 3 s.
    let a = capture(&fixtures, &linked());
    let (a220, a330) = levels(&a, 3_100, 3_900);
    assert!(a330 > 0.1 && a220 < 0.05, "baseline: {a220} {a330}");

    let mut p = linked();
    run(
        &mut p,
        EditCommand::SetAudioTail {
            clip: ClipId(24),
            tail: secs(1),
        },
    );
    // The model: A's audio is 4 s long and reads 1 s more of its source.
    let c = p.clip(ClipId(24)).unwrap();
    assert_eq!((c.timeline_start, c.duration), (secs(0), secs(4)));
    assert_eq!(p.clip(ClipId(25)).unwrap().timeline_start, secs(4));
    let a = capture(&fixtures, &p);
    let (x, y) = levels(&a, 3_150, 3_850);
    assert!(
        x > 0.1 && y < 0.05,
        "A's tone runs on after the cut: {x} {y}"
    );
    let (x, y) = levels(&a, 4_150, 5_850);
    assert!(y > 0.1 && x < 0.05, "B's tone follows at 4 s: {x} {y}");
    let (x, y) = levels(&a, 200, 2_800);
    assert!(x > 0.1 && y < 0.05, "A before the cut: {x} {y}");
}

#[test]
fn a_j_cut_starts_the_incoming_audio_before_the_cut() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = linked();
    run(
        &mut p,
        EditCommand::SetAudioLead {
            clip: ClipId(25),
            lead: secs(1),
        },
    );
    let b = p.clip(ClipId(25)).unwrap();
    assert_eq!((b.timeline_start, b.source_in), (secs(2), secs(1)));
    let a = capture(&fixtures, &p);
    let (x, y) = levels(&a, 2_150, 2_850);
    assert!(
        y > 0.1 && x < 0.05,
        "B's tone starts a second early: {x} {y}"
    );
    let (x, y) = levels(&a, 200, 1_800);
    assert!(x > 0.1 && y < 0.05, "A until 2 s: {x} {y}");
    let (x, y) = levels(&a, 3_150, 5_850);
    assert!(y > 0.1 && x < 0.05, "B after the cut: {x} {y}");
}
