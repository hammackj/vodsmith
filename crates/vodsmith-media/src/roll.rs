//! The frames of a credit roll (decision 0006).
//!
//! The roll's block is drawn once (`textblock::render`), as tall as it is.
//! Each frame is then just the window: the rows of the roll that are inside
//! it at that frame (the viewport of [`Roll::viewport`], rounded to whole
//! pixels), with the window's linear ramps multiplied into alpha. One PNG
//! per frame, numbered from 0, so the engine plays them as an image
//! sequence overlay placed at the window's top.
//!
//! The frames are cached in `.vodsmith/roll/<hash>/`, named by everything
//! that changes them. They are written to a `.tmp` folder first and renamed
//! when all are there, so a half-drawn roll is never used.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use image::RgbaImage;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::textblock::{REFERENCE_HEIGHT, Roll};
use vodsmith_core::time::FrameRate;

use crate::error::{MediaError, Result};
use crate::textblock::{FontCache, render};

/// The file pattern of a roll's frames inside its folder.
pub const PATTERN: &str = "%05d.png";

/// The folder of `roll`'s frames for a `width` x `height` project at `fps`.
pub fn frames_dir(
    paths: &ProjectPaths,
    roll: &Roll,
    width: u32,
    height: u32,
    fps: FrameRate,
) -> PathBuf {
    let mut h = blake3::Hasher::new();
    h.update(serde_json::to_string(roll).unwrap_or_default().as_bytes());
    for v in [width, height, fps.num, fps.den] {
        h.update(&v.to_le_bytes());
    }
    let hex = h.finalize().to_hex();
    paths.state_dir().join("roll").join(&hex[..20])
}

/// The image path a roll clip names: the pattern inside `dir`.
pub fn pattern_path(dir: &Path) -> String {
    dir.join(PATTERN).to_string_lossy().into_owned()
}

/// The window in output pixels: `(top, bottom, fade)`.
fn window_px(roll: &Roll, height: u32) -> (i64, i64, f64) {
    let k = f64::from(height) / REFERENCE_HEIGHT;
    let w = roll.window;
    (
        (w.top * k).round() as i64,
        (w.bottom * k).round() as i64,
        w.fade * k,
    )
}

/// The alpha factor of screen row `y` in a window `top..bottom` with
/// linear ramps `fade` pixels long at both edges (measured at pixel
/// centres).
fn ramp(y: i64, top: i64, bottom: i64, fade: f64) -> f32 {
    if fade <= 0.0 {
        return 1.0;
    }
    let c = y as f64 + 0.5;
    let a = ((c - top as f64) / fade).min((bottom as f64 - c) / fade);
    a.clamp(0.0, 1.0) as f32
}

/// Frame `f`: the window's rows of `tall` at the roll's viewport.
fn frame(roll: &Roll, tall: &RgbaImage, height: u32, f: u32) -> RgbaImage {
    let k = f64::from(height) / REFERENCE_HEIGHT;
    let (top, bottom, fade) = window_px(roll, height);
    let v = (roll.viewport(f) * k).round() as i64;
    let w = tall.width();
    let mut out = RgbaImage::new(w, (bottom - top).max(1) as u32);
    for (row, screen_y) in (top..bottom).enumerate() {
        let src_y = screen_y + v;
        if src_y < 0 || src_y >= i64::from(tall.height()) {
            continue;
        }
        let a = ramp(screen_y, top, bottom, fade);
        if a <= 0.0 {
            continue;
        }
        for x in 0..w {
            let mut p = *tall.get_pixel(x, src_y as u32);
            if p[3] == 0 {
                continue;
            }
            p[3] = (f32::from(p[3]) * a).round() as u8;
            out.put_pixel(x, row as u32, p);
        }
    }
    out
}

