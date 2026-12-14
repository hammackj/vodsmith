//! Constant clip speed on the fixtures: a clip at N times speed
//! shows every Nth source frame and lasts 1/N as long, in the preview and in
//! the final render. Frame codes are the ground truth. Skipped without
//! fixtures or NVENC.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use vodsmith_core::edit::{EditCommand, Executor};
use vodsmith_core::model::{Author, ClipId, Project, SpeedAudio};
use vodsmith_core::time::{Ns, Speed};
use vodsmith_engine::{Cmd, MediaResolver, MediaStream, RenderSettings, SeekMode, render};
use vodsmith_media::require_fixtures;
use vodsmith_media::testsupport::{AudioAnalyzer, read_code};

mod common;
use common::*;

fn render_resolver(fixtures: &Path) -> MediaResolver {
    let fixtures = fixtures.to_path_buf();
    let proxy_root = proxies(&fixtures);
    Arc::new(move |asset, stream| {
        let file = match stream {
            MediaStream::Video => fixtures.join(format!("{}.mov", asset.cache_key)),
            MediaStream::Audio(n) => proxy_root
                .join(&asset.cache_key)
                .join(format!("audio_{n}.wav")),
        };
        ges::glib::filename_to_uri(file, None)
            .ok()
            .map(|u| u.to_string())
    })
}

fn have_nvenc() -> bool {
    gst::init().ok();
    gst::ElementFactory::find("nvh264enc").is_some()
        && Command::new("ffmpeg").arg("-version").output().is_ok()
}

