//! Transitions and video fades in the engine, on the frame-code
//! fixtures.
//!
//! Project: A (source 1..4 s) at 0..3 s, B (source 2..5 s) at 3..6 s on V1,
//! each with its Voice (A1) and Game (A2) audio linked to it; 60 fps, so the
//! cut is frame 180. A's code at timeline frame f is `A_BASE + 60 + f`, B's is
//! `B_BASE + 120 + (f - 180)`, also inside an overlap (the clips continue
//! their source).
//!
//! Pixel checks read the 20 cells of the frame-code strip: a white cell is
//! luma 255 and a black one 0, so a cell where A is white and B black reads
//! `255 * (1 - w)` in a blend with B's weight `w`.

use std::time::{Duration, Instant};

use ges::prelude::*;
use vodsmith_core::edit::{EditCommand, Executor};
use vodsmith_core::model::{Author, ClipId, LinkId, Project, TransitionId, TransitionKind};
use vodsmith_core::testutil::{A1, A2, V1, secs};
use vodsmith_core::time::Ns;
use vodsmith_engine::timeline::has_fade;
use vodsmith_engine::{
    Cmd, Event, GesTimeline, Mode, SeekMode, SyncOutcome, build, proxy_resolver,
};
use vodsmith_media::require_fixtures;

mod common;
use common::*;

fn run(p: &mut Project, cmd: EditCommand) {
    Executor::execute(p, cmd, Author::User).expect("command");
}

fn frames(n: i64) -> Ns {
    FPS.frame_to_ns(n)
}

/// A then B (see the module docs), the video and audio of each linked.
fn linked() -> Project {
    let mut p = project((0, 1), (0, 2), 3, 3);
    for c in &mut p.clips {
        c.link_group = Some(LinkId(if c.timeline_start == Ns::ZERO { 1 } else { 2 }));
    }
    p
}

fn with(kind: TransitionKind, duration: Ns) -> Project {
    let mut p = linked();
    add(&mut p, kind, duration);
    p
}

fn add(p: &mut Project, kind: TransitionKind, duration: Ns) {
    run(
        p,
        EditCommand::AddTransition {
            track: V1,
            left: ClipId(20),
            right: ClipId(21),
            kind,
            duration,
        },
    );
}

/// Luma of each of the 20 code cells and the mean luma of the whole frame.
struct Probe {
    cells: [f64; 20],
    mean: f64,
}

fn probe(data: &[u8], width: usize) -> Probe {
    let luma = |p: &[u8]| (f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])) / 3.0;
    let mean =
        data.as_chunks::<4>().0.iter().map(|p| luma(p)).sum::<f64>() / (data.len() / 4) as f64;
    Probe {
        cells: cell_lumas(data, width),
        mean,
    }
}

const TOL: f64 = 16.0;