/// Draws all of `roll`'s frames for a `width` x `height` project into
/// `dir` (unless they are there already). `progress` gets the fraction done;
/// setting `cancel` stops early (and leaves nothing behind). Returns the
/// fonts that were missing.
pub fn render_frames(
    roll: &Roll,
    width: u32,
    height: u32,
    dir: &Path,
    progress: &(dyn Fn(f32) + Sync),
    cancel: &AtomicBool,
) -> Result<Vec<String>> {
    roll.check().map_err(MediaError::Invalid)?;
    if dir.join("00000.png").is_file() {
        return Ok(Vec::new());
    }
    let mut fonts = FontCache::default();
    let drawn = render(&roll.block, width, height, &mut fonts)?;
    let tall = drawn.image;
    let tmp = dir.with_extension("tmp");
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp).map_err(|e| MediaError::io(&tmp, e))?;
    }
    std::fs::create_dir_all(&tmp).map_err(|e| MediaError::io(&tmp, e))?;
    let done = AtomicU32::new(0);
    let failed = std::sync::Mutex::new(None::<MediaError>);
    let threads = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(16) as u32;
    std::thread::scope(|s| {
        for t in 0..threads {
            let (tall, tmp, done, failed) = (&tall, &tmp, &done, &failed);
            s.spawn(move || {
                let mut f = t;
                while f < roll.frames {
                    if cancel.load(Ordering::Relaxed)
                        || failed.lock().map(|g| g.is_some()).unwrap_or(true)
                    {
                        return;
                    }
                    let img = frame(roll, tall, height, f);
                    let path = tmp.join(format!("{f:05}.png"));
                    if let Err(e) = save_png(&img, &path) {
                        if let Ok(mut g) = failed.lock() {
                            g.get_or_insert(e);
                        }
                        return;
                    }
                    let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                    progress(n as f32 / roll.frames as f32);
                    f += threads;
                }
            });
        }
    });
    if let Some(e) = failed.into_inner().ok().flatten() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if cancel.load(Ordering::Relaxed) {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(MediaError::Invalid("cancelled".into()));
    }
    std::fs::rename(&tmp, dir).map_err(|e| MediaError::io(dir, e))?;
    Ok(drawn.warnings)
}

/// A frame as a PNG with fast compression: most of a frame is transparent,
/// and encode time is most of the roll's cost.
fn save_png(img: &RgbaImage, path: &Path) -> Result<()> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let file = std::fs::File::create(path).map_err(|e| MediaError::io(path, e))?;
    let w = std::io::BufWriter::new(file);
    PngEncoder::new_with_quality(w, CompressionType::Fast, FilterType::Adaptive)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|e| MediaError::Invalid(format!("cannot write {}: {e}", path.display())))
}

/// Roll clips of `project` whose frames are missing (a fresh checkout, a
/// cleared cache): their ids and rolls. Drawing them takes a while, so the
/// caller does it off the UI thread.
pub fn missing(
    project: &vodsmith_core::model::Project,
) -> Vec<(vodsmith_core::model::ClipId, Roll, PathBuf)> {
    use vodsmith_core::model::ClipContent;
    project
        .clips
        .iter()
        .filter_map(|c| match &c.content {
            ClipContent::Image {
                image,
                roll: Some(r),
                ..
            } => {
                let dir = Path::new(image).parent()?.to_path_buf();
                (!dir.join("00000.png").is_file()).then(|| (c.id, r.clone(), dir))
            }
            _ => None,
        })
        .collect()
}

/// A line about a roll that scrolls too fast to read, if it does: a name
/// should be on screen at least [`MIN_NAME_SECS`] (lengthen
/// the roll rather than shrinking the type).
pub fn speed_warning(roll: &Roll, fps: FrameRate) -> Option<String> {
    let s = roll.stats(fps);
    (s.name_secs < vodsmith_core::textblock::MIN_NAME_SECS).then(|| {
        format!(
            "each name is on screen for only {:.1} s; make the roll longer (at least {:.0} s \
             for this list) rather than the text smaller",
            s.name_secs,
            f64::from(roll.frames) * f64::from(fps.den) / f64::from(fps.num.max(1))
                * vodsmith_core::textblock::MIN_NAME_SECS
                / s.name_secs
        )
    })
}

#[cfg(test)]
mod tests {
    use vodsmith_core::textblock::{FontSource, RollWindow, TextBlock, TextLine, TextStyle};

    use super::*;

    /// A block of `n` 100-px lines of a solid bar (an "I" run) on a 400 px
    /// wide project of height 1080 (so pixels are reference pixels).
    fn roll(n: usize, frames: u32) -> Roll {
        Roll {
            block: TextBlock {
                styles: vec![TextStyle {
                    font: FontSource::File(
                        concat!(
                            env!("CARGO_MANIFEST_DIR"),
                            "/../vodsmith-app/assets/fonts/Inter-Regular.ttf"
                        )
                        .into(),
                    ),
                    weight: 400,
                    size: 80.0,
                    colour: [255, 255, 255, 255],
                    tracking: 0.0,
                    outline: None,
                    shadow: None,
                }],
                lines: (0..n)
                    .map(|_| TextLine {
                        text: "IIIIII".into(),
                        style: 0,
                        before: 0.0,
                        advance: 100.0,
                    })
                    .collect(),
                bottom: 0.0,
            },
            window: RollWindow {
                top: 100.0,
                bottom: 600.0,
                fade: 100.0,
            },
            frames,
        }
    }

