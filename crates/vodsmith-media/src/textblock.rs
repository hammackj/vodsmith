//! Draws a [`TextBlock`] onto a transparent RGBA
//! image: each line in its style, centred on the image's width, with the
//! outline and drop shadow of the outro's Kdenlive titles.
//!
//! Glyphs come from `ab_glyph`, as in the thumbnail renderer, whose coverage
//! masks this shares (`thumb::render::Mask`): the outline is the glyph
//! coverage dilated by half the outline width (a pen centred on the edge),
//! the shadow a blurred, offset copy of the outlined glyphs. Each line is
//! drawn in a strip just tall enough for it and its shadow, so a tall credit
//! roll costs one strip per line, not a full-size mask per line.
//!
//! Fonts are found by family through fontconfig (`fc-match`) or read from
//! a file. A variable font is set to the style's weight on its `wght` axis,
//! so TikTok Sans 400 and 700 come from its single file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, VariableFont, point};
use image::RgbaImage;
use vodsmith_core::textblock::{FontSource, REFERENCE_HEIGHT, TextBlock, TextStyle};

use crate::error::{MediaError, Result};
use crate::thumb::render::{Mask, over, paint};

/// A drawn block and what was skipped (a font that is not there).
#[derive(Clone, Debug)]
pub struct RenderedBlock {
    pub image: RgbaImage,
    pub warnings: Vec<String>,
}

/// Fonts by source and weight, loaded once per render (or kept across
/// renders by the caller).
#[derive(Default)]
pub struct FontCache {
    loaded: HashMap<(FontSource, u16), Option<Arc<FontVec>>>,
}

impl FontCache {
    /// The font for `source` at `weight`, or why there is none.
    pub fn get(
        &mut self,
        source: &FontSource,
        weight: u16,
    ) -> std::result::Result<Arc<FontVec>, String> {
        let entry = self
            .loaded
            .entry((source.clone(), weight))
            .or_insert_with(|| load(source, weight));
        entry.clone().ok_or_else(|| match source {
            FontSource::Family(f) => format!("font {f:?} is not installed"),
            FontSource::File(p) => format!("font file {p} is missing or unreadable"),
        })
    }
}

fn load(source: &FontSource, weight: u16) -> Option<Arc<FontVec>> {
    let path = match source {
        FontSource::Family(f) => crate::fonts::family_file(f, weight)?,
        FontSource::File(p) => PathBuf::from(p),
    };
    let mut font = FontVec::try_from_vec(std::fs::read(&path).ok()?).ok()?;
    if font.variations().iter().any(|v| &v.tag == b"wght") {
        font.set_variation(b"wght", f32::from(weight));
    }
    Some(Arc::new(font))
}

/// Width of `s` at `px` with `tracking` after every character.
fn line_width(font: &FontVec, px: f32, tracking: f32, s: &str) -> f32 {
    let f = font.as_scaled(PxScale::from(px));
    let mut w = 0.0;
    let mut prev = None;
    for ch in s.chars() {
        let id = f.glyph_id(ch);
        if let Some(p) = prev {
            w += f.kern(p, id);
        }
        w += f.h_advance(id) + tracking;
        prev = Some(id);
    }
    w
}

/// The pixel scale of an output `canvas_h` tall.
fn scale(canvas_h: u32) -> f64 {
    f64::from(canvas_h) / REFERENCE_HEIGHT
}

/// The block's height in pixels on an output `canvas_h` tall.
pub fn height_px(block: &TextBlock, canvas_h: u32) -> u32 {
    (block.height() * scale(canvas_h)).ceil().max(1.0) as u32
}

/// Draws `block` `width` pixels wide, sized for an output `canvas_h` tall
/// (sizes are at 1080 and scale with it). The image is as tall as the block.
pub fn render(
    block: &TextBlock,
    width: u32,
    canvas_h: u32,
    fonts: &mut FontCache,
) -> Result<RenderedBlock> {
    block.check().map_err(MediaError::Invalid)?;
    let k = scale(canvas_h);
    let mut image = RgbaImage::new(width.max(1), height_px(block, canvas_h));
    let mut warnings = Vec::new();
    for (line, top) in block.lines.iter().zip(block.line_tops()) {
        if line.text.trim().is_empty() {
            continue;
        }
        let style = &block.styles[line.style];
        let font = match fonts.get(&style.font, style.weight) {
            Ok(f) => f,
            Err(e) => {
                if !warnings.contains(&e) {
                    warnings.push(e);
                }
                continue;
            }
        };
        draw_line(&mut image, &font, style, &line.text, top * k, k);
    }
    Ok(RenderedBlock { image, warnings })
}

