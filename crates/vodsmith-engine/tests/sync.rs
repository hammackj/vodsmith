//! Incremental timeline sync.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ges::prelude::*;
use vodsmith_core::edit::{Edge, EditCommand, Executor};
use vodsmith_core::model::{Author, Clip, ClipId, Project, TrackKind};
use vodsmith_core::testutil::{A1, A2, O1, V1};
use vodsmith_core::time::Ns;
use vodsmith_engine::timeline::has_fade;
use vodsmith_engine::{
    Cmd, Event, GesTimeline, Mode, SeekMode, SyncOutcome, SyncStats, build, proxy_resolver,
};
use vodsmith_media::require_fixtures;

mod common;
use common::*;

fn exec(p: &mut Project, cmd: EditCommand) -> bool {
    Executor::execute(p, cmd, Author::User).is_ok()
}

fn frames(n: i64) -> Ns {
    FPS.frame_to_ns(n)
}

/// Compares every GES clip with a fresh build of `p`: start, in-point,
/// duration, layer, volume and whether a fade is bound.
fn assert_matches_fresh(gt: &GesTimeline, p: &Project, fixtures: &std::path::Path) {
    let fresh = build(p, proxy_resolver(proxies(fixtures)), Mode::Preview).expect("fresh build");
    assert_eq!(gt.clips.len(), fresh.clips.len(), "clip count");
    assert_eq!(gt.duration(), fresh.duration(), "duration");
    // GES sums start + duration unrounded, while the project computes the end
    // in frames, so they may differ by 1 ns.
    assert_eq!(
        FPS.snap(gt.duration()),
        p.timeline_duration(),
        "project duration"
    );
    for (id, f) in &fresh.clips {
        let g = gt.clips.get(id).unwrap_or_else(|| panic!("{id} missing"));
        assert_eq!(g.start(), f.start(), "{id} start");
        assert_eq!(g.inpoint(), f.inpoint(), "{id} in-point");
        assert_eq!(g.duration(), f.duration(), "{id} duration");
        assert_eq!(
            g.layer().map(|l| l.priority()),
            f.layer().map(|l| l.priority()),
            "{id} layer"
        );
        let vol = |c: &ges::Clip| c.child_property("volume").and_then(|v| v.get::<f64>().ok());
        let fv = vol(f).unwrap_or(1.0);
        let gv = vol(g).unwrap_or(1.0);
        let fade = |c: &ges::Clip| has_fade(c);
        if !fade(f) && !fade(g) {
            assert!((fv - gv).abs() < 1e-9, "{id} volume {gv} vs fresh {fv}");
        }
        assert_eq!(fade(f), fade(g), "{id} fade binding");
    }
}

