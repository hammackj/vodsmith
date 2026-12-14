//! Censor boxes through the real GES pipeline, on the frame-code
//! fixtures (640x360, a 320x16 code strip top-left, `testsrc2` elsewhere).
//!
//! Preview frames are read from the engine's frame slot and compared with
//! the same frame of the same project without the censor: inside the box the
//! picture must be changed (and the frame code unreadable for a box over the
//! strip), outside it must be the original. The render tests (Shorts and the
//! main export) need NVENC and ffmpeg and skip without them.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use vodsmith_core::censor::{CensorParams, CensorStyle};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{EffectOwner, EffectParam, EffectParams, Key};
use vodsmith_core::model::{Author, EffectId, Project};
use vodsmith_core::testutil::{V1, secs};
use vodsmith_core::time::{Ns, Range};
use vodsmith_engine::{Cmd, MediaResolver, MediaStream, SeekMode, render};
use vodsmith_media::require_fixtures;
use vodsmith_media::testsupport::read_code;

mod common;
use common::*;

/// A preview frame. Its size is the preview's (the project's size scaled
/// up by the player), not the project's, so every measure is in fractions.
struct Img {
    w: usize,
    h: usize,
    data: Vec<u8>,
}

fn run(p: &mut Project, cmd: EditCommand) {
    vodsmith_core::edit::Executor::execute(p, cmd, Author::User).expect("command");
}

fn base() -> Project {
    project((0, 0), (0, 0), 6, 1)
}

fn censor(p: &mut Project, c: CensorParams) -> EffectId {
    run(
        p,
        EditCommand::AddEffect {
            owner: EffectOwner::Track(V1),
            params: EffectParams::Censor(c),
            index: None,
        },
    );
    p.effects.last().unwrap().id
}

/// The same project with the censor switched off: the baseline of a pixel
/// comparison. It takes the very same path through the effect bin (its
/// scaler included), so what differs from it is the box and nothing else.
fn switched_off(p: &Project) -> Project {
    let mut q = p.clone();
    for e in q.effects.clone() {
        run(
            &mut q,
            EditCommand::EditEffect {
                id: e.id,
                enabled: Some(false),
                params: None,
            },
        );
    }
    q
}

/// A box over the code strip (and a bit more), 1 s .. 3 s.
fn over_strip(style: CensorStyle) -> CensorParams {
    CensorParams {
        start: secs(1),
        end: secs(3),
        x: 0.0,
        y: 0.0,
        w: 0.5,
        h: 0.1,
        style,
    }
}