/// Draws one line whose box top is at `top` (pixels).
fn draw_line(
    image: &mut RgbaImage,
    font: &FontVec,
    style: &TextStyle,
    text: &str,
    top: f64,
    k: f64,
) {
    let px = (style.size * k) as f32;
    let tracking = (style.tracking * k) as f32;
    let scaled = font.as_scaled(PxScale::from(px));
    let outline_r = style.outline.map_or(0.0, |(w, _)| (w * k / 2.0) as f32);
    let (sh_dx, sh_dy, sh_blur) = style.shadow.map_or((0, 0, 0), |s| {
        (
            (s.offset.0 * k).round() as i32,
            (s.offset.1 * k).round() as i32,
            (s.blur * k * 0.5).round().max(0.0) as usize,
        )
    });
    // The strip holds the glyphs, their outline and the shadow's reach.
    let margin =
        (outline_r.ceil() as i32 + 3 * sh_blur as i32 + sh_dx.abs().max(sh_dy.abs()) + 2).max(2);
    let baseline = top as f32 + scaled.ascent();
    let y0 = (baseline - scaled.ascent()).floor() as i32 - margin;
    let strip_h = ((scaled.ascent() - scaled.descent()).ceil() as i32 + 2 * margin).max(1) as u32;
    let w = image.width();

    let lw = line_width(font, px, tracking, text);
    let mut x = (w as f32 - lw) / 2.0;
    let local_baseline = baseline - y0 as f32;
    let mut fill = Mask::new(w, strip_h);
    let mut prev = None;
    for ch in text.chars() {
        let id = scaled.glyph_id(ch);
        if let Some(p) = prev {
            x += scaled.kern(p, id);
        }
        let g = id.with_scale_and_position(PxScale::from(px), point(x, local_baseline));
        x += scaled.h_advance(id) + tracking;
        prev = Some(id);
        if let Some(o) = font.outline_glyph(g) {
            let b = o.px_bounds();
            o.draw(|gx, gy, c| {
                let (fx, fy) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if fx >= 0 && fy >= 0 && (fx as u32) < w && (fy as u32) < strip_h {
                    let v = &mut fill.v[fy as usize * w as usize + fx as usize];
                    *v = v.max(c);
                }
            });
        }
    }

    let outline = (outline_r >= 0.25).then(|| fill.dilate(outline_r));
    let mut strip = RgbaImage::new(w, strip_h);
    if let Some(s) = style.shadow {
        let base = outline.as_ref().unwrap_or(&fill);
        paint(
            &mut strip,
            &base.shifted(sh_dx, sh_dy).blurred(sh_blur),
            s.colour,
        );
    }
    if let (Some(o), Some((_, colour))) = (&outline, style.outline) {
        paint(&mut strip, o, colour);
    }
    paint(&mut strip, &fill, style.colour);
    composite(image, &strip, y0);
}

/// `strip` over `image` with its top at row `y0` (rows outside are cut).
fn composite(image: &mut RgbaImage, strip: &RgbaImage, y0: i32) {
    for (sx, sy, p) in strip.enumerate_pixels() {
        if p[3] == 0 {
            continue;
        }
        let y = y0 + sy as i32;
        if y < 0 || y as u32 >= image.height() {
            continue;
        }
        over(
            image.get_pixel_mut(sx, y as u32),
            [p[0], p[1], p[2]],
            f32::from(p[3]) / 255.0,
        );
    }
}

/// Where a text overlay's PNG for `block` at `width` x `canvas_h` goes:
/// `<project>/.vodsmith/text/<hash>.png`, named by the content, so the same
/// text is drawn once and an edit gets a new file (the engine reloads an
/// overlay when its image path changes).
pub fn cached_path(
    paths: &vodsmith_core::io::ProjectPaths,
    block: &TextBlock,
    width: u32,
    canvas_h: u32,
) -> PathBuf {
    let mut h = blake3::Hasher::new();
    h.update(serde_json::to_string(block).unwrap_or_default().as_bytes());
    h.update(&width.to_le_bytes());
    h.update(&canvas_h.to_le_bytes());
    let hex = h.finalize().to_hex();
    paths
        .state_dir()
        .join("text")
        .join(format!("{}.png", &hex[..20]))
}

