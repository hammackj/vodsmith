//! Engine tests on the synthetic fixtures (`scripts/gen-fixtures.sh`); they
//! skip cleanly when the fixtures are missing.
//!
//! GES allows one valid thread per timeline and the engine needs the global
//! default `MainContext`, so every test takes `SERIAL`.

use std::time::{Duration, Instant};

use ges::prelude::*;
use vodsmith_core::time::{Ns, Range};
use vodsmith_engine::{
    Cmd, Event, MediaResolver, Mode, PlayState, SeekMode, build, proxy_resolver,
};
use vodsmith_media::require_fixtures;

mod common;
use common::*;

#[test]
fn builds_two_clip_timeline() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let proxy_root = proxies(&fixtures);
    // A: source 1 s..3 s at 0; B: source 2 s..4 s at 2 s.
    let p = project((0, 1), (0, 2), 2, 2);
    let gt = build(&p, proxy_resolver(proxy_root), Mode::Preview).expect("build");
    assert_eq!(gt.duration(), p.timeline_duration());
    assert_eq!(gt.clips.len(), p.clips.len());
    for c in &p.clips {
        let g = &gt.clips[&c.id];
        assert_eq!(g.start().nseconds() as i64, c.timeline_start.0, "{}", c.id);
        assert_eq!(g.inpoint().nseconds() as i64, c.source_in.0, "{}", c.id);
        assert_eq!(g.duration().nseconds() as i64, c.duration.0, "{}", c.id);
    }
    // Track restriction caps pin I420 (decision 0003, bug 2).
    let caps = gt.video_track.restriction_caps().expect("video caps");
    let s = caps.structure(0).unwrap();
    assert_eq!(s.get::<&str>("format").unwrap(), "I420");
    assert_eq!(
        (s.get::<i32>("width"), s.get::<i32>("height")),
        (Ok(960), Ok(540))
    );
    // Render mode uses the project size.
    let r = build(&p, proxy_resolver(proxies(&fixtures)), Mode::Render).expect("render build");
    let s = r.video_track.restriction_caps().unwrap();
    assert_eq!(s.structure(0).unwrap().get::<i32>("width"), Ok(640));
}

#[test]
fn missing_media_is_an_error() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let p = project((0, 0), (0, 0), 2, 2);
    let none: MediaResolver = std::sync::Arc::new(|_, _| None);
    assert!(build(&p, none, Mode::Preview).is_err());
    let _ = fixtures;
}

// ---- player ----

#[test]
fn player_seek_play_step() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());

    // Seek within a clip, across the cut, and back.
    let mut lat = vec![];
    for (frame, mode) in [
        (120, SeekMode::Accurate),
        (300, SeekMode::Accurate),
        (40, SeekMode::Fast),
        (200, SeekMode::Fast),
        (179, SeekMode::Accurate),
        (180, SeekMode::Accurate),
    ] {
        let d = r.seek_to_frame(frame, mode);
        eprintln!("seek frame {frame} {mode:?}: {d:?}");
        lat.push((frame, d));
    }
    assert!(lat[0].1 < Duration::from_millis(150), "{lat:?}");
    // Allow one cold cross-clip seek to exceed 150 ms on a busy machine.
    assert!(
        lat.iter().all(|(_, d)| *d < Duration::from_millis(500)),
        "{lat:?}"
    );

    // Play 2 s from frame 30.
    r.seek_to_frame(30, SeekMode::Accurate);
    r.h.send(Cmd::Play);
    r.wait_event(Duration::from_secs(2), |e| {
        *e == Event::StateChanged(PlayState::Playing)
    });
    let seq0 = r.h.frame().seq();
    std::thread::sleep(Duration::from_secs(2));
    let frames = r.h.frame().seq() - seq0;
    r.h.send(Cmd::Pause);
    r.wait_event(Duration::from_secs(2), |e| {
        *e == Event::StateChanged(PlayState::Paused)
    });
    let Event::Position(pos) =
        r.wait_event(Duration::from_secs(2), |e| matches!(e, Event::Position(_)))
    else {
        unreachable!()
    };
    eprintln!("played 2 s: {frames} frames, paused at {pos}");
    assert!((105..=125).contains(&frames), "frames {frames}");
    let f = FPS.ns_to_frame_floor(pos);
    assert!((30 + 100..=30 + 135).contains(&f), "paused at frame {f}");
    std::thread::sleep(Duration::from_millis(100));
    // The frame on screen is the paused position.
    assert_eq!(r.code(), r.expected(f), "paused frame code");

    // Step +1, +1, -1.
    for (n, want) in [(1, f + 1), (1, f + 2), (-1, f + 1)] {
        let seq0 = r.h.frame().seq();
        let t0 = Instant::now();
        r.h.send(Cmd::Step(n));
        let d = r.wait_code(r.expected(want), seq0, Duration::from_secs(2));
        eprintln!("step {n:+}: {d:?} (since send {:?})", t0.elapsed());
        assert!(d < Duration::from_millis(150));
    }
}