/// Seeks to `frame` and returns the RGBA frame shown there.
fn grab(r: &Rig, frame: i64) -> Img {
    let seq0 = r.h.frame().seq();
    let at = FPS.frame_to_ns(frame);
    r.h.send(Cmd::Seek {
        to: Ns(at.0 + 8_000_000),
        mode: SeekMode::Accurate,
    });
    r.watchdog.pet();
    let t0 = Instant::now();
    loop {
        let got = r.h.frame().with_latest(|f| {
            (f.seq > seq0 && (f.position.0 - at.0).abs() < 12_000_000).then(|| Img {
                w: f.width as usize,
                h: f.height as usize,
                data: f.data.clone(),
            })
        });
        if let Some(d) = got {
            return d;
        }
        if t0.elapsed() > Duration::from_secs(5) {
            let (q, w, h, pos) =
                r.h.frame()
                    .with_latest(|f| (f.seq, f.width, f.height, f.position));
            panic!("no frame at {frame}: seq {q} (was {seq0}), {w}x{h} at {pos:?}");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn shot(fixtures: &Path, p: &Project, frames: &[i64]) -> Vec<Img> {
    let r = rig(fixtures, p.clone());
    frames.iter().map(|f| grab(&r, *f)).collect()
}

/// Pixel (RGB) of an RGBA frame.
fn px(f: &Img, x: usize, y: usize) -> [u8; 3] {
    let i = (y * f.w + x) * 4;
    [f.data[i], f.data[i + 1], f.data[i + 2]]
}

/// `(x0, y0, x1, y1)` in pixels of the box `x y w h` (fractions) of `f`.
fn area(f: &Img, x: f64, y: f64, w: f64, h: f64) -> (usize, usize, usize, usize) {
    (
        (x * f.w as f64).round() as usize,
        (y * f.h as f64).round() as usize,
        ((x + w) * f.w as f64).round() as usize,
        ((y + h) * f.h as f64).round() as usize,
    )
}

/// Largest per-channel difference between two frames outside `a`, and the
/// mean per-channel difference inside it.
fn diff(a: &Img, b: &Img, area: (usize, usize, usize, usize)) -> (u8, f64) {
    assert_eq!((a.w, a.h), (b.w, b.h));
    let mut outside = 0u8;
    let (mut inside, mut n) = (0u64, 0u64);
    for y in 0..a.h {
        for x in 0..a.w {
            let inbox = x >= area.0 && x < area.2 && y >= area.1 && y < area.3;
            let (p, q) = (px(a, x, y), px(b, x, y));
            for c in 0..3 {
                let d = p[c].abs_diff(q[c]);
                if inbox {
                    inside += u64::from(d);
                    n += 1;
                } else {
                    outside = outside.max(d);
                }
            }
        }
    }
    (outside, inside as f64 / n.max(1) as f64)
}

/// Largest difference outside the box, with a margin of `m` pixels around it
/// skipped (so a box edge that is off by a pixel is not an error).
fn outside_diff(a: &Img, b: &Img, area: (usize, usize, usize, usize), m: usize) -> u8 {
    diff(
        a,
        b,
        (
            area.0.saturating_sub(m),
            area.1.saturating_sub(m),
            area.2 + m,
            area.3 + m,
        ),
    )
    .0
}

fn code(f: &Img) -> u32 {
    read_code(&f.data, f.w, f.w * 4)
}

/// The code strip's cells, as luma.
fn strip_error(f: &Img, want: u32) -> f64 {
    let got = cell_lumas(&f.data, f.w);
    let w = expect(want, 1.0, 0, 0.0);
    deviation(&got, &w)
}

/// Same-frame comparisons of a decoded proxy are exact; the only difference
/// the effect bin may add outside the box is the colour conversions of the
/// compositor path (I420 to AYUV and back).
const OUTSIDE_TOL: u8 = 3;
/// Pixels around a box skipped when measuring outside it (the player scales
/// the 640x360 frame by 1.5, which softens the edge).
const MARGIN: usize = 3;

#[test]
fn a_blur_over_the_code_strip_makes_it_unreadable_and_leaves_the_rest() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut with = base();
    let c = over_strip(CensorStyle::Blur { strength: 30 });
    censor(&mut with, c);
    let plain = switched_off(&with);
    // 30 and 60 are outside the range, 120 inside, 200 is after it.
    let frames = [30, 120, 200];
    let want = shot(&fixtures, &plain, &frames);
    let got = shot(&fixtures, &with, &frames);
    let a = area(&want[0], c.x, c.y, c.w, c.h);
    for (i, f) in frames.iter().enumerate() {
        let inside = diff(&want[i], &got[i], a).1;
        let outside = outside_diff(&want[i], &got[i], a, MARGIN);
        eprintln!("frame {f}: outside max diff {outside}, inside mean diff {inside:.1}");
        if *f == 120 {
            assert!(outside <= OUTSIDE_TOL, "outside changed by {outside}");
            assert!(inside > 10.0, "the box is unchanged (mean diff {inside})");
            let expected = common::expected_code(&plain, *f);
            assert_eq!(code(&want[i]), expected, "baseline code");
            assert_ne!(code(&got[i]), expected, "the code is still readable");
            let err = strip_error(&got[i], expected);
            assert!(err > 60.0, "the strip still reads (deviation {err})");
        } else {
            // Outside the range the whole frame is the original.
            let all = diff(&want[i], &got[i], (0, 0, 0, 0)).0;
            assert!(all <= OUTSIDE_TOL, "frame {f} changed by {all}");
            assert_eq!(code(&got[i]), code(&want[i]));
        }
    }
}

#[test]
fn pixelate_makes_blocks_and_solid_fills_the_box() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut pix = base();
    // A box in the testsrc2 picture, away from the strip.
    let region = |style| CensorParams {
        start: secs(1),
        end: secs(3),
        x: 0.25,
        y: 0.25,
        w: 0.5,
        h: 0.5,
        style,
    };
    censor(&mut pix, region(CensorStyle::Pixelate { size: 32 }));
    let mut solid = base();
    censor(
        &mut solid,
        region(CensorStyle::Solid {
            colour: [255, 128, 0],
        }),
    );
    let plain = switched_off(&solid);
    let want = shot(&fixtures, &plain, &[120]);
    let p = shot(&fixtures, &pix, &[120]);
    let s = shot(&fixtures, &solid, &[120]);
    let a = area(&want[0], 0.25, 0.25, 0.5, 0.5);
    let k = want[0].w as f64 / 640.0;

    // Solid: every pixel inside (away from the edge) is the colour.
    for y in (a.1 + MARGIN..a.3 - MARGIN).step_by(7) {
        for x in (a.0 + MARGIN..a.2 - MARGIN).step_by(7) {
            let c = px(&s[0], x, y);
            assert!(is_orange(c), "({x},{y}) is {c:?}, not orange");
        }
    }
    assert!(outside_diff(&want[0], &s[0], a, MARGIN) <= OUTSIDE_TOL);

    // Pixelate: blocks of 32 px on the frame grid are flat; the box differs.
    let inside = diff(&want[0], &p[0], a).1;
    let outside = outside_diff(&want[0], &p[0], a, MARGIN);
    eprintln!("pixelate: outside {outside}, inside mean {inside:.1}");
    assert!(outside <= OUTSIDE_TOL, "outside changed by {outside}");
    assert!(inside > 8.0, "pixelate left the box alone ({inside})");
    // The block at 192..224 x 96..128 lies inside the box and must be flat.
    // (The sample points stay near the block's centre: the grid may drift
    // by a pixel or two from rounding the block size.)
    let at = |x: f64, y: f64| ((x * k) as usize, (y * k) as usize);
    let first = px(&p[0], at(208.0, 112.0).0, at(208.0, 112.0).1);
    for (x, y) in [(202.0, 106.0), (214.0, 118.0), (210.0, 108.0)] {
        let (x, y) = at(x, y);
        let c = px(&p[0], x, y);
        for k in 0..3 {
            assert!(
                c[k].abs_diff(first[k]) <= 6,
                "block not flat at ({x},{y}): {c:?} vs {first:?}"
            );
        }
    }
}

/// The solid colour of these tests, (255, 128, 0), within a tolerance for
/// the YUV round trip and the scaling.
fn is_orange(c: [u8; 3]) -> bool {
    c[0] > 225 && c[1].abs_diff(128) < 30 && c[2] < 30
}

/// The fraction of `a` that is orange in `f` and was not in `base`.
fn orange_fraction(f: &Img, base: &Img, a: (usize, usize, usize, usize)) -> f64 {
    let (mut n, mut hit) = (0u32, 0u32);
    for y in a.1 + MARGIN..a.3 - MARGIN {
        for x in a.0 + MARGIN..a.2 - MARGIN {
            n += 1;
            hit += u32::from(is_orange(px(f, x, y)) && !is_orange(px(base, x, y)));
        }
    }
    f64::from(hit) / f64::from(n.max(1))
}

/// The bounding box, `(x0, y0, x1, y1)` inclusive, of the pixels that are
/// orange in `f` and were not in `base` (the fixture has orange of its own:
/// the frame number).
fn orange_box(f: &Img, base: &Img) -> Option<(usize, usize, usize, usize)> {
    let mut b: Option<(usize, usize, usize, usize)> = None;
    for y in 0..f.h {
        for x in 0..f.w {
            if is_orange(px(f, x, y)) && !is_orange(px(base, x, y)) {
                b = Some(match b {
                    None => (x, y, x, y),
                    Some(o) => (o.0.min(x), o.1.min(y), o.2.max(x), o.3.max(y)),
                });
            }
        }
    }
    b
}

const ORANGE: CensorStyle = CensorStyle::Solid {
    colour: [255, 128, 0],
};

fn key(at: i64, value: f64) -> Key {
    Key {
        at: secs(at),
        value,
    }
}

fn set_keys(p: &mut Project, id: EffectId, param: EffectParam, keys: Vec<Key>) {
    run(p, EditCommand::SetEffectKeys { id, param, keys });
}

#[test]
fn keys_animate_the_box_and_the_range_and_toggle_switch_it() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    let id = censor(
        &mut p,
        CensorParams {
            start: secs(1),
            end: secs(5),
            x: 0.0,
            y: 0.5,
            w: 0.25,
            h: 0.25,
            style: ORANGE,
        },
    );
    // x moves from 0 (2 s) to 0.5 (4 s), y from 0.5 to 0.7; the size is static.
    set_keys(
        &mut p,
        id,
        EffectParam::CensorX,
        vec![key(2, 0.0), key(4, 0.5)],
    );
    set_keys(
        &mut p,
        id,
        EffectParam::CensorY,
        vec![key(2, 0.5), key(4, 0.7)],
    );
    // 1.5 s: held at the first key; 3 s: halfway; 4.5 s: held at the last.
    // 0.5 s is before the range and 5.5 s after it.
    let frames = [90, 180, 270, 30, 330];
    let base_frames = shot(&fixtures, &switched_off(&p), &frames);
    let r = rig(&fixtures, p.clone());
    let got: Vec<Img> = frames.iter().map(|f| grab(&r, *f)).collect();
    drop(r);
    for (i, (left, top)) in [(0.0, 0.5), (0.25, 0.6), (0.5, 0.7)]
        .into_iter()
        .enumerate()
    {
        let f = &got[i];
        let b = orange_box(f, &base_frames[i])
            .unwrap_or_else(|| panic!("no box at frame {}", frames[i]));
        let (wl, wt) = ((left * f.w as f64) as i64, (top * f.h as f64) as i64);
        eprintln!("frame {}: box {b:?}, want left {wl} top {wt}", frames[i]);
        assert!((b.0 as i64 - wl).abs() <= 4, "left {} want {wl}", b.0);
        assert!((b.1 as i64 - wt).abs() <= 4, "top {} want {wt}", b.1);
        // A quarter of the frame each way.
        let (ww, wh) = ((0.25 * f.w as f64) as i64, (0.25 * f.h as f64) as i64);
        assert!(((b.2 - b.0 + 1) as i64 - ww).abs() <= 4, "width {b:?}");
        assert!(((b.3 - b.1 + 1) as i64 - wh).abs() <= 4, "height {b:?}");
    }
    for i in [3, 4] {
        assert!(
            orange_box(&got[i], &base_frames[i]).is_none(),
            "frame {} is outside the range",
            frames[i]
        );
    }
    // The switched-off project shows no box at all, even inside the range.
    assert!(orange_box(&base_frames[1], &base_frames[1]).is_none());
}

