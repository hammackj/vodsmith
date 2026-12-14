//! Final render on the fixtures: frame count, per-frame codes and
//! beep timing measured on the output file with ffmpeg as ground truth.
//! Skipped without fixtures or NVENC.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ClipId, Project};
use vodsmith_core::testutil::{A1, A2, O1, V1, secs};
use vodsmith_core::time::{Ns, Range};
use vodsmith_engine::{
    EncoderPolicy, EngineError, Loudness, MediaResolver, MediaStream, RenderSettings, RenderStage,
    VideoCodec, render,
};
use vodsmith_media::require_fixtures;
use vodsmith_media::testsupport::{AudioAnalyzer, read_code};

mod common;
use common::*;

/// Originals for video, proxy WAVs for audio: what the app resolver does.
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

macro_rules! require_nvenc {
    () => {
        if !have_nvenc() {
            eprintln!("skipping: needs nvh264enc and ffmpeg");
            return;
        }
    };
}

fn out_file(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    dir.path().join(name)
}

struct Probe {
    codec: String,
    width: u32,
    height: u32,
    packets: i64,
}

fn probe(file: &Path) -> Probe {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_packets",
            "-show_entries",
            "stream=codec_name,width,height,nb_read_packets",
            "-of",
            "csv=p=0",
        ])
        .arg(file)
        .output()
        .expect("ffprobe");
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let f: Vec<&str> = text.split(',').collect();
    assert_eq!(f.len(), 4, "ffprobe said {text:?}");
    Probe {
        codec: f[0].into(),
        width: f[1].parse().unwrap(),
        height: f[2].parse().unwrap(),
        packets: f[3].parse().unwrap(),
    }
}

/// Every video frame's code, decoded by ffmpeg (no frame duplication or
/// dropping: `-fps_mode passthrough`).
fn frame_codes(file: &Path, w: usize, h: usize) -> Vec<u32> {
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

/// Mono-mixed f32 samples of the audio track at 48 kHz, stereo interleaved.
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

/// Port of the engine spike's beep-offset script: offsets in ms of each
/// beep onset from the nearest whole second (the beeps sit exactly on whole
/// seconds of timeline time). Mono mix of the first channel pair.
fn beep_offsets_ms(stereo: &[f32]) -> Vec<f64> {
    let x: Vec<f32> = stereo
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| (c[0] + c[1]) / 2.0)
        .collect();
    let mut offs = Vec::new();
    let mut q = 0u32;
    for i in 2..x.len() {
        if (x[i] - 2.0 * x[i - 1] + x[i - 2]).abs() > 0.004 {
            if q >= 9600 {
                let ms = i as f64 / 48.0;
                offs.push(ms - (ms / 1000.0).round() * 1000.0);
            }
            q = 0;
        } else {
            q += 1;
        }
    }
    offs
}

fn analyze(stereo: &[f32]) -> AudioAnalyzer {
    let mut a = AudioAnalyzer::new();
    a.push(0, 2, stereo, false);
    a
}

fn settings(out: PathBuf) -> RenderSettings {
    RenderSettings::h264(out, 640, 360, 8_000)
}

/// A src 1..4 s at 0 s, B src 2..5 s at 3 s: 6 s, 360 frames, a hard cut at
/// frame 180, beeps on every whole second.
fn two_clip_project() -> Project {
    project((0, 1), (0, 2), 3, 3)
}

