//! Native thumbnail renderer: composes the series'
//! [`ThumbLayout`] onto an RGBA canvas and exports `<name>_ep<NN>.jpg`
//! (at most 2 MB, the thumbnail quality loop) with a `.thumb.json` sidecar.
//!
//! Text uses `ab_glyph`: the largest size from full down to half at which the
//! text fits in `max_lines` wrapped lines; failing that, half size with the
//! last line cut with "…". The outline is the glyph
//! coverage dilated by the outline width, the shadow a blurred offset copy.
//! Every text slot is drawn on a layer the size of its rectangle, so nothing
//! can land outside the slot. A missing logo, image or font skips that slot
//! with a warning ([`Rendered::warnings`]); it never fails the render.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use ab_glyph::{Font, FontVec, PxScale, ScaleFont, point};
use image::imageops::{self, FilterType};
use image::{DynamicImage, RgbaImage};
use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::series::Series;
use vodsmith_core::thumblayout::{
    Align, AssetRef, EpisodeValues, FramePlacement, LINE_HEIGHT, REFERENCE_HEIGHT, Rgba, Slot,
    SlotKind, TextSlot, ThumbLayout,
};

use crate::error::{MediaError, Result};
use crate::framegrab::thumbnails_dir;
use crate::kra::{ExportedJpg, write_limited_jpg};
use crate::thumb::make::episode_stem;

/// Grey drawn in the frame slot when there is no frame.
const PLACEHOLDER: [u8; 4] = [90, 90, 96, 255];
/// The most a frame can be zoomed in.
const MAX_ZOOM: f64 = 8.0;

/// The episode's frame and where it sits in the `Frame` slot.
#[derive(Clone, Copy)]
pub struct FrameInput<'a> {
    pub image: &'a RgbaImage,
    pub placement: FramePlacement,
}

/// A rendered thumbnail and what was skipped.
#[derive(Clone, Debug)]
pub struct Rendered {
    pub image: RgbaImage,
    /// One line per skipped slot or asset.
    pub warnings: Vec<String>,
    /// Where each text slot's letters (with their outline, not the
    /// shadow) were drawn, by slot id: `[x, y, w, h]` in canvas pixels.
    /// The layout editor boxes text by these rather than by the slot.
    pub text_bounds: HashMap<String, [u32; 4]>,
}

// ----------------------------------------------------------------- helpers

/// `rel` joined under `dir`, refusing anything that leaves it.
pub(crate) fn safe_join(dir: &Path, rel: &str) -> Option<PathBuf> {
    let p = Path::new(rel);
    p.components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| dir.join(p))
}