    fn rows_with_ink(img: &RgbaImage) -> Vec<u32> {
        (0..img.height())
            .filter(|&y| (0..img.width()).any(|x| img.get_pixel(x, y)[3] > 0))
            .collect()
    }

    #[test]
    fn the_ramps_are_linear_and_the_window_is_fully_opaque_inside() {
        assert_eq!(ramp(100, 100, 600, 100.0), 0.005);
        assert!((ramp(149, 100, 600, 100.0) - 0.495).abs() < 1e-6);
        assert_eq!(ramp(200, 100, 600, 100.0), 1.0);
        assert_eq!(ramp(400, 100, 600, 100.0), 1.0);
        assert!((ramp(599, 100, 600, 100.0) - 0.005).abs() < 1e-6);
        assert_eq!(ramp(99, 100, 600, 100.0), 0.0);
    }

    #[test]
    fn first_and_last_frames_put_the_roll_at_the_window_edges() {
        let r = roll(3, 60);
        let tall = render(&r.block, 400, 1080, &mut FontCache::default())
            .unwrap()
            .image;
        assert_eq!(tall.height(), 300);
        // Frame 0: the roll's top is at the window's bottom, so nothing of
        // it is inside yet.
        assert!(rows_with_ink(&frame(&r, &tall, 1080, 0)).is_empty());
        // The last frame: its bottom has reached the window's top.
        assert!(rows_with_ink(&frame(&r, &tall, 1080, 59)).is_empty());
        // Half way, it is inside, and its ink moves up from frame to frame.
        let a = rows_with_ink(&frame(&r, &tall, 1080, 25));
        let b = rows_with_ink(&frame(&r, &tall, 1080, 30));
        assert!(!a.is_empty() && !b.is_empty());
        assert!(b[0] < a[0], "it scrolls up");
        // Frames are the window's size.
        let f = frame(&r, &tall, 1080, 30);
        assert_eq!((f.width(), f.height()), (400, 500));
    }

    #[test]
    fn render_frames_writes_every_frame_once_and_can_be_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let r = roll(2, 24);
        let out = dir.path().join("roll/abc");
        let last = std::sync::Mutex::new(0.0f32);
        let w = render_frames(
            &r,
            400,
            1080,
            &out,
            &|p| *last.lock().unwrap() = p,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(w.is_empty());
        assert_eq!(std::fs::read_dir(&out).unwrap().count(), 24);
        assert!(out.join("00023.png").is_file());
        assert_eq!(*last.lock().unwrap(), 1.0);
        assert!(!out.with_extension("tmp").exists());
        // Cancelled before it starts: nothing is left.
        let other = dir.path().join("roll/def");
        assert!(render_frames(&r, 400, 1080, &other, &|_| {}, &AtomicBool::new(true)).is_err());
        assert!(!other.exists() && !other.with_extension("tmp").exists());
    }

    #[test]
    fn the_folder_is_named_by_everything_that_changes_the_frames() {
        let paths = ProjectPaths::new("/p");
        let fps = FrameRate::new(60, 1);
        let a = frames_dir(&paths, &roll(2, 60), 3840, 2160, fps);
        assert!(a.starts_with("/p/.vodsmith/roll"));
        assert_eq!(a, frames_dir(&paths, &roll(2, 60), 3840, 2160, fps));
        assert_ne!(a, frames_dir(&paths, &roll(3, 60), 3840, 2160, fps));
        assert_ne!(a, frames_dir(&paths, &roll(2, 90), 3840, 2160, fps));
        assert_ne!(a, frames_dir(&paths, &roll(2, 60), 1920, 1080, fps));
        assert!(pattern_path(&a).ends_with("/%05d.png"));
    }

    #[test]
    fn a_roll_that_is_too_fast_says_how_long_it_should_be() {
        let fps = FrameRate::new(60, 1);
        // 3 lines (300 px) over a 500 px window in 1 s: far too fast.
        let fast = roll(3, 60);
        let w = speed_warning(&fast, fps).expect("a warning");
        assert!(w.contains("make the roll longer"), "{w}");
        // The same list over 10 s is fine.
        assert!(speed_warning(&roll(3, 600), fps).is_none());
    }
}