#[test]
fn render_two_clip_timeline_is_frame_and_beep_exact() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = two_clip_project();
    let out = out_file(&dir, "out.mp4");
    let job = render(
        Arc::new(p.clone()),
        render_resolver(&fixtures),
        settings(out.clone()),
    )
    .expect("start");
    let res = job.wait().expect("render");
    eprintln!(
        "render: {} frames in {:.2} s (ges {:.2} s + ffmpeg {:.2} s) = {:.2}x real time, encoder {}",
        res.total_frames,
        res.wall_seconds,
        res.ges_seconds,
        res.remux_seconds,
        res.realtime_factor,
        res.encoder
    );
    assert_eq!(res.encoder, "nvh264enc");
    assert_eq!(res.total_frames, 360);
    assert!(out.is_file());
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().ends_with(".render"))
        .collect();
    assert!(left.is_empty(), "staging folders left behind: {left:?}");

    let pr = probe(&out);
    assert_eq!((pr.codec.as_str(), pr.width, pr.height), ("h264", 640, 360));
    assert_eq!(pr.packets, 360, "exact frame count");

    // Every frame carries the code the timeline mapping says, cut included.
    let codes = frame_codes(&out, 640, 360);
    assert_eq!(codes.len(), 360);
    let wrong: Vec<(usize, u32, u32)> = codes
        .iter()
        .enumerate()
        .filter(|(n, c)| **c != expected_code(&p, *n as i64))
        .map(|(n, c)| (n, *c, expected_code(&p, n as i64)))
        .collect();
    assert!(
        wrong.is_empty(),
        "wrong frame codes (frame, got, want): {:?}",
        &wrong[..wrong.len().min(8)]
    );
    assert_eq!(&codes[179..181], &[A_BASE + 60 + 179, B_BASE + 120]);

    // Beeps within 1 ms of their whole second, measured on the final MP4.
    let audio = decode_audio(&out);
    let offs = beep_offsets_ms(&audio);
    eprintln!("beep offsets ms: {offs:.3?}");
    assert!(offs.len() >= 5, "found {} beeps", offs.len());
    assert!(offs.iter().all(|o| o.abs() <= 1.0), "{offs:?}");
    // Audio is no longer than the video.
    let secs = audio.len() as f64 / 2.0 / 48_000.0;
    assert!((secs - 6.0).abs() < 0.03, "audio is {secs} s");
}

#[test]
fn render_applies_the_mix() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    // A only, 3 s: game muted, voice at 0.5 (clip) x 0.5 (track), game clip
    // untouched but on a muted track.
    let mut p = project((0, 0), (0, 0), 3, 3);
    for cmd in [
        EditCommand::SetTrackMix {
            id: A2,
            muted: Some(true),
            solo: None,
            gain: None,
        },
        EditCommand::SetTrackMix {
            id: A1,
            muted: None,
            solo: None,
            gain: Some(0.5),
        },
        EditCommand::SetClipAudio {
            ids: vec![ClipId(22)],
            gain: Some(0.5),
            fade_in: Some(secs(1)),
            fade_out: None,
        },
    ] {
        vodsmith_core::edit::Executor::execute(&mut p, cmd, Author::User).unwrap();
    }
    let out = out_file(&dir, "mix.mp4");
    let res = render(
        Arc::new(p),
        render_resolver(&fixtures),
        settings(out.clone()),
    )
    .unwrap()
    .wait()
    .expect("render");
    assert_eq!(res.total_frames, 360);
    let a = analyze(&decode_audio(&out));
    // Beeps at 0 s (inside the fade-in, quiet), 1 s, 2 s, then B's.
    let beep_at = |sec: u64| {
        a.mic_blocks
            .iter()
            .filter(|(t, _)| *t >= sec * 1_000_000_000 && *t < sec * 1_000_000_000 + 60_000_000)
            .map(|(_, v)| *v)
            .fold(0.0, f32::max)
    };
    let mic_full = beep_at(2); // after the fade: 0.5 * 0.5 * 0.5
    eprintln!(
        "mic after fade {mic_full:.3} (want 0.125); beep at 1 s {:.3}",
        beep_at(1)
    );
    assert!((mic_full - 0.125).abs() < 0.0125 + 0.02, "{mic_full}");
    // The 1 s beep is at 50 ms..: the fade is over by then? No: fade ends at
    // 1 s, so the beep at 1 s is already at full level.
    assert!((beep_at(1) - 0.125).abs() < 0.0125 + 0.02);
    // The game track is muted for the whole file.
    let game_max = a
        .game_blocks
        .iter()
        .filter(|(t, ..)| *t < 3_000_000_000)
        .map(|(_, x, _)| *x)
        .fold(0.0, f32::max);
    assert!(game_max < 0.02, "game tone leaked: {game_max}");
}

