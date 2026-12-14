//! Gain effects through the real GES pipeline: levels as keyed,
//! disabled restores the level, track effects, and incremental sync.

use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{EffectOwner, EffectParam, EffectParams, GainParams, Key};
use vodsmith_core::model::{Author, ClipId, EffectId, Project};
use vodsmith_core::testutil::{A2, secs};
use vodsmith_engine::{Mode, build, proxy_resolver};
use vodsmith_media::require_fixtures;
use vodsmith_media::testsupport::AudioAnalyzer;

mod common;
use common::*;

fn run(p: &mut Project, cmd: EditCommand) {
    vodsmith_core::edit::Executor::execute(p, cmd, Author::User).expect("command");
}

fn base() -> Project {
    project((0, 0), (0, 0), 3, 3)
}

fn capture(fixtures: &std::path::Path, p: &Project) -> AudioAnalyzer {
    let gt = build(p, proxy_resolver(proxies(fixtures)), Mode::Preview).expect("build");
    capture_audio(&gt)
}

/// Median 220 Hz amplitude of the blocks starting in `from..to` seconds.
fn game(a: &AudioAnalyzer, from: u64, to: u64) -> f32 {
    let mut v: Vec<f32> = a
        .game_blocks
        .iter()
        .filter(|(t, ..)| *t >= from * 1_000_000_000 && *t < to * 1_000_000_000)
        .map(|(_, x, _)| *x)
        .collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn near(got: f32, want: f32, what: &str) {
    let tol = (want * 0.1).max(0.02);
    eprintln!("{what}: {got:.3} (want {want:.3})");
    assert!((got - want).abs() <= tol, "{what}: {got} vs {want}");
}

fn add_gain(p: &mut Project, owner: EffectOwner, gain: f64) -> EffectId {
    run(
        p,
        EditCommand::AddEffect {
            owner,
            params: EffectParams::Gain(GainParams { gain }),
            index: None,
        },
    );
    p.effects.last().unwrap().id
}

#[test]
fn gain_effect_scales_keys_and_disables() {
    let fixtures = require_fixtures!();
    let _g = serial();
    near(game(&capture(&fixtures, &base()), 0, 3), 0.3, "baseline");

    // Static gain 0.5 on the game clip.
    let mut p = base();
    let id = add_gain(&mut p, EffectOwner::Clip(ClipId(24)), 0.5);
    near(game(&capture(&fixtures, &p), 0, 3), 0.15, "gain 0.5");

    // Disabled: back to the original level.
    run(
        &mut p,
        EditCommand::EditEffect {
            id,
            enabled: Some(false),
            params: None,
        },
    );
    near(game(&capture(&fixtures, &p), 0, 3), 0.3, "disabled");

    // Keys: unity until 1 s, then a step down to 0.5 by 1.1 s... use a ramp
    // 1.0 at 0 s to 0.0 at 3 s: the level at ~0.5 s is about 5/6.
    run(
        &mut p,
        EditCommand::EditEffect {
            id,
            enabled: Some(true),
            params: None,
        },
    );
    run(
        &mut p,
        EditCommand::SetEffectKeys {
            id,
            param: EffectParam::Gain,
            keys: vec![
                Key {
                    at: secs(0),
                    value: 1.0,
                },
                Key {
                    at: secs(1),
                    value: 1.0,
                },
                Key {
                    at: secs(2),
                    value: 0.0,
                },
            ],
        },
    );
    let a = capture(&fixtures, &p);
    near(game(&a, 0, 1), 0.3, "keyed: before the ramp");
    near(game(&a, 2, 3), 0.0, "keyed: after the ramp");
}

#[test]
fn track_effect_applies_to_the_tracks_clips() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    add_gain(&mut p, EffectOwner::Track(A2), 0.5);
    near(game(&capture(&fixtures, &p), 0, 6), 0.15, "track gain 0.5");
}

/// A fresh timeline of `old`, synced to `new`, then played.
fn synced(fixtures: &std::path::Path, old: &Project, new: &Project) -> AudioAnalyzer {
    let mut gt = build(old, proxy_resolver(proxies(fixtures)), Mode::Preview).expect("build");
    gt.sync(old, new).expect("sync");
    capture_audio(&gt)
}

#[test]
fn effect_edits_sync_incrementally() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let plain = base();
    // Add (a structure change: the clip is rebuilt).
    let mut with = plain.clone();
    let id = add_gain(&mut with, EffectOwner::Clip(ClipId(24)), 0.5);
    near(
        game(&synced(&fixtures, &plain, &with), 0, 3),
        0.15,
        "synced add",
    );
    // Edit the value (a point rewrite on the existing binding).
    let mut edited = with.clone();
    run(
        &mut edited,
        EditCommand::EditEffect {
            id,
            enabled: None,
            params: Some(EffectParams::Gain(GainParams { gain: 2.0 })),
        },
    );
    near(
        game(&synced(&fixtures, &with, &edited), 0, 3),
        0.6,
        "synced edit",
    );
    // Remove it again.
    let mut removed = with.clone();
    run(&mut removed, EditCommand::RemoveEffect { id });
    near(
        game(&synced(&fixtures, &with, &removed), 0, 3),
        0.3,
        "synced remove",
    );
}
