//! Punch-in zoom through the real GES pipeline, on the frame-code
//! fixtures (640x360, a 320x16 code strip top-left, `testsrc2` elsewhere).
//!
//! The strip is the ruler: its 20 cells are 16 px wide with known edges, so
//! a zoom of `s` around the top-left corner (`cx = cy = 0`: the window stops
//! at the frame's corner) puts cell `i` at `[16 i s, 16 (i + 1) s]` px, and
//! the position and scale of the picture are read off the frame as bits at
//! predicted places. The whole picture is checked against a software
//! resampling of the unzoomed frame as well.
//!
//! Preview tests read frames from the engine's frame slot (and sync edits
//! into the loaded project, which is the live-edit path of the editor);
//! render tests (the main export and a Short) need NVENC and ffmpeg and skip
//! without them.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{EffectParam, Key};
use vodsmith_core::model::{Author, ClipId, CropKey, EffectId, Project, Short, ShortId};
use vodsmith_core::testutil::secs;
use vodsmith_core::time::{Ns, Range};
use vodsmith_engine::{
    Cmd, MediaResolver, MediaStream, Reframe, RenderSettings, SHORT_SIZE, SeekMode, render,
};
use vodsmith_media::require_fixtures;

mod common;
use common::*;

/// A preview frame (its size is the preview's, not the project's).
struct Img {
    w: usize,
    h: usize,
    data: Vec<u8>,
}

fn run(p: &mut Project, cmd: EditCommand) {
    vodsmith_core::edit::Executor::execute(p, cmd, Author::User).expect("command");
}

/// A: 6 s from source 0, on V1.
fn base() -> Project {
    project((0, 0), (0, 0), 6, 1)
}

/// A punch-in on A from `at` s for `len` s.
fn punch(p: &mut Project, at: i64, len: i64, scale: f64, cx: f64, cy: f64) -> EffectId {
    run(
        p,
        EditCommand::PunchIn {
            clip: ClipId(20),
            at: secs(at),
            duration: secs(len),
            scale,
            cx,
            cy,
        },
    );
    p.effects.last().unwrap().id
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

fn sync(r: &Rig, p: &Project) {
    r.h.send(Cmd::Sync {
        project: Arc::new(p.clone()),
    });
    std::thread::sleep(Duration::from_millis(300));
}

fn luma(f: &Img, x: usize, y: usize) -> f64 {
    let i = (y * f.w + x) * 4;
    (f64::from(f.data[i]) + f64::from(f.data[i + 1]) + f64::from(f.data[i + 2])) / 3.0
}

/// How many of the strip's 20 cells read wrong when the picture is zoomed
/// `s` times around the top-left corner. Cell `i` is sampled at its centre,
/// on the middle row of the strip. Cells whose centre is off the frame are
/// not counted; the count of those that are is returned too.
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

/// Mean absolute difference between `f` and the software zoom of `plain` by
/// `s` around the top-left (nearest neighbour; the picture has gradients, so
/// this is only a coarse measure), over the pixels below the strip.
fn resample_error(f: &Img, plain: &Img, s: f64) -> f64 {
    let (mut sum, mut n) = (0u64, 0u64);
    for y in (f.h / 5..f.h).step_by(3) {
        for x in (0..f.w).step_by(3) {
            let (sx, sy) = (
                ((x as f64 / s) as usize).min(plain.w - 1),
                ((y as f64 / s) as usize).min(plain.h - 1),
            );
            let (a, b) = ((y * f.w + x) * 4, (sy * plain.w + sx) * 4);
            for c in 0..3 {
                sum += u64::from(f.data[a + c].abs_diff(plain.data[b + c]));
                n += 1;
            }
        }
    }
    sum as f64 / n as f64
}

fn code_at(p: &Project, frame: i64) -> u32 {
    expected_code(p, frame)
}

#[test]
fn a_punch_in_zooms_eases_and_goes_back_in_the_preview() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let plain = base();
    let mut p = base();
    // 1 s .. 4 s at 2x, looking at the top-left corner: ease 1.00 .. 1.25 s
    // and 3.75 .. 4.00 s (the fixtures run at 60 fps: frames 60..75 and
    // 225..240).
    punch(&mut p, 1, 3, 2.0, 0.0, 0.0);
    let r = rig(&fixtures, p.clone());
    let base_r = rig(&fixtures, plain.clone());

    // Before: untouched, the strip reads at 1x.
    let f = grab(&r, 30);
    assert_eq!(cell_errors(&f, code_at(&p, 30), 1.0), (0, 20));
    // Held: every cell reads right at 2x, and the picture is the resampled
    // plain frame.
    let f = grab(&r, 120);
    assert_eq!(
        cell_errors(&f, code_at(&p, 120), 2.0),
        (0, 20),
        "strip at 2x"
    );
    let plain_f = grab(&base_r, 120);
    let zoomed_err = resample_error(&f, &plain_f, 2.0);
    let unzoomed_err = resample_error(&f, &plain_f, 1.0);
    eprintln!("hold: error vs the 2x resampling {zoomed_err:.1}, vs 1x {unzoomed_err:.1}");
    assert!(
        zoomed_err * 2.0 < unzoomed_err,
        "{zoomed_err} {unzoomed_err}"
    );
    // The ease in: frame 66 (1.1 s) is 0.4 of the way, 1.4x.
    let f = grab(&r, 66);
    assert_eq!(cell_errors(&f, code_at(&p, 66), 1.4).0, 0, "strip at 1.4x");
    // A wrong scale misreads it: the eased frame is not the held one.
    assert!(cell_errors(&f, code_at(&p, 66), 2.0).0 > 2);
    // The ease out: frame 234 (3.9 s) is 1.4x again.
    let f = grab(&r, 234);
    assert_eq!(cell_errors(&f, code_at(&p, 234), 1.4).0, 0, "ease out");
    // And back to 1x after.
    let f = grab(&r, 300);
    assert_eq!(cell_errors(&f, code_at(&p, 300), 1.0), (0, 20));
}