/// Seeks to `frame` and waits until the strip matches `want` within [`TOL`];
/// returns the deviation. Panics with the last reading on a timeout.
fn shows(r: &Rig, frame: i64, want: &[f64; 20], what: &str) -> f64 {
    let seq0 = r.h.frame().seq();
    let mid = Ns(FPS.frame_to_ns(frame).0 + 8_000_000);
    r.h.send(Cmd::Seek {
        to: mid,
        mode: SeekMode::Accurate,
    });
    r.watchdog.pet();
    let t0 = Instant::now();
    loop {
        let (seq, p) =
            r.h.frame()
                .with_latest(|f| (f.seq, (f.seq > 0).then(|| probe(&f.data, f.width as usize))));
        if let Some(p) = p
            && seq > seq0
        {
            let d = deviation(&p.cells, want);
            if d <= TOL {
                eprintln!(
                    "{what}: frame {frame} strip deviation {d:.1}, mean luma {:.1}",
                    p.mean
                );
                return d;
            }
            if t0.elapsed() > Duration::from_secs(4) {
                panic!(
                    "{what}: frame {frame}: deviation {d:.1}, got {:?}, want {want:?}",
                    p.cells
                );
            }
        } else if t0.elapsed() > Duration::from_secs(4) {
            panic!("{what}: frame {frame}: no new frame");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn black() -> [f64; 20] {
    [0.0; 20]
}

#[test]
fn dissolve_middle_frame_is_a_50_50_blend_and_the_rest_is_untouched() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, with(TransitionKind::Dissolve, secs(1)));
    // Outside the 150..210 overlap: the plain sources.
    for f in [100, 149] {
        shows(&r, f, &expect(a_code(f), 1.0, 0, 0.0), "before");
    }
    for f in [211, 300] {
        shows(&r, f, &expect(0, 0.0, b_code(f), 1.0), "after");
    }
    // Inside, B's weight grows linearly: 0 at 150, 0.5 at the cut, 1 at 210.
    let mut worst: f64 = 0.0;
    for (f, w) in [(150, 0.0), (165, 0.25), (180, 0.5), (195, 0.75), (210, 1.0)] {
        worst = worst.max(shows(
            &r,
            f,
            &expect(a_code(f), 1.0 - w, b_code(f), w),
            &format!("blend w={w}"),
        ));
    }
    eprintln!("dissolve: worst cell deviation {worst:.1} of 255");
}

#[test]
fn odd_dissolve_splits_n_over_two_rounded_down_into_the_left_clip() {
    let fixtures = require_fixtures!();
    let _g = serial();
    // 5 frames: 2 in A (178..180), 3 in B (180..183).
    let p = with(TransitionKind::Dissolve, frames(5));
    let gt = build(&p, proxy_resolver(proxies(&fixtures)), Mode::Preview).unwrap();
    let ge = |id: u64| {
        let c = &gt.clips[&ClipId(id)];
        (c.start(), c.inpoint(), c.duration())
    };
    let ns = |n: i64| ges::gst::ClockTime::from_nseconds(frames(n).0 as u64);
    // A extends by B's share (3), B starts early by A's share (2).
    assert_eq!(ge(20), (ns(0), ns(60), ns(180 + 3)));
    assert_eq!(ge(21), (ns(178), ns(120 - 2), ns(180 + 2)));
    let d = gt.dissolves[0];
    assert_eq!((d.overlap.start, d.overlap.end), (frames(178), frames(183)));
    // The outgoing clip fades out over the whole overlap, linked audio too.
    let fade = |id: u64| has_fade(&gt.clips[&ClipId(id)]);
    assert!(fade(20) && !fade(21) && fade(22) && fade(23));
}

/// GES stacks a later-added clip below; the engine fixes the order when the
/// incoming clip happens to be added first.
#[test]
fn dissolve_blends_when_the_incoming_clip_was_added_first() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = with(TransitionKind::Dissolve, secs(1));
    p.clips.reverse();
    let r = rig(&fixtures, p);
    shows(
        &r,
        180,
        &expect(a_code(180), 0.5, b_code(180), 0.5),
        "reversed order",
    );
    shows(
        &r,
        165,
        &expect(a_code(165), 0.75, b_code(165), 0.25),
        "reversed order",
    );
}

#[test]
fn dip_to_black_middle_frame_is_black() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, with(TransitionKind::DipToBlack, secs(1)));
    shows(&r, 100, &expect(a_code(100), 1.0, 0, 0.0), "before");
    shows(&r, 150, &expect(a_code(150), 1.0, 0, 0.0), "fade starts");
    // A fades out over 150..180, B in over 180..210 (linear alpha).
    shows(&r, 165, &expect(a_code(165), 0.5, 0, 0.0), "A half");
    shows(&r, 180, &black(), "the cut");
    shows(&r, 195, &expect(0, 0.0, b_code(195), 0.5), "B half");
    shows(&r, 210, &expect(0, 0.0, b_code(210), 1.0), "fade ends");
    shows(&r, 300, &expect(0, 0.0, b_code(300), 1.0), "after");
}

#[test]
fn video_fade_in_starts_black_and_ends_on_the_source_frame() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = linked();
    run(
        &mut p,
        EditCommand::SetClipFades {
            clips: vec![ClipId(20)],
            fade_in: Some(secs(1)),
            fade_out: None,
        },
    );
    let r = rig(&fixtures, p);
    shows(&r, 0, &black(), "first frame");
    shows(&r, 30, &expect(a_code(30), 0.5, 0, 0.0), "half way");
    shows(&r, 60, &expect(a_code(60), 1.0, 0, 0.0), "after the fade");
    shows(&r, 100, &expect(a_code(100), 1.0, 0, 0.0), "later");
}

