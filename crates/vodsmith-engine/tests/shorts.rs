//! Vertical shorts: the 9:16 crop, its keyframes, burned-in
//! captions and the audio, measured on the rendered MP4 with ffmpeg as
//! ground truth. Skipped without fixtures or NVENC.
//!
//! The fixtures are 640x360 with a frame-code strip in the top-left 320x16
//! pixels (20 cells of 16 px). The 9:16 window of a 640x360 frame is 202 px
//! wide (`crop_window_width`), so 202 source pixels become 1080 output
//! pixels (x5.347). Inside the strip the window shows black and white
//! cells, whose edges sit at known source columns, so the window's position
//! is read off the output as the x positions of the cell edges.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use vodsmith_core::captions::{Caption, CaptionWord};
use vodsmith_core::edit::crop_window_width;
use vodsmith_core::model::{Author, CaptionLayout, CaptionStyle, CropKey, Project, Short, ShortId};
use vodsmith_core::testutil::secs;
use vodsmith_core::time::{Ns, Range};
use vodsmith_engine::{
    CaptionCue, EngineError, Loudness, MediaResolver, MediaStream, Reframe, RenderSettings,
    SHORT_SIZE, caption_cues, render,
};
use vodsmith_media::require_fixtures;

mod common;
use common::*;

const W: usize = 1080;
const H: usize = 1920;
/// The window width in source pixels on the 640x360 fixtures.
const WIN: f64 = 202.0;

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

/// A only: 6 s from source 0.
fn project_a() -> Project {
    project((0, 0), (0, 0), 6, 1)
}

fn short_of(crop: Vec<CropKey>) -> Short {
    Short {
        id: ShortId(1),
        name: "test".into(),
        range: Range::new(Ns::ZERO, secs(1)),
        crop,
        captions: None,
        hide_titles: false,
        created_by: Author::User,
    }
}

fn reframe(crop: Vec<CropKey>) -> Reframe {
    Reframe {
        short: short_of(crop),
        captions: Vec::new(),
        caption_size: 72,
    }
}

fn settings(out: PathBuf, range: Range, reframe: Option<Reframe>) -> RenderSettings {
    let mut s = RenderSettings::h264(out, 640, 360, 12_000);
    s.range = Some(range);
    s.reframe = reframe;
    s
}

fn render_to(
    fixtures: &Path,
    p: &Project,
    out: &Path,
    range: Range,
    reframe: Option<Reframe>,
) -> vodsmith_engine::RenderResult {
    render(
        Arc::new(p.clone()),
        render_resolver(fixtures),
        settings(out.to_path_buf(), range, reframe),
    )
    .expect("start")
    .wait()
    .expect("render")
}

/// The wanted frames of `file` (index -> RGBA), `w`x`h`.
fn frames(file: &Path, w: usize, h: usize, want: &[usize]) -> Vec<Vec<u8>> {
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
    let mut got = Vec::new();
    let mut n = 0;
    while out.read_exact(&mut buf).is_ok() {
        if want.contains(&n) {
            got.push(buf.clone());
        }
        n += 1;
    }
    assert!(child.wait().unwrap().success());
    assert_eq!(got.len(), want.len(), "file has {n} frames");
    got
}

fn frame_count(file: &Path) -> (usize, usize, usize) {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_packets",
            "-show_entries",
            "stream=width,height,nb_read_packets",
            "-of",
            "csv=p=0",
        ])
        .arg(file)
        .output()
        .expect("ffprobe");
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let f: Vec<usize> = text.split(',').map(|v| v.parse().unwrap()).collect();
    (f[0], f[1], f[2])
}

fn luma(rgba: &[u8], x: usize, y: usize) -> f64 {
    let p = (y * W + x) * 4;
    (f64::from(rgba[p]) + f64::from(rgba[p + 1]) + f64::from(rgba[p + 2])) / 3.0
}