#[test]
fn the_centre_moves_the_window_and_stays_in_the_frame() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    // Centre 0.75, 0.75 at 2x: the window is the bottom-right quadrant, so
    // the picture is the plain frame's bottom-right quadrant, doubled.
    punch(&mut p, 1, 3, 2.0, 0.75, 0.75);
    let r = rig(&fixtures, p.clone());
    let base_r = rig(&fixtures, base());
    let f = grab(&r, 120);
    let plain = grab(&base_r, 120);
    let (mut sum, mut other, mut n) = (0u64, 0u64, 0u64);
    for y in (0..f.h).step_by(3) {
        for x in (0..f.w).step_by(3) {
            let sx = (f.w / 2 + x / 2).min(plain.w - 1);
            let sy = (f.h / 2 + y / 2).min(plain.h - 1);
            let (a, b) = ((y * f.w + x) * 4, (sy * plain.w + sx) * 4);
            let c = (y * plain.w + x) * 4; // the top-left quadrant, for contrast
            for k in 0..3 {
                sum += u64::from(f.data[a + k].abs_diff(plain.data[b + k]));
                other += u64::from(f.data[a + k].abs_diff(plain.data[c + k]));
                n += 1;
            }
        }
    }
    let (err, contrast) = (sum as f64 / n as f64, other as f64 / n as f64);
    eprintln!("bottom-right window: error {err:.1}, vs top-left {contrast:.1}");
    assert!(err * 2.0 < contrast);
    // A centre at the edge is clamped: (1, 1) is the same window as 0.75.
    let mut q = base();
    punch(&mut q, 1, 3, 2.0, 1.0, 1.0);
    let r2 = rig(&fixtures, q);
    let g = grab(&r2, 120);
    let mut worst = 0u8;
    for y in (0..f.h).step_by(5) {
        for x in (0..f.w).step_by(5) {
            let a = (y * f.w + x) * 4;
            for k in 0..3 {
                worst = worst.max(f.data[a + k].abs_diff(g.data[a + k]));
            }
        }
    }
    assert!(worst < 40, "clamped centres differ by {worst}");
}