#[test]
fn video_fade_out_ends_black_on_the_last_frame() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = linked();
    run(
        &mut p,
        EditCommand::SetClipFades {
            clips: vec![ClipId(21)],
            fade_in: None,
            fade_out: Some(secs(1)),
        },
    );
    let r = rig(&fixtures, p);
    shows(
        &r,
        300,
        &expect(0, 0.0, b_code(300), 1.0),
        "before the fade",
    );
    shows(&r, 330, &expect(0, 0.0, b_code(330), 0.5), "half way");
    // The last frame (359) has alpha 1/60: nearly black.
    shows(
        &r,
        359,
        &expect(0, 0.0, b_code(359), 1.0 / 60.0),
        "last frame",
    );
}

/// Audio of `p` through the real pipeline; 100 ms blocks at 220 Hz (A's
/// game tone) and 330 Hz (B's), centred `t - 50 ms`.
fn game_blocks(
    fixtures: &std::path::Path,
    p: &Project,
) -> vodsmith_media::testsupport::AudioAnalyzer {
    let gt = build(p, proxy_resolver(proxies(fixtures)), Mode::Preview).expect("build");
    capture_audio(&gt)
}

/// Checks the 220/330 Hz amplitudes against `want(centre) -> (a, b)` for
/// every block centred in `from..to` seconds. Returns the worst error.
fn check_tones(
    a: &vodsmith_media::testsupport::AudioAnalyzer,
    from: f64,
    to: f64,
    want: impl Fn(f64) -> (f64, f64),
) -> f64 {
    let mut worst: f64 = 0.0;
    let mut n = 0;
    for (t, a220, a330) in &a.game_blocks {
        let c = (*t as f64 - 50_000_000.0) / 1e9;
        if c < from || c > to {
            continue;
        }
        let (wa, wb) = want(c);
        let err = (f64::from(*a220) - wa)
            .abs()
            .max((f64::from(*a330) - wb).abs());
        worst = worst.max(err);
        n += 1;
        assert!(
            err <= 0.02,
            "t={c:.2}s: 220 Hz {a220:.3} (want {wa:.3}), 330 Hz {a330:.3} (want {wb:.3})"
        );
    }
    assert!(n >= 8, "only {n} blocks");
    worst
}

#[test]
fn audio_crossfades_across_a_dissolve_without_a_gap_or_click() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let a = game_blocks(&fixtures, &with(TransitionKind::Dissolve, secs(1)));
    // 2.5..3.5 s: A's tone ramps 0.3 -> 0, B's 0 -> 0.3; the level of the
    // two together stays 0.3 (amplitudes of two tones add linearly).
    let worst = check_tones(&a, 0.6, 5.4, |c| {
        let w = ((c - 2.5) / 1.0).clamp(0.0, 1.0);
        (0.3 * (1.0 - w), 0.3 * w)
    });
    let sum_worst = a
        .game_blocks
        .iter()
        .filter(|(t, ..)| (2.4e9..3.6e9).contains(&(*t as f64)))
        .map(|(_, x, y)| (f64::from(x + y) - 0.3).abs())
        .fold(0.0, f64::max);
    eprintln!("dissolve audio: worst tone error {worst:.4}, worst |A+B-0.3| {sum_worst:.4}");
    assert!(sum_worst <= 0.03);
    assert!(a.jumps.is_empty(), "clicks: {:?}", a.jumps);
    assert!(
        a.zero_runs
            .iter()
            .all(|(t, _)| *t < 50_000_000 || *t > 5_900_000_000),
        "gaps: {:?}",
        a.zero_runs
    );
    assert!(a.ts_gaps.is_empty(), "timestamp gaps: {:?}", a.ts_gaps);
}

#[test]
fn audio_dips_across_dip_to_black() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let a = game_blocks(&fixtures, &with(TransitionKind::DipToBlack, secs(1)));
    // A fades out over 2.5..3.0, B in over 3.0..3.5.
    let worst = check_tones(&a, 0.6, 5.4, |c| {
        let out = ((3.0 - c) / 0.5).clamp(0.0, 1.0);
        let inn = ((c - 3.0) / 0.5).clamp(0.0, 1.0);
        (0.3 * out, 0.3 * inn)
    });
    eprintln!("dip audio: worst tone error {worst:.4}");
    assert!(a.jumps.is_empty(), "clicks: {:?}", a.jumps);
}

/// The GES side of `p` as (start, inpoint, duration) per clip.
fn ges_clips(gt: &GesTimeline) -> Vec<(ClipId, u64, u64, u64)> {
    let mut v: Vec<_> = gt
        .clips
        .iter()
        .map(|(id, c)| {
            (
                *id,
                c.start().nseconds(),
                c.inpoint().nseconds(),
                c.duration().nseconds(),
            )
        })
        .collect();
    v.sort();
    v
}

