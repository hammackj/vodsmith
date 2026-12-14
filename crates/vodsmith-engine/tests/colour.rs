//! Basic colour through the real GES pipeline, on the frame-code
//! fixtures (640x360, a 320x16 code strip top-left, `testsrc2` elsewhere).
//!
//! A colour effect is a `GESEffect` bin on the clip (`videobalance !
//! gamma`). The bin must keep the compositor placement that GES stamps on
//! each frame (`GESFrameCompositionMeta`: layer, geometry, alpha), or the
//! zoom, the Short's crop, the fades and the layers above would break (see
//! `censor::carry`). These tests prove it is kept by checking each of
//! those with a colour effect on the clip, with pixel numbers printed.
//!
//! Preview tests read frames from the engine's frame slot; the Short test
//! renders and needs NVENC and ffmpeg (skipped without them).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use vodsmith_core::colour::ColourParams;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{EffectOwner, EffectParam, EffectParams, Key};
use vodsmith_core::model::{
    Author, ClipId, CropKey, EffectId, OverlayPlace, Project, Short, ShortId,
};
use vodsmith_core::testutil::{O1, V1, secs};
use vodsmith_core::time::{Ns, Range};
use vodsmith_engine::{Cmd, MediaResolver, MediaStream, Reframe, RenderSettings, SeekMode, render};
use vodsmith_media::require_fixtures;

mod common;
use common::*;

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

fn add_colour(p: &mut Project, owner: EffectOwner, c: ColourParams) -> EffectId {
    run(
        p,
        EditCommand::AddEffect {
            owner,
            params: EffectParams::Colour(c),
            index: None,
        },
    );
    p.effects.last().unwrap().id
}

fn on_clip(p: &mut Project, c: ColourParams) -> EffectId {
    add_colour(p, EffectOwner::Clip(ClipId(20)), c)
}

fn grey() -> ColourParams {
    ColourParams {
        saturation: 0.0,
        ..ColourParams::NEUTRAL
    }
}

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
            panic!("no frame at {frame}");
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn shot(fixtures: &Path, p: &Project, frame: i64) -> Img {
    grab(&rig(fixtures, p.clone()), frame)
}

fn px(f: &Img, x: usize, y: usize) -> [u8; 3] {
    let i = (y * f.w + x) * 4;
    [f.data[i], f.data[i + 1], f.data[i + 2]]
}

fn luma(f: &Img, x: usize, y: usize) -> f64 {
    let p = px(f, x, y);
    (f64::from(p[0]) + f64::from(p[1]) + f64::from(p[2])) / 3.0
}

/// Mean and maximum chroma (max channel minus min channel) of the pixels
/// below the strip.
fn chroma(f: &Img) -> (f64, u8) {
    let (mut sum, mut n, mut max) = (0u64, 0u64, 0u8);
    for y in (f.h / 5..f.h).step_by(2) {
        for x in (0..f.w).step_by(2) {
            let p = px(f, x, y);
            let c = p.iter().max().unwrap() - p.iter().min().unwrap();
            sum += u64::from(c);
            max = max.max(c);
            n += 1;
        }
    }
    (sum as f64 / n as f64, max)
}

fn mean_luma(f: &Img) -> f64 {
    let (mut sum, mut n) = (0.0, 0.0);
    for y in (f.h / 5..f.h).step_by(3) {
        for x in (0..f.w).step_by(3) {
            sum += luma(f, x, y);
            n += 1.0;
        }
    }
    sum / n
}

/// Mean absolute difference over the pixels below the strip.
fn diff(a: &Img, b: &Img) -> f64 {
    let (mut sum, mut n) = (0u64, 0u64);
    for y in (a.h / 5..a.h).step_by(3) {
        for x in (0..a.w).step_by(3) {
            let (p, q) = (px(a, x, y), px(b, x, y));
            for c in 0..3 {
                sum += u64::from(p[c].abs_diff(q[c]));
                n += 1;
            }
        }
    }
    sum as f64 / n as f64
}

fn cell_errors(f: &Img, code: u32, s: f64) -> (usize, usize) {
    let (w, h) = (f.w as f64, f.h as f64);
    let (mut wrong, mut seen) = (0, 0);
    for i in 0..20 {
        let x = s * (f64::from(i) + 0.5) * w / 40.0;
        if x >= w - 2.0 {
            continue;
        }
        let y = s * 8.0 / 360.0 * h;
        seen += 1;
        let white = luma(f, x as usize, y as usize) > 128.0;
        if white != ((code >> i) & 1 == 1) {
            wrong += 1;
        }
    }
    (wrong, seen)
}