/// The PNG of `block` for a project of `width` x `height`, drawn now if it
/// is not cached yet. Returns its path and any skipped fonts.
pub fn cached_png(
    paths: &vodsmith_core::io::ProjectPaths,
    block: &TextBlock,
    width: u32,
    height: u32,
    fonts: &mut FontCache,
) -> Result<(PathBuf, Vec<String>)> {
    let path = cached_path(paths, block, width, height);
    if path.is_file() {
        return Ok((path, Vec::new()));
    }
    let warnings = render_png(block, width, height, fonts, &path)?;
    Ok((path, warnings))
}

/// Draws every text overlay of `project` whose PNG is missing (a fresh
/// checkout, a moved project, a cleared cache), at the path the clip names.
/// Returns one line per problem; it never fails the caller.
pub fn ensure_text_images(project: &vodsmith_core::model::Project) -> Vec<String> {
    use vodsmith_core::model::ClipContent;
    let (w, h) = (project.settings.width, project.settings.height);
    let mut fonts = FontCache::default();
    let mut warnings = Vec::new();
    for c in &project.clips {
        let ClipContent::Image {
            image,
            text: Some(block),
            ..
        } = &c.content
        else {
            continue;
        };
        let path = Path::new(image);
        if path.is_file() {
            continue;
        }
        match render_png(block, w, h, &mut fonts, path) {
            Ok(ws) => warnings.extend(ws),
            Err(e) => warnings.push(format!("text {}: {e}", c.id)),
        }
    }
    warnings.dedup();
    warnings
}

/// Draws `block` and writes it to `path` as a PNG (atomically).
pub fn render_png(
    block: &TextBlock,
    width: u32,
    canvas_h: u32,
    fonts: &mut FontCache,
    path: &Path,
) -> Result<Vec<String>> {
    let r = render(block, width, canvas_h, fonts)?;
    let mut png = std::io::Cursor::new(Vec::new());
    r.image
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|e| MediaError::Invalid(format!("cannot encode {}: {e}", path.display())))?;
    crate::library::write_atomic(path, png.get_ref())?;
    Ok(r.warnings)
}

#[cfg(test)]
mod tests {
    use vodsmith_core::textblock::{Shadow, TextLine};

    use super::*;