/// X positions in a row of the strip where black turns white or back.
fn measured_edges(rgba: &[u8]) -> Vec<usize> {
    // Row 40 is inside the strip (it is 16 source rows = 85 output rows).
    let bit = |x| luma(rgba, x, 40) > 128.0;
    (1..W).filter(|&x| bit(x) != bit(x - 1)).collect()
}

/// Where the cell edges of frame code `code` fall in the output when the
/// window's left edge is at source column `left`.
fn predicted_edges(code: u32, left: f64) -> Vec<f64> {
    let scale = f64::from(SHORT_SIZE.0) / WIN;
    (1..20)
        .filter(|i| (code >> i) & 1 != (code >> (i - 1)) & 1)
        .map(|i| (16.0 * f64::from(i) - left) * scale)
        .filter(|x| *x > 3.0 && *x < f64::from(SHORT_SIZE.0) - 3.0)
        .collect()
}

/// Asserts the edges of `rgba` are those of window position `left`, and
/// returns the largest deviation in output pixels.
fn check_window(rgba: &[u8], code: u32, left: f64, what: &str) -> f64 {
    let got = measured_edges(rgba);
    let want = predicted_edges(code, left);
    assert!(
        !want.is_empty(),
        "{what}: code {code} has no edge in the window"
    );
    assert_eq!(
        got.len(),
        want.len(),
        "{what}: edges {got:?}, expected about {want:.1?} (left {left})"
    );
    let dev = got
        .iter()
        .zip(&want)
        .map(|(g, w)| (*g as f64 - w).abs())
        .fold(0.0, f64::max);
    eprintln!("{what}: left {left:.2}, edges {got:?} vs {want:.1?}, max deviation {dev:.2} px");
    assert!(dev <= 3.0, "{what}: edges {got:?} vs {want:.1?}");
    dev
}

fn left_of(x: f64) -> f64 {
    x * 640.0 - WIN / 2.0
}

#[test]
fn window_sizes_are_those_of_the_test() {
    assert_eq!(crop_window_width(640, 360), WIN as u32);
}

#[test]
fn a_static_key_puts_the_window_where_crop_at_says() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = project_a();
    let out = dir.path().join("short.mp4");
    // Timeline frames 60..120.
    let range = Range::new(secs(1), secs(2));
    let res = render_to(
        &fixtures,
        &p,
        &out,
        range,
        Some(reframe(vec![CropKey {
            at: Ns::ZERO,
            x: 0.25,
        }])),
    );
    assert_eq!((res.width, res.height), (1080, 1920));
    assert_eq!(res.total_frames, 60);
    assert_eq!(frame_count(&out), (1080, 1920, 60), "size and frame count");
    let picks = [0usize, 30, 59];
    let fr = frames(&out, W, H, &picks);
    for (n, f) in picks.iter().zip(&fr) {
        check_window(
            f,
            expected_code(&p, 60 + *n as i64),
            left_of(0.25),
            &format!("static, frame {n}"),
        );
    }
}

#[test]
fn two_keys_move_the_window_linearly() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = project_a();
    let out = dir.path().join("short.mp4");
    // 1 s at timeline frame 60; the window goes from x 0.2 to 0.3 (left 27
    // to 91 source pixels, inside the strip) over the whole short.
    let range = Range::new(secs(1), secs(2));
    render_to(
        &fixtures,
        &p,
        &out,
        range,
        Some(reframe(vec![
            CropKey {
                at: Ns::ZERO,
                x: 0.2,
            },
            CropKey {
                at: secs(1),
                x: 0.3,
            },
        ])),
    );
    let picks = [0usize, 15, 30, 45, 59];
    let fr = frames(&out, W, H, &picks);
    let mut lefts = Vec::new();
    for (n, f) in picks.iter().zip(&fr) {
        let t = *n as f64 / 60.0;
        let x = 0.2 + 0.1 * t;
        let left = left_of(x);
        check_window(
            f,
            expected_code(&p, 60 + *n as i64),
            left,
            &format!("moving, frame {n}"),
        );
        lefts.push(left);
    }
    // The window really moved: 27 px at the start, about 90 at the end.
    assert!(lefts.last().unwrap() - lefts[0] > 60.0);
}