// ---- the effect itself ----

#[test]
fn saturation_zero_is_greyscale_and_neutral_or_disabled_restores_the_pixels() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let plain = base();
    let mut p = base();
    let id = on_clip(&mut p, grey());
    let r = rig(&fixtures, p.clone());
    let base_r = rig(&fixtures, plain);
    let (f, b) = (grab(&r, 120), grab(&base_r, 120));
    let (c_on, max_on) = chroma(&f);
    let (c_base, max_base) = chroma(&b);
    eprintln!(
        "chroma: saturation 0 mean {c_on:.2} max {max_on}; plain mean {c_base:.2} max {max_base}"
    );
    assert!(c_base > 20.0, "the fixture must have colour");
    assert!(max_on <= 3 && c_on < 1.0, "greyscale: {c_on} {max_on}");
    // The strip still reads (colour does not touch the frame code).
    assert_eq!(cell_errors(&f, expected_code(&r.project, 120), 1.0).0, 0);
    // Luma is kept (BT.601 greyscale of the picture): the means are close.
    eprintln!(
        "mean luma: grey {:.1} plain {:.1}",
        mean_luma(&f),
        mean_luma(&b)
    );
    assert!((mean_luma(&f) - mean_luma(&b)).abs() < 6.0);

    // Reset (the neutral values) restores the original pixels.
    let mut reset = p.clone();
    run(
        &mut reset,
        EditCommand::EditEffect {
            id,
            enabled: None,
            params: Some(EffectParams::Colour(ColourParams::NEUTRAL)),
        },
    );
    // Disabled restores them too.
    let mut off = p.clone();
    run(
        &mut off,
        EditCommand::EditEffect {
            id,
            enabled: Some(false),
            params: None,
        },
    );
    for (what, q) in [("reset", &reset), ("disabled", &off)] {
        let g = shot(&fixtures, q, 120);
        let d = diff(&g, &b);
        eprintln!("{what}: mean difference from the plain frame {d:.3}");
        assert!(d < 1.0, "{what}: {d}");
        assert!(chroma(&g).0 > 20.0, "{what}: colour is back");
    }
}

#[test]
fn live_edits_apply_to_the_loaded_project_and_a_reset_restores_it() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    let id = on_clip(&mut p, ColourParams::NEUTRAL);
    let r = rig(&fixtures, p.clone());
    let b = grab(&r, 120);
    let sync = |r: &Rig, p: &Project| {
        r.h.send(Cmd::Sync {
            project: Arc::new(p.clone()),
        });
        std::thread::sleep(Duration::from_millis(300));
    };
    let edit = |p: &mut Project, c: ColourParams| {
        run(
            p,
            EditCommand::EditEffect {
                id,
                enabled: None,
                params: Some(EffectParams::Colour(c)),
            },
        );
    };
    edit(&mut p, grey());
    sync(&r, &p);
    let f = grab(&r, 120);
    eprintln!("live sat 0: chroma {:.2}", chroma(&f).0);
    assert!(chroma(&f).0 < 1.0);
    // Brightness up, then gamma up, each raise the mean luma.
    let l0 = mean_luma(&b);
    edit(
        &mut p,
        ColourParams {
            brightness: 0.3,
            ..ColourParams::NEUTRAL
        },
    );
    sync(&r, &p);
    let l_bright = mean_luma(&grab(&r, 120));
    edit(
        &mut p,
        ColourParams {
            gamma: 2.0,
            ..ColourParams::NEUTRAL
        },
    );
    sync(&r, &p);
    let l_gamma = mean_luma(&grab(&r, 120));
    // Contrast down pulls the picture towards mid grey (lower spread).
    edit(
        &mut p,
        ColourParams {
            contrast: 0.3,
            ..ColourParams::NEUTRAL
        },
    );
    sync(&r, &p);
    let flat = grab(&r, 120);
    let spread = |f: &Img| {
        let v: Vec<f64> = (f.h / 5..f.h)
            .step_by(7)
            .flat_map(|y| (0..f.w).step_by(7).map(move |x| (x, y)))
            .map(|(x, y)| luma(f, x, y))
            .collect();
        let m = v.iter().sum::<f64>() / v.len() as f64;
        (v.iter().map(|x| (x - m).powi(2)).sum::<f64>() / v.len() as f64).sqrt()
    };
    eprintln!(
        "luma: neutral {l0:.1}, brightness .3 {l_bright:.1}, gamma 2 {l_gamma:.1}; spread {:.1} -> {:.1} at contrast .3",
        spread(&b),
        spread(&flat)
    );
    assert!(l_bright > l0 + 10.0);
    assert!(l_gamma > l0 + 10.0);
    assert!(spread(&flat) < spread(&b) * 0.75);
    // Back to neutral on the same loaded project.
    edit(&mut p, ColourParams::NEUTRAL);
    sync(&r, &p);
    let d = diff(&grab(&r, 120), &b);
    eprintln!("reset on the live project: difference {d:.3}");
    assert!(d < 1.0);
}