#[test]
fn player_loop_range() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());
    r.h.send(Cmd::SetLoop(Some(Range::new(
        Ns(500_000_000),
        Ns(1_000_000_000),
    ))));
    r.seek_to_frame(30, SeekMode::Accurate);
    r.h.send(Cmd::Play);
    let mut min = i64::MAX;
    let mut max = 0;
    let t0 = Instant::now();
    let mut wraps = 0;
    let mut last = 0;
    while t0.elapsed() < Duration::from_millis(2500) {
        let f = r.h.frame().with_latest(|f| f.position.0);
        if f < last - 100_000_000 {
            wraps += 1;
        }
        last = f;
        if f > 0 {
            min = min.min(f);
            max = max.max(f);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    eprintln!("loop: positions {min}..{max} ns, {wraps} wraps");
    assert!(wraps >= 2, "wraps {wraps}");
    // The loop point is polled every few ms and frames already queued in the
    // sinks still show, so the last position can overshoot the 1.0 s end by
    // several frames when the machine is busy (0.1 s on a quiet one, 0.14 s
    // seen under load). It must stay close, not exact.
    assert!(max <= 1_300_000_000, "max {max}");
    assert!(min > 400_000_000, "min {min}");
}

#[test]
fn player_rate_2x() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());

    // 2x forward.
    r.seek_to_frame(0, SeekMode::Accurate);
    r.h.send(Cmd::SetRate(2.0));
    r.h.send(Cmd::Play);
    std::thread::sleep(Duration::from_secs(1));
    let p2 = r.h.frame().with_latest(|f| f.position.0);
    eprintln!("2x for 1 s: position {p2}");
    assert!(p2 > 1_500_000_000 && p2 < 2_600_000_000, "{p2}");
    r.h.send(Cmd::Pause);
}

#[test]
fn player_rate_reverse() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());
    // Reverse from 2 s.
    r.h.send(Cmd::SetRate(-1.0));
    r.seek_to_frame(120, SeekMode::Accurate);
    r.h.send(Cmd::Play);
    std::thread::sleep(Duration::from_millis(1000));
    let seq0 = r.h.frame().seq();
    let p_a = r.h.frame().with_latest(|f| f.position.0);
    std::thread::sleep(Duration::from_millis(500));
    let p_b = r.h.frame().with_latest(|f| f.position.0);
    let n = r.h.frame().seq() - seq0;
    eprintln!("reverse: {p_a} -> {p_b}, {n} frames in 0.5 s");
    r.h.send(Cmd::Pause);
    assert!(p_b < p_a, "reverse playback did not move backwards");
}

/// Dragging the playhead at 1x, 10x and 60x shows at least 15 distinct
/// frames per second. Mimics the ruler: a pointer event every 16 ms, a Fast
/// seek only when the target frame changes, an Accurate seek on release.
///
/// A quiet machine shows ~55 fps at 1x and 10x and ~23 at 60x. Every Fast
/// seek at 10x and 60x decodes from a keyframe, so when the CPUs are
/// oversubscribed (other builds or renders on the machine; 128 busy loops on
/// 32 cores reproduce it) 10x falls to ~8 fps. That is load, not the engine:
/// it happened with no other GES thread around, the default-context dispatch
/// was never skipped, and a thread loading assets the whole time (the
/// dispatch skipped half its rounds) left the rate unchanged. So a speed
/// below the bar is measured again, up to `ATTEMPTS` times; a real
/// regression (seeks not coalesced, the engine blocking) fails every time.
#[test]
fn player_scrub_shows_15_frames_per_second() {
    const ATTEMPTS: usize = 3;
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());
    let dur_ns = r.project.timeline_duration().0 as f64;
    let last_frame = FPS.ns_to_frame_floor(r.project.timeline_duration()) - 1;
    for speed in [1.0f64, 10.0, 60.0] {
        let mut rates = vec![];
        for _ in 0..ATTEMPTS {
            let fps = scrub_fps(&r, speed, dur_ns, last_frame);
            rates.push(fps);
            // Release: the exact frame appears.
            r.seek_to_frame(100, SeekMode::Accurate);
            if fps >= 15.0 {
                break;
            }
        }
        assert!(
            rates.iter().any(|&f| f >= 15.0),
            "{speed}x scrub shows only {rates:.1?} fps in {ATTEMPTS} attempts"
        );
    }
}