#[test]
fn render_hevc_and_scaled_output() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    if gst::ElementFactory::find("nvh265enc").is_none() {
        eprintln!("skipping: no nvh265enc");
        return;
    }
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = project((0, 0), (0, 0), 1, 1);
    let out = out_file(&dir, "hevc.mp4");
    let mut s = settings(out.clone());
    s.video = VideoCodec::Hevc {
        bitrate_kbps: 4_000,
    };
    s.width = 320;
    s.height = 180;
    let res = render(Arc::new(p), render_resolver(&fixtures), s)
        .unwrap()
        .wait()
        .expect("render");
    assert_eq!(res.encoder, "nvh265enc");
    let pr = probe(&out);
    assert_eq!((pr.codec.as_str(), pr.width, pr.height), ("hevc", 320, 180));
    assert_eq!(pr.packets, 120);
}

#[test]
fn render_progress_cancel_and_errors() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = Arc::new(two_clip_project());

    // Progress goes forward and ends at Done.
    let out = out_file(&dir, "p.mp4");
    let job = render(p.clone(), render_resolver(&fixtures), settings(out.clone())).unwrap();
    let mut last = 0.0;
    let mut stages = std::collections::BTreeSet::new();
    while !job.is_finished() {
        let pr = job.progress();
        stages.insert(format!("{:?}", pr.stage));
        let f = pr.fraction();
        assert!(f + 1e-9 >= last, "progress went back: {last} -> {f}");
        last = f;
        std::thread::sleep(Duration::from_millis(20));
    }
    let pr = job.progress();
    job.wait().expect("render");
    eprintln!("progress stages seen: {stages:?}, last fraction {last:.2}");
    assert!(stages.contains("Encoding"));
    assert_eq!(pr.stage, RenderStage::Done);
    assert_eq!(pr.fraction(), 1.0);

    // Cancel: an error, and no files (not even the output) are left.
    let out = out_file(&dir, "c.mp4");
    let job = render(p.clone(), render_resolver(&fixtures), settings(out.clone())).unwrap();
    while job.progress().stage == RenderStage::Preparing {
        std::thread::sleep(Duration::from_millis(5));
    }
    job.cancel();
    assert!(matches!(job.wait(), Err(EngineError::Cancelled)));
    assert!(!out.exists());
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("c.mp4"))
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");

    // Missing media is reported by wait().
    let none: MediaResolver = Arc::new(|_, _| None);
    let job = render(p.clone(), none, settings(out_file(&dir, "n.mp4"))).unwrap();
    assert!(matches!(job.wait(), Err(EngineError::NoMedia { .. })));

    // An empty timeline fails at once.
    let empty = Project::new(vodsmith_core::model::ProjectSettings::new(FPS, 640, 360));
    assert!(
        render(
            Arc::new(empty),
            render_resolver(&fixtures),
            settings(out_file(&dir, "e.mp4"))
        )
        .is_err()
    );
}

/// The player keeps working while a render runs (separate threads and
/// pipelines in one process).
#[test]
fn render_runs_beside_the_player() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let r = rig(&fixtures, two_clips_project());
    let p = Arc::new(two_clip_project());
    let job = render(
        p,
        render_resolver(&fixtures),
        settings(out_file(&dir, "b.mp4")),
    )
    .unwrap();
    let t0 = Instant::now();
    let mut n = 0;
    while !job.is_finished() {
        r.seek_to_frame(20 + (n * 37) % 300, vodsmith_engine::SeekMode::Accurate);
        n += 1;
    }
    eprintln!("{n} player seeks during a {:?} render", t0.elapsed());
    job.wait().expect("render");
    assert!(n > 3);
}