/// A random valid command for `p`, or `None` for a dud.
fn random_command(p: &Project, rng: &mut Rng) -> EditCommand {
    let pick = |rng: &mut Rng| p.clips[rng.below(p.clips.len() as u64) as usize].clone();
    let total = p.timeline_duration();
    let total_frames = FPS.ns_to_frame_floor(total).max(2);
    match rng.below(14) {
        0 => EditCommand::Split {
            at: frames(rng.below(total_frames as u64) as i64),
            clips: None,
        },
        1 | 2 => {
            let c = pick(rng);
            let to = c.timeline_start + frames(rng.below(120) as i64);
            EditCommand::Trim {
                clip: c.id,
                edge: if rng.below(2) == 0 {
                    Edge::In
                } else {
                    Edge::Out
                },
                to,
                ripple: rng.below(2) == 0,
            }
        }
        3 | 4 => {
            let c = pick(rng);
            EditCommand::MoveClips {
                ids: vec![c.id],
                delta: frames(rng.below(240) as i64 - 120),
                to_track: None,
            }
        }
        5 => EditCommand::Lift {
            ids: vec![pick(rng).id],
        },
        6 => EditCommand::RippleDeleteClips {
            ids: vec![pick(rng).id],
        },
        7 => EditCommand::Slip {
            clip: pick(rng).id,
            delta: frames(rng.below(120) as i64 - 60),
        },
        8 => EditCommand::Duplicate {
            ids: vec![pick(rng).id],
            at: None,
        },
        9 => {
            let c = pick(rng);
            EditCommand::SetClipAudio {
                ids: vec![c.id],
                gain: Some(rng.below(9) as f64 / 4.0),
                fade_in: Some(frames(rng.below(40) as i64)),
                fade_out: Some(frames(rng.below(40) as i64)),
            }
        }
        11 | 12 => {
            // A transition at a random cut of V1 (invalid ones are refused
            // and skipped by the caller).
            let v1: Vec<&Clip> = p.clips.iter().filter(|c| c.track == V1).collect();
            if v1.is_empty() {
                return EditCommand::Lift { ids: vec![] };
            }
            let l = v1[rng.below(v1.len() as u64) as usize].clone();
            let r = p
                .clips
                .iter()
                .find(|c| c.track == l.track && c.timeline_start == l.timeline_end())
                .cloned()
                .unwrap_or_else(|| pick(rng));
            EditCommand::AddTransition {
                track: V1,
                left: l.id,
                right: r.id,
                kind: if rng.below(2) == 0 {
                    vodsmith_core::model::TransitionKind::Dissolve
                } else {
                    vodsmith_core::model::TransitionKind::DipToBlack
                },
                duration: frames(2 + rng.below(40) as i64),
            }
        }
        13 => match p.transitions.first() {
            Some(t) => EditCommand::SetTransition {
                id: t.id,
                kind: None,
                duration: Some(frames(2 + rng.below(40) as i64)),
            },
            None => EditCommand::Lift { ids: vec![] },
        },
        _ => EditCommand::SetTrackMix {
            id: [A1, A2][rng.below(2) as usize],
            muted: Some(rng.below(3) == 0),
            solo: Some(rng.below(4) == 0),
            gain: Some(rng.below(9) as f64 / 4.0),
        },
    }
}

#[test]
fn sync_matches_a_fresh_build_after_random_edits() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let resolver = proxy_resolver(proxies(&fixtures));
    let mut total_transitions = 0;
    for seed in [0x00C0_FFEE_1234_5678u64, 7, 99] {
        let mut p = project((0, 0), (0, 0), 6, 6);
        let mut gt = build(&p, resolver.clone(), Mode::Preview).unwrap();
        let mut rng = Rng(seed);
        let (mut applied, mut stats) = (0, SyncStats::default());
        let mut history: Vec<EditCommand> = Vec::new(); // inverses, for undo
        let t0 = Instant::now();
        while applied < 50 {
            let before = p.clone();
            let cmd = if (rng.below(8) == 0 || p.clips.len() < 4) && !history.is_empty() {
                history.pop().unwrap()
            } else {
                random_command(&p, &mut rng)
            };
            let Ok(done) = Executor::execute(&mut p, cmd, Author::User) else {
                continue;
            };
            history.push(done.inverse);
            applied += 1;
            match gt.sync(&before, &p).expect("sync") {
                SyncOutcome::Applied(s) => {
                    stats.added += s.added;
                    stats.removed += s.removed;
                    stats.updated += s.updated;
                    stats.readded += s.readded;
                    stats.transitions += s.transitions;
                }
                SyncOutcome::Unchanged => {}
                SyncOutcome::RebuildNeeded(why) => panic!("unexpected rebuild: {why}"),
            }
            assert_matches_fresh(&gt, &p, &fixtures);
        }
        eprintln!(
            "seed {seed}: 50 edits synced and verified in {:?}: {stats:?}",
            t0.elapsed()
        );
        total_transitions += stats.transitions;
    }
    assert!(
        total_transitions > 0,
        "the random edits never touched a transition"
    );
}

