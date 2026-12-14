//! Track and clip audio mix: Goertzel amplitudes through the real
//! GES pipeline, the method of the spike's criterion 8.
//!
//! Fixture signals: A's Voice stream (A1) beeps 1 kHz at 0.5 for 50 ms every
//! second, A's Game stream (A2) is a steady 220 Hz at 0.3.

use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ClipId, Project};
use vodsmith_core::testutil::secs;
use vodsmith_core::testutil::{A1, A2};
use vodsmith_engine::{Mode, build, proxy_resolver};
use vodsmith_media::require_fixtures;
use vodsmith_media::testsupport::AudioAnalyzer;

mod common;
use common::*;

fn run(p: &mut Project, cmd: EditCommand) {
    vodsmith_core::edit::Executor::execute(p, cmd, Author::User).expect("command");
}

/// A then B, 3 s each; the checks look only at A's first 3 s.
fn base() -> Project {
    project((0, 0), (0, 0), 3, 3)
}

fn capture(fixtures: &std::path::Path, p: &Project) -> AudioAnalyzer {
    let gt = build(p, proxy_resolver(proxies(fixtures)), Mode::Preview).expect("build");
    capture_audio(&gt)
}

/// Peak 1 kHz amplitude (10 ms blocks) in the first 3 s.
fn mic(a: &AudioAnalyzer) -> f32 {
    a.mic_blocks
        .iter()
        .filter(|(t, _)| *t < 3_000_000_000)
        .map(|(_, v)| *v)
        .fold(0.0, f32::max)
}

/// Median 220 Hz amplitude (100 ms blocks) in the first 3 s.
fn game(a: &AudioAnalyzer) -> f32 {
    let mut v: Vec<f32> = a
        .game_blocks
        .iter()
        .filter(|(t, ..)| *t < 3_000_000_000)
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

#[test]
fn track_mute_solo_gain_and_clip_gain() {
    let fixtures = require_fixtures!();
    let _g = serial();

    let a = capture(&fixtures, &base());
    near(mic(&a), 0.5, "baseline mic");
    near(game(&a), 0.3, "baseline game");

    // Mute the mic track.
    let mut p = base();
    run(
        &mut p,
        EditCommand::SetTrackMix {
            id: A1,
            muted: Some(true),
            solo: None,
            gain: None,
        },
    );
    let a = capture(&fixtures, &p);
    near(mic(&a), 0.0, "A1 muted: mic");
    near(game(&a), 0.3, "A1 muted: game");

    // Solo the mic: the game track goes silent.
    let mut p = base();
    run(
        &mut p,
        EditCommand::SetTrackMix {
            id: A1,
            muted: None,
            solo: Some(true),
            gain: None,
        },
    );
    let a = capture(&fixtures, &p);
    near(mic(&a), 0.5, "A1 solo: mic");
    near(game(&a), 0.0, "A1 solo: game");

    // Track gain 0.5 on the game track.
    let mut p = base();
    run(
        &mut p,
        EditCommand::SetTrackMix {
            id: A2,
            muted: None,
            solo: None,
            gain: Some(0.5),
        },
    );
    let a = capture(&fixtures, &p);
    near(mic(&a), 0.5, "A2 gain 0.5: mic");
    near(game(&a), 0.15, "A2 gain 0.5: game");

    // Clip gain 0.5 on the mic clip (c22), combined with track gain 0.5.
    let mut p = base();
    run(
        &mut p,
        EditCommand::SetClipAudio {
            ids: vec![ClipId(22)],
            gain: Some(0.5),
            fade_in: None,
            fade_out: None,
        },
    );
    let a = capture(&fixtures, &p);
    near(mic(&a), 0.25, "clip gain 0.5: mic");
    near(game(&a), 0.3, "clip gain 0.5: game");
    run(
        &mut p,
        EditCommand::SetTrackMix {
            id: A1,
            muted: None,
            solo: None,
            gain: Some(0.5),
        },
    );
    let a = capture(&fixtures, &p);
    near(mic(&a), 0.125, "clip 0.5 x track 0.5: mic");
}

/// A 1 s linear fade-in on a clip with a non-zero in-point: amplitude at time
/// t is 0.3 * t, so the 100 ms blocks centred on 0.5 s hold 0.15. Also a
/// fade-out at the end of the clip.
#[test]
fn clip_fades_are_linear_and_sample_accurate() {
    let fixtures = require_fixtures!();
    let _g = serial();
    // Game clip c24: source 1 s..4 s at timeline 0 s..3 s.
    let mut p = project((0, 1), (0, 0), 3, 3);
    run(
        &mut p,
        EditCommand::SetClipAudio {
            ids: vec![ClipId(24)],
            gain: None,
            fade_in: Some(secs(1)),
            fade_out: Some(secs(1)),
        },
    );
    let c = p.clips.iter().find(|c| c.id == ClipId(24)).unwrap();
    assert_eq!((c.fade_in, c.fade_out), (secs(1), secs(1)));
    let a = capture(&fixtures, &p);
    let blocks: Vec<(f64, f32)> = a
        .game_blocks
        .iter()
        .filter(|(t, ..)| *t <= 3_000_000_000)
        .map(|(t, x, _)| ((*t as f64 - 50_000_000.0) / 1e9, *x))
        .collect();
    let mut worst: f64 = 0.0;
    for (centre, amp) in &blocks {
        let want = if *centre < 1.0 {
            0.3 * centre
        } else if *centre > 2.0 {
            0.3 * (3.0 - centre)
        } else {
            0.3
        };
        let err = (*amp as f64 - want).abs();
        worst = worst.max(err);
        assert!(
            err <= (want * 0.1).max(0.012),
            "t={centre:.2}s amp {amp:.3} want {want:.3}"
        );
    }
    eprintln!(
        "fade: {} blocks, worst error {worst:.4} (full scale 0.3)",
        blocks.len()
    );
    // The mic track is untouched.
    near(mic(&a), 0.5, "mic during fades");
}

#[test]
fn sync_applies_mix_like_a_fresh_build() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let resolver = proxy_resolver(proxies(&fixtures));
    let p0 = base();
    let mut gt = build(&p0, resolver.clone(), Mode::Preview).unwrap();
    let mut p1 = p0.clone();
    run(
        &mut p1,
        EditCommand::SetTrackMix {
            id: A1,
            muted: Some(true),
            solo: None,
            gain: None,
        },
    );
    run(
        &mut p1,
        EditCommand::SetClipAudio {
            ids: vec![ClipId(24)],
            gain: Some(0.5),
            fade_in: Some(secs(1)),
            fade_out: None,
        },
    );
    let out = gt.sync(&p0, &p1).unwrap();
    eprintln!("sync outcome {out:?}");
    assert!(matches!(out, vodsmith_engine::SyncOutcome::Applied(_)));
    // The audio of the *synced* timeline, not of a fresh build.
    let a = capture_audio(&gt);
    near(mic(&a), 0.0, "synced mute: mic");
    near(
        game_at(&a, 0.5),
        0.5 * 0.5 * 0.3,
        "synced clip gain and fade at 0.5 s",
    );
    near(
        game_at(&a, 1.5),
        0.5 * 0.3,
        "synced clip gain after the fade",
    );
}