/// A muted video or overlay track must not appear in the render (follow-up
/// from P2): the overlay covers V1 for the first second unless it is muted.
#[test]
fn muted_video_tracks_are_not_rendered() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut p = project((0, 1), (0, 2), 2, 2);
    // B's frames 3 s into its source, on the overlay for the first second.
    p.clips.push(clip(40, O1, 11, None, 0, 3, 1));
    let shown = |p: &Project, name: &str| {
        let out = out_file(&dir, name);
        render(
            Arc::new(p.clone()),
            render_resolver(&fixtures),
            settings(out.clone()),
        )
        .unwrap()
        .wait()
        .expect("render");
        frame_codes(&out, 640, 360)
    };
    let with_overlay = shown(&p, "o.mp4");
    assert_eq!(with_overlay.len(), 240);
    assert!(
        with_overlay[..60].iter().all(|c| *c >= B_BASE),
        "overlay should cover V1: {:?}",
        &with_overlay[..3]
    );

    vodsmith_core::edit::Executor::execute(
        &mut p,
        EditCommand::SetTrackMix {
            id: O1,
            muted: Some(true),
            solo: None,
            gain: None,
        },
        Author::User,
    )
    .unwrap();
    let muted = shown(&p, "m.mp4");
    assert_eq!(muted.len(), 240);
    let wrong: Vec<usize> = muted
        .iter()
        .enumerate()
        .filter(|(n, c)| **c != expected_code(&p, *n as i64))
        .map(|(n, _)| n)
        .take(5)
        .collect();
    assert!(wrong.is_empty(), "muted overlay still visible at {wrong:?}");

    // Everything muted: still a valid file of the right length, no V1 frames.
    vodsmith_core::edit::Executor::execute(
        &mut p,
        EditCommand::SetTrackMix {
            id: V1,
            muted: Some(true),
            solo: None,
            gain: None,
        },
        Author::User,
    )
    .unwrap();
    let black = shown(&p, "b.mp4");
    assert_eq!(black.len(), 240);
    assert!(
        black.iter().all(|c| *c < A_BASE),
        "muted V1 still visible: {:?}",
        &black[..3]
    );
}

/// Integrated loudness and true peak of the first audio stream, by ffmpeg.
fn measure(file: &Path) -> (f64, f64) {
    let out = Command::new("ffmpeg")
        .args(["-nostdin", "-nostats", "-v", "info", "-i"])
        .arg(file)
        .args(["-map", "0:a:0", "-af", "ebur128=peak=true:framelog=quiet"])
        .args(["-f", "null", "-"])
        .output()
        .expect("ffmpeg");
    vodsmith_engine::parse_ebur128_summary(&String::from_utf8_lossy(&out.stderr))
        .expect("a loudness summary")
}

fn rendered(
    fixtures: &Path,
    p: &Project,
    out: PathBuf,
    tweak: impl FnOnce(&mut RenderSettings),
) -> vodsmith_engine::RenderResult {
    let mut s = settings(out);
    tweak(&mut s);
    render(Arc::new(p.clone()), render_resolver(fixtures), s)
        .expect("start")
        .wait()
        .expect("render")
}

#[test]
fn render_range_is_frame_exact() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = two_clip_project();
    let out = out_file(&dir, "r.mp4");
    // 2 s..4.5 s straddles the cut at 3 s.
    let res = rendered(&fixtures, &p, out.clone(), |s| {
        s.range = Some(Range::new(secs(2), secs(2) + Ns(2_500_000_000)));
    });
    assert_eq!(res.total_frames, 150);
    let codes = frame_codes(&out, 640, 360);
    assert_eq!(codes.len(), 150);
    let wrong: Vec<usize> = codes
        .iter()
        .enumerate()
        .filter(|(n, c)| **c != expected_code(&p, 120 + *n as i64))
        .map(|(n, _)| n)
        .take(5)
        .collect();
    assert!(wrong.is_empty(), "wrong frames {wrong:?}");
    let secs_audio = decode_audio(&out).len() as f64 / 2.0 / 48_000.0;
    assert!((secs_audio - 2.5).abs() < 0.03, "audio is {secs_audio} s");
}