#[test]
fn a_keyed_saturation_ramps_through_the_persistent_binding() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    let id = on_clip(&mut p, ColourParams::NEUTRAL);
    // Saturation 1 at 0 s down to 0 at 4 s (clip time).
    run(
        &mut p,
        EditCommand::SetEffectKeys {
            id,
            param: EffectParam::ColourSaturation,
            keys: vec![
                Key {
                    at: Ns::ZERO,
                    value: 1.0,
                },
                Key {
                    at: secs(4),
                    value: 0.0,
                },
            ],
        },
    );
    let r = rig(&fixtures, p);
    let c: Vec<f64> = [0, 60, 120, 180, 240, 300]
        .iter()
        .map(|f| chroma(&grab(&r, *f)).0)
        .collect();
    eprintln!("chroma at 0,1,2,3,4,5 s: {c:.1?}");
    assert!(c[0] > 20.0 && c[4] < 1.0 && c[5] < 1.0);
    assert!(c[0] > c[1] && c[1] > c[2] && c[2] > c[3] && c[3] > c[4]);
    // About half way at 2 s.
    assert!((c[2] / c[0] - 0.5).abs() < 0.12, "{:.2}", c[2] / c[0]);
}

#[test]
fn a_track_colour_applies_to_every_clip_on_the_track() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    add_colour(&mut p, EffectOwner::Track(V1), grey());
    let r = rig(&fixtures, p);
    // Clip A (frame 120) and clip B (frame 400, after the 6 s cut).
    for f in [120, 400] {
        let c = chroma(&grab(&r, f));
        eprintln!("track colour, frame {f}: chroma {:.2} max {}", c.0, c.1);
        assert!(c.0 < 1.0, "frame {f}");
    }
}

// ---- the compositor placement survives the bin ----

/// A colour effect keeps the zoom: the strip reads at 2x and the
/// picture is grey.
#[test]
fn colour_keeps_the_zoom() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    run(
        &mut p,
        EditCommand::PunchIn {
            clip: ClipId(20),
            at: secs(1),
            duration: secs(3),
            scale: 2.0,
            cx: 0.0,
            cy: 0.0,
        },
    );
    on_clip(&mut p, grey());
    let f = shot(&fixtures, &p, 120);
    let (wrong2, seen) = cell_errors(&f, expected_code(&p, 120), 2.0);
    let wrong1 = cell_errors(&f, expected_code(&p, 120), 1.0).0;
    let c = chroma(&f);
    eprintln!(
        "zoom 2x + grey: strip errors at 2x {wrong2}/{seen}, at 1x {wrong1}; chroma {:.2}",
        c.0
    );
    assert_eq!(wrong2, 0);
    assert!(wrong1 > 3);
    assert!(c.0 < 1.0);
    // And the zoomed picture without colour is the same geometry: the
    // luma of the grey frame follows the plain zoomed frame.
    let mut z = base();
    run(
        &mut z,
        EditCommand::PunchIn {
            clip: ClipId(20),
            at: secs(1),
            duration: secs(3),
            scale: 2.0,
            cx: 0.0,
            cy: 0.0,
        },
    );
    let zf = shot(&fixtures, &z, 120);
    // Pixel for pixel, the grey frame is the plain zoomed frame's BT.601
    // luma: the same geometry, only the colour gone.
    let (mut sum, mut n) = (0.0, 0.0);
    for y in (f.h / 5..f.h).step_by(5) {
        for x in (0..f.w).step_by(5) {
            let q = px(&zf, x, y);
            let y709 =
                0.2126 * f64::from(q[0]) + 0.7152 * f64::from(q[1]) + 0.0722 * f64::from(q[2]);
            sum += (f64::from(px(&f, x, y)[0]) - y709).abs();
            n += 1.0;
        }
    }
    eprintln!(
        "zoomed grey vs the plain zoomed frame's luma: mean difference {:.2}",
        sum / n
    );
    assert!(sum / n < 6.0);
}