fn ges_dissolves(gt: &GesTimeline) -> Vec<(TransitionId, ClipId, ClipId)> {
    let mut v: Vec<_> = gt
        .dissolves
        .iter()
        .map(|d| (d.id, d.left, d.right))
        .collect();
    v.sort();
    v
}

/// The left clip of every dissolve is stacked above the right one.
fn assert_stacked(gt: &GesTimeline) {
    let z = |id: ClipId| {
        gt.clips[&id]
            .child_property("zorder")
            .and_then(|v| v.get::<u32>().ok())
            .expect("zorder")
    };
    for d in &gt.dissolves {
        assert!(z(d.left) > z(d.right), "{d:?} not stacked");
    }
}

#[test]
fn sync_adds_changes_and_removes_a_transition_like_a_fresh_build() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let resolver = proxy_resolver(proxies(&fixtures));
    let p0 = linked();
    let mut gt = build(&p0, resolver.clone(), Mode::Preview).unwrap();
    let fresh = |p: &Project| build(p, resolver.clone(), Mode::Preview).unwrap();

    let step = |gt: &mut GesTimeline, before: &Project, after: &Project, what: &str| {
        let SyncOutcome::Applied(s) = gt.sync(before, after).expect(what) else {
            panic!("{what}: nothing applied");
        };
        eprintln!("{what}: {s:?}");
        let f = fresh(after);
        assert_eq!(ges_clips(gt), ges_clips(&f), "{what}: clips");
        assert_eq!(ges_dissolves(gt), ges_dissolves(&f), "{what}: dissolves");
        assert_stacked(gt);
        assert_eq!(gt.duration(), f.duration(), "{what}: duration");
        s
    };

    // Add a dissolve: the 2 video and 4 audio clips involved change in
    // place, nothing is re-added.
    let mut p1 = p0.clone();
    add(&mut p1, TransitionKind::Dissolve, secs(1));
    let s = step(&mut gt, &p0, &p1, "add");
    assert_eq!(
        (s.updated, s.readded, s.added, s.removed, s.transitions),
        (6, 0, 0, 0, 1)
    );
    assert_eq!(gt.dissolves.len(), 1);

    // Shorten it: the same clips change again.
    let id = p1.transitions[0].id;
    let mut p2 = p1.clone();
    run(
        &mut p2,
        EditCommand::SetTransition {
            id,
            kind: None,
            duration: Some(frames(30)),
        },
    );
    let s = step(&mut gt, &p1, &p2, "shorten");
    assert_eq!((s.readded, s.added, s.removed), (0, 0, 0));
    assert_eq!(s.transitions, 1);

    // Dissolve -> dip to black: no overlap any more.
    let mut p3 = p2.clone();
    run(
        &mut p3,
        EditCommand::SetTransition {
            id,
            kind: Some(TransitionKind::DipToBlack),
            duration: None,
        },
    );
    step(&mut gt, &p2, &p3, "to dip");
    assert!(gt.dissolves.is_empty());

    // Back to a dissolve, then remove it.
    let mut p4 = p3.clone();
    run(
        &mut p4,
        EditCommand::SetTransition {
            id,
            kind: Some(TransitionKind::Dissolve),
            duration: None,
        },
    );
    step(&mut gt, &p3, &p4, "to dissolve");
    let mut p5 = p4.clone();
    run(&mut p5, EditCommand::RemoveTransition { id });
    let s = step(&mut gt, &p4, &p5, "remove");
    assert_eq!((s.updated, s.readded, s.transitions), (6, 0, 1));
    assert!(gt.dissolves.is_empty());
    assert_eq!(ges_clips(&gt), ges_clips(&fresh(&p0)), "back to the start");

    // A video fade added and removed changes only that clip.
    let mut p6 = p5.clone();
    run(
        &mut p6,
        EditCommand::SetClipFades {
            clips: vec![ClipId(20)],
            fade_in: Some(secs(1)),
            fade_out: None,
        },
    );
    assert_eq!(
        gt.sync(&p5, &p6).unwrap(),
        SyncOutcome::Applied(Default::default())
    );
    let v = has_fade(&gt.clips[&ClipId(20)]);
    assert!(v, "alpha fade bound");
    assert_eq!(
        gt.sync(&p6, &p5).unwrap(),
        SyncOutcome::Applied(Default::default())
    );
    let v = has_fade(&gt.clips[&ClipId(20)]);
    assert!(!v, "alpha fade unbound");
    let _ = (A1, A2);
}