#[test]
fn edits_while_loaded_move_remove_and_disable_the_zoom() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    let r = rig(&fixtures, p.clone());
    let check = |p: &Project, s: f64, what: &str| {
        let (wrong, seen) = cell_errors(&grab(&r, 120), code_at(p, 120), s);
        assert_eq!(wrong, 0, "{what}: {wrong} of {seen} cells wrong");
        seen
    };
    assert_eq!(check(&p, 1.0, "untouched"), 20);
    // Added live (a structural change: the clip is rebuilt).
    let id = punch(&mut p, 1, 3, 2.0, 0.0, 0.0);
    sync(&r, &p);
    assert_eq!(check(&p, 2.0, "added"), 20);
    // The scale keys are raised to 3x (a point rewrite on live bindings).
    let keys = p.effects[0]
        .keys_of(EffectParam::ZoomScale)
        .unwrap()
        .to_vec();
    let raised: Vec<Key> = keys
        .iter()
        .map(|k| Key {
            at: k.at,
            value: if k.value > 1.0 { 3.0 } else { 1.0 },
        })
        .collect();
    run(
        &mut p,
        EditCommand::SetEffectKeys {
            id,
            param: EffectParam::ZoomScale,
            keys: raised,
        },
    );
    let recoveries = r.h.recoveries();
    sync(&r, &p);
    assert_eq!(check(&p, 3.0, "3x"), 13);
    // Switched off: the whole frame again.
    run(
        &mut p,
        EditCommand::EditEffect {
            id,
            enabled: Some(false),
            params: None,
        },
    );
    sync(&r, &p);
    check(&p, 1.0, "off");
    // On again, then removed.
    run(
        &mut p,
        EditCommand::EditEffect {
            id,
            enabled: Some(true),
            params: None,
        },
    );
    sync(&r, &p);
    check(&p, 3.0, "on again");
    run(&mut p, EditCommand::RemoveEffect { id });
    sync(&r, &p);
    check(&p, 1.0, "removed");
    assert_eq!(r.h.recoveries(), recoveries, "the engine had to recover");
}

#[test]
fn a_trimmed_clip_keeps_the_zoom_on_the_same_moment() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    // A 2x punch-in at 2 s .. 5 s; then the clip's start is trimmed to 1 s.
    // The keys follow the clip's new start (they are relative to it), so the
    // zoom stays on the same moments of the picture.
    punch(&mut p, 2, 3, 2.0, 0.0, 0.0);
    let r = rig(&fixtures, p.clone());
    let check = |p: &Project, frame: i64, s: f64, what: &str| {
        let f = grab(&r, frame);
        let (wrong, seen) = cell_errors(&f, code_at(p, frame), s);
        assert_eq!(wrong, 0, "{what}: {wrong} of {seen} cells wrong");
    };
    check(&p, 180, 2.0, "held before the trim");
    run(
        &mut p,
        EditCommand::Trim {
            clip: ClipId(20),
            edge: vodsmith_core::edit::Edge::In,
            to: secs(1),
            ripple: false,
        },
    );
    sync(&r, &p);
    check(&p, 180, 2.0, "held after the trim");
    check(&p, 90, 1.0, "before the punch-in");
    check(&p, 330, 1.0, "after the punch-in");
}

#[test]
fn a_fade_still_works_on_a_zoomed_clip() {
    let fixtures = require_fixtures!();
    let _g = serial();
    // The zoom drives the clip's own positioner, so the alpha binding of
    // the fades must be untouched (a per-clip effect would have ended it).
    let mut p = base();
    punch(&mut p, 0, 3, 2.0, 0.0, 0.0);
    run(
        &mut p,
        EditCommand::SetClipFades {
            clips: vec![ClipId(20)],
            fade_in: Some(secs(2)),
            fade_out: None,
        },
    );
    let r = rig(&fixtures, p.clone());
    let mean = |f: &Img| {
        let mut sum = 0u64;
        for y in (f.h / 4..f.h).step_by(4) {
            for x in (0..f.w).step_by(4) {
                sum += luma(f, x, y) as u64;
            }
        }
        sum as f64 / ((f.h * 3 / 4 / 4) * (f.w / 4)) as f64
    };
    // 0.25 s into a 2 s fade is 12% opacity, 1.5 s is 75%, 2.5 s is full.
    let (early, mid, late) = (grab(&r, 15), grab(&r, 90), grab(&r, 150));
    let (a, b, c) = (mean(&early), mean(&mid), mean(&late));
    eprintln!("mean luma while fading in: {a:.1}, {b:.1}, {c:.1}");
    assert!(a < b && b < c, "{a} {b} {c}");
    assert!(a < c * 0.35, "the first frames are not faded ({a} vs {c})");
    // And it is zoomed while it fades.
    let (wrong, _) = cell_errors(&mid, code_at(&p, 90), 2.0);
    assert!(wrong <= 4, "{wrong} strip cells wrong at 2x while fading");
}

fn is_orange(c: [u8; 3]) -> bool {
    c[0] > 225 && c[1].abs_diff(128) < 30 && c[2] < 30
}