/// Source-over of straight-alpha `src` (rgb + coverage `a` in 0..1) on `dst`.
pub(crate) fn over(dst: &mut image::Rgba<u8>, src: [u8; 3], a: f32) {
    if a <= 0.0 {
        return;
    }
    let a = a.min(1.0);
    let da = f32::from(dst[3]) / 255.0;
    let out_a = a + da * (1.0 - a);
    for i in 0..3 {
        let c = (f32::from(src[i]) * a + f32::from(dst[i]) * da * (1.0 - a)) / out_a;
        dst[i] = c.round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

fn scale_of(canvas_h: u32) -> f64 {
    f64::from(canvas_h) / REFERENCE_HEIGHT
}

// -------------------------------------------------------------------- text

pub(crate) struct Fonts<'a> {
    pub dir: &'a Path,
    pub loaded: HashMap<String, Option<FontVec>>,
}

/// The key of the fallback font in [`Fonts::loaded`] (not a path).
const FALLBACK: &str = "\0fallback";

impl<'a> Fonts<'a> {
    /// The slot's font; when it has none (an empty name) or its file is
    /// missing, the fallback font ([`fallback_font`]), so the text is still
    /// drawn (a number slot saved without a font showed nothing).
    pub fn get(
        &mut self,
        font: &AssetRef,
        series: &Series,
        warnings: &mut Vec<String>,
    ) -> Option<&FontVec> {
        let rel = font.relative_path(series)?;
        let named = !matches!(font, AssetRef::Font(n) if n.trim().is_empty());
        let dir = self.dir;
        if named {
            let own = self.loaded.entry(rel.clone()).or_insert_with(|| {
                let loaded = safe_join(dir, &rel)
                    .and_then(|p| std::fs::read(p).ok())
                    .and_then(|b| FontVec::try_from_vec(b).ok());
                if loaded.is_none() {
                    warnings.push(format!(
                        "font {rel} is missing or unreadable; using the default font"
                    ));
                }
                loaded
            });
            if own.is_some() {
                return self.loaded.get(&rel).and_then(Option::as_ref);
            }
        }
        self.loaded
            .entry(FALLBACK.to_string())
            .or_insert_with(|| {
                let f = fallback_font();
                if f.is_none() {
                    warnings.push("no default font found (fontconfig)".to_string());
                }
                f
            })
            .as_ref()
    }
}

/// The font of a text slot that names none: the user's default font
/// (Settings) in bold, else the system's bold sans, as fontconfig
/// matches them.
fn fallback_font() -> Option<FontVec> {
    let mut patterns = Vec::new();
    if let Some(family) = crate::library::default_font() {
        patterns.push(format!("{family}:bold"));
    }
    patterns.push("sans-serif:bold".to_string());
    patterns.into_iter().find_map(|pat| {
        let file = crate::fonts::match_file(&pat)?;
        FontVec::try_from_vec(std::fs::read(file).ok()?).ok()
    })
}

fn text_width(font: &FontVec, px: f32, s: &str) -> f32 {
    let f = font.as_scaled(PxScale::from(px));
    let mut w = 0.0;
    let mut prev = None;
    for ch in s.chars() {
        let id = f.glyph_id(ch);
        if let Some(p) = prev {
            w += f.kern(p, id);
        }
        w += f.h_advance(id);
        prev = Some(id);
    }
    w
}

/// `s` cut with "…" so it is at most `avail` wide.
fn ellipsize(font: &FontVec, px: f32, s: &str, avail: f32) -> String {
    if text_width(font, px, s) <= avail {
        return s.to_string();
    }
    let mut chars: Vec<char> = s.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let t: String = chars.iter().collect();
        let t = format!("{}…", t.trim_end());
        if text_width(font, px, &t) <= avail {
            return t;
        }
    }
    "…".to_string()
}