/// Drags the playhead for 3 s at `speed` x real time; returns frames shown
/// per second.
fn scrub_fps(r: &Rig, speed: f64, dur_ns: f64, last_frame: i64) -> f64 {
    let secs = 3.0;
    let seq0 = r.h.frame().seq();
    let (mut sent, mut last) = (0u32, -1i64);
    let t0 = Instant::now();
    while t0.elapsed().as_secs_f64() < secs {
        // A sawtooth over the timeline at `speed` x real time.
        let pos = (t0.elapsed().as_secs_f64() * speed * 1e9) % dur_ns;
        let frame = FPS.ns_to_frame_floor(Ns(pos as i64)).min(last_frame);
        if frame != last {
            last = frame;
            sent += 1;
            r.h.send(Cmd::Seek {
                to: Ns(FPS.frame_to_ns(frame).0 + 8_000_000),
                mode: SeekMode::Fast,
            });
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    let shown = r.h.frame().seq() - seq0;
    let fps = shown as f64 / secs;
    eprintln!("scrub {speed}x: {sent} seeks sent, {shown} frames shown, {fps:.0} fps");
    fps
}

/// A seek during reverse playback moves the reverse clock with it.
#[test]
fn player_reverse_seek_rebases_the_clock() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());
    r.h.send(Cmd::SetRate(-1.0));
    r.seek_to_frame(240, SeekMode::Accurate);
    r.h.send(Cmd::Play);
    std::thread::sleep(Duration::from_millis(400));
    r.h.send(Cmd::Seek {
        to: Ns(FPS.frame_to_ns(60).0 + 8_000_000),
        mode: SeekMode::Accurate,
    });
    std::thread::sleep(Duration::from_millis(400));
    let p = r.h.frame().with_latest(|f| f.position.0);
    r.h.send(Cmd::Pause);
    // 2 s minus the 0.4 s of reverse since the seek; without the rebase the
    // old clock would put it near 3.2 s.
    assert!(p < 2_000_000_000, "reverse clock ignored the seek: {p}");
}

/// Reverse playback stops at the start of the timeline with Eos and Paused.
#[test]
fn player_reverse_stops_at_start() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());
    r.h.send(Cmd::SetRate(-2.0));
    r.seek_to_frame(30, SeekMode::Accurate);
    r.h.send(Cmd::Play);
    r.wait_event(Duration::from_secs(5), |e| *e == Event::Eos);
    r.wait_event(Duration::from_secs(2), |e| {
        *e == Event::StateChanged(PlayState::Paused)
    });
    std::thread::sleep(Duration::from_millis(300));
    let p = r.h.frame().with_latest(|f| f.position.0);
    assert!(p < 100_000_000, "{p}");
}

/// Regression: 2x playback, pause, then a seek right after the previous one
/// landed used to wedge GES (rejected seek, then no AsyncDone). The engine
/// rebuilds the pipeline and carries on.
#[test]
fn player_survives_rate_changes() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let r = rig(&fixtures, two_clips_project());
    r.h.send(Cmd::SetRate(2.0));
    r.h.send(Cmd::Play);
    std::thread::sleep(Duration::from_secs(1));
    r.h.send(Cmd::Pause);
    r.h.send(Cmd::SetRate(-1.0));
    r.seek_to_frame(120, SeekMode::Accurate);
    r.h.send(Cmd::Play);
    std::thread::sleep(Duration::from_millis(500));
    let p_a = r.h.frame().with_latest(|f| f.position.0);
    std::thread::sleep(Duration::from_millis(500));
    let p_b = r.h.frame().with_latest(|f| f.position.0);
    r.h.send(Cmd::Pause);
    assert!(p_b < p_a, "{p_a} -> {p_b}");
    r.h.send(Cmd::SetRate(1.0));
    r.seek_to_frame(200, SeekMode::Accurate);
}

// ---- preview from the original before a proxy exists ----