#[test]
fn render_with_cpu_encoders() {
    let fixtures = require_fixtures!();
    if !Command::new("ffmpeg").arg("-version").output().is_ok() {
        return;
    }
    gst::init().ok();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = project((0, 0), (0, 0), 2, 2);
    for (codec, enc, name) in [
        (
            VideoCodec::H264 {
                bitrate_kbps: 4_000,
            },
            "x264enc",
            "h264",
        ),
        (
            VideoCodec::Hevc {
                bitrate_kbps: 4_000,
            },
            "x265enc",
            "hevc",
        ),
    ] {
        if gst::ElementFactory::find(enc).is_none() {
            eprintln!("skipping {enc}");
            continue;
        }
        let out = out_file(&dir, &format!("{enc}.mp4"));
        // Files named like the old fixed temp paths are someone else's.
        let lookalikes = [
            out_file(&dir, &format!("{enc}.mp4.part")),
            out_file(&dir, &format!("{enc}.mp4.render.mov")),
        ];
        for l in &lookalikes {
            std::fs::write(l, b"not the render's").unwrap();
        }
        let t0 = Instant::now();
        let res = rendered(&fixtures, &p, out.clone(), |s| {
            s.video = codec;
            s.encoder_policy = EncoderPolicy::SoftwareOnly;
        });
        eprintln!("{enc}: {} frames in {:?}", res.total_frames, t0.elapsed());
        assert_eq!(res.encoder, enc);
        let pr = probe(&out);
        assert_eq!(pr.codec, name);
        assert_eq!(pr.packets, 240);
        let codes = frame_codes(&out, 640, 360);
        let wrong = codes
            .iter()
            .enumerate()
            .filter(|(n, c)| **c != expected_code(&p, *n as i64))
            .count();
        assert_eq!(wrong, 0, "{enc}: wrong frame codes");
        for l in &lookalikes {
            assert_eq!(std::fs::read(l).unwrap(), b"not the render's", "{l:?}");
        }
    }
    // NvencOnly with a missing plugin would be an error; Auto never is.
    assert!(
        VideoCodec::H264 { bitrate_kbps: 1 }
            .pick_encoder(EncoderPolicy::Auto)
            .is_ok()
    );
}

/// The 4K YouTube master preset: x264 constant quality (CRF 15) at
/// the medium preset with a keyframe every half second. x264 writes its
/// settings into the stream, so they are read back from the file.
#[test]
fn render_h264_crf_is_x264_constant_quality() {
    let fixtures = require_fixtures!();
    if !Command::new("ffmpeg").arg("-version").output().is_ok() {
        return;
    }
    gst::init().ok();
    if gst::ElementFactory::find("x264enc").is_none() {
        eprintln!("skipping: no x264enc");
        return;
    }
    let crf = VideoCodec::H264Crf { crf: 15 };
    assert!(crf.pick_encoder(EncoderPolicy::NvencOnly).is_err());
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = project((0, 0), (0, 0), 1, 1);
    let out = out_file(&dir, "crf.mp4");
    let res = rendered(&fixtures, &p, out.clone(), |s| s.video = crf);
    assert_eq!(res.encoder, "x264enc", "Auto still picks x264 for CRF");
    let pr = probe(&out);
    assert_eq!(pr.codec, "h264");
    let bytes = std::fs::read(&out).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    let opts = &text[text
        .find("x264 - core")
        .expect("x264 settings in the stream")..];
    let opts = &opts[..opts.find('\0').unwrap_or(opts.len()).min(2000)];
    for want in ["rc=crf", "crf=15.0", "keyint=30", "subme=7", "ref=3"] {
        assert!(opts.contains(want), "{want} missing from {opts}");
    }
}