/// Greedy word wrap; a line may still be too wide when one word is.
fn wrap_words(font: &FontVec, px: f32, text: &str, avail: f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let trial = if cur.is_empty() {
            word.to_string()
        } else {
            format!("{cur} {word}")
        };
        if cur.is_empty() || text_width(font, px, &trial) <= avail {
            cur = trial;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur = word.to_string();
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// The size and lines the text is drawn with: the largest size in
/// `[0.5 * base_px, base_px]` (2 % steps) at which the text fits in
/// `max_lines` lines wrapped at word boundaries. When it does not fit even
/// at half size, it wraps at half size and the last line ends with "…"; a
/// single word wider than the slot is cut with "…".
fn fit(
    font: &FontVec,
    base_px: f32,
    text: &str,
    avail: f32,
    max_lines: usize,
) -> (f32, Vec<String>) {
    let max_lines = max_lines.max(1);
    let min_px = base_px * 0.5;
    let mut px = base_px;
    loop {
        let lines = wrap_words(font, px, text, avail);
        if lines.len() <= max_lines && lines.iter().all(|l| text_width(font, px, l) <= avail) {
            return (px, lines);
        }
        if px <= min_px {
            break;
        }
        px = (px * 0.98).max(min_px);
    }
    let mut lines = wrap_words(font, min_px, text, avail);
    if lines.len() > max_lines {
        let rest = lines.split_off(max_lines - 1).join(" ");
        lines.push(format!("{rest}…"));
    }
    let lines = lines
        .into_iter()
        .map(|l| ellipsize(font, min_px, &l, avail))
        .collect();
    (min_px, lines)
}

/// A coverage mask the size of a layer.
pub(crate) struct Mask {
    pub(crate) w: usize,
    pub(crate) h: usize,
    pub(crate) v: Vec<f32>,
}

impl Mask {
    pub(crate) fn new(w: u32, h: u32) -> Self {
        Mask {
            w: w as usize,
            h: h as usize,
            v: vec![0.0; (w * h) as usize],
        }
    }

    /// The smallest box holding every pixel that shows, `[x, y, w, h]`.
    pub(crate) fn bounds(&self) -> Option<[u32; 4]> {
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        for y in 0..self.h {
            for x in 0..self.w {
                if self.v[y * self.w + x] > 0.05 {
                    x0 = x0.min(x);
                    x1 = x1.max(x);
                    y0 = y0.min(y);
                    y1 = y1.max(y);
                }
            }
        }
        (x0 <= x1).then(|| {
            [
                x0 as u32,
                y0 as u32,
                (x1 - x0 + 1) as u32,
                (y1 - y0 + 1) as u32,
            ]
        })
    }

    pub(crate) fn dilate(&self, r: f32) -> Mask {
        let mut out = Mask {
            w: self.w,
            h: self.h,
            v: self.v.clone(),
        };
        let reach = (r + 0.5).ceil() as i32;
        let mut disc = Vec::new();
        for dy in -reach..=reach {
            for dx in -reach..=reach {
                let d = ((dx * dx + dy * dy) as f32).sqrt();
                let wgt = (r + 0.5 - d).clamp(0.0, 1.0);
                if wgt > 0.0 && (dx, dy) != (0, 0) {
                    disc.push((dx, dy, wgt));
                }
            }
        }
        let (w, h) = (self.w as i32, self.h as i32);
        let at = |x: i32, y: i32| -> f32 {
            if x < 0 || y < 0 || x >= w || y >= h {
                0.0
            } else {
                self.v[(y * w + x) as usize]
            }
        };
        for y in 0..h {
            for x in 0..w {
                let c = at(x, y);
                if c <= 0.0 {
                    continue;
                }
                // Interior pixels are covered by their neighbours' discs.
                if c >= 1.0
                    && at(x - 1, y) >= 1.0
                    && at(x + 1, y) >= 1.0
                    && at(x, y - 1) >= 1.0
                    && at(x, y + 1) >= 1.0
                {
                    continue;
                }
                for &(dx, dy, wgt) in &disc {
                    let (nx, ny) = (x + dx, y + dy);
                    if nx < 0 || ny < 0 || nx >= w || ny >= h {
                        continue;
                    }
                    let i = (ny * w + nx) as usize;
                    out.v[i] = out.v[i].max(c * wgt);
                }
            }
        }
        out
    }

    pub(crate) fn shifted(&self, dx: i32, dy: i32) -> Mask {
        let mut out = Mask {
            w: self.w,
            h: self.h,
            v: vec![0.0; self.v.len()],
        };
        for y in 0..self.h as i32 {
            for x in 0..self.w as i32 {
                let (sx, sy) = (x - dx, y - dy);
                if sx >= 0 && sy >= 0 && sx < self.w as i32 && sy < self.h as i32 {
                    out.v[y as usize * self.w + x as usize] =
                        self.v[sy as usize * self.w + sx as usize];
                }
            }
        }
        out
    }

    /// Three box blurs of radius `r` (close to a Gaussian).
    pub(crate) fn blurred(mut self, r: usize) -> Mask {
        if r == 0 {
            return self;
        }
        for _ in 0..3 {
            self.box_pass(r, true);
            self.box_pass(r, false);
        }
        self
    }

    fn box_pass(&mut self, r: usize, horizontal: bool) {
        let (len, lines) = if horizontal {
            (self.w, self.h)
        } else {
            (self.h, self.w)
        };
        let idx = |line: usize, i: usize| {
            if horizontal {
                line * self.w + i
            } else {
                i * self.w + line
            }
        };
        let norm = (2 * r + 1) as f32;
        let mut buf = vec![0.0f32; len];
        for line in 0..lines {
            let mut sum = 0.0;
            for i in 0..=r.min(len - 1) {
                sum += self.v[idx(line, i)];
            }
            for (i, b) in buf.iter_mut().enumerate() {
                *b = sum / norm;
                if i + r + 1 < len {
                    sum += self.v[idx(line, i + r + 1)];
                }
                if i >= r {
                    sum -= self.v[idx(line, i - r)];
                }
            }
            for (i, b) in buf.iter().enumerate() {
                let k = idx(line, i);
                self.v[k] = *b;
            }
        }
    }
}

pub(crate) fn paint(layer: &mut RgbaImage, mask: &Mask, colour: Rgba) {
    let ca = f32::from(colour[3]) / 255.0;
    for (i, &m) in mask.v.iter().enumerate() {
        if m > 0.0 {
            let (x, y) = ((i % mask.w) as u32, (i / mask.w) as u32);
            over(
                layer.get_pixel_mut(x, y),
                [colour[0], colour[1], colour[2]],
                m * ca,
            );
        }
    }
}

/// How a text slot is set: the fitted size, the wrapped lines and the
/// insets, shared by the JPG renderer and the `.kra` export so the
/// two agree.
pub(crate) struct TextFit {
    /// Fitted font size in canvas pixels.
    pub px: f32,
    pub lines: Vec<String>,
    /// Inset of the text from the slot's left and right edges.
    pub pad: f32,
    /// Width available to a line.
    pub avail: f32,
    /// Outline width in canvas pixels.
    pub outline_px: f32,
}

pub(crate) fn fit_text(
    font: &FontVec,
    t: &TextSlot,
    text: &str,
    w: u32,
    h: u32,
    canvas_h: u32,
) -> TextFit {
    let k = scale_of(canvas_h);
    let base_px = (t.size * k) as f32;
    let outline_px = (t.outline.0 * k).max(0.0) as f32;
    // Room inside the slot for the outline (and the shadow's reach).
    let pad = outline_px.ceil().max(1.0);
    let avail = (w as f32 - 2.0 * pad).max(1.0);
    let line_h = base_px.max(1.0) * LINE_HEIGHT as f32;
    let max_lines =
        (t.max_lines.max(1) as usize).min(((h as f32 / line_h).floor() as usize).max(1));
    let (px, lines) = fit(font, base_px, text, avail, max_lines);
    TextFit {
        px,
        lines,
        pad,
        avail,
        outline_px,
    }
}

/// Baseline of line `i` inside the slot, for text set at `px`.
pub(crate) fn baseline_y(font: &FontVec, px: f32, i: usize) -> f32 {
    let scaled = font.as_scaled(PxScale::from(px));
    let lh = px * LINE_HEIGHT as f32;
    i as f32 * lh + (lh + scaled.ascent() + scaled.descent()) / 2.0
}

/// Draws one text slot onto a transparent layer of `w` x `h` pixels.
/// Also returns the letters' bounds in the layer (`[x, y, w, h]`), outline
/// included.
fn text_layer(
    font: &FontVec,
    t: &TextSlot,
    text: &str,
    w: u32,
    h: u32,
    canvas_h: u32,
) -> (RgbaImage, Option<[u32; 4]>) {
    text_layer_inner(font, t, text, w, h, canvas_h, false)
}

/// [`text_layer`]; with `shadow_only` only the shadow is drawn (the `.kra`
/// export keeps outline and fill as editable text).
pub(crate) fn text_layer_parts(
    font: &FontVec,
    t: &TextSlot,
    text: &str,
    w: u32,
    h: u32,
    canvas_h: u32,
    shadow_only: bool,
) -> RgbaImage {
    text_layer_inner(font, t, text, w, h, canvas_h, shadow_only).0
}

fn text_layer_inner(
    font: &FontVec,
    t: &TextSlot,
    text: &str,
    w: u32,
    h: u32,
    canvas_h: u32,
    shadow_only: bool,
) -> (RgbaImage, Option<[u32; 4]>) {
    let k = scale_of(canvas_h);
    let shadow = t.shadow;
    let sh_off = shadow.map_or((0, 0), |s| {
        (
            (s.offset.0 * k).round() as i32,
            (s.offset.1 * k).round() as i32,
        )
    });
    let sh_blur = shadow.map_or(0, |s| (s.blur * k * 0.5).round().max(0.0) as usize);
    let TextFit {
        px,
        lines,
        pad,
        avail,
        outline_px,
    } = fit_text(font, t, text, w, h, canvas_h);

    let scaled = font.as_scaled(PxScale::from(px));
    let mut fill = Mask::new(w, h);
    for (i, line) in lines.iter().enumerate() {
        let lw = text_width(font, px, line);
        let x0 = match t.align {
            Align::Left => pad,
            Align::Center => pad + (avail - lw) / 2.0,
            Align::Right => pad + avail - lw,
        };
        let baseline = baseline_y(font, px, i);
        let mut x = x0;
        let mut prev = None;
        for ch in line.chars() {
            let id = scaled.glyph_id(ch);
            if let Some(p) = prev {
                x += scaled.kern(p, id);
            }
            let g = id.with_scale_and_position(PxScale::from(px), point(x, baseline));
            x += scaled.h_advance(id);
            prev = Some(id);
            if let Some(o) = font.outline_glyph(g) {
                let b = o.px_bounds();
                o.draw(|gx, gy, c| {
                    let (fx, fy) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                    if fx >= 0 && fy >= 0 && (fx as u32) < w && (fy as u32) < h {
                        let v = &mut fill.v[fy as usize * w as usize + fx as usize];
                        *v = v.max(c);
                    }
                });
            }
        }
    }

    let outline = (outline_px >= 0.5).then(|| fill.dilate(outline_px));
    let ink = outline.as_ref().unwrap_or(&fill).bounds();
    let mut layer = RgbaImage::new(w, h);
    if let Some(s) = shadow {
        let base = outline.as_ref().unwrap_or(&fill);
        paint(
            &mut layer,
            &base.shifted(sh_off.0, sh_off.1).blurred(sh_blur),
            s.colour,
        );
    }
    if shadow_only {
        return (layer, ink);
    }
    if let Some(o) = &outline {
        paint(&mut layer, o, t.outline.1);
    }
    paint(&mut layer, &fill, t.fill);
    (layer, ink)
}

// ---------------------------------------------------------------- the frame

pub(crate) fn place_frame(
    frame: &RgbaImage,
    placement: FramePlacement,
    w: u32,
    h: u32,
) -> RgbaImage {
    let (iw, ih) = (f64::from(frame.width()), f64::from(frame.height()));
    let cover = (f64::from(w) / iw).max(f64::from(h) / ih);
    let s = cover * placement.zoom.clamp(1.0, MAX_ZOOM);
    let ww = (f64::from(w) / s).min(iw);
    let wh = (f64::from(h) / s).min(ih);
    let px = placement.pan.0.clamp(-1.0, 1.0);
    let py = placement.pan.1.clamp(-1.0, 1.0);
    let x = ((iw - ww) / 2.0 * (1.0 + px)).clamp(0.0, iw - ww);
    let y = ((ih - wh) / 2.0 * (1.0 + py)).clamp(0.0, ih - wh);
    let crop = imageops::crop_imm(
        frame,
        x.round() as u32,
        y.round() as u32,
        (ww.round() as u32).clamp(1, frame.width()),
        (wh.round() as u32).clamp(1, frame.height()),
    )
    .to_image();
    imageops::resize(&crop, w, h, FilterType::Lanczos3)
}

pub(crate) fn draw_panel(
    canvas: &mut RgbaImage,
    rect: (i64, i64, u32, u32),
    colour: Rgba,
    opacity: f64,
    radius: f64,
) {
    let (x0, y0, w, h) = rect;
    let (hw, hh) = (f64::from(w) / 2.0, f64::from(h) / 2.0);
    let r = (radius * scale_of(canvas.height())).clamp(0.0, hw.min(hh));
    let alpha = (opacity.clamp(0.0, 1.0) * f64::from(colour[3]) / 255.0) as f32;
    for py in 0..i64::from(h) {
        for px in 0..i64::from(w) {
            let (cx, cy) = (x0 + px, y0 + py);
            if cx < 0
                || cy < 0
                || cx >= i64::from(canvas.width())
                || cy >= i64::from(canvas.height())
            {
                continue;
            }
            let qx = (px as f64 + 0.5 - hw).abs() - (hw - r);
            let qy = (py as f64 + 0.5 - hh).abs() - (hh - r);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let cov = (0.5 - d).clamp(0.0, 1.0) as f32;
            over(
                canvas.get_pixel_mut(cx as u32, cy as u32),
                [colour[0], colour[1], colour[2]],
                cov * alpha,
            );
        }
    }
}

// ------------------------------------------------------------------ render

/// Draws `layout` at `size` pixels (the editor preview passes a smaller one
/// than the export). `series` and `series_dir` locate logos, images and
/// fonts; `frame` fills the `Frame` slot (a grey block when `None`).
pub fn render_layout(
    layout: &ThumbLayout,
    series: &Series,
    series_dir: &Path,
    values: &EpisodeValues,
    frame: Option<FrameInput<'_>>,
    size: (u32, u32),
) -> Rendered {
    let size = (size.0.max(1), size.1.max(1));
    let mut canvas = RgbaImage::from_pixel(size.0, size.1, image::Rgba(layout.background));
    let mut warnings = Vec::new();
    let mut text_bounds = HashMap::new();
    let mut fonts = Fonts {
        dir: series_dir,
        loaded: HashMap::new(),
    };
    let inputs = SlotInputs {
        series,
        series_dir,
        values,
        frame,
    };
    for slot in layout.draw_order() {
        draw_slot(
            &mut canvas,
            slot,
            inputs,
            &mut fonts,
            &mut warnings,
            &mut text_bounds,
        );
    }
    for w in &warnings {
        tracing::warn!("thumbnail layout: {w}");
    }
    Rendered {
        image: canvas,
        warnings,
        text_bounds,
    }
}

/// What every slot of one render reads: the series and its folder (logos,
/// images, fonts), the episode's values and the frame for the `Frame` slot.
#[derive(Clone, Copy)]
struct SlotInputs<'a> {
    series: &'a Series,
    series_dir: &'a Path,
    values: &'a EpisodeValues,
    frame: Option<FrameInput<'a>>,
}

fn draw_slot(
    canvas: &mut RgbaImage,
    slot: &Slot,
    inputs: SlotInputs<'_>,
    fonts: &mut Fonts<'_>,
    warnings: &mut Vec<String>,
    text_bounds: &mut HashMap<String, [u32; 4]>,
) {
    let SlotInputs {
        series,
        series_dir,
        values,
        frame,
    } = inputs;
    let size = canvas.dimensions();
    match &slot.kind {
        SlotKind::Frame => {
            let (x, y, w, h) = slot.rect(size, None).to_px();
            if w == 0 || h == 0 {
                return;
            }
            let img = match frame {
                Some(f) => place_frame(f.image, f.placement, w, h),
                None => RgbaImage::from_pixel(w, h, image::Rgba(PLACEHOLDER)),
            };
            imageops::overlay(canvas, &img, x, y);
        }
        SlotKind::Image(asset) => {
            let Some(rel) = asset.relative_path(series) else {
                warnings.push(format!(
                    "slot {}: the {} is not set",
                    slot.id,
                    asset_label(asset)
                ));
                return;
            };
            let loaded = safe_join(series_dir, &rel)
                .ok_or_else(|| "path leaves the series folder".to_string())
                .and_then(|p| image::open(p).map_err(|e| e.to_string()));
            let img = match loaded {
                Ok(i) => i.to_rgba8(),
                Err(e) => {
                    warnings.push(format!("slot {}: {rel} cannot be read ({e})", slot.id));
                    return;
                }
            };
            let aspect = f64::from(img.width()) / f64::from(img.height().max(1));
            let (x, y, w, h) = slot.rect(size, Some(aspect)).to_px();
            if w == 0 || h == 0 {
                return;
            }
            let scaled = imageops::resize(&img, w, h, FilterType::Lanczos3);
            imageops::overlay(canvas, &scaled, x, y);
        }
        SlotKind::Panel {
            colour,
            opacity,
            radius,
        } => {
            draw_panel(
                canvas,
                slot.rect(size, None).to_px(),
                *colour,
                *opacity,
                *radius,
            );
        }
        SlotKind::Text(t) => {
            let text = t.expand(series, values);
            if text.trim().is_empty() {
                return;
            }
            let (x, y, w, h) = slot.rect(size, None).to_px();
            if w == 0 || h == 0 {
                return;
            }
            let Some(font) = fonts.get(&t.font, series, warnings) else {
                warnings.push(format!("slot {}: skipped, no font", slot.id));
                return;
            };
            let (layer, ink) = text_layer(font, t, &text, w, h, size.1);
            if let Some([ix, iy, iw, ih]) = ink {
                // The slot may start off the canvas (negative `x`, `y`).
                let bx = (x + i64::from(ix)).max(0) as u32;
                let by = (y + i64::from(iy)).max(0) as u32;
                text_bounds.insert(slot.id.clone(), [bx, by, iw, ih]);
            }
            imageops::overlay(canvas, &layer, x, y);
        }
    }
}

pub(crate) fn asset_label(a: &AssetRef) -> &'static str {
    match a {
        AssetRef::SeriesLogo => "series logo",
        AssetRef::GameLogo => "game logo",
        AssetRef::Image(_) => "image",
        AssetRef::Font(_) => "font",
    }
}

