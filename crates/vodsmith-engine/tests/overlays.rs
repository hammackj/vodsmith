//! Image overlays through the real GES pipeline, on the frame-code
//! fixtures (640x360).
//!
//! A flat orange PNG (2:1) is placed on an overlay track. Preview frames are
//! read from the engine's frame slot and compared with the same frame of the
//! project without the overlay: the orange bounding box must be where the
//! place says, its colour the blend of the opacity, and everything outside
//! it the original. All measures are fractions of the frame (the preview is
//! the project's size scaled up by the player).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use vodsmith_core::censor::{CensorParams, CensorStyle};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::EffectOwner;
use vodsmith_core::model::{Author, OverlayKey, OverlayPlace, Project, TrackKind};
use vodsmith_core::overlay::{Corner, corner_card, watermark};
use vodsmith_core::testutil::{O1, V1, secs};
use vodsmith_core::time::{Ns, Range};
use vodsmith_engine::{Cmd, SeekMode};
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

/// A flat orange 100x50 PNG in `dir`.
fn orange_png(dir: &Path) -> PathBuf {
    let path = dir.join("logo.png");
    let img = image::RgbaImage::from_pixel(100, 50, image::Rgba([255, 128, 0, 255]));
    img.save(&path).expect("write the png");
    path
}

fn add(p: &mut Project, track: vodsmith_core::model::TrackId, range: (i64, i64), image: &Path) {
    run(
        p,
        EditCommand::AddOverlay {
            track,
            range: Range::new(secs(range.0), secs(range.1)),
            image: image.to_string_lossy().into_owned(),
            place: OverlayPlace {
                x: 0.5,
                y: 0.5,
                w: 0.25,
                opacity: 1.0,
            },
            keys: Vec::new(),
        },
    );
}

/// The same project with every overlay fully transparent: the baseline of a
/// pixel comparison. It takes the very same path through the compositor, so
/// what differs from it is the overlay and nothing else (a second layer
/// alone shifts colours by a level or two).
fn hidden(p: &Project) -> Project {
    let mut q = p.clone();
    for c in p.clips.iter().filter(|c| c.is_image()) {
        let vodsmith_core::model::ClipContent::Image { place, .. } = &c.content else {
            unreachable!()
        };
        run(
            &mut q,
            EditCommand::EditOverlay {
                clip: c.id,
                image: None,
                place: Some(OverlayPlace {
                    opacity: 0.0,
                    ..*place
                }),
                keys: None,
            },
        );
    }
    q
}

fn overlay_id(p: &Project) -> vodsmith_core::model::ClipId {
    p.clips.iter().find(|c| c.is_image()).unwrap().id
}