/// The bounding box (fractions) of the orange pixels of `f` that `base` does
/// not have.
fn orange_box(f: &Img, base: &Img) -> Option<(f64, f64, f64, f64)> {
    let px = |i: &Img, x: usize, y: usize| {
        let o = (y * i.w + x) * 4;
        [i.data[o], i.data[o + 1], i.data[o + 2]]
    };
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
    let (w, h) = (f.w as f64, f.h as f64);
    b.map(|b| {
        (
            b.0 as f64 / w,
            b.1 as f64 / h,
            (b.2 + 1) as f64 / w,
            (b.3 + 1) as f64 / h,
        )
    })
}

/// A solid orange censor over `[0, 5)` s on V1 with the box `(x, y, w, h)`.
fn censor_orange(p: &mut Project, x: f64, y: f64, w: f64, h: f64) {
    use vodsmith_core::censor::{CensorParams, CensorStyle};
    use vodsmith_core::effect::{EffectOwner, EffectParams};
    use vodsmith_core::testutil::V1;
    run(
        p,
        EditCommand::AddEffect {
            owner: EffectOwner::Track(V1),
            params: EffectParams::Censor(CensorParams {
                start: secs(0),
                end: secs(5),
                x,
                y,
                w,
                h,
                style: CensorStyle::Solid {
                    colour: [255, 128, 0],
                },
            }),
            index: None,
        },
    );
}

/// The same project without its censors.
fn without_censors(p: &Project) -> Project {
    let mut q = p.clone();
    q.effects
        .retain(|e| e.kind() != vodsmith_core::effect::EffectKind::Censor);
    q
}

/// A censor over a zoomed clip keeps the zoom. (It used to hide it:
/// the censor's bin dropped the clip's compositor placement, see
/// `censor::carry`.) The box is in the source frame, so it is zoomed with the
/// picture: a 2x zoom around the top-left corner doubles its position and
/// size.
#[test]
fn a_censor_over_a_zoom_keeps_the_zoom() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = base();
    punch(&mut p, 0, 5, 2.0, 0.0, 0.0);
    censor_orange(&mut p, 0.1, 0.2, 0.25, 0.2);
    let mut off = p.clone();
    let id = off.effects.last().unwrap().id;
    run(
        &mut off,
        EditCommand::EditEffect {
            id,
            enabled: Some(false),
            params: None,
        },
    );
    let (r, r_off) = (rig(&fixtures, p.clone()), rig(&fixtures, off));
    let (f, base_f) = (grab(&r, 150), grab(&r_off, 150));
    let b = orange_box(&f, &base_f).expect("the box shows");
    eprintln!("box under a 2x zoom: {b:.4?}");
    for (got, want, what) in [
        (b.0, 0.2, "left"),
        (b.1, 0.4, "top"),
        (b.2, 0.7, "right"),
        (b.3, 0.8, "bottom"),
    ] {
        assert!((got - want).abs() < 0.012, "{what}: {got:.3} vs {want}");
    }
    // The picture is at 2x (the strip reads there) even with the box on.
    let e = cell_errors(&f, code_at(&p, 150), 2.0).0;
    eprintln!("strip errors at 2x with the censor: {e}");
    assert_eq!(e, 0);
    assert!(cell_errors(&f, code_at(&p, 150), 1.0).0 > 3);
    // And the censored frame equals the uncensored one outside the box.
    let plain = rig(&fixtures, without_censors(&p));
    let pf = grab(&plain, 150);
    assert_eq!(cell_errors(&pf, code_at(&p, 150), 2.0).0, 0);
}

// ---- renders: the main export and a Short ----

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

macro_rules! require_render {
    () => {
        if !have_render_tools() {
            eprintln!("skipping: needs nvh264enc and ffmpeg");
            return;
        }
    };
}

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

/// X positions in row `y`, left of `limit` (the strip's end), where black
/// turns white or back.
fn edges(rgba: &[u8], w: usize, y: usize, limit: usize) -> Vec<usize> {
    let bit = |x: usize| {
        let i = (y * w + x) * 4;
        (u32::from(rgba[i]) + u32::from(rgba[i + 1]) + u32::from(rgba[i + 2])) / 3 > 128
    };
    (1..w.min(limit))
        .filter(|&x| bit(x) != bit(x - 1))
        .collect()
}