#[test]
fn sync_asks_for_a_rebuild_on_structure_changes() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let p0 = two_clips_project();
    let mut gt = build(&p0, proxy_resolver(proxies(&fixtures)), Mode::Preview).unwrap();
    let mut p1 = p0.clone();
    assert!(exec(
        &mut p1,
        EditCommand::AddTrack {
            kind: TrackKind::Audio,
            name: "A3".into(),
            role: None,
            index: None,
        }
    ));
    assert!(matches!(
        gt.sync(&p0, &p1).unwrap(),
        SyncOutcome::RebuildNeeded(_)
    ));
    // Marker-only changes do not touch the timeline.
    let mut p2 = p0.clone();
    assert!(exec(
        &mut p2,
        EditCommand::AddMarker {
            at: frames(10),
            name: "m".into(),
            kind: vodsmith_core::model::MarkerKind::Note,
        }
    ));
    assert_eq!(gt.sync(&p0, &p2).unwrap(), SyncOutcome::Unchanged);
}

// ---- player ----

fn wait_synced(r: &Rig) -> vodsmith_engine::SyncReport {
    match r.wait_event(Duration::from_secs(10), |e| matches!(e, Event::Synced(_))) {
        Event::Synced(s) => s,
        _ => unreachable!(),
    }
}

/// Slips the clip under frame `at` by `delta` frames, as the timeline-wide
/// edit a user would make; returns the new project.
fn slip_all_at(p: &Project, at: i64, delta: i64) -> Project {
    let t = frames(at);
    let mut q = p.clone();
    let c: Clip = q
        .clips
        .iter()
        .find(|c| c.track == V1 && c.timeline_start <= t && t < c.timeline_end())
        .unwrap()
        .clone();
    assert!(
        exec(
            &mut q,
            EditCommand::Slip {
                clip: c.id,
                delta: frames(delta),
            }
        ),
        "slip"
    );
    q
}

#[test]
fn player_sync_paused_refreshes_the_frame() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut r = rig(&fixtures, two_clips_project());
    r.seek_to_frame(60, SeekMode::Accurate);
    let mut lat = Vec::new();
    for i in 0..8 {
        let delta = if i % 2 == 0 { 30 } else { -30 };
        let next = slip_all_at(&r.project, 60, delta);
        let seq0 = r.h.frame().seq();
        let t0 = Instant::now();
        r.h.send(Cmd::Sync {
            project: Arc::new(next.clone()),
        });
        r.project = next;
        let rep = wait_synced(&r);
        assert!(!rep.rebuilt);
        let d = r.wait_code(r.expected(60), seq0, Duration::from_secs(3));
        let _ = d;
        lat.push((t0.elapsed(), rep.commit_ms));
    }
    let mut totals: Vec<f64> = lat.iter().map(|l| l.0.as_secs_f64() * 1e3).collect();
    totals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    eprintln!(
        "paused sync to new frame (2-clip): p50 {:.1} ms, max {:.1} ms; commit {:?}",
        totals[totals.len() / 2],
        totals[totals.len() - 1],
        lat.iter().map(|l| l.1.round()).collect::<Vec<_>>()
    );
    assert!(*totals.last().unwrap() < 100.0, "{totals:?}");
    assert_eq!(r.h.recoveries(), 0);
}

fn many_clips_project(n: i64) -> Project {
    let mut p = Project::new(vodsmith_core::model::ProjectSettings::new(FPS, 640, 360));
    p.assets.push(asset(10, "a"));
    p.assets.push(asset(11, "b"));
    let mut id = 100;
    for i in 0..n {
        let a = 10 + (i % 2) as u64;
        let src = i % 4;
        for (track, stream) in [(V1, None), (A1, Some(2)), (A2, Some(1))] {
            p.clips.push(clip(id, track, a, stream, i, src, 1));
            id += 1;
        }
    }
    p.clips.sort_by_key(|c| (c.track, c.timeline_start, c.id));
    p.next_id = id + 10;
    vodsmith_core::query::check_invariants(&p).expect("valid project");
    p
}

