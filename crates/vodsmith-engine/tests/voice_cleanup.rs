//! Voice cleanup: `webrtcdsp` inside a GES effect bin, in the
//! preview pipeline and in the final render, measured on a synthetic
//! speech-like signal (harmonic bursts, half a second on and off) over white
//! noise. The noise floor is the RMS of the gaps between the bursts.
//!
//! The preview test needs no fixtures (it writes its own WAV). The render
//! test needs the video fixtures and `ffmpeg`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ges::prelude::*;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{
    CompressorPreset, EffectOwner, EffectParams, EqPreset, NoiseLevel, VoiceCleanupParams,
};
use vodsmith_core::model::{
    Asset, AudioRole, AudioStreamInfo, Author, EffectId, Project, ProjectSettings,
};
use vodsmith_core::testutil::{A1, V1, secs};
use vodsmith_engine::{
    EncoderPolicy, MediaResolver, MediaStream, Mode, RenderSettings, VideoCodec, build, render,
};
use vodsmith_media::require_fixtures;

mod common;
use common::{FPS, clip, serial};

const RATE: usize = 48_000;
const SECONDS: usize = 6;

/// Tiny deterministic generator (xorshift) so the noise is reproducible.
struct Rng(u64);
impl Rng {
    fn gauss(&mut self) -> f64 {
        // Sum of 12 uniforms: close enough to normal for a noise floor.
        let mut s = 0.0;
        for _ in 0..12 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            s += (self.0 >> 11) as f64 / (1u64 << 53) as f64;
        }
        s - 6.0
    }
}