// ------------------------------------------------------------------ export

/// Per-episode choices, kept next to the JPG so a re-export is repeatable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThumbSidecar {
    /// The frame image.
    pub frame: PathBuf,
    pub placement: FramePlacement,
    /// Replaces `{ep_title}` for the thumbnail only.
    pub title_override: Option<String>,
}

/// `<project>/thumbnails/<name>_ep<NN>.thumb.json`
pub fn sidecar_path(paths: &ProjectPaths, name: &str, episode: u32) -> PathBuf {
    thumbnails_dir(paths).join(format!("{}.thumb.json", episode_stem(name, episode)))
}

/// `<project>/thumbnails/<name>_ep<NN>.jpg`, the thumbnail maker's name.
pub fn jpg_path(paths: &ProjectPaths, name: &str, episode: u32) -> PathBuf {
    thumbnails_dir(paths).join(format!("{}.jpg", episode_stem(name, episode)))
}

/// Reads a sidecar.
pub fn read_sidecar(path: &Path) -> Result<ThumbSidecar> {
    let bytes = std::fs::read(path).map_err(|e| MediaError::io(path, e))?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// What to export.
pub struct LayoutExport<'a> {
    pub paths: &'a ProjectPaths,
    /// The project name (file stem part).
    pub name: &'a str,
    pub series: &'a Series,
    pub series_dir: &'a Path,
    pub episode: u32,
    /// The episode's own title (`{ep_title}`).
    pub title: Option<&'a str>,
    /// Thumbnail-only replacement for the title.
    pub title_override: Option<&'a str>,
    /// The chosen frame image (JPG or PNG).
    pub frame: &'a Path,
    pub placement: FramePlacement,
}