    fn inter() -> FontSource {
        FontSource::File(
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../vodsmith-app/assets/fonts/Inter-Regular.ttf"
            )
            .into(),
        )
    }

    fn style() -> TextStyle {
        TextStyle {
            font: inter(),
            weight: 400,
            size: 44.0,
            colour: [255, 255, 255, 255],
            tracking: 0.0,
            outline: None,
            shadow: None,
        }
    }

    fn one(text: &str, style: TextStyle) -> TextBlock {
        TextBlock {
            styles: vec![style],
            lines: vec![TextLine {
                text: text.into(),
                style: 0,
                before: 0.0,
                advance: 66.0,
            }],
            bottom: 0.0,
        }
    }

    /// Bounding box of pixels with alpha above `min`: (x0, y0, x1, y1).
    fn bbox(img: &RgbaImage, min: u8) -> (u32, u32, u32, u32) {
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        for (x, y, p) in img.enumerate_pixels() {
            if p[3] > min {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        (x0, y0, x1, y1)
    }

    fn ink(img: &RgbaImage) -> f64 {
        img.pixels().map(|p| f64::from(p[3])).sum()
    }

    #[test]
    fn a_line_is_centred_and_the_layout_scales_with_the_output() {
        let b = one("Hobz and Friendz", style());
        let mut fonts = FontCache::default();
        let hd = render(&b, 1920, 1080, &mut fonts).unwrap();
        let uhd = render(&b, 3840, 2160, &mut fonts).unwrap();
        assert!(hd.warnings.is_empty(), "{:?}", hd.warnings);
        assert_eq!((hd.image.height(), uhd.image.height()), (66, 132));
        let (x0, y0, x1, y1) = bbox(&hd.image, 0);
        let centre = f64::from(x0 + x1) / 2.0;
        assert!((centre - 960.0).abs() <= 1.5, "centre {centre}");
        let (u0, v0, u1, v1) = bbox(&uhd.image, 0);
        let (w_hd, w_uhd) = (f64::from(x1 - x0), f64::from(u1 - u0));
        assert!((w_uhd - 2.0 * w_hd).abs() <= 3.0, "{w_hd} vs {w_uhd}");
        assert!((f64::from(v0) - 2.0 * f64::from(y0)).abs() <= 2.0);
        assert!((f64::from(v1) - 2.0 * f64::from(y1)).abs() <= 3.0);
    }

    #[test]
    fn tracking_is_added_after_every_character() {
        let text = "MEMBER";
        let mut fonts = FontCache::default();
        let plain = render(&one(text, style()), 1920, 1080, &mut fonts).unwrap();
        let tracked = render(
            &one(
                text,
                TextStyle {
                    tracking: 10.0,
                    ..style()
                },
            ),
            1920,
            1080,
            &mut fonts,
        )
        .unwrap();
        let w = |img: &RgbaImage| {
            let (x0, _, x1, _) = bbox(img, 0);
            f64::from(x1 - x0)
        };
        // Five gaps between six letters (the trailing one adds no ink).
        let grew = w(&tracked.image) - w(&plain.image);
        assert!((grew - 50.0).abs() <= 1.5, "grew {grew}");
    }

    #[test]
    fn outline_and_shadow_match_the_kdenlive_titles() {
        let mut fonts = FontCache::default();
        let plain = render(&one("I", style()), 1920, 1080, &mut fonts).unwrap();
        // A 2 px pen reaches 1 px outside the glyph.
        let outlined = render(
            &one(
                "I",
                TextStyle {
                    outline: Some((2.0, [0, 0, 0, 190])),
                    ..style()
                },
            ),
            1920,
            1080,
            &mut fonts,
        )
        .unwrap();
        let (a, _, b, _) = bbox(&plain.image, 0);
        let (c, _, d, _) = bbox(&outlined.image, 0);
        assert_eq!((a - c, d - b), (1, 1), "the outline is 1 px each side");
        assert!(ink(&outlined.image) > ink(&plain.image));

        // Shadow alone (the fill transparent): its ink sits offset by (3, 4)
        // at 1080 and (6, 8) at 4K.
        let shadow_only = |h: u32| {
            let s = TextStyle {
                colour: [255, 255, 255, 0],
                shadow: Some(Shadow {
                    offset: (3.0, 4.0),
                    blur: 0.0,
                    colour: [0, 0, 0, 0xc8],
                }),
                ..style()
            };
            render(&one("I", s), 1920 * h / 1080, h, &mut FontCache::default()).unwrap()
        };
        let p = render(&one("I", style()), 1920, 1080, &mut fonts).unwrap();
        let s = shadow_only(1080);
        let (px0, py0, ..) = bbox(&p.image, 0);
        let (sx0, sy0, ..) = bbox(&s.image, 0);
        assert_eq!((sx0 - px0, sy0 - py0), (3, 4));
        let p4 = render(&one("I", style()), 3840, 2160, &mut fonts).unwrap();
        let s4 = shadow_only(2160);
        let (px0, py0, ..) = bbox(&p4.image, 0);
        let (sx0, sy0, ..) = bbox(&s4.image, 0);
        assert_eq!((sx0 - px0, sy0 - py0), (6, 8));
        // The shadow's alpha is the colour's (#c8), not opaque.
        assert!(s.image.pixels().all(|q| q[3] <= 0xc8));
    }

    #[test]
    fn lines_stack_by_their_advances_and_styles() {
        let mut gold = style();
        gold.colour = [242, 193, 78, 255];
        let b = TextBlock {
            styles: vec![gold, style()],
            lines: vec![
                TextLine {
                    text: "THANK YOU".into(),
                    style: 0,
                    before: 0.0,
                    advance: 100.0,
                },
                TextLine {
                    text: "Name".into(),
                    style: 1,
                    before: 20.0,
                    advance: 66.0,
                },
            ],
            bottom: 30.0,
        };
        let r = render(&b, 1920, 1080, &mut FontCache::default()).unwrap();
        assert_eq!(r.image.height(), 216);
        // The gold heading is in the first 100 rows, the white name below 120.
        let row_colour = |y0: u32, y1: u32| {
            r.image
                .enumerate_pixels()
                .filter(|(_, y, p)| *y >= y0 && *y < y1 && p[3] == 255)
                .map(|(_, _, p)| (p[0], p[1], p[2]))
                .next()
        };
        assert_eq!(row_colour(0, 100), Some((242, 193, 78)));
        assert_eq!(row_colour(120, 186), Some((255, 255, 255)));
    }

    #[test]
    fn a_missing_font_skips_its_lines_with_a_warning() {
        let b = one(
            "x",
            TextStyle {
                font: FontSource::Family("No Such Font VODsmith".into()),
                ..style()
            },
        );
        let r = render(&b, 200, 1080, &mut FontCache::default()).unwrap();
        assert_eq!(r.warnings.len(), 1);
        assert_eq!(ink(&r.image), 0.0);
    }

    /// TikTok Sans (the outro's font) is one variable file: 700 must come
    /// out bolder than 400. Skipped where it is not installed.
    #[test]
    fn a_variable_font_follows_the_weight() {
        let tiktok = FontSource::Family("TikTok Sans".into());
        let mut fonts = FontCache::default();
        if fonts.get(&tiktok, 400).is_err() {
            eprintln!("skipping: TikTok Sans is not installed");
            return;
        }
        let at = |w: u16, fonts: &mut FontCache| {
            let s = TextStyle {
                font: tiktok.clone(),
                weight: w,
                ..style()
            };
            ink(&render(&one("Thank You", s), 1920, 1080, fonts)
                .unwrap()
                .image)
        };
        let (regular, bold) = (at(400, &mut fonts), at(700, &mut fonts));
        assert!(bold > regular * 1.2, "400: {regular}, 700: {bold}");
    }

    #[test]
    fn the_cache_names_by_content_and_ensure_redraws_a_missing_png() {
        use vodsmith_core::io::ProjectPaths;
        let dir = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(dir.path());
        let mut fonts = FontCache::default();
        let a = one("Thank You", style());
        let (pa, w) = cached_png(&paths, &a, 640, 360, &mut fonts).unwrap();
        assert!(w.is_empty() && pa.is_file());
        assert!(pa.starts_with(dir.path().join(".vodsmith/text")));
        // The same block is the same file; other text or size is another.
        assert_eq!(cached_path(&paths, &a, 640, 360), pa);
        assert_ne!(cached_path(&paths, &one("Thanks", style()), 640, 360), pa);
        assert_ne!(cached_path(&paths, &a, 1280, 720), pa);

        // A project whose text PNG was deleted gets it back.
        let mut p = vodsmith_core::testutil::project_with_assets();
        p.settings.width = 640;
        p.settings.height = 360;
        let mut c = p.clips.first().cloned().unwrap_or_else(|| {
            vodsmith_core::testutil::clip(
                1,
                vodsmith_core::testutil::V1,
                vodsmith_core::time::Ns(0),
                vodsmith_core::time::Ns(1),
            )
        });
        c.content = vodsmith_core::model::ClipContent::Image {
            image: pa.to_string_lossy().into_owned(),
            place: vodsmith_core::model::OverlayPlace {
                x: 0.0,
                y: 0.5,
                w: 1.0,
                opacity: 1.0,
            },
            keys: Vec::new(),
            text: Some(a.clone()),
            roll: None,
        };
        p.clips = vec![c];
        std::fs::remove_file(&pa).unwrap();
        assert!(ensure_text_images(&p).is_empty());
        assert!(pa.is_file(), "redrawn");
    }

    #[test]
    fn render_png_writes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t/thanks.png");
        let warnings = render_png(
            &one("Thank You", style()),
            640,
            1080,
            &mut FontCache::default(),
            &path,
        )
        .unwrap();
        assert!(warnings.is_empty());
        let img = image::open(&path).unwrap();
        assert_eq!((img.width(), img.height()), (640, 66));
        assert!(crate::library::no_temp_files(path.parent().unwrap()));
    }
}