/// Amplitude at `centre` seconds: mean of the two 100 ms blocks around it.
fn game_at(a: &AudioAnalyzer, centre: f64) -> f32 {
    let at = |c: f64| {
        a.game_blocks
            .iter()
            .find(|(t, ..)| ((*t as f64 - 50_000_000.0) / 1e9 - c).abs() < 0.01)
            .unwrap()
            .1
    };
    (at(centre - 0.05) + at(centre + 0.05)) / 2.0
}

/// A fade is attached to the clip's source time; slipping the clip (in-point
/// change) through `sync` must move the control points with it.
#[test]
fn fade_follows_a_slip_through_sync() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let resolver = proxy_resolver(proxies(&fixtures));
    let mut p0 = project((0, 1), (0, 0), 3, 3);
    run(
        &mut p0,
        EditCommand::SetClipAudio {
            ids: vec![ClipId(24)],
            gain: None,
            fade_in: Some(secs(1)),
            fade_out: None,
        },
    );
    let mut gt = build(&p0, resolver, Mode::Preview).unwrap();
    let mut p1 = p0.clone();
    run(
        &mut p1,
        EditCommand::Slip {
            clip: ClipId(24),
            delta: secs(1),
        },
    );
    assert_eq!(
        p1.clips
            .iter()
            .find(|c| c.id == ClipId(24))
            .unwrap()
            .source_in,
        secs(2)
    );
    assert!(matches!(
        gt.sync(&p0, &p1).unwrap(),
        vodsmith_engine::SyncOutcome::Applied(_)
    ));
    let a = capture_audio(&gt);
    near(game_at(&a, 0.5), 0.15, "fade at 0.5 s after slip");
    near(game_at(&a, 1.5), 0.3, "full level after the fade");
}