/// Edges of the code strip for `code`: cell `i` starts at `x(16 i)` in the
/// output; only edges away from the frame's sides count.
fn predicted(code: u32, w: usize, x: impl Fn(f64) -> f64) -> Vec<f64> {
    (1..20)
        .filter(|i| (code >> i) & 1 != (code >> (i - 1)) & 1)
        .map(|i| x(16.0 * f64::from(i)))
        .filter(|x| *x > 3.0 && *x < w as f64 - 3.0)
        .collect()
}

fn check_edges(got: &[usize], want: &[f64], what: &str) {
    assert!(!want.is_empty(), "{what}: no edge to check");
    assert_eq!(got.len(), want.len(), "{what}: {got:?} vs {want:.1?}");
    let dev = got
        .iter()
        .zip(want)
        .map(|(g, w)| (*g as f64 - w).abs())
        .fold(0.0, f64::max);
    eprintln!("{what}: {got:?} vs {want:.1?}, deviation {dev:.2}");
    assert!(dev <= 3.0, "{what}: {got:?} vs {want:.1?}");
}

fn render_to(
    fixtures: &Path,
    p: &Project,
    out: &Path,
    range: Range,
    reframe: Option<Reframe>,
) -> vodsmith_engine::RenderResult {
    let mut s = RenderSettings::h264(out.to_path_buf(), 640, 360, 12_000);
    s.range = Some(range);
    s.reframe = reframe;
    render(Arc::new(p.clone()), render_resolver(fixtures), s)
        .expect("start")
        .wait()
        .expect("render")
}

#[test]
fn the_main_export_zooms_and_eases_like_the_preview() {
    let fixtures = require_fixtures!();
    require_render!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut p = base();
    // 1 s .. 4 s at 2x around the top-left corner; ease 1.00 .. 1.25 s.
    punch(&mut p, 1, 3, 2.0, 0.0, 0.0);
    let out: PathBuf = dir.path().join("main.mp4");
    // Timeline 0.5 s .. 2.5 s: frames 30..150 at 60 fps.
    let range = Range::new(Ns(500_000_000), Ns(2_500_000_000));
    render_to(&fixtures, &p, &out, range, None);
    let picks = [0usize, 35, 50, 100];
    let fr = frames(&out, 640, 360, &picks);
    for (n, f) in picks.iter().zip(&fr) {
        let frame = 30 + *n as i64;
        let t = frame as f64 / 60.0;
        let s = if t < 1.0 {
            1.0
        } else {
            (1.0 + (t - 1.0) / 0.25).min(2.0)
        };
        let want = predicted(code_at(&p, frame), 640, |x| x * s);
        let limit = (320.0 * s) as usize - 3;
        check_edges(
            &edges(f, 640, 8, limit),
            &want,
            &format!("export frame {frame} at {s:.2}x"),
        );
    }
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

#[test]
fn a_short_zooms_inside_its_crop_window() {
    let fixtures = require_fixtures!();
    require_render!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut p = base();
    // The 9:16 window of a 640x360 frame is 202 px wide; the crop puts it at
    // 59..261 (x 0.25). A 2x punch-in at centre 0.2 narrows it to 101 px,
    // centred on 128 px: 77.5..178.5. One output px is 101/1080 source px.
    punch(&mut p, 1, 3, 2.0, 0.2, 0.0);
    let out = dir.path().join("short.mp4");
    // Short frames 0..60 are timeline 1 s .. 2 s: held from 1.25 s.
    let range = Range::new(secs(1), secs(2));
    let r = render_to(&fixtures, &p, &out, range, Some(short_reframe(0.25)));
    assert_eq!((r.width, r.height), (SHORT_SIZE.0, SHORT_SIZE.1));
    let picks = [20usize, 30, 59];
    let fr = frames(&out, 1080, 1920, &picks);
    for (n, f) in picks.iter().zip(&fr) {
        let want = predicted(code_at(&p, 60 + *n as i64), 1080, |x| {
            (x - 77.5) * 1080.0 / 101.0
        });
        check_edges(
            &edges(f, 1080, 40, 1080),
            &want,
            &format!("short frame {n}"),
        );
    }
    // The same Short without the zoom has the 202 px window (59..261).
    let q = base();
    let out2 = dir.path().join("plain.mp4");
    render_to(&fixtures, &q, &out2, range, Some(short_reframe(0.25)));
    let f = frames(&out2, 1080, 1920, &[30]).remove(0);
    let want = predicted(code_at(&q, 90), 1080, |x| (x - 59.0) * 1080.0 / 202.0);
    check_edges(&edges(&f, 1080, 40, 1080), &want, "short without zoom");
}

/// Bounding box `(x0, y0, x1, y1)` in pixels of the solid orange that `base`
/// does not have (both RGBA, `w` x `h`).
fn orange_bbox(f: &[u8], base: &[u8], w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
    let orange = |d: &[u8], i: usize| d[i] > 215 && (95..165).contains(&d[i + 1]) && d[i + 2] < 60;
    let mut b: Option<(usize, usize, usize, usize)> = None;
    let mut n = 0;
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            if orange(f, i) && !orange(base, i) {
                n += 1;
                b = Some(match b {
                    None => (x, y, x, y),
                    Some(o) => (o.0.min(x), o.1.min(y), o.2.max(x), o.3.max(y)),
                });
            }
        }
    }
    b.filter(|_| n > 200)
}