fn edit(p: &mut Project, place: Option<OverlayPlace>, keys: Option<Vec<OverlayKey>>) {
    let clip = overlay_id(p);
    run(
        p,
        EditCommand::EditOverlay {
            clip,
            image: None,
            place,
            keys,
        },
    );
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
        assert!(t0.elapsed() < Duration::from_secs(5), "no frame at {frame}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Keeps a frame as a PNG when `VODSMITH_SHOT_DIR` is set.
fn save(f: &Img, name: &str) {
    let Ok(dir) = std::env::var("VODSMITH_SHOT_DIR") else {
        return;
    };
    let img = image::RgbaImage::from_raw(f.w as u32, f.h as u32, f.data.clone()).unwrap();
    img.save(Path::new(&dir).join(name)).unwrap();
}

fn px(f: &Img, x: usize, y: usize) -> [u8; 3] {
    let i = (y * f.w + x) * 4;
    [f.data[i], f.data[i + 1], f.data[i + 2]]
}

fn is_orange(c: [u8; 3]) -> bool {
    c[0] > 215 && (95..165).contains(&c[1]) && c[2] < 60
}

/// True if the 5x5 block around `(x, y)` is all orange in `f` and none of it
/// was in `base` (so a stray orange stroke of the fixture, such as the frame
/// number, never counts).
fn solid_orange(f: &Img, base: &Img, x: usize, y: usize) -> bool {
    if x < 2 || y < 2 || x + 2 >= f.w || y + 2 >= f.h {
        return false;
    }
    (y - 2..=y + 2)
        .all(|j| (x - 2..=x + 2).all(|i| is_orange(px(f, i, j)) && !is_orange(px(base, i, j))))
}

/// Bounding box of the overlay as fractions of the frame `(left, top, right,
/// bottom)`: the solid orange that `base` does not have, grown back by the
/// 2 px the erosion took. A box that touches the frame edge is clipped there.
fn orange_box(f: &Img, base: &Img) -> Option<(f64, f64, f64, f64)> {
    let mut b: Option<(usize, usize, usize, usize)> = None;
    for y in 2..f.h.saturating_sub(2) {
        for x in 2..f.w.saturating_sub(2) {
            if solid_orange(f, base, x, y) {
                b = Some(match b {
                    None => (x, y, x, y),
                    Some(o) => (o.0.min(x), o.1.min(y), o.2.max(x), o.3.max(y)),
                });
            }
        }
    }
    b.map(|b| {
        let (x0, y0) = (b.0.saturating_sub(2), b.1.saturating_sub(2));
        let (x1, y1) = ((b.2 + 3).min(f.w), (b.3 + 3).min(f.h));
        (
            x0 as f64 / f.w as f64,
            y0 as f64 / f.h as f64,
            x1 as f64 / f.w as f64,
            y1 as f64 / f.h as f64,
        )
    })
}

/// Sum of the blue channel over the region (fractions) of `f`.
fn blue_sum(f: &Img, r: (f64, f64, f64, f64)) -> f64 {
    let (x0, y0) = ((r.0 * f.w as f64) as usize, (r.1 * f.h as f64) as usize);
    let (x1, y1) = ((r.2 * f.w as f64) as usize, (r.3 * f.h as f64) as usize);
    let mut s = 0.0;
    for y in y0..y1.min(f.h) {
        for x in x0..x1.min(f.w) {
            s += f64::from(px(f, x, y)[2]);
        }
    }
    s
}

/// Mean per-channel difference between two frames outside the box
/// (fractions, with a margin of a few pixels). Two separately decoded
/// proxies differ in a few noisy pixels, so a mean is what stays stable.
fn outside_diff(a: &Img, b: &Img, r: (f64, f64, f64, f64)) -> f64 {
    let m = 4.0;
    let (x0, y0) = (r.0 * a.w as f64 - m, r.1 * a.h as f64 - m);
    let (x1, y1) = (r.2 * a.w as f64 + m, r.3 * a.h as f64 + m);
    let (mut sum, mut n) = (0u64, 0u64);
    for y in 0..a.h {
        for x in 0..a.w {
            if (x as f64) >= x0 && (x as f64) < x1 && (y as f64) >= y0 && (y as f64) < y1 {
                continue;
            }
            let (p, q) = (px(a, x, y), px(b, x, y));
            for c in 0..3 {
                sum += u64::from(p[c].abs_diff(q[c]));
                n += 1;
            }
        }
    }
    sum as f64 / n.max(1) as f64
}

fn shots(fixtures: &Path, p: &Project, frames: &[i64]) -> Vec<Img> {
    let r = rig(fixtures, p.clone());
    frames.iter().map(|f| grab(&r, *f)).collect()
}

fn near(a: f64, b: f64, tol: f64, what: &str) {
    assert!((a - b).abs() <= tol, "{what}: {a:.3}, wanted {b:.3}");
}

/// Mean difference allowed outside an overlay.
const OUTSIDE_MEAN: f64 = 1.0;

/// The 2:1 image 0.25 wide on a 16:9 frame is 0.25 * 16/9 / 2 tall.
const H_FRAC: f64 = 0.25 * 640.0 * 0.5 / 360.0;

#[test]
fn a_placed_image_shows_where_the_place_says_for_its_range_only() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let png = orange_png(dir.path());
    let mut with = base();
    add(&mut with, O1, (1, 3), &png);
    // 0.5 s before, 1.5 s and 2.5 s inside, 3.5 s after.
    let frames = [30, 90, 150, 210];
    let want = shots(&fixtures, &hidden(&with), &frames);
    let got = shots(&fixtures, &with, &frames);
    for i in [0, 3] {
        assert!(
            orange_box(&got[i], &want[i]).is_none(),
            "frame {} is outside the range",
            frames[i]
        );
        assert!(outside_diff(&got[i], &want[i], (0.0, 0.0, 0.0, 0.0)) < OUTSIDE_MEAN);
    }
    save(&got[1], "overlay-static.png");
    save(&want[1], "overlay-static-base.png");
    for i in [1, 2] {
        let b = orange_box(&got[i], &want[i]).expect("overlay visible");
        near(b.0, 0.5, 0.012, "left");
        near(b.1, 0.5, 0.012, "top");
        near(b.2, 0.75, 0.012, "right");
        near(b.3, 0.5 + H_FRAC, 0.015, "bottom");
        let d = outside_diff(&got[i], &want[i], b);
        assert!(
            d < OUTSIDE_MEAN,
            "the picture outside the overlay changed by {d}"
        );
    }
}

#[test]
fn opacity_blends_and_a_fade_ramps_it() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let png = orange_png(dir.path());
    let region = (0.52, 0.52, 0.73, 0.5 + H_FRAC - 0.02);

    // Opacity 0.4: blue (0 in orange) keeps 60 % of the picture.
    let mut faint = base();
    add(&mut faint, O1, (1, 5), &png);
    edit(
        &mut faint,
        Some(OverlayPlace {
            x: 0.5,
            y: 0.5,
            w: 0.25,
            opacity: 0.4,
        }),
        None,
    );
    // And a one second fade in on a second project.
    let mut fading = base();
    add(&mut fading, O1, (1, 5), &png);
    let id = overlay_id(&fading);
    run(
        &mut fading,
        EditCommand::SetClipFades {
            clips: vec![id],
            fade_in: Some(secs(1)),
            fade_out: Some(secs(1)),
        },
    );
    // 2 s in the middle of the static one; 1.5 s (half of the fade in) and
    // 2 s (full) and 4.5 s (half of the fade out) of the fading one.
    let base_faint = shots(&fixtures, &hidden(&faint), &[120]);
    let want = shots(&fixtures, &hidden(&fading), &[120, 90, 120, 270]);
    let f = shots(&fixtures, &faint, &[120]);
    let ratio = blue_sum(&f[0], region) / blue_sum(&base_faint[0], region);
    eprintln!("opacity 0.4: blue kept {ratio:.2}");
    near(ratio, 0.6, 0.08, "blue kept at opacity 0.4");
    assert!(
        orange_box(&f[0], &want[0]).is_none(),
        "a faint overlay must not be opaque"
    );

    let g = shots(&fixtures, &fading, &[90, 120, 270]);
    let kept = |i: usize, j: usize| blue_sum(&g[i], region) / blue_sum(&want[j], region);
    eprintln!(
        "fade: {:.2} {:.2} {:.2}",
        kept(0, 1),
        kept(1, 2),
        kept(2, 3)
    );
    near(kept(0, 1), 0.5, 0.1, "halfway through the fade in");
    near(kept(1, 2), 0.0, 0.06, "full opacity");
    near(kept(2, 3), 0.5, 0.1, "halfway through the fade out");
}