/// A 16-bit stereo WAV: five harmonics of 220 Hz in bursts (0.5 s on, 0.5 s
/// off, a 3 Hz wobble) over white noise of sigma 0.02.
fn write_noisy_wav(path: &Path) {
    let n = RATE * SECONDS;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut pcm = Vec::with_capacity(n * 4);
    for i in 0..n {
        let t = i as f64 / RATE as f64;
        let on = (t * 2.0).floor() as i64 % 2 == 0;
        let voice = if on {
            (1..=5)
                .map(|k| (2.0 * std::f64::consts::PI * 220.0 * k as f64 * t).sin() / k as f64)
                .sum::<f64>()
                * 0.15
                * (1.0 + 0.3 * (2.0 * std::f64::consts::PI * 3.0 * t).sin())
        } else {
            0.0
        };
        let x = ((voice + rng.gauss() * 0.02).clamp(-1.0, 1.0) * 32767.0) as i16;
        pcm.extend_from_slice(&x.to_le_bytes());
        pcm.extend_from_slice(&x.to_le_bytes());
    }
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&(RATE as u32).to_le_bytes());
    out.extend_from_slice(&(RATE as u32 * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend_from_slice(&pcm);
    std::fs::write(path, out).unwrap();
}

/// dBFS RMS of the gaps (0.5 s windows trimmed by 100 ms each side), from
/// 1.5 s on so the suppressor has adapted. Interleaved stereo input.
fn gap_floor_db(stereo: &[f32]) -> f64 {
    let mut sum = 0.0;
    let mut count = 0usize;
    for gap in [3usize, 5, 7, 9, 11] {
        let from = (gap * RATE / 2 + RATE / 10) * 2;
        let to = ((gap + 1) * RATE / 2 - RATE / 10) * 2;
        if to > stereo.len() {
            continue;
        }
        for x in &stereo[from..to] {
            sum += (*x as f64) * (*x as f64);
            count += 1;
        }
    }
    assert!(count > 0, "no gap to measure");
    20.0 * (sum / count as f64).sqrt().max(1e-9).log10()
}

/// dBFS RMS of the bursts (the same trimming), to see the voice survive.
fn burst_level_db(stereo: &[f32]) -> f64 {
    let mut sum = 0.0;
    let mut count = 0usize;
    for b in [2usize, 4, 6, 8, 10] {
        let from = (b * RATE / 2 + RATE / 10) * 2;
        let to = ((b + 1) * RATE / 2 - RATE / 10) * 2;
        if to > stereo.len() {
            continue;
        }
        for x in &stereo[from..to] {
            sum += (*x as f64) * (*x as f64);
            count += 1;
        }
    }
    20.0 * (sum / count as f64).sqrt().max(1e-9).log10()
}

fn mic_asset(with_video: bool) -> Asset {
    let mut a = common::asset(10, "a");
    if !with_video {
        a.video = None;
    }
    a.audio = vec![AudioStreamInfo {
        index: 0,
        title: None,
        channels: 2,
        sample_rate: 48_000,
        role: AudioRole::Mic,
    }];
    a.duration = secs(SECONDS as i64);
    a
}

/// A1 holds the noisy WAV for 6 s; with `fixtures` the V1 clip is the video
/// fixture too (the render needs a video).
fn mic_project(with_video: bool) -> Project {
    let mut p = Project::new(ProjectSettings::new(FPS, 640, 360));
    p.assets.push(mic_asset(with_video));
    if with_video {
        p.clips.push(clip(20, V1, 10, None, 0, 0, 6));
    }
    p.clips.push(clip(22, A1, 10, Some(0), 0, 0, 6));
    p.next_id = 30;
    p
}

fn resolver(wav: PathBuf, video: Option<PathBuf>) -> MediaResolver {
    Arc::new(move |_, stream| {
        let file = match stream {
            MediaStream::Audio(_) => wav.clone(),
            MediaStream::Video => video.clone()?,
        };
        ges::glib::filename_to_uri(file, None)
            .ok()
            .map(|u| u.to_string())
    })
}

fn run(p: &mut Project, cmd: EditCommand) {
    vodsmith_core::edit::Executor::execute(p, cmd, Author::User).expect("command");
}

fn add_cleanup(p: &mut Project, v: VoiceCleanupParams) -> EffectId {
    run(
        p,
        EditCommand::AddEffect {
            owner: EffectOwner::Track(A1),
            params: EffectParams::VoiceCleanup(v),
            index: None,
        },
    );
    p.effects.last().unwrap().id
}

/// Plays the timeline through the preview pipeline (`ges::Pipeline`, the
/// player's graph) as fast as possible and returns interleaved stereo F32.
fn play(gt: &vodsmith_engine::GesTimeline) -> Vec<f32> {
    let pipeline = ges::Pipeline::new();
    pipeline.set_timeline(&gt.timeline).expect("set_timeline");
    let fake = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
        .unwrap();
    pipeline.preview_set_video_sink(Some(&fake));
    let bin = gst::parse::bin_from_description(
        "audioconvert ! audioresample ! \
         audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved ! \
         appsink name=cap sync=false",
        true,
    )
    .expect("audio sink bin");
    let sink = bin
        .by_name("cap")
        .unwrap()
        .downcast::<gst_app::AppSink>()
        .unwrap();
    let samples = Arc::new(Mutex::new(Vec::<f32>::new()));
    let s2 = samples.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let buf = sample.buffer().unwrap();
                let map = buf.map_readable().unwrap();
                s2.lock().unwrap().extend(
                    map.as_slice()
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                );
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    pipeline.preview_set_audio_sink(Some(&bin));
    pipeline.set_mode(ges::PipelineFlags::FULL_PREVIEW).unwrap();
    pipeline.set_state(gst::State::Playing).expect("play");
    let bus = pipeline.bus().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "capture timed out");
        let Some(msg) = bus.timed_pop(gst::ClockTime::from_nseconds(left.as_nanos() as u64)) else {
            panic!("capture timed out");
        };
        match msg.view() {
            gst::MessageView::Eos(_) => break,
            gst::MessageView::Error(e) => panic!("capture error: {} ({:?})", e.error(), e.debug()),
            _ => {}
        }
    }
    pipeline.set_state(gst::State::Null).unwrap();
    drop(sink);
    let mut g = samples.lock().unwrap();
    std::mem::take(&mut *g)
}

fn preview(p: &Project, wav: &Path) -> Vec<f32> {
    let gt = build(p, resolver(wav.to_path_buf(), None), Mode::Preview).expect("build");
    play(&gt)
}

fn high() -> VoiceCleanupParams {
    VoiceCleanupParams {
        noise: NoiseLevel::High,
        ..VoiceCleanupParams::NEUTRAL
    }
}

#[test]
fn preview_noise_suppression_lowers_the_floor_and_disabling_bypasses() {
    gst::init().unwrap();
    ges::init().unwrap();
    if gst::ElementFactory::find("webrtcdsp").is_none() {
        eprintln!("skipping: needs webrtcdsp");
        return;
    }
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("noisy.wav");
    write_noisy_wav(&wav);

    let plain = mic_project(false);
    let base = preview(&plain, &wav);
    let base_floor = gap_floor_db(&base);
    let base_burst = burst_level_db(&base);
    eprintln!(
        "baseline: floor {base_floor:.1} dB, burst {base_burst:.1} dB, {} samples",
        base.len()
    );

    let mut p = plain.clone();
    let id = add_cleanup(&mut p, high());
    let cleaned = preview(&p, &wav);
    let floor = gap_floor_db(&cleaned);
    let burst = burst_level_db(&cleaned);
    eprintln!(
        "noise=high: floor {floor:.1} dB ({:.1} dB lower), burst {burst:.1} dB, {} samples",
        base_floor - floor,
        cleaned.len()
    );
    assert!(
        base_floor - floor >= 10.0,
        "noise floor only dropped by {:.1} dB",
        base_floor - floor
    );
    // The voice is still there and no audio went missing.
    assert!(
        (base_burst - burst).abs() < 6.0,
        "burst {burst} vs {base_burst}"
    );
    assert!(
        (cleaned.len() as i64 - base.len() as i64).abs() < RATE as i64 / 10,
        "length {} vs {}",
        cleaned.len(),
        base.len()
    );

    // Disabled: back to the plain signal.
    run(
        &mut p,
        EditCommand::EditEffect {
            id,
            enabled: Some(false),
            params: None,
        },
    );
    let off = gap_floor_db(&preview(&p, &wav));
    eprintln!("disabled: floor {off:.1} dB");
    assert!((off - base_floor).abs() < 1.0, "{off} vs {base_floor}");
}

