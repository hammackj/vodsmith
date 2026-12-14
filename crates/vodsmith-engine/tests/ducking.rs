//! Auto-ducking through the real GES pipeline: the game track
//! drops under the mic's speech and recovers after the release, a cut moves
//! the envelope with it, and a baked duck renders the same.

use vodsmith_core::ducking::DuckParams;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{EffectOwner, EffectParams};
use vodsmith_core::model::{AssetId, Author, Project};
use vodsmith_core::testutil::{A2, secs};
use vodsmith_core::time::{Ns, Range};
use vodsmith_engine::{Mode, build, proxy_resolver};
use vodsmith_media::require_fixtures;
use vodsmith_media::testsupport::AudioAnalyzer;

mod common;
use common::*;

fn run(p: &mut Project, cmd: EditCommand) {
    vodsmith_core::edit::Executor::execute(p, cmd, Author::User).expect("command");
}

/// 6 s of game tone (220 Hz, 0.3) on A2 and voice on A1 (stream 2).
fn base() -> Project {
    project((0, 0), (0, 0), 3, 3)
}

/// A duck on the game track: -12 dB, 100 ms attack and release, no hold,
/// with the mic speaking from 1 s to 2 s of recording `a` (asset 10, mic
/// stream 2).
fn ducked() -> Project {
    let mut p = base();
    run(
        &mut p,
        EditCommand::SetSpeech {
            asset: AssetId(10),
            stream: 2,
            spans: vec![Range::new(secs(1), secs(2))],
        },
    );
    run(
        &mut p,
        EditCommand::AddEffect {
            owner: EffectOwner::Track(A2),
            params: EffectParams::Duck(DuckParams {
                amount_db: -12.0,
                attack: Ns(100_000_000),
                release: Ns(100_000_000),
                hold: Ns::ZERO,
                under: Default::default(),
            }),
            index: None,
        },
    );
    p
}

fn capture(fixtures: &std::path::Path, p: &Project) -> AudioAnalyzer {
    let gt = build(p, proxy_resolver(proxies(fixtures)), Mode::Preview).expect("build");
    capture_audio(&gt)
}

/// Median 220 Hz amplitude of the blocks starting in `from..to` seconds.
fn game(a: &AudioAnalyzer, from: f64, to: f64) -> f32 {
    let (lo, hi) = ((from * 1e9) as u64, (to * 1e9) as u64);
    let mut v: Vec<f32> = a
        .game_blocks
        .iter()
        .filter(|(t, ..)| *t >= lo && *t < hi)
        .map(|(_, x, _)| *x)
        .collect();
    assert!(!v.is_empty(), "no blocks in {from}..{to}");
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn near(got: f32, want: f32, what: &str) {
    let tol = (want * 0.12).max(0.02);
    eprintln!("{what}: {got:.3} (want {want:.3})");
    assert!((got - want).abs() <= tol, "{what}: {got} vs {want}");
}

const FULL: f32 = 0.3;
// -12 dB.
const DUCKED: f32 = 0.3 * 0.2512;

fn check_envelope(a: &AudioAnalyzer, shift: f64) {
    near(
        game(a, 0.0 - shift.min(0.0), 0.6 - shift),
        FULL,
        "before the speech",
    );
    near(
        game(a, 1.3 - shift, 1.7 - shift),
        DUCKED,
        "during the speech",
    );
    near(game(a, 2.4 - shift, 2.9 - shift), FULL, "after the release");
}

#[test]
fn music_drops_under_the_speech_and_recovers() {
    let fixtures = require_fixtures!();
    let _g = serial();
    check_envelope(&capture(&fixtures, &ducked()), 0.0);
}

#[test]
fn cutting_the_timeline_moves_the_envelope() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = ducked();
    // Remove the first second: the speech now sits at 0 s .. 1 s.
    run(
        &mut p,
        EditCommand::RippleDelete {
            range: Range::new(secs(0), secs(1)),
        },
    );
    let a = capture(&fixtures, &p);
    near(game(&a, 0.3, 0.7), DUCKED, "speech moved to the start");
    near(game(&a, 1.4, 1.9), FULL, "recovered after the moved speech");
}

#[test]
fn a_baked_duck_renders_like_the_duck() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = ducked();
    let id = p.effects[0].id;
    run(&mut p, EditCommand::BakeDuck { id });
    check_envelope(&capture(&fixtures, &p), 0.0);
}

#[test]
fn a_disabled_duck_is_unity() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = ducked();
    let id = p.effects[0].id;
    run(
        &mut p,
        EditCommand::EditEffect {
            id,
            enabled: Some(false),
            params: None,
        },
    );
    near(game(&capture(&fixtures, &p), 1.3, 1.7), FULL, "disabled");
}