#[test]
fn a_corner_card_slides_in_holds_and_slides_out() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let png = orange_png(dir.path());
    let mut p = base();
    add(&mut p, O1, (1, 5), &png);
    let pre = corner_card(
        Corner::BottomRight,
        0.25,
        secs(4),
        secs(1),
        2.0,
        640.0 / 360.0,
    );
    edit(&mut p, Some(pre.place), Some(pre.keys.clone()));
    let rest_x = pre.place.x;
    let rest_y = pre.place.y;
    // 1.0 s: just off the right edge; 1.5 s: halfway in; 3 s: at rest;
    // 4.5 s: halfway out; 5.5 s: gone.
    let frames = [60, 90, 180, 270, 330];
    let want = shots(&fixtures, &hidden(&p), &frames);
    let got = shots(&fixtures, &p, &frames);
    assert!(
        orange_box(&got[0], &want[0]).is_none(),
        "the card must start off the frame"
    );
    assert!(orange_box(&got[4], &want[4]).is_none(), "after the range");
    let half_x = (1.0 + rest_x) / 2.0;
    for (i, left) in [(1, half_x), (2, rest_x), (3, half_x)] {
        let b = orange_box(&got[i], &want[i]).unwrap_or_else(|| panic!("no card at {i}"));
        near(b.0, left, 0.015, "left edge");
        near(b.1, rest_y, 0.015, "top edge");
        // The bottom edge is the same all the way.
        near(b.3, rest_y + H_FRAC, 0.02, "bottom edge");
        // Clipped at the right edge of the frame while sliding.
        near(b.2, (left + 0.25).min(1.0), 0.015, "right edge");
    }
}