fn frame_codes(file: &Path) -> Vec<u32> {
    let (w, h) = (640usize, 360usize);
    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(file)
        .args([
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("ffmpeg");
    let mut out = child.stdout.take().unwrap();
    let mut buf = vec![0u8; w * h * 4];
    let mut codes = Vec::new();
    while out.read_exact(&mut buf).is_ok() {
        codes.push(read_code(&buf, w, w * 4));
    }
    assert!(child.wait().unwrap().success());
    codes
}

fn decode_audio(file: &Path) -> Vec<f32> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(file)
        .args([
            "-map", "0:a:0", "-ar", "48000", "-ac", "2", "-f", "f32le", "-",
        ])
        .output()
        .expect("ffmpeg");
    assert!(out.status.success());
    out.stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

/// A (source `a_src` .. +`a_len` s, sped up) then B (source 2 s, `b_len` s):
/// the ticket's fixture shape. The audio of A follows A's speed.
fn project_at(a_src: i64, a_len: i64, b_len: i64, speed: (i64, i64), audio: SpeedAudio) -> Project {
    let mut p = project((0, a_src), (0, 2), a_len, b_len);
    Executor::execute(
        &mut p,
        EditCommand::SetClipSpeed {
            clips: vec![ClipId(20), ClipId(22), ClipId(24)],
            speed: Speed::new(speed.0, speed.1).unwrap(),
            audio,
        },
        Author::User,
    )
    .expect("speed");
    p
}

fn out_path(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    dir.path().join(name)
}

/// What the frame codes of the output should be, by the core mapping.
fn expected_codes(p: &Project) -> Vec<u32> {
    let total = FPS.ns_to_frame_round(p.timeline_duration());
    (0..total).map(|n| expected_code(p, n)).collect()
}

fn render_to(fixtures: &Path, p: &Project, out: &Path) -> u32 {
    let res = render(
        Arc::new(p.clone()),
        render_resolver(fixtures),
        RenderSettings::h264(out.to_path_buf(), 640, 360, 8_000),
    )
    .expect("start")
    .wait()
    .expect("render");
    res.total_frames as u32
}

#[test]
fn render_4x_shows_every_4th_frame_and_lasts_a_quarter() {
    let fixtures = require_fixtures!();
    if !have_nvenc() {
        eprintln!("skipping: needs nvh264enc and ffmpeg");
        return;
    }
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    // A: 4 s of source from 1 s, at 4x = 1 s; B: 2 s from 2 s.
    let p = project_at(1, 4, 2, (4, 1), SpeedAudio::Auto);
    assert_eq!(p.clip(ClipId(20)).unwrap().duration, FPS.frame_to_ns(60));
    assert_eq!(p.timeline_duration(), FPS.frame_to_ns(180));
    let out = out_path(&dir, "fast.mp4");
    assert_eq!(render_to(&fixtures, &p, &out), 180, "A is 1 s, B is 2 s");
    let codes = frame_codes(&out);
    assert_eq!(codes.len(), 180);
    // Frame n of A shows source frame 60 + 4n.
    for n in 0..60u32 {
        assert_eq!(codes[n as usize], A_BASE + 60 + 4 * n, "frame {n}");
    }
    assert_eq!(codes[60], B_BASE + 120, "B follows right after A");
    assert_eq!(codes, expected_codes(&p));

    // The audio of A is muted above 2x; B's is not. The file is 3 s long.
    let audio = decode_audio(&out);
    let secs = audio.len() as f64 / 2.0 / 48_000.0;
    assert!((secs - 3.0).abs() < 0.05, "audio is {secs} s");
    let mut a = AudioAnalyzer::new();
    a.push(0, 2, &audio, false);
    let game = |lo: u64, hi: u64| {
        a.game_blocks
            .iter()
            .filter(|(t, ..)| *t >= lo * 1_000_000 && *t < hi * 1_000_000)
            .map(|(_, x, y)| x.max(*y))
            .fold(0.0, f32::max)
    };
    assert!(game(100, 900) < 0.02, "A's game audio leaked while muted");
    assert!(game(1100, 2900) > 0.05, "B's game audio is missing");
}

#[test]
fn render_half_speed_repeats_frames_and_lasts_twice() {
    let fixtures = require_fixtures!();
    if !have_nvenc() {
        eprintln!("skipping: needs nvh264enc and ffmpeg");
        return;
    }
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    // A: 2 s of source from 1 s at 1/2x = 4 s.
    let p = project_at(1, 2, 1, (1, 2), SpeedAudio::Auto);
    assert_eq!(p.clip(ClipId(20)).unwrap().duration, FPS.frame_to_ns(240));
    let out = out_path(&dir, "slow.mp4");
    assert_eq!(render_to(&fixtures, &p, &out), 300);
    let codes = frame_codes(&out);
    assert_eq!(codes.len(), 300);
    for n in 0..240u32 {
        // The frame that contains the source time of the output frame.
        assert_eq!(codes[n as usize], A_BASE + 60 + n / 2, "frame {n}");
    }
    assert_eq!(codes[240], B_BASE + 120);
}

#[test]
fn render_keeps_pitch_corrected_audio_at_2x() {
    let fixtures = require_fixtures!();
    if !have_nvenc() {
        eprintln!("skipping: needs nvh264enc and ffmpeg");
        return;
    }
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    // A: 4 s of source from 1 s at 2x = 2 s, game tone 220 Hz kept at 220 Hz.
    let p = project_at(1, 4, 1, (2, 1), SpeedAudio::Auto);
    let out = out_path(&dir, "keep.mp4");
    assert_eq!(render_to(&fixtures, &p, &out), 180);
    let audio = decode_audio(&out);
    let secs = audio.len() as f64 / 2.0 / 48_000.0;
    assert!((secs - 3.0).abs() < 0.05, "audio is {secs} s");
    let mut a = AudioAnalyzer::new();
    a.push(0, 2, &audio, false);
    let (mut at220, mut at330) = (0.0f32, 0.0f32);
    for (t, x, y) in &a.game_blocks {
        if *t > 300_000_000 && *t < 1_700_000_000 {
            at220 = at220.max(*x);
            at330 = at330.max(*y);
        }
    }
    assert!(at220 > 0.1, "the game tone is missing: {at220}");
    assert!(
        at330 < at220 * 0.2,
        "the pitch moved: 220 Hz {at220}, 330 Hz {at330}"
    );
}

#[test]
fn preview_4x_shows_every_4th_frame() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let p = project_at(1, 4, 2, (4, 1), SpeedAudio::Auto);
    let r = rig(&fixtures, p.clone());
    let end = r.project.timeline_duration();
    assert_eq!(end, FPS.frame_to_ns(180));
    for n in [0, 1, 2, 7, 30, 58, 59, 60, 61, 120, 179] {
        // 1 ms into the frame: at 4x that is 4 ms of source, less than a
        // source frame (the rig's own half-frame slack would be two).
        let seq0 = r.h.frame().seq();
        r.h.send(Cmd::Seek {
            to: Ns(FPS.frame_to_ns(n).0 + 1_000_000),
            mode: SeekMode::Accurate,
        });
        r.wait_code(expected_code(&p, n), seq0, Duration::from_secs(3));
    }
    assert_eq!(expected_code(&p, 1), A_BASE + 60 + 4);
    // The mapping the engine plays is the core's.
    let c = p.clip(ClipId(20)).unwrap();
    assert_eq!(
        c.timeline_to_source(FPS.frame_to_ns(30)),
        FPS.frame_to_ns(60 + 120)
    );
}

/// Mean brightness of the lower part of every frame (below the code strip).
fn frame_means(file: &Path) -> Vec<f64> {
    let (w, h) = (640usize, 360usize);
    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(file)
        .args([
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .expect("ffmpeg");
    let mut out = child.stdout.take().unwrap();
    let mut buf = vec![0u8; w * h * 4];
    let mut means = Vec::new();
    while out.read_exact(&mut buf).is_ok() {
        let rows = &buf[w * 4 * 100..];
        let sum: u64 = rows
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| u64::from(p[1]))
            .sum();
        means.push(sum as f64 / (rows.len() / 4) as f64);
    }
    assert!(child.wait().unwrap().success());
    means
}

#[test]
fn a_fade_on_a_sped_up_clip_lasts_its_timeline_length() {
    let fixtures = require_fixtures!();
    if !have_nvenc() {
        eprintln!("skipping: needs nvh264enc and ffmpeg");
        return;
    }
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    // A: 5 s of source from 1 s at 4x = 1.25 s, with a 1 s fade-in on the
    // timeline (4 s of source).
    let mut p = project_at(1, 5, 1, (4, 1), SpeedAudio::Auto);
    Executor::execute(
        &mut p,
        EditCommand::SetClipFades {
            clips: vec![ClipId(20)],
            fade_in: Some(FPS.frame_to_ns(60)),
            fade_out: None,
        },
        Author::User,
    )
    .expect("fade");
    assert_eq!(p.clip(ClipId(20)).unwrap().duration, FPS.frame_to_ns(75));
    let out = out_path(&dir, "fade.mp4");
    render_to(&fixtures, &p, &out);
    let m = frame_means(&out);
    let full = m[70];
    assert!(full > 20.0, "the picture is black: {full}");
    assert!(m[0] < full * 0.1, "starts from black: {} vs {full}", m[0]);
    let half = m[30] / full;
    assert!((0.35..0.65).contains(&half), "half way is {half}");
    assert!(m[62] > full * 0.9, "the fade is over after 1 s: {}", m[62]);
}

fn game_level(a: &AudioAnalyzer, from_ms: u64, to_ms: u64) -> f32 {
    let mut v: Vec<f32> = a
        .game_blocks
        .iter()
        .filter(|(t, ..)| *t >= from_ms * 1_000_000 && *t < to_ms * 1_000_000)
        .map(|(_, x, _)| *x)
        .collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

#[test]
fn effect_keys_on_a_sped_up_clip_are_in_timeline_time() {
    use vodsmith_core::effect::{EffectOwner, EffectParam, EffectParams, GainParams, Key};
    let fixtures = require_fixtures!();
    let _g = serial();
    // A game clip: 4 s of source at 2x = 2 s, audio kept; its gain is 1.0
    // until 1.0 s of the clip, then falls to 0 at 1.5 s. Read as source
    // time the fall would be at 0.5 to 0.75 s of the clip.
    let mut p = project_at(1, 4, 1, (2, 1), SpeedAudio::Keep);
    assert_eq!(p.clip(ClipId(24)).unwrap().duration, FPS.frame_to_ns(120));
    Executor::execute(
        &mut p,
        EditCommand::AddEffect {
            owner: EffectOwner::Clip(ClipId(24)),
            params: EffectParams::Gain(GainParams { gain: 1.0 }),
            index: None,
        },
        Author::User,
    )
    .unwrap();
    let id = p.effects.last().unwrap().id;
    Executor::execute(
        &mut p,
        EditCommand::SetEffectKeys {
            id,
            param: EffectParam::Gain,
            keys: vec![
                Key {
                    at: Ns(0),
                    value: 1.0,
                },
                Key {
                    at: Ns(1_000_000_000),
                    value: 1.0,
                },
                Key {
                    at: Ns(1_500_000_000),
                    value: 0.0,
                },
            ],
        },
        Author::User,
    )
    .unwrap();
    let gt = vodsmith_engine::build(
        &p,
        vodsmith_engine::proxy_resolver(proxies(&fixtures)),
        vodsmith_engine::Mode::Preview,
    )
    .expect("build");
    let a = capture_audio(&gt);
    let (early, late) = (game_level(&a, 600, 900), game_level(&a, 1650, 1950));
    eprintln!("early {early:.3} late {late:.3}");
    assert!(early > 0.2, "full level before the ramp: {early}");
    assert!(late < 0.03, "silent after the ramp: {late}");
}

fn assert_timeline_matches(gt: &vodsmith_engine::GesTimeline, p: &Project) {
    use ges::prelude::*;
    assert_eq!(gt.duration(), p.timeline_duration());
    for c in &p.clips {
        let g = &gt.clips[&c.id];
        assert_eq!(
            g.start().nseconds() as i64,
            c.timeline_start.0,
            "{} start",
            c.id
        );
        assert_eq!(
            g.inpoint().nseconds() as i64,
            c.source_in.0,
            "{} in-point",
            c.id
        );
        assert_eq!(
            g.duration().nseconds() as i64,
            c.duration.0,
            "{} duration",
            c.id
        );
    }
}

#[test]
fn a_speed_change_syncs_incrementally_and_matches_a_fresh_build() {
    use vodsmith_engine::{Mode, SyncOutcome, build};
    let fixtures = require_fixtures!();
    let _g = serial();
    let resolver = vodsmith_engine::proxy_resolver(proxies(&fixtures));
    let p0 = project((0, 1), (0, 2), 4, 2);
    let mut gt = build(&p0, resolver.clone(), Mode::Preview).expect("build");
    assert_timeline_matches(&gt, &p0);

    // 4x on A: A shrinks to 1 s and B moves up.
    let mut p1 = p0.clone();
    let step = |p: &mut Project, cmd| {
        Executor::execute(p, cmd, Author::User).expect("command");
    };
    step(
        &mut p1,
        EditCommand::SetClipSpeed {
            clips: vec![ClipId(20), ClipId(22), ClipId(24)],
            speed: Speed::times(4).unwrap(),
            audio: SpeedAudio::Auto,
        },
    );
    let out = gt.sync(&p0, &p1).expect("sync");
    assert!(matches!(out, SyncOutcome::Applied(_)), "{out:?}");
    assert_timeline_matches(&gt, &p1);

    // A trim and a split of the sped-up clip change it in place.
    let mut p2 = p1.clone();
    step(
        &mut p2,
        EditCommand::Trim {
            clip: ClipId(20),
            edge: vodsmith_core::edit::Edge::Out,
            to: FPS.frame_to_ns(40),
            ripple: false,
        },
    );
    step(
        &mut p2,
        EditCommand::Split {
            at: FPS.frame_to_ns(20),
            clips: Some(vec![ClipId(20)]),
        },
    );
    gt.sync(&p1, &p2).expect("sync");
    assert_timeline_matches(&gt, &p2);

    // And back to normal speed.
    let mut p3 = p2.clone();
    let split_off = p3
        .clips
        .iter()
        .filter(|c| {
            c.track == vodsmith_core::testutil::V1 && c.asset == vodsmith_core::model::AssetId(10)
        })
        .map(|c| c.id)
        .collect::<Vec<_>>();
    step(
        &mut p3,
        EditCommand::SetClipSpeed {
            clips: split_off,
            speed: Speed::NORMAL,
            audio: SpeedAudio::Auto,
        },
    );
    gt.sync(&p2, &p3).expect("sync");
    assert_timeline_matches(&gt, &p3);
    let fresh = build(&p3, resolver, Mode::Preview).expect("build");
    assert_timeline_matches(&fresh, &p3);
}