/// Count of pixels in rows `rows` of `a` that differ from `b` by more than
/// 100 in luma.
fn changed(a: &[u8], b: &[u8], rows: std::ops::Range<usize>) -> usize {
    let mut n = 0;
    for y in rows {
        for x in 0..W {
            if (luma(a, x, y) - luma(b, x, y)).abs() > 100.0 {
                n += 1;
            }
        }
    }
    n
}

#[test]
fn captions_appear_in_the_lower_third_at_their_times() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = project_a();
    let range = Range::new(secs(1), secs(3));
    let keys = vec![CropKey {
        at: Ns::ZERO,
        x: 0.25,
    }];
    // One cue from 0.5 s to 1.0 s of the short (frames 30..60).
    let style = CaptionStyle::default();
    let cues = caption_cues(
        &[Caption {
            range: Range::new(Ns(500_000_000), Ns(1_000_000_000)),
            text: "WATCH THIS BOSS FALL".into(),
            words: Vec::new(),
        }],
        &style,
    );
    assert_eq!(cues.len(), 1);
    let plain = dir.path().join("plain.mp4");
    let capt = dir.path().join("captioned.mp4");
    render_to(&fixtures, &p, &plain, range, Some(reframe(keys.clone())));
    render_to(
        &fixtures,
        &p,
        &capt,
        range,
        Some(Reframe {
            short: short_of(keys),
            captions: cues,
            caption_size: style.size,
        }),
    );
    // Frames before, inside (twice) and after the cue.
    let picks = [10usize, 29, 31, 45, 59, 61, 100];
    let a = frames(&plain, W, H, &picks);
    let b = frames(&capt, W, H, &picks);
    let third = H * 2 / 3;
    for (i, n) in picks.iter().enumerate() {
        let lower = changed(&a[i], &b[i], third..H);
        let upper = changed(&a[i], &b[i], 0..third);
        eprintln!("frame {n}: {lower} px changed in the lower third, {upper} above");
        let inside = (30..60).contains(n);
        if inside {
            assert!(lower > 3_000, "frame {n}: no text ({lower} px)");
        } else {
            assert!(lower < 300, "frame {n}: unexpected text ({lower} px)");
        }
        assert!(upper < 300, "frame {n}: text above the lower third");
        // The text sits above the bottom tenth, where players draw controls.
        assert!(
            changed(&a[i], &b[i], H * 9 / 10..H) < 300,
            "frame {n}: text in the bottom tenth"
        );
    }
}

fn is_yellow(px: &[u8]) -> bool {
    // HIGHLIGHT_COLOR is #FFE600; allow for the encode.
    px[0] > 200 && px[1] > 170 && px[2] < 90
}

/// `(count, mean x)` of the yellow pixels of the lower third of `frame`
/// that are not yellow in `plain`.
fn yellow(frame: &[u8], plain: &[u8]) -> (usize, f64) {
    let (mut n, mut sum) = (0usize, 0f64);
    for y in H * 2 / 3..H {
        for x in 0..W {
            let i = (y * W + x) * 4;
            if is_yellow(&frame[i..i + 4]) && !is_yellow(&plain[i..i + 4]) {
                n += 1;
                sum += x as f64;
            }
        }
    }
    (n, if n > 0 { sum / n as f64 } else { 0.0 })
}

/// Horizontal extent of the pixels of the lower third that differ from `plain`.
fn text_extent(frame: &[u8], plain: &[u8]) -> (usize, usize) {
    let (mut lo, mut hi) = (usize::MAX, 0);
    for y in H * 2 / 3..H {
        for x in 0..W {
            let i = (y * W + x) * 4;
            if (0..3).any(|c| (i32::from(frame[i + c]) - i32::from(plain[i + c])).abs() > 100) {
                lo = lo.min(x);
                hi = hi.max(x);
            }
        }
    }
    (lo, hi)
}