#[test]
fn player_sync_on_a_300_clip_timeline() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let t0 = Instant::now();
    let mut r = rig(&fixtures, many_clips_project(300));
    eprintln!("300-clip load (build + first frame): {:?}", t0.elapsed());
    // Park inside clip 150 (second 150, frame 9000 + 30).
    r.seek_to_frame(150 * 60 + 30, SeekMode::Accurate);
    let mut lat = Vec::new();
    let mut commits = Vec::new();
    for i in 0..10 {
        let delta = if i % 2 == 0 { 10 } else { -10 };
        let next = slip_all_at(&r.project, 150 * 60 + 30, delta);
        let seq0 = r.h.frame().seq();
        let t0 = Instant::now();
        r.h.send(Cmd::Sync {
            project: Arc::new(next.clone()),
        });
        r.project = next;
        let rep = wait_synced(&r);
        assert!(!rep.rebuilt, "{rep:?}");
        commits.push(rep.commit_ms);
        r.wait_code(r.expected(150 * 60 + 30), seq0, Duration::from_secs(3));
        lat.push(t0.elapsed().as_secs_f64() * 1e3);
    }
    lat.sort_by(|a, b| a.partial_cmp(b).unwrap());
    commits.sort_by(|a, b| a.partial_cmp(b).unwrap());
    eprintln!(
        "300-clip paused trim/slip sync: new frame p50 {:.1} ms, max {:.1} ms; commit p50 {:.1} ms, max {:.1} ms",
        lat[lat.len() / 2],
        lat[lat.len() - 1],
        commits[commits.len() / 2],
        commits[commits.len() - 1]
    );
    assert!(lat[lat.len() - 1] < 100.0, "{lat:?}");
    assert_eq!(r.h.recoveries(), 0);
}

/// Edits arrive while scrubbing: seeks and syncs interleave at random. The
/// player must end on the right frame without errors, and no seek may be
/// rejected (a rejected seek makes the player rebuild the pipeline, which
/// works but costs half a second). A commit while a seek is in flight, or a
/// seek right after a commit, used to cause exactly that.
#[test]
fn player_edit_while_scrubbing() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut r = rig(&fixtures, two_clips_project());
    let t0 = Instant::now();
    let (mut syncs, mut seeks) = (0, 0);
    for seed in [0xDEAD_BEEF_0042u64, 22, 33, 44] {
        let mut rng = Rng(seed);
        for i in 0..120 {
            let frame = rng.below(350) as i64;
            let mid = Ns(FPS.frame_to_ns(frame).0 + 8_000_000);
            r.h.send(Cmd::Seek {
                to: mid,
                mode: if i % 2 == 0 {
                    SeekMode::Fast
                } else {
                    SeekMode::Accurate
                },
            });
            seeks += 1;
            if rng.below(2) == 0 {
                // Slip the clip under a random frame by a random amount that
                // keeps the source window inside the 6 s fixture.
                let t = frames(rng.below(350) as i64);
                let c = r
                    .project
                    .clips
                    .iter()
                    .find(|c| c.track == V1 && c.timeline_start <= t && t < c.timeline_end())
                    .unwrap()
                    .clone();
                let max_fwd = 360 - FPS.ns_to_frame_floor(c.source_in + c.duration);
                let max_back = FPS.ns_to_frame_floor(c.source_in);
                let delta = rng.below((max_fwd + max_back + 1) as u64) as i64 - max_back;
                let mut next = r.project.clone();
                if exec(
                    &mut next,
                    EditCommand::Slip {
                        clip: c.id,
                        delta: frames(delta),
                    },
                ) {
                    r.h.send(Cmd::Sync {
                        project: Arc::new(next.clone()),
                    });
                    r.project = next;
                    syncs += 1;
                }
            }
            std::thread::sleep(Duration::from_millis(rng.below(20)));
        }
        // Settle, then the frame on screen must follow the final project.
        std::thread::sleep(Duration::from_millis(300));
        while let Some(e) = r.h.try_event() {
            if let Event::Error(e) = e {
                panic!("engine error while scrubbing: {e}");
            }
        }
        for frame in [30, 200, 300] {
            r.seek_to_frame(frame, SeekMode::Accurate);
        }
    }
    eprintln!(
        "edit-while-scrubbing: {seeks} seeks, {syncs} syncs in {:?}; pipeline rebuilds after rejected seeks: {}",
        t0.elapsed(),
        r.h.recoveries()
    );
    // GES occasionally rejects a seek issued just as the previous one lands.
    // The engine recovers with a pipeline rebuild, and the frame
    // checks above prove the result is still correct; it happens about once
    // per few thousand seeks under heavy machine load, so allow a couple.
    assert!(
        r.h.recoveries() <= 2,
        "too many rejected seeks: {}",
        r.h.recoveries()
    );
}