/// The files written.
#[derive(Clone, Debug)]
pub struct ExportedLayout {
    pub jpg: ExportedJpg,
    pub sidecar: PathBuf,
    pub warnings: Vec<String>,
}

/// Renders the series' layout for the episode at the layout's size and
/// writes the JPG (at most 2 MB) and the sidecar. The series needs a
/// `thumbnail_layout`.
pub fn export_layout_jpg(req: &LayoutExport<'_>) -> Result<ExportedLayout> {
    // With the series logo the episode chose.
    let series = crate::logos::for_episode(req.series, req.paths);
    let req = &LayoutExport {
        series: &series,
        ..*req
    };
    let layout = req.series.thumbnail_layout.as_ref().ok_or_else(|| {
        MediaError::Invalid(format!("series {} has no thumbnail layout", req.series.id))
    })?;
    let frame = image::open(req.frame)
        .map_err(|e| MediaError::Invalid(format!("{}: {e}", req.frame.display())))?
        .to_rgba8();
    let title_override = req.title_override.map(str::trim).filter(|t| !t.is_empty());
    let values = EpisodeValues {
        episode: Some(req.episode),
        title: title_override.or(req.title).map(str::to_string),
    };
    let rendered = render_layout(
        layout,
        req.series,
        req.series_dir,
        &values,
        Some(FrameInput {
            image: &frame,
            placement: req.placement,
        }),
        layout.size,
    );
    let rgb = DynamicImage::ImageRgba8(rendered.image).to_rgb8();
    let mut jpg = write_limited_jpg(&rgb, &jpg_path(req.paths, req.name, req.episode))?;
    let mut warnings = rendered.warnings;
    warnings.extend(crate::thumb::make::copy_beside_video(
        req.paths,
        req.name,
        req.episode,
        &mut jpg,
    ));
    let sidecar = sidecar_path(req.paths, req.name, req.episode);
    let side = ThumbSidecar {
        frame: req.frame.to_path_buf(),
        placement: req.placement,
        title_override: title_override.map(str::to_string),
    };
    crate::library::write_atomic(&sidecar, &serde_json::to_vec_pretty(&side)?)?;
    Ok(ExportedLayout {
        jpg,
        sidecar,
        warnings,
    })
}