#[test]
fn render_normalizes_loudness() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = two_clip_project();

    let plain = out_file(&dir, "plain.mp4");
    let r0 = rendered(&fixtures, &p, plain.clone(), |_| {});
    assert!(r0.loudness.is_none());
    let (l0, tp0) = measure(&plain);
    eprintln!("unnormalized: {l0:.2} LUFS, true peak {tp0:.2}");

    // -8 LUFS needs the true-peak limiter.
    for target in [-14.0, -20.0, -8.0] {
        let out = out_file(&dir, &format!("n{target}.mp4"));
        let r = rendered(&fixtures, &p, out.clone(), |s| {
            s.loudness = Some(Loudness {
                target_lufs: target,
            });
        });
        let rep = r.loudness.expect("report");
        let (l, tp) = measure(&out);
        eprintln!(
            "target {target}: measured before {:.2}, gain {:.2} dB, limited {}, output {l:.2} LUFS / {tp:.2} dBTP",
            rep.measured_lufs, rep.gain_db, rep.limiter_used
        );
        assert!((rep.measured_lufs - l0).abs() < 0.3, "pass 1 disagrees");
        assert_eq!(rep.output_lufs.map(|v| (v - l).abs() < 0.05), Some(true));
        if rep.limiter_used {
            assert!(tp <= -0.8, "peak {tp}");
        } else {
            assert!((l - target).abs() <= 0.5, "output {l} vs target {target}");
        }
    }
}