#[test]
fn a_watermark_preset_holds_its_corner_at_low_opacity() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let png = orange_png(dir.path());
    let mut p = base();
    add(&mut p, O1, (0, 6), &png);
    let w = watermark(Corner::BottomRight, 2.0, 640.0 / 360.0);
    edit(&mut p, Some(w.place), Some(w.keys));
    let want = shots(&fixtures, &hidden(&p), &[10, 180, 350]);
    let got = shots(&fixtures, &p, &[10, 180, 350]);
    let region = (
        w.place.x + 0.01,
        w.place.y + 0.01,
        w.place.x + w.place.w - 0.01,
        w.place.y + w.place.w * 640.0 * 0.5 / 360.0 - 0.01,
    );
    for i in 0..3 {
        let kept = blue_sum(&got[i], region) / blue_sum(&want[i], region);
        near(kept, 1.0 - w.place.opacity, 0.1, "watermark blend");
        let outside = (
            w.place.x,
            w.place.y,
            w.place.x + w.place.w,
            w.place.y + w.place.w * 640.0 * 0.5 / 360.0,
        );
        assert!(outside_diff(&got[i], &want[i], outside) < OUTSIDE_MEAN);
    }
}

#[test]
fn edits_while_loaded_move_the_image_without_rebuilding() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let png = orange_png(dir.path());
    let mut p = base();
    add(&mut p, O1, (1, 5), &png);
    let r = rig(&fixtures, p.clone());
    let want = shots(&fixtures, &hidden(&p), &[120]);
    let b = orange_box(&grab(&r, 120), &want[0]).expect("visible");
    near(b.0, 0.5, 0.012, "left before the edit");
    // Move it to the top left and make it smaller.
    edit(
        &mut p,
        Some(OverlayPlace {
            x: 0.1,
            y: 0.2,
            w: 0.125,
            opacity: 1.0,
        }),
        None,
    );
    r.h.send(Cmd::Sync {
        project: std::sync::Arc::new(p.clone()),
    });
    std::thread::sleep(Duration::from_millis(300));
    let b = orange_box(&grab(&r, 120), &want[0]).expect("still visible");
    near(b.0, 0.1, 0.012, "left after the edit");
    near(b.1, 0.2, 0.012, "top after the edit");
    near(b.2, 0.225, 0.012, "right after the edit");
}

/// While a censor on the video track is active, an overlay on a layer above
/// it stays visible and in place (the censor's bin used to drop the
/// source's compositor placement, so its output sorted above the overlay).
#[test]
fn a_censor_over_the_video_does_not_touch_an_overlay_above_it() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let png = orange_png(dir.path());
    let mut p = base();
    add(&mut p, O1, (1, 5), &png);
    run(
        &mut p,
        EditCommand::AddEffect {
            owner: EffectOwner::Track(V1),
            params: vodsmith_core::effect::EffectParams::Censor(solid_left(0)),
            index: None,
        },
    );
    let want = shots(&fixtures, &hidden(&p), &[120]);
    let got = shots(&fixtures, &p, &[120]);
    save(&got[0], "overlay-censor.png");
    let b = orange_box(&got[0], &want[0]).expect("overlay visible over a censor");
    near(b.0, 0.5, 0.012, "left");
    near(b.1, 0.5, 0.012, "top");
    near(b.2, 0.75, 0.012, "right");
    near(b.3, 0.5 + H_FRAC, 0.015, "bottom");
    // Outside the overlay the censor's green is still there: the picture is
    // the baseline's (a censored frame, not the plain one).
    assert!(outside_diff(&got[0], &want[0], b) < OUTSIDE_MEAN);
}

/// A solid box over the left 40 % of the frame from `start` to 6 s.
fn solid_left(start: i64) -> CensorParams {
    CensorParams {
        start: secs(start),
        end: secs(6),
        x: 0.0,
        y: 0.0,
        w: 0.4,
        h: 1.0,
        style: CensorStyle::Solid {
            colour: [0, 170, 60],
        },
    }
}