#[test]
fn word_captions_light_each_word_within_a_frame_of_its_start() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = project_a();
    let range = Range::new(secs(1), secs(3));
    let keys = vec![CropKey {
        at: Ns::ZERO,
        x: 0.25,
    }];
    // A synthetic transcript: three words at 0.52 s, 1.02 s and 1.51 s of
    // the short (60 fps: frames 31.2, 61.2 and 90.6, so each shows from
    // frame 32, 62 and 91).
    let ms = |m: i64| Ns(m * 1_000_000);
    let word = |a: i64, b: i64, t: &str| CaptionWord {
        range: Range::new(ms(a), ms(b)),
        text: t.into(),
    };
    let words = vec![
        word(520, 980, "ALPHA"),
        word(1020, 1480, "BRAVO"),
        word(1510, 1950, "CHARLIE"),
    ];
    let style = CaptionStyle {
        style: CaptionLayout::Words,
        ..CaptionStyle::default()
    };
    let cues = caption_cues(
        &[Caption {
            range: Range::new(ms(520), ms(1950)),
            text: "ALPHA BRAVO CHARLIE".into(),
            words,
        }],
        &style,
    );
    assert_eq!(cues.len(), 3);
    let plain = dir.path().join("plain.mp4");
    let capt = dir.path().join("words.mp4");
    render_to(&fixtures, &p, &plain, range, Some(reframe(keys.clone())));
    render_to(
        &fixtures,
        &p,
        &capt,
        range,
        Some(Reframe {
            short: short_of(keys),
            captions: cues,
            caption_size: style.size,
        }),
    );
    let starts = [32usize, 62, 91];
    let mut picks: Vec<usize> = Vec::new();
    for s in starts {
        picks.extend(s - 2..=s + 2);
    }
    picks.push(10);
    // Frames inside the group, for the layout check.
    picks.extend([45, 75, 100]);
    picks.sort_unstable();
    let a = frames(&plain, W, H, &picks);
    let b = frames(&capt, W, H, &picks);
    let at = |n: usize| picks.iter().position(|p| *p == n).unwrap();
    let cx = |n: usize| yellow(&b[at(n)], &a[at(n)]);

    assert_eq!(cx(10).0, 0, "highlight before the first word");
    for (k, s) in starts.iter().enumerate() {
        // Where the highlight sits before this word starts and after.
        let (before_n, before_x) = cx(s - 2);
        let (after_n, after_x) = cx(s + 2);
        assert!(after_n > 1_000, "word {k}: no highlight at frame {}", s + 2);
        if k == 0 {
            assert_eq!(before_n, 0, "first word lit early");
        } else {
            assert!(
                after_x > before_x + 60.0,
                "word {k}: highlight did not move right"
            );
        }
        let lit = |n: usize| {
            let (cnt, x) = cx(n);
            cnt > 1_000 && (k == 0 || (x - after_x).abs() < (x - before_x).abs())
        };
        let first = (s - 2..=s + 2).find(|n| lit(*n)).expect("never lit");
        eprintln!("word {k}: due at frame {s}, first lit at frame {first}");
        assert!(
            first + 1 >= *s && first <= s + 1,
            "word {k}: lit at frame {first}, due at {s}"
        );
    }
    // Stable layout: the text block has the same width whichever word is lit.
    let ext: Vec<(usize, usize)> = [45usize, 75, 100]
        .iter()
        .map(|n| text_extent(&b[at(*n)], &a[at(*n)]))
        .collect();
    eprintln!("text extents per active word: {ext:?}");
    for e in &ext {
        assert!(
            e.0.abs_diff(ext[0].0) <= 4 && e.1.abs_diff(ext[0].1) <= 4,
            "{ext:?}"
        );
    }
}