fn orange_png(dir: &Path) -> PathBuf {
    let path = dir.join("logo.png");
    image::RgbaImage::from_pixel(100, 50, image::Rgba([255, 128, 0, 255]))
        .save(&path)
        .expect("write the png");
    path
}

/// Layers above a coloured clip stay on top, in place and in colour, whether
/// the colour is on the clip or on its track.
#[test]
fn colour_keeps_the_overlay_above_it_in_place_and_in_colour() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let png = orange_png(dir.path());
    let mut p = base();
    run(
        &mut p,
        EditCommand::AddOverlay {
            track: O1,
            range: Range::new(secs(1), secs(5)),
            image: png.to_string_lossy().into_owned(),
            place: OverlayPlace {
                x: 0.5,
                y: 0.5,
                w: 0.25,
                opacity: 1.0,
            },
            keys: Vec::new(),
        },
    );
    let mut on_clip_p = p.clone();
    on_clip(&mut on_clip_p, grey());
    let mut on_track = p.clone();
    add_colour(&mut on_track, EffectOwner::Track(V1), grey());
    for (what, q) in [("clip colour", &on_clip_p), ("track colour", &on_track)] {
        let f = shot(&fixtures, q, 120);
        // Inside the 25 % x 12.5 % image: orange, not grey.
        let inside = px(
            &f,
            (f.w as f64 * 0.62) as usize,
            (f.h as f64 * 0.57) as usize,
        );
        // Just outside its left edge: grey picture.
        let outside = px(
            &f,
            (f.w as f64 * 0.45) as usize,
            (f.h as f64 * 0.57) as usize,
        );
        // Corner pixels of the image (inside by a few pixels).
        let tl = px(
            &f,
            (f.w as f64 * 0.51) as usize,
            (f.h as f64 * 0.52) as usize,
        );
        let br = px(
            &f,
            (f.w as f64 * 0.74) as usize,
            (f.h as f64 * 0.60) as usize,
        );
        eprintln!("{what}: inside {inside:?} corners {tl:?} {br:?} outside {outside:?}");
        for c in [inside, tl, br] {
            assert!(
                c[0] > 215 && (95..165).contains(&c[1]) && c[2] < 60,
                "{what}: {c:?}"
            );
        }
        let spread = outside.iter().max().unwrap() - outside.iter().min().unwrap();
        assert!(
            spread <= 3,
            "{what}: the picture is grey outside: {outside:?}"
        );
        // Whole-frame: the picture is grey except the overlay box.
        let (mut coloured, mut total) = (0u32, 0u32);
        for y in (0..f.h).step_by(2) {
            for x in (0..f.w).step_by(2) {
                let c = px(&f, x, y);
                total += 1;
                if c.iter().max().unwrap() - c.iter().min().unwrap() > 6 {
                    coloured += 1;
                }
            }
        }
        let share = f64::from(coloured) / f64::from(total);
        eprintln!(
            "{what}: coloured pixels {:.4} of the frame (the overlay is 0.0556)",
            share
        );
        assert!((share - 0.0556).abs() < 0.01, "{what}: {share}");
    }
}