#[test]
fn render_waits_for_the_gpu_gate_and_never_opens_a_third_session() {
    use vodsmith_core::gpu::{Holder, MAX_NVENC_SESSIONS, nvenc};
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = Arc::new(two_clip_project());
    let gate = nvenc();

    // A proxy encode holds its share and something else holds the other slot.
    let proxy = gate.try_acquire(Holder::Proxy).expect("proxy slot");
    let other = gate.try_acquire(Holder::Export).expect("second slot");
    assert_eq!(gate.open(), MAX_NVENC_SESSIONS);

    let out = out_file(&dir, "gate.mp4");
    let job = render(p, render_resolver(&fixtures), settings(out.clone())).unwrap();
    let t0 = Instant::now();
    while job.progress().stage != RenderStage::WaitingForGpu {
        assert!(t0.elapsed() < Duration::from_secs(10), "never waited");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(job.progress().stage, RenderStage::WaitingForGpu);
    assert!(!out.exists());
    assert_eq!(gate.open(), MAX_NVENC_SESSIONS, "the export took a slot");

    // Free the second slot: the export runs beside the held proxy session.
    drop(other);
    let mut peak = 0;
    while !job.is_finished() {
        peak = peak.max(gate.open());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(peak <= MAX_NVENC_SESSIONS, "{peak} sessions open");
    job.wait().unwrap();
    assert!(out.exists());
    drop(proxy);
    assert_eq!(gate.open(), 0, "permits must be released");
}

/// Cell lumas of every frame of the file, decoded by ffmpeg.
fn frame_cells(file: &Path, w: usize, h: usize) -> Vec<[f64; 20]> {
    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(file)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("ffmpeg");
    let mut out = child.stdout.take().unwrap();
    let mut buf = vec![0u8; w * h * 4];
    let mut v = Vec::new();
    while out.read_exact(&mut buf).is_ok() {
        v.push(cell_lumas(&buf, w));
    }
    assert!(child.wait().unwrap().success());
    v
}

/// A (src 1 s) then B (src 2 s), 3 s each, linked audio; a 1 s dissolve at
/// the cut and a 1 s video fade-in on A.
fn dissolve_project() -> Project {
    let mut p = project((0, 1), (0, 2), 3, 3);
    for c in &mut p.clips {
        c.link_group = Some(vodsmith_core::model::LinkId(
            if c.timeline_start == Ns::ZERO { 1 } else { 2 },
        ));
    }
    for cmd in [
        EditCommand::AddTransition {
            track: V1,
            left: ClipId(20),
            right: ClipId(21),
            kind: vodsmith_core::model::TransitionKind::Dissolve,
            duration: secs(1),
        },
        EditCommand::SetClipFades {
            clips: vec![ClipId(20)],
            fade_in: Some(secs(1)),
            fade_out: None,
        },
    ] {
        vodsmith_core::edit::Executor::execute(&mut p, cmd, Author::User).expect("edit");
    }
    p
}

/// A dissolve (1 s, centred on the cut at 3 s), a video fade-in on A and the
/// linked audio crossfade, rendered: the file shows what the preview shows.
#[test]
fn render_dissolve_and_video_fade_match_the_preview() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = dissolve_project();
    let out = out_file(&dir, "t.mp4");
    let res = rendered(&fixtures, &p, out.clone(), |_| {});
    assert_eq!(
        res.total_frames, 360,
        "a transition does not change the length"
    );
    let cells = frame_cells(&out, 640, 360);
    assert_eq!(cells.len(), 360);
    let mut worst: f64 = 0.0;
    let mut check = |f: usize, want: [f64; 20], what: &str| {
        let d = deviation(&cells[f], &want);
        eprintln!("render {what}: frame {f} strip deviation {d:.1}");
        worst = worst.max(d);
        assert!(d <= 16.0, "{what}: frame {f}: {:?} vs {want:?}", cells[f]);
    };
    check(0, [0.0; 20], "fade-in first frame");
    check(30, expect(a_code(30), 0.5, 0, 0.0), "fade-in half");
    check(100, expect(a_code(100), 1.0, 0, 0.0), "plain A");
    check(149, expect(a_code(149), 1.0, 0, 0.0), "before the dissolve");
    for (f, w) in [(150, 0.0), (165, 0.25), (180, 0.5), (195, 0.75), (210, 1.0)] {
        check(
            f,
            expect(a_code(f as i64), 1.0 - w, b_code(f as i64), w),
            &format!("dissolve w={w}"),
        );
    }
    check(300, expect(0, 0.0, b_code(300), 1.0), "plain B");
    eprintln!("render: worst strip deviation {worst:.1} of 255");

    // The audio crosses over the same span: A's 220 Hz tone out, B's 330 Hz
    // in, and the sum of the two stays 0.3.
    let a = analyze(&decode_audio(&out));
    let mut sum_worst: f64 = 0.0;
    for (t, a220, a330) in &a.game_blocks {
        let c = (*t as f64 - 50_000_000.0) / 1e9;
        if !(2.6..=3.4).contains(&c) {
            continue;
        }
        let w = (c - 2.5).clamp(0.0, 1.0);
        let err = (f64::from(*a220) - 0.3 * (1.0 - w))
            .abs()
            .max((f64::from(*a330) - 0.3 * w).abs());
        sum_worst = sum_worst.max(err);
        assert!(err <= 0.03, "t={c:.2}: {a220:.3} / {a330:.3}");
    }
    eprintln!("render: worst audio crossfade tone error {sum_worst:.4}");
    assert!(a.jumps.is_empty(), "clicks in the render: {:?}", a.jumps);
}

/// A range that starts inside the first half of a dissolve keeps the blend:
/// the cut is at 1 s of the render, so frame 60 is the 50/50 frame.
#[test]
fn render_range_through_a_dissolve_keeps_the_blend() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = dissolve_project();
    let out = out_file(&dir, "r.mp4");
    let res = rendered(&fixtures, &p, out.clone(), |s| {
        s.range = Some(Range::new(secs(2), secs(2) + Ns(2_500_000_000)));
    });
    assert_eq!(res.total_frames, 150);
    let cells = frame_cells(&out, 640, 360);
    assert_eq!(cells.len(), 150);
    // Render frame n is timeline frame 120 + n.
    for (n, w) in [(30usize, 0.0), (60, 0.5), (90, 1.0)] {
        let f = 120 + n as i64;
        let want = expect(a_code(f), 1.0 - w, b_code(f), w);
        let d = deviation(&cells[n], &want);
        eprintln!("render range w={w}: frame {n} strip deviation {d:.1}");
        assert!(d <= 16.0, "frame {n}: {:?} vs {want:?}", cells[n]);
    }
}