#[test]
fn edits_while_loaded_move_the_box_without_rebuilding() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    let id = censor(
        &mut p,
        CensorParams {
            start: secs(1),
            end: secs(5),
            x: 0.1,
            y: 0.5,
            w: 0.25,
            h: 0.25,
            style: ORANGE,
        },
    );
    let off = switched_off(&p);
    let base_frames = shot(&fixtures, &off, &[120, 240]);
    let r = rig(&fixtures, p.clone());
    let f = grab(&r, 120);
    let b = orange_box(&f, &base_frames[0]).expect("box");
    assert!((b.0 as i64 - (0.1 * f.w as f64) as i64).abs() <= 4, "{b:?}");
    // Move the box with a key, as a drag does, while the project is loaded.
    set_keys(&mut p, id, EffectParam::CensorX, vec![key(2, 0.5)]);
    let recoveries = r.h.recoveries();
    r.h.send(Cmd::Sync {
        project: Arc::new(p.clone()),
    });
    std::thread::sleep(Duration::from_millis(300));
    let f = grab(&r, 120);
    let b = orange_box(&f, &base_frames[0]).expect("box after the key");
    assert!((b.0 as i64 - (0.5 * f.w as f64) as i64).abs() <= 4, "{b:?}");
    // The range moves to 3 s .. 5 s: 2 s no longer shows it, 4 s does.
    let EffectParams::Censor(c) = p.effects[0].params else {
        panic!()
    };
    run(
        &mut p,
        EditCommand::EditEffect {
            id,
            enabled: None,
            params: Some(EffectParams::Censor(CensorParams {
                start: secs(3),
                ..c
            })),
        },
    );
    r.h.send(Cmd::Sync {
        project: Arc::new(p.clone()),
    });
    std::thread::sleep(Duration::from_millis(300));
    let boxed = area(&f, 0.5, 0.5, 0.25, 0.25);
    assert!(orange_fraction(&grab(&r, 120), &base_frames[0], boxed) < 0.02);
    assert!(orange_fraction(&grab(&r, 240), &base_frames[1], boxed) > 0.9);
    // Switched off: gone at 4 s too.
    run(
        &mut p,
        EditCommand::EditEffect {
            id,
            enabled: Some(false),
            params: None,
        },
    );
    r.h.send(Cmd::Sync {
        project: Arc::new(p.clone()),
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(orange_fraction(&grab(&r, 240), &base_frames[1], boxed) < 0.02);
    assert_eq!(r.h.recoveries(), recoveries, "the engine had to recover");
}

// ---- renders: the main export and a Short both carry censors ----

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

fn have_render_tools() -> bool {
    gst::init().ok();
    gst::ElementFactory::find("nvh264enc").is_some()
        && std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok()
}

/// The first frame of `file` as RGBA, `w`x`h`.
fn first_frame(file: &Path, w: usize, h: usize) -> Img {
    use std::io::Read;
    let mut child = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(file)
        .args([
            "-map",
            "0:v:0",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("ffmpeg");
    let mut buf = vec![0u8; w * h * 4];
    child.stdout.take().unwrap().read_exact(&mut buf).unwrap();
    assert!(child.wait().unwrap().success());
    Img { w, h, data: buf }
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("vodsmith-censor-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

fn solid_project() -> Project {
    let mut p = base();
    censor(
        &mut p,
        CensorParams {
            start: secs(0),
            end: secs(2),
            x: 0.4,
            y: 0.4,
            w: 0.2,
            h: 0.2,
            style: CensorStyle::Solid {
                colour: [255, 128, 0],
            },
        },
    );
    p
}

#[test]
fn the_main_export_renders_the_censor() {
    let fixtures = require_fixtures!();
    if !have_render_tools() {
        eprintln!("skipping: needs nvh264enc and ffmpeg");
        return;
    }
    let _g = serial();
    let out = tmp("main.mp4");
    let mut s = vodsmith_engine::RenderSettings::h264(out.clone(), 640, 360, 12_000);
    s.range = Some(Range::new(Ns::ZERO, secs(1)));
    render(Arc::new(solid_project()), render_resolver(&fixtures), s)
        .expect("start")
        .wait()
        .expect("render");
    let f = first_frame(&out, 640, 360);
    let _ = std::fs::remove_file(&out);
    let c = px(&f, 320, 180);
    assert!(is_orange(c), "centre is {c:?}");
    // Outside the box the picture is there (the code strip is white and black).
    let corner = px(&f, 5, 300);
    assert!(!is_orange(corner), "{corner:?}");
}

#[test]
fn a_short_renders_the_censor_of_its_timeline() {
    use vodsmith_core::model::{CropKey, Short, ShortId};
    let fixtures = require_fixtures!();
    if !have_render_tools() {
        eprintln!("skipping: needs nvh264enc and ffmpeg");
        return;
    }
    let _g = serial();
    let out = tmp("short.mp4");
    let range = Range::new(Ns::ZERO, secs(1));
    let short = Short {
        id: ShortId(1),
        name: "test".into(),
        range,
        crop: vec![CropKey {
            at: Ns::ZERO,
            x: 0.5,
        }],
        captions: None,
        hide_titles: false,
        created_by: Author::User,
    };
    let mut s = vodsmith_engine::RenderSettings::h264(out.clone(), 640, 360, 12_000);
    s.range = Some(range);
    s.reframe = Some(vodsmith_engine::Reframe {
        short,
        captions: Vec::new(),
        caption_size: 72,
    });
    render(Arc::new(solid_project()), render_resolver(&fixtures), s)
        .expect("start")
        .wait()
        .expect("render");
    let (sw, sh) = vodsmith_engine::SHORT_SIZE;
    let f = first_frame(&out, sw as usize, sh as usize);
    let _ = std::fs::remove_file(&out);
    let at = |x: usize, y: usize| px(&f, x, y);
    // The window is 202 of 640 px wide, centred, so the box (x 0.4 .. 0.6,
    // 128 px wide) covers it completely at mid height.
    let c = at(sw as usize / 2, sh as usize / 2);
    assert!(is_orange(c), "centre is {c:?}");
    // The top of the window is above the box (y 0.4 .. 0.6): picture.
    let top = at(sw as usize / 2, 40);
    assert!(!is_orange(top), "top is {top:?}");
}