/// Renders each thumbnail candidate (`pngs`) through the series' layout:
/// the logo, episode number and title over the frame, written as
/// `<same name>-layout.jpg` beside it at the layout's size (and
/// `-layout.png` when that fits in 2 MB). Nothing without a
/// layout. Returns the JPGs and what was skipped.
pub fn layout_candidates(
    pngs: &[PathBuf],
    series: &Series,
    series_dir: &Path,
    values: &EpisodeValues,
) -> Result<(Vec<PathBuf>, Vec<String>)> {
    let Some(layout) = series.thumbnail_layout.as_ref() else {
        return Ok((Vec::new(), Vec::new()));
    };
    let mut out = Vec::new();
    let mut warnings = Vec::new();
    for png in pngs {
        let frame = match image::open(png) {
            Ok(i) => i.to_rgba8(),
            Err(e) => {
                warnings.push(format!("{}: {e}", png.display()));
                continue;
            }
        };
        let rendered = render_layout(
            layout,
            series,
            series_dir,
            values,
            Some(FrameInput {
                image: &frame,
                placement: FramePlacement::default(),
            }),
            layout.size,
        );
        for w in rendered.warnings {
            if !warnings.contains(&w) {
                warnings.push(w);
            }
        }
        let rgb = DynamicImage::ImageRgba8(rendered.image).to_rgb8();
        let stem = png.file_stem().unwrap_or_default().to_string_lossy();
        let jpg = png.with_file_name(format!("{stem}-layout.jpg"));
        write_limited_jpg(&rgb, &jpg)?;
        out.push(jpg);
    }
    Ok((out, warnings))
}

#[cfg(test)]
mod tests;