/// A video fade with a colour effect: the fade's alpha still comes through
/// (the frame darkens by the same ratio as without colour).
#[test]
fn colour_keeps_the_fades() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut plain = base();
    run(
        &mut plain,
        EditCommand::SetClipFades {
            clips: vec![ClipId(20)],
            fade_in: Some(secs(2)),
            fade_out: Some(secs(0)),
        },
    );
    let mut p = plain.clone();
    on_clip(&mut p, grey());
    let (r, pr) = (rig(&fixtures, p), rig(&fixtures, plain));
    // 1 s into the 2 s fade in is half; 3 s is full.
    let ratio = |r: &Rig| {
        let half = mean_luma(&grab(r, 60));
        let full = mean_luma(&grab(r, 180));
        (half / full, half, full)
    };
    let (rc, hc, fc) = ratio(&r);
    let (rp, hp, fp) = ratio(&pr);
    eprintln!("fade in: with colour {rc:.3} ({hc:.1}/{fc:.1}), plain {rp:.3} ({hp:.1}/{fp:.1})");
    assert!(rp < 0.7, "the fade darkens: {rp}");
    assert!((rc - rp).abs() < 0.08, "{rc} vs {rp}");
    assert!(chroma(&grab(&r, 60)).0 < 1.0);
}

// ---- Shorts ----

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
        && Command::new("ffmpeg").arg("-version").output().is_ok()
}

fn frame_of(file: &Path, w: usize, h: usize, n: usize) -> Vec<u8> {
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
        ])
        .args(["-pix_fmt", "rgba", "-"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("ffmpeg");
    let mut out = child.stdout.take().unwrap();
    let mut buf = vec![0u8; w * h * 4];
    let mut got = None;
    let mut i = 0;
    while out.read_exact(&mut buf).is_ok() {
        if i == n {
            got = Some(buf.clone());
        }
        i += 1;
    }
    assert!(child.wait().unwrap().success());
    got.expect("frame")
}

fn edges(rgba: &[u8], w: usize, y: usize, limit: usize) -> Vec<usize> {
    let bit = |x: usize| {
        let i = (y * w + x) * 4;
        (u32::from(rgba[i]) + u32::from(rgba[i + 1]) + u32::from(rgba[i + 2])) / 3 > 128
    };
    (1..w.min(limit))
        .filter(|&x| bit(x) != bit(x - 1))
        .collect()
}

fn short_reframe(x: f64) -> Reframe {
    Reframe {
        short: Short {
            id: ShortId(1),
            name: "test".into(),
            range: Range::new(Ns::ZERO, secs(2)),
            crop: vec![CropKey { at: Ns::ZERO, x }],
            captions: None,
            hide_titles: false,
            created_by: Author::User,
        },
        captions: Vec::new(),
        caption_size: 72,
    }
}

/// A Short's 9:16 crop with colour on the clip: the crop window is the same
/// as without colour (strip edges identical, within a pixel) and the picture
/// is grey.
#[test]
fn a_short_keeps_its_crop_under_colour() {
    let fixtures = require_fixtures!();
    if !have_render_tools() {
        eprintln!("skipping: needs nvh264enc and ffmpeg");
        return;
    }
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let plain = base();
    let mut p = base();
    on_clip(&mut p, grey());
    let range = Range::new(secs(1), secs(2));
    let render_to = |q: &Project, name: &str| {
        let out = dir.path().join(name);
        let mut s = RenderSettings::h264(out.clone(), 640, 360, 12_000);
        s.range = Some(range);
        s.reframe = Some(short_reframe(0.25));
        render(Arc::new(q.clone()), render_resolver(&fixtures), s)
            .expect("start")
            .wait()
            .expect("render");
        out
    };
    let (a, b) = (render_to(&p, "grey.mp4"), render_to(&plain, "plain.mp4"));
    let (fa, fb) = (frame_of(&a, 1080, 1920, 30), frame_of(&b, 1080, 1920, 30));
    // The 202 px window starts at source x 59: edges of the strip agree.
    let (ea, eb) = (edges(&fa, 1080, 40, 1080), edges(&fb, 1080, 40, 1080));
    eprintln!("short strip edges: grey {ea:?} plain {eb:?}");
    assert!(!ea.is_empty());
    assert_eq!(ea.len(), eb.len());
    for (x, y) in ea.iter().zip(&eb) {
        assert!(x.abs_diff(*y) <= 2, "{ea:?} vs {eb:?}");
    }
    let img = Img {
        w: 1080,
        h: 1920,
        data: fa,
    };
    let c = chroma(&img);
    eprintln!(
        "short chroma with saturation 0: mean {:.2} max {}",
        c.0, c.1
    );
    assert!(c.0 < 1.5);
    let imgb = Img {
        w: 1080,
        h: 1920,
        data: fb,
    };
    assert!(chroma(&imgb).0 > 15.0);
}