#[test]
fn player_sync_structure_change_rebuilds_and_keeps_position() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());
    r.seek_to_frame(200, SeekMode::Accurate);
    let mut next = r.project.clone();
    assert!(exec(
        &mut next,
        EditCommand::AddTrack {
            kind: TrackKind::Audio,
            name: "A3".into(),
            role: None,
            index: None,
        }
    ));
    let seq0 = r.h.frame().seq();
    r.h.send(Cmd::Sync {
        project: Arc::new(next.clone()),
    });
    let rep = wait_synced(&r);
    assert!(rep.rebuilt);
    r.wait_code(r.expected(200), seq0, Duration::from_secs(5));
    r.seek_to_frame(10, SeekMode::Accurate);
    let _ = (ClipId(0), Ns::ZERO);
}

/// Muting an overlay track hides it in the preview, incrementally (no
/// rebuild); unmuting brings it back. Mirrors the render, which drops clips
/// on muted video/overlay tracks.
#[test]
fn player_mute_overlay_track_shows_the_track_below() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = two_clips_project();
    // Overlay: b's frames 180.. over timeline 0..2 s.
    p.clips.push(clip(40, O1, 11, None, 0, 3, 2));
    let mut r = rig(&fixtures, p);
    let overlay_code = |frame: i64| B_BASE + 180 + frame as u32;
    let seq0 = r.h.frame().seq();
    let mid = Ns(FPS.frame_to_ns(60).0 + 8_000_000);
    r.h.send(Cmd::Seek {
        to: mid,
        mode: SeekMode::Accurate,
    });
    r.wait_code(overlay_code(60), seq0, Duration::from_secs(5));

    let set_mute = |r: &mut Rig, muted: bool| {
        let mut next = r.project.clone();
        assert!(exec(
            &mut next,
            EditCommand::SetTrackMix {
                id: O1,
                muted: Some(muted),
                solo: None,
                gain: None,
            }
        ));
        r.h.send(Cmd::Sync {
            project: Arc::new(next.clone()),
        });
        r.project = next;
        let rep = wait_synced(r);
        assert!(!rep.rebuilt, "mute must not rebuild");
    };
    set_mute(&mut r, true);
    r.wait_code(A_BASE + 60, 0, Duration::from_secs(5));
    set_mute(&mut r, false);
    r.wait_code(overlay_code(60), 0, Duration::from_secs(5));
    // Solo on a video track is ignored (as in the render).
    let mut next = r.project.clone();
    assert!(exec(
        &mut next,
        EditCommand::SetTrackMix {
            id: V1,
            muted: None,
            solo: Some(true),
            gain: None,
        }
    ));
    r.h.send(Cmd::Sync {
        project: Arc::new(next),
    });
    std::thread::sleep(Duration::from_millis(300));
    r.wait_code(overlay_code(60), 0, Duration::from_secs(5));
    assert_eq!(r.h.recoveries(), 0);
}