/// An image on a lower overlay track than a censored one keeps its pad size
/// and position (a censor on an overlay track sits on the video
/// layer, so the image is not run through its bin).
#[test]
fn an_overlay_under_a_censor_on_a_higher_overlay_track_is_placed_right() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let png = orange_png(dir.path());
    let mut p = base();
    // O1 is the top layer; a second overlay track goes below it.
    run(
        &mut p,
        EditCommand::AddTrack {
            kind: TrackKind::Overlay,
            name: "Overlay 2".into(),
            role: None,
            index: None,
        },
    );
    let o2 = p
        .tracks
        .iter()
        .rev()
        .find(|t| t.kind == TrackKind::Overlay)
        .unwrap()
        .id;
    add(&mut p, o2, (1, 5), &png);
    // A censor on the top overlay track covers the left 40 % of the video;
    // the image lies to the right of it and must show in place.
    run(
        &mut p,
        EditCommand::AddEffect {
            owner: EffectOwner::Track(O1),
            params: vodsmith_core::effect::EffectParams::Censor(CensorParams {
                start: secs(0),
                end: secs(6),
                x: 0.0,
                y: 0.0,
                w: 0.4,
                h: 1.0,
                style: CensorStyle::Solid {
                    colour: [0, 170, 60],
                },
            }),
            index: None,
        },
    );
    let want = shots(&fixtures, &hidden(&p), &[120]);
    let got = shots(&fixtures, &p, &[120]);
    // The image lies right of the censored strip, so it must show in place.
    save(&got[0], "overlay-under-censor.png");
    let b = orange_box(&got[0], &want[0]).expect("overlay visible");
    near(b.0, 0.5, 0.012, "left");
    near(b.1, 0.5, 0.012, "top");
    near(b.2, 0.75, 0.012, "right");
    near(b.3, 0.5 + H_FRAC, 0.015, "bottom");
    // The censor still draws its strip on the video.
    let c = px(&got[0], got[0].w / 10, got[0].h / 2);
    assert!(
        c[0] < 20 && c[1].abs_diff(170) < 12 && c[2].abs_diff(60) < 12,
        "{c:?}"
    );
}

/// An overlay inside the censor's box stays on top and crisp: the box is
/// drawn on the video beneath, the overlay over it.
#[test]
fn an_overlay_inside_a_censor_box_stays_on_top() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let png = orange_png(dir.path());
    let mut p = base();
    add(&mut p, O1, (1, 5), &png);
    run(
        &mut p,
        EditCommand::AddEffect {
            owner: EffectOwner::Track(V1),
            params: vodsmith_core::effect::EffectParams::Censor(CensorParams {
                start: secs(0),
                end: secs(6),
                x: 0.3,
                y: 0.2,
                w: 0.65,
                h: 0.6,
                style: CensorStyle::Solid {
                    colour: [0, 170, 60],
                },
            }),
            index: None,
        },
    );
    let want = shots(&fixtures, &hidden(&p), &[120]);
    let got = shots(&fixtures, &p, &[120]);
    save(&got[0], "overlay-in-censor.png");
    let b = orange_box(&got[0], &want[0]).expect("overlay visible inside the box");
    near(b.0, 0.5, 0.012, "left");
    near(b.1, 0.5, 0.012, "top");
    near(b.2, 0.75, 0.012, "right");
    near(b.3, 0.5 + H_FRAC, 0.015, "bottom");
    // Next to the overlay, still inside the box, the video is covered.
    let c = px(&got[0], (got[0].w as f64 * 0.4) as usize, got[0].h / 2);
    assert!(c[0] < 20 && c[1].abs_diff(170) < 12, "{c:?}");
    assert!(outside_diff(&got[0], &want[0], b) < OUTSIDE_MEAN);
}

#[test]
fn a_censor_that_is_not_active_leaves_the_overlay_alone() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let png = orange_png(dir.path());
    let mut p = base();
    add(&mut p, O1, (1, 5), &png);
    // The censor runs from 3 s on; the overlay is looked at at 2 s.
    run(
        &mut p,
        EditCommand::AddEffect {
            owner: EffectOwner::Track(V1),
            params: vodsmith_core::effect::EffectParams::Censor(solid_left(3)),
            index: None,
        },
    );
    let want = shots(&fixtures, &hidden(&p), &[120]);
    let got = shots(&fixtures, &p, &[120]);
    let b = orange_box(&got[0], &want[0]).expect("overlay visible");
    near(b.0, 0.5, 0.012, "left");
    near(b.1, 0.5, 0.012, "top");
    near(b.2, 0.75, 0.012, "right");
    near(b.3, 0.5 + H_FRAC, 0.015, "bottom");
    assert!(outside_diff(&got[0], &want[0], b) < OUTSIDE_MEAN);
}