#[test]
fn preview_follows_a_transition_added_and_removed_while_paused() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let p0 = linked();
    let r = rig(&fixtures, p0.clone());
    let plain = expect(0, 0.0, b_code(180), 1.0);
    shows(&r, 180, &plain, "no transition");

    let sync = |p: &Project| {
        r.h.send(Cmd::Sync {
            project: std::sync::Arc::new(p.clone()),
        });
        let Event::Synced(s) =
            r.wait_event(Duration::from_secs(10), |e| matches!(e, Event::Synced(_)))
        else {
            unreachable!()
        };
        assert!(!s.rebuilt, "incremental: {s:?}");
        s
    };

    let mut p1 = p0.clone();
    add(&mut p1, TransitionKind::Dissolve, secs(1));
    sync(&p1);
    shows(
        &r,
        180,
        &expect(a_code(180), 0.5, b_code(180), 0.5),
        "dissolve added",
    );
    shows(&r, 149, &expect(a_code(149), 1.0, 0, 0.0), "before it");

    let id = p1.transitions[0].id;
    let mut p2 = p1.clone();
    run(
        &mut p2,
        EditCommand::SetTransition {
            id,
            kind: Some(TransitionKind::DipToBlack),
            duration: None,
        },
    );
    sync(&p2);
    shows(&r, 180, &black(), "changed to dip");

    let mut p3 = p2.clone();
    run(&mut p3, EditCommand::RemoveTransition { id });
    sync(&p3);
    shows(&r, 180, &plain, "removed");
    shows(
        &r,
        165,
        &expect(a_code(165), 1.0, 0, 0.0),
        "removed, inside the old region",
    );
}

/// Fades and transitions changed over and over while playing. Every change
/// rewrites `volume` and `alpha` control points under the streaming threads.
/// Replacing the control bindings instead crashed: GStreamer walks an
/// element's binding list in `gst_object_sync_values` without a lock.
#[test]
fn fades_and_transitions_change_while_playing() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let p0 = linked();
    let r = rig(&fixtures, p0.clone());
    let restart = || {
        r.h.send(Cmd::Seek {
            to: frames(140),
            mode: SeekMode::Accurate,
        });
        r.h.send(Cmd::Play);
    };
    restart();
    let mut p = p0;
    for i in 0..40i64 {
        let mut next = p.clone();
        match i % 4 {
            0 => add(&mut next, TransitionKind::Dissolve, secs(1)),
            1 => {
                run(
                    &mut next,
                    EditCommand::SetClipFades {
                        clips: vec![ClipId(20), ClipId(21)],
                        fade_in: Some(frames(10 + i)),
                        fade_out: Some(frames(5 + i)),
                    },
                );
                run(
                    &mut next,
                    EditCommand::SetClipAudio {
                        ids: vec![ClipId(22), ClipId(23)],
                        gain: Some(0.5 + 0.01 * i as f64),
                        fade_in: Some(frames(10 + i)),
                        fade_out: Some(frames(5 + i)),
                    },
                );
            }
            2 => {
                let id = next.transitions[0].id;
                run(&mut next, EditCommand::RemoveTransition { id });
            }
            _ => {
                run(
                    &mut next,
                    EditCommand::SetClipFades {
                        clips: vec![ClipId(20), ClipId(21)],
                        fade_in: Some(Ns::ZERO),
                        fade_out: Some(Ns::ZERO),
                    },
                );
                run(
                    &mut next,
                    EditCommand::SetClipAudio {
                        ids: vec![ClipId(22), ClipId(23)],
                        gain: Some(1.0),
                        fade_in: Some(Ns::ZERO),
                        fade_out: Some(Ns::ZERO),
                    },
                );
            }
        }
        r.h.send(Cmd::Sync {
            project: std::sync::Arc::new(next.clone()),
        });
        let Event::Synced(s) =
            r.wait_event(Duration::from_secs(10), |e| matches!(e, Event::Synced(_)))
        else {
            unreachable!()
        };
        assert!(!s.rebuilt, "edit {i} applied incrementally: {s:?}");
        p = next;
        // The sync re-seeks and playback goes on; keep it near the cut.
        if i % 8 == 7 {
            restart();
        }
    }
}