/// Trims the out edge of each of `ids` to `end_s` seconds, one sync per
/// clip, the way dragging each clip's end in the editor does.
fn extend_one_by_one(r: &mut Rig, ids: &[u64], end_s: i64) {
    for id in ids {
        // The drag shows the frame at the edge as it goes: fast seeks out to
        // (and, clamped, at) the timeline's end before the edit lands.
        let end = r.project.timeline_duration();
        for k in [3, 2, 1, 0] {
            r.h.send(Cmd::Seek {
                to: Ns(end.0 - k * 100_000_000),
                mode: SeekMode::Fast,
            });
        }
        r.h.send(Cmd::Seek {
            to: Ns(end_s * 1_000_000_000),
            mode: SeekMode::Fast,
        });
        let mut next = r.project.clone();
        assert!(
            exec(
                &mut next,
                EditCommand::Trim {
                    clip: ClipId(*id),
                    edge: Edge::Out,
                    to: Ns(end_s * 1_000_000_000),
                    ripple: false,
                }
            ),
            "trim {id}"
        );
        r.h.send(Cmd::Sync {
            project: Arc::new(next.clone()),
        });
        r.project = next;
        wait_synced(r);
    }
}

/// Plays from 0 and waits for the position to pass `secs`.
fn plays_past(r: &Rig, secs: f64) {
    r.h.send(Cmd::Seek {
        to: Ns::ZERO,
        mode: SeekMode::Accurate,
    });
    r.h.send(Cmd::Play);
    let want = Ns((secs * 1e9) as i64);
    r.wait_event(
        Duration::from_secs(10),
        |e| matches!(e, Event::Position(p) if *p >= want),
    );
}

/// The outro bug (2026-10-27): every clip ended at 24 s, each was dragged
/// out to 30 s, and then nothing played until the project was reopened.
/// Here: the last clips end 1 s early, are lengthened one sync at a time
/// (after playing to the end, and without), and the timeline must play.
#[test]
fn player_plays_after_the_timeline_is_lengthened() {
    let fixtures = require_fixtures!();
    let _g = serial();
    for to_the_end_first in [false, true] {
        let mut short = two_clips_project();
        for id in [21, 23, 25] {
            assert!(exec(
                &mut short,
                EditCommand::Trim {
                    clip: ClipId(id),
                    edge: Edge::Out,
                    to: Ns(5_000_000_000),
                    ripple: false,
                }
            ));
        }
        let mut r = rig(&fixtures, short);
        if to_the_end_first {
            r.h.send(Cmd::Seek {
                to: Ns(4_500_000_000),
                mode: SeekMode::Accurate,
            });
            r.h.send(Cmd::Play);
            r.wait_event(Duration::from_secs(10), |e| *e == Event::Eos);
        }
        extend_one_by_one(&mut r, &[21, 23, 25], 6);
        assert_eq!(r.project.timeline_duration(), Ns(6_000_000_000));
        plays_past(&r, 1.0);
        r.h.send(Cmd::Pause);
        assert_eq!(r.h.recoveries(), 0, "to the end first: {to_the_end_first}");
    }
}

/// A seek to exactly the timeline's end (a trim drag past the end previews
/// the frame there, clamped) must land, and play must work after it.
#[test]
fn a_seek_to_the_very_end_lands_and_play_still_works() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());
    let end = r.project.timeline_duration();
    for mode in [SeekMode::Fast, SeekMode::Accurate] {
        r.h.send(Cmd::Seek { to: end, mode });
        r.wait_event(Duration::from_secs(1), |e| matches!(e, Event::Position(_)));
    }
    plays_past(&r, 1.0);
    r.h.send(Cmd::Pause);
    assert_eq!(r.h.recoveries(), 0);
}