/// A styled text overlay is the PNG its block draws, across the
/// frame with its top at `y`: orange text shows where the PNG is opaque, in
/// those rows only, and a fade-in starts it from transparent.
#[test]
fn a_text_overlay_shows_its_png_across_the_frame() {
    use vodsmith_core::textblock::{FontSource, TextBlock, TextLine, TextStyle};
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let block = TextBlock {
        styles: vec![TextStyle {
            font: FontSource::File(
                concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../vodsmith-app/assets/fonts/Inter-SemiBold.ttf"
                )
                .into(),
            ),
            weight: 600,
            size: 120.0,
            colour: [255, 128, 0, 255],
            tracking: 0.0,
            outline: None,
            shadow: None,
        }],
        lines: vec![TextLine {
            text: "IIII".into(),
            style: 0,
            before: 0.0,
            advance: 150.0,
        }],
        bottom: 0.0,
    };
    let mut with = base();
    let (w, h) = (with.settings.width, with.settings.height);
    let png = dir.path().join("text.png");
    let warnings =
        vodsmith_media::textblock::render_png(&block, w, h, &mut Default::default(), &png).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let y = 0.5;
    run(
        &mut with,
        EditCommand::AddText {
            track: O1,
            range: Range::new(secs(1), secs(3)),
            text: block,
            image: png.to_string_lossy().into_owned(),
            y,
        },
    );
    let id = overlay_id(&with);
    run(
        &mut with,
        EditCommand::SetClipFades {
            clips: vec![id],
            fade_in: Some(secs(1)),
            fade_out: None,
        },
    );
    // The clip's first frame (60) is still transparent; 150 is past the fade.
    let frames = [60, 150];
    let want = shots(&fixtures, &hidden(&with), &frames);
    let got = shots(&fixtures, &with, &frames);
    assert!(
        orange_box(&got[0], &want[0]).is_none(),
        "faded in from nothing"
    );
    let b = orange_box(&got[1], &want[1]).expect("the text shows");
    let text_png = image::open(&png).unwrap().to_rgba8();
    // The text's ink, in frame fractions, from the PNG itself.
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for (x, yy, p) in text_png.enumerate_pixels() {
        if p[3] == 255 {
            x0 = x0.min(x);
            y0 = y0.min(yy);
            x1 = x1.max(x);
            y1 = y1.max(yy);
        }
    }
    let (fw, fh) = (f64::from(w), f64::from(h));
    near(b.0, f64::from(x0) / fw, 0.012, "left");
    near(b.1, y + f64::from(y0) / fh, 0.015, "top");
    near(b.2, f64::from(x1 + 1) / fw, 0.012, "right");
    near(b.3, y + f64::from(y1 + 1) / fh, 0.015, "bottom");
    save(&got[1], "text-overlay.png");
    // Above the text block the picture is untouched.
    let d = outside_diff(&got[1], &want[1], (0.0, y, 1.0, 1.0));
    assert!(
        d < OUTSIDE_MEAN,
        "the picture above the text changed by {d}"
    );
}

/// A numbered PNG sequence (`%05d.png`) plays as an overlay
/// through `imagesequence://`, frame by frame, with its alpha.
#[test]
fn an_image_sequence_overlay_plays_its_frames_with_alpha() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let seq = dir.path().join("roll");
    std::fs::create_dir_all(&seq).unwrap();
    // 2 s at 60 fps: a 40 px orange block moving 4 px a frame; its top half
    // opaque, its bottom half at alpha 128.
    for i in 0..120u32 {
        let mut img = image::RgbaImage::new(640, 100);
        for y in 0..100 {
            for x in (i * 4)..(i * 4 + 40).min(640) {
                let a = if y < 50 { 255 } else { 128 };
                img.put_pixel(x, y, image::Rgba([255, 128, 0, a]));
            }
        }
        img.save(seq.join(format!("{i:05}.png"))).unwrap();
    }
    let mut with = base();
    run(
        &mut with,
        EditCommand::AddOverlay {
            track: O1,
            range: Range::new(secs(1), secs(3)),
            image: seq.join("%05d.png").to_string_lossy().into_owned(),
            place: OverlayPlace {
                x: 0.0,
                y: 0.5,
                w: 1.0,
                opacity: 1.0,
            },
            keys: Vec::new(),
        },
    );
    // Clip frames 10 and 70 (timeline 70 and 130).
    let frames = [70, 130];
    let want = shots(&fixtures, &hidden(&with), &frames);
    let got = shots(&fixtures, &with, &frames);
    save(&got[0], "seq-10.png");
    save(&got[1], "seq-70.png");
    let a = orange_box(&got[0], &want[0]).expect("frame 10 shows the block");
    let b = orange_box(&got[1], &want[1]).expect("frame 70 shows the block");
    near(a.0, 40.0 / 640.0, 0.012, "frame 10 left");
    near(b.0, 280.0 / 640.0, 0.012, "frame 70 left");
    // Only the opaque half is solid orange: the box ends half way down.
    near(
        a.3,
        0.5 + 50.0 / 360.0,
        0.015,
        "solid part ends at the alpha step",
    );
}