#[test]
fn caption_cues_follow_the_style() {
    let style = CaptionStyle {
        max_lines: 2,
        max_chars: 12,
        size: 72,
        ..CaptionStyle::default()
    };
    let cues: Vec<CaptionCue> = caption_cues(
        &[Caption {
            range: Range::new(Ns(0), Ns(4_000_000_000)),
            text: "this is a longer sentence with many words in it".into(),
            words: Vec::new(),
        }],
        &style,
    );
    assert!(cues.len() >= 2);
    for c in &cues {
        assert!(c.text.lines().count() <= 2 && c.text.lines().all(|l| l.chars().count() <= 12));
    }
}

/// Decoded stereo f32 of the first audio stream.
fn audio(file: &Path) -> Vec<f32> {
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

#[test]
fn the_audio_is_the_main_exports_over_the_same_range() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = two_clips_with_audio();
    let range = Range::new(secs(1), secs(4));
    let main = dir.path().join("main.mp4");
    let short = dir.path().join("short.mp4");
    let loud = Some(Loudness { target_lufs: -14.0 });
    let mut s = settings(main.clone(), range, None);
    s.loudness = loud;
    render(Arc::new(p.clone()), render_resolver(&fixtures), s)
        .expect("start")
        .wait()
        .expect("main");
    let mut s = settings(short.clone(), range, Some(reframe(Vec::new())));
    s.loudness = loud;
    render(Arc::new(p.clone()), render_resolver(&fixtures), s)
        .expect("start")
        .wait()
        .expect("short");
    let (a, b) = (audio(&main), audio(&short));
    assert_eq!(a.len(), b.len(), "same length");
    let peak = a.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    let worst = a
        .iter()
        .zip(&b)
        .fold(0.0f32, |m, (x, y)| m.max((x - y).abs()));
    eprintln!(
        "audio: {} samples, peak {peak:.3}, largest difference {worst:.6}",
        a.len()
    );
    assert!(peak > 0.05, "the audio is silent");
    assert!(worst < 0.002, "audio differs by {worst}");
}

fn two_clips_with_audio() -> Project {
    project((0, 1), (0, 2), 3, 3)
}

#[test]
fn cancel_stops_a_short_and_leaves_nothing() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let p = project_a();
    let out = dir.path().join("short.mp4");
    let job = render(
        Arc::new(p),
        render_resolver(&fixtures),
        settings(
            out.clone(),
            Range::new(secs(0), secs(6)),
            Some(reframe(Vec::new())),
        ),
    )
    .expect("start");
    job.cancel();
    match job.wait() {
        Err(EngineError::Cancelled) => {}
        other => panic!("expected Cancelled, got {other:?}"),
    }
    let left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

#[test]
fn the_crop_runs_on_across_a_cut() {
    let fixtures = require_fixtures!();
    require_nvenc!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    // A until 3 s, then B (second clip's in-point is 2 s): the short is
    // timeline 2..4 s, so frame 60 of it is the cut.
    let p = two_clips_with_audio();
    let out = dir.path().join("short.mp4");
    let range = Range::new(secs(2), secs(4));
    render_to(
        &fixtures,
        &p,
        &out,
        range,
        Some(reframe(vec![
            CropKey {
                at: Ns::ZERO,
                x: 0.2,
            },
            CropKey {
                at: secs(2),
                x: 0.3,
            },
        ])),
    );
    let picks = [5usize, 58, 62, 110];
    let fr = frames(&out, W, H, &picks);
    for (n, f) in picks.iter().zip(&fr) {
        let left = left_of(0.2 + 0.1 * (*n as f64 / 120.0));
        check_window(
            f,
            expected_code(&p, 120 + *n as i64),
            left,
            &format!("across the cut, frame {n}"),
        );
    }
}