/// The box is drawn at the bin's resolution (the source's, 640x360), so it
/// lands on whole source pixels: up to one of them (`tol` output pixels)
/// off, and the zoom magnifies that.
fn check_box(got: (usize, usize, usize, usize), want: (f64, f64, f64, f64), tol: f64, what: &str) {
    let g = [got.0, got.1, got.2 + 1, got.3 + 1].map(|v| v as f64);
    let w = [want.0, want.1, want.2, want.3];
    eprintln!("{what}: box {g:?} vs {w:?}");
    for (a, b) in g.iter().zip(&w) {
        assert!((a - b).abs() <= tol, "{what}: {g:?} vs {w:?}");
    }
}

#[test]
fn the_main_export_keeps_the_zoom_under_a_censor() {
    let fixtures = require_fixtures!();
    require_render!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut p = base();
    punch(&mut p, 1, 3, 2.0, 0.0, 0.0);
    censor_orange(&mut p, 0.1, 0.2, 0.25, 0.2);
    let range = Range::new(Ns(500_000_000), Ns(2_500_000_000));
    let out = dir.path().join("censored.mp4");
    render_to(&fixtures, &p, &out, range, None);
    let plain = without_censors(&p);
    let out2 = dir.path().join("plain.mp4");
    render_to(&fixtures, &plain, &out2, range, None);
    // Export frame 100 is timeline frame 130 (2.17 s): the zoom is held.
    let (f, g) = (
        frames(&out, 640, 360, &[100]).remove(0),
        frames(&out2, 640, 360, &[100]).remove(0),
    );
    let frame = 130;
    let want = predicted(code_at(&p, frame), 640, |x| x * 2.0);
    check_edges(
        &edges(&f, 640, 8, 637),
        &want,
        "export strip under a censor",
    );
    // The box (0.1, 0.2, 0.25, 0.2) of the source, doubled: x 128..448,
    // y 144..288.
    let b = orange_bbox(&f, &g, 640, 360).expect("the box shows");
    check_box(b, (128.0, 144.0, 448.0, 288.0), 4.0, "export");
}

#[test]
fn a_short_keeps_the_zoom_under_a_censor() {
    let fixtures = require_fixtures!();
    require_render!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let mut p = base();
    // As `a_short_zooms_inside_its_crop_window`: the window shows source x
    // 77.5..178.5 and y 0..180 on the 1080x1920 canvas. A box over source x
    // 102.4..128 and y 18..108 is at x 266..540, y 192..1152 there.
    punch(&mut p, 1, 3, 2.0, 0.2, 0.0);
    censor_orange(&mut p, 0.16, 0.05, 0.04, 0.25);
    let range = Range::new(secs(1), secs(2));
    let out = dir.path().join("short.mp4");
    render_to(&fixtures, &p, &out, range, Some(short_reframe(0.25)));
    let plain = without_censors(&p);
    let out2 = dir.path().join("short-plain.mp4");
    render_to(&fixtures, &plain, &out2, range, Some(short_reframe(0.25)));
    let (f, g) = (
        frames(&out, 1080, 1920, &[30]).remove(0),
        frames(&out2, 1080, 1920, &[30]).remove(0),
    );
    let want = predicted(code_at(&p, 90), 1080, |x| (x - 77.5) * 1080.0 / 101.0);
    check_edges(
        &edges(&f, 1080, 40, 1080),
        &want,
        "short strip under a censor",
    );
    let b = orange_bbox(&f, &g, 1080, 1920).expect("the box shows");
    // One source pixel is 10.7 output pixels here.
    check_box(b, (266.0, 192.0, 540.0, 1152.0), 12.0, "short");
}