#[test]
fn plays_video_from_the_original_while_only_audio_proxies_exist() {
    let fixtures = require_fixtures!();
    let _g = serial();
    // A proxies dir with the audio WAVs of "a" but no video proxy.
    let src = proxies(&fixtures).join("a");
    let tmp = tempfile::tempdir().unwrap();
    let dst = tmp.path().join("a");
    std::fs::create_dir_all(&dst).unwrap();
    for f in std::fs::read_dir(&src).unwrap() {
        let f = f.unwrap().path();
        if f.extension().is_some_and(|e| e == "wav") {
            std::fs::copy(&f, dst.join(f.file_name().unwrap())).unwrap();
        }
    }
    assert!(vodsmith_core::io::find_video_proxy(&dst).is_none());
    // One video clip of the original (multi-audio), one audio clip from a WAV.
    let mut p = project((0, 1), (0, 2), 2, 2);
    p.assets[0].path = fixtures.join("a.mov");
    p.clips
        .retain(|c| c.asset.0 == 10 && c.track != vodsmith_core::testutil::A2);
    let res = proxy_resolver(tmp.path().to_path_buf());
    let vuri = res(&p.assets[0], vodsmith_engine::MediaStream::Video).unwrap();
    assert!(vuri.ends_with("/a.mov"), "{vuri}");
    let gt = build(&p, res, Mode::Preview).expect("build from the original");
    assert_eq!(gt.clips.len(), p.clips.len());
    // The video clip exposes only its video stream, the audio clip only audio.
    let types = |id: u64| {
        gt.clips[&vodsmith_core::model::ClipId(id)]
            .children(false)
            .into_iter()
            .filter_map(|c| c.downcast::<ges::TrackElement>().ok())
            .map(|e| e.track_type())
            .collect::<Vec<_>>()
    };
    assert!(types(20).iter().all(|t| *t == ges::TrackType::VIDEO));
    assert!(!types(20).is_empty());
    assert!(types(22).iter().all(|t| *t == ges::TrackType::AUDIO));
    // Once a proxy exists the resolver switches to it.
    std::fs::copy(src.join("video.mp4"), dst.join("video.mp4")).unwrap();
    let res = proxy_resolver(tmp.path().to_path_buf());
    let vuri = res(&p.assets[0], vodsmith_engine::MediaStream::Video).unwrap();
    assert!(vuri.ends_with("/a/video.mp4"), "{vuri}");
}

#[test]
fn resolver_leaves_nothing_to_play_without_original_or_proxy() {
    let tmp = tempfile::tempdir().unwrap();
    let p = project((0, 0), (0, 0), 2, 2);
    // Neither /fixtures/a.mov nor a proxy exists: the proxy URI (which fails
    // to load) is returned, and the app leaves such clips out.
    let uri =
        proxy_resolver(tmp.path().to_path_buf())(&p.assets[0], vodsmith_engine::MediaStream::Video)
            .unwrap();
    assert!(uri.ends_with("/a/video.mp4"), "{uri}");
}

/// A project whose proxies are the old MJPEG `video.mov` ones still
/// plays them, and seeks land on the exact frame.
#[test]
fn legacy_mjpeg_proxy_still_plays_and_seeks_exactly() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let root = proxies_as(&fixtures, vodsmith_core::model::ProxyCodec::Mjpeg);
    assert!(root.join("a/video.mov").is_file() && !root.join("a/video.mp4").exists());
    let r = rig_with(proxy_resolver(root), two_clips_project());
    for frame in [0, 7, 100, 179, 180, 181, 300, 359, 12] {
        r.seek_to_frame(frame, SeekMode::Accurate);
        assert_eq!(r.code(), r.expected(frame), "frame {frame}");
    }
}

/// The H.264 proxy (GOP of 15, no B-frames) shows the exact frame
/// after accurate seeks in every position of the GOP, forward and back.
#[test]
fn h264_proxy_seeks_exactly() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let root = proxies(&fixtures);
    assert!(root.join("a/video.mp4").is_file() && !root.join("a/video.mov").exists());
    let r = rig(&fixtures, two_clips_project());
    for frame in [
        0, 14, 15, 16, 29, 100, 179, 180, 181, 194, 300, 359, 61, 60, 59, 3,
    ] {
        r.seek_to_frame(frame, SeekMode::Accurate);
        assert_eq!(r.code(), r.expected(frame), "frame {frame}");
    }
}