#[test]
fn preview_default_chain_gate_and_eq_build_and_run() {
    gst::init().unwrap();
    ges::init().unwrap();
    if gst::ElementFactory::find("webrtcdsp").is_none() {
        return;
    }
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("noisy.wav");
    write_noisy_wav(&wav);
    let base_floor = gap_floor_db(&preview(&mic_project(false), &wav));
    for (name, v, drop) in [
        ("clean up", VoiceCleanupParams::CLEAN_UP, 3.0),
        (
            "everything",
            VoiceCleanupParams {
                noise: NoiseLevel::VeryHigh,
                gate: true,
                compressor: CompressorPreset::Strong,
                eq: EqPreset::DeBoom,
            },
            3.0,
        ),
        (
            "gate only",
            VoiceCleanupParams {
                gate: true,
                ..VoiceCleanupParams::NEUTRAL
            },
            // The gate sits at -36 dBFS, below this test noise (sigma 0.02):
            // it must run and not make things worse.
            -0.5,
        ),
    ] {
        let mut p = mic_project(false);
        add_cleanup(&mut p, v);
        let out = preview(&p, &wav);
        let floor = gap_floor_db(&out);
        eprintln!("{name}: floor {floor:.1} dB (plain {base_floor:.1})");
        assert!(out.len() > RATE * 2 * (SECONDS - 1), "{name}: short output");
        assert!(floor <= base_floor - drop, "{name}: floor {floor}");
    }
}

fn decode(file: &Path) -> Vec<f32> {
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

fn rendered(p: &Project, wav: &Path, video: &Path, out: PathBuf) -> Vec<f32> {
    let mut s = RenderSettings::h264(out.clone(), 640, 360, 4_000);
    s.video = VideoCodec::H264 {
        bitrate_kbps: 4_000,
    };
    s.encoder_policy = EncoderPolicy::SoftwareOnly;
    render(
        Arc::new(p.clone()),
        resolver(wav.to_path_buf(), Some(video.to_path_buf())),
        s,
    )
    .expect("start")
    .wait()
    .expect("render");
    decode(&out)
}

#[test]
fn render_applies_noise_suppression_and_disabling_bypasses() {
    let fixtures = require_fixtures!();
    gst::init().unwrap();
    ges::init().unwrap();
    if gst::ElementFactory::find("webrtcdsp").is_none()
        || gst::ElementFactory::find("x264enc").is_none()
        || Command::new("ffmpeg").arg("-version").output().is_err()
    {
        eprintln!("skipping: needs webrtcdsp, x264enc and ffmpeg");
        return;
    }
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("noisy.wav");
    write_noisy_wav(&wav);
    let video = fixtures.join("a.mov");

    let plain = mic_project(true);
    let base = rendered(&plain, &wav, &video, dir.path().join("plain.mp4"));
    let base_floor = gap_floor_db(&base);
    let mut p = plain.clone();
    let id = add_cleanup(&mut p, high());
    let cleaned = rendered(&p, &wav, &video, dir.path().join("clean.mp4"));
    let floor = gap_floor_db(&cleaned);
    eprintln!(
        "render: plain {base_floor:.1} dB, noise=high {floor:.1} dB ({:.1} dB lower)",
        base_floor - floor
    );
    assert!(
        base_floor - floor >= 10.0,
        "render noise floor only dropped by {:.1} dB",
        base_floor - floor
    );
    run(
        &mut p,
        EditCommand::EditEffect {
            id,
            enabled: Some(false),
            params: None,
        },
    );
    let off = gap_floor_db(&rendered(&p, &wav, &video, dir.path().join("off.mp4")));
    eprintln!("render disabled: {off:.1} dB");
    assert!((off - base_floor).abs() < 1.0, "{off} vs {base_floor}");
}
