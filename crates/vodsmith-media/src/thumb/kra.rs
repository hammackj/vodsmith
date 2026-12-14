//! Layered `.kra` export of the series thumbnail layout.
//!
//! Rust prepares every pixel layer in the job's scratch folder with the same
//! geometry and text fitting as the JPG renderer ([`crate::thumb::render`]),
//! and an embedded `kritarunner` script assembles the document. Bottom to
//! top, in the layout's draw order:
//! - `Background`: the layout's background colour;
//! - the frame slot: a paint layer named `<frame>.jpg` (so
//!   [`crate::kra::insertion_point`] finds it), placed per the sidecar;
//! - image slots and panels: paint layers named after the slot id;
//! - text slots: `<id> shadow`, a paint layer baked by Rust (only when the
//!   slot has a shadow), then a vector layer `<id>` with one SVG `<text>`
//!   (font family, fitted size, fill, stroke), so the text stays editable.
//!   The episode number slot therefore is a vector layer whose only text is
//!   the number, which [`crate::kra::svg_number`] looks for.
//!
//! Text only shows in the right font when Krita can see it: a series font
//! that fontconfig does not know produces a warning (nothing is installed).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use ab_glyph::FontVec;
use image::RgbaImage;
use image::imageops;
use serde_json::json;
use vodsmith_core::thumblayout::{Align, EpisodeValues, Rgba, SlotKind, TextSlot};

use crate::error::{MediaError, Result};
use crate::framegrab::thumbnails_dir;
use crate::kra::{kritarunner, layer_name_for, run_script};
use crate::thumb::make::episode_stem;
use crate::thumb::render::{
    Fonts, LayoutExport, TextFit, asset_label, baseline_y, draw_panel, fit_text, place_frame,
    safe_join, text_layer_parts,
};

/// The script `kritarunner` runs; embedded so the binary does not depend on
/// the repository.
pub const LAYOUT_SCRIPT: &str = include_str!("../../assets/krita/vodsmith_layout.py");
const MODULE: &str = "vodsmith_layout";

/// `<project>/thumbnails/<name>_ep<NN>.kra`, next to the JPG.
pub fn kra_path(paths: &vodsmith_core::io::ProjectPaths, name: &str, episode: u32) -> PathBuf {
    thumbnails_dir(paths).join(format!("{}.kra", episode_stem(name, episode)))
}

/// The exported document.
#[derive(Clone, Debug)]
pub struct ExportedKra {
    pub path: PathBuf,
    /// Layer names, bottom to top (the first is `Background`).
    pub layers: Vec<String>,
    /// Skipped slots, fonts Krita cannot see.
    pub warnings: Vec<String>,
}

fn invalid(msg: impl Into<String>) -> MediaError {
    MediaError::Invalid(msg.into())
}

enum Spec {
    Paint { name: String, raw: PathBuf },
    Vector { name: String, svg: String },
}

fn bgra(img: &RgbaImage) -> Vec<u8> {
    let mut px = img.as_raw().clone();
    for p in px.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    px
}

fn hex(c: Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Family name, and whether the face is bold or italic, from the font file.
fn family_of(bytes: &[u8]) -> Option<(String, bool, bool)> {
    use read_fonts::TableProvider;
    use read_fonts::tables::os2::SelectionFlags;
    let font = read_fonts::FontRef::from_index(bytes, 0).ok()?;
    let family = crate::series_assets::font_name(&font, &[read_fonts::types::NameId::FAMILY_NAME])
        .or_else(|| crate::series_assets::font_names(bytes).map(|(f, _)| f))?;
    let sel = font
        .os2()
        .map(|t| t.fs_selection())
        .unwrap_or(SelectionFlags::empty());
    Some((
        family,
        sel.contains(SelectionFlags::BOLD),
        sel.contains(SelectionFlags::ITALIC),
    ))
}

/// The SVG of one text slot: one `<text>` element, lines as `<tspan>`s, in
/// canvas pixels (the document is 72 dpi and the SVG is in points).
fn text_svg(
    font: &FontVec,
    family: &(String, bool, bool),
    t: &TextSlot,
    fit: &TextFit,
    rect: (i64, i64),
    canvas: (u32, u32),
) -> String {
    let (anchor, x_local) = match t.align {
        Align::Left => ("start", fit.pad),
        Align::Center => ("middle", fit.pad + fit.avail / 2.0),
        Align::Right => ("end", fit.pad + fit.avail),
    };
    let x = rect.0 as f32 + x_local;
    let mut attrs = format!(
        "fill=\"{}\" fill-opacity=\"{:.3}\" text-anchor=\"{anchor}\"",
        hex(t.fill),
        f32::from(t.fill[3]) / 255.0
    );
    if fit.outline_px >= 0.5 {
        attrs += &format!(
            " stroke=\"{}\" stroke-opacity=\"{:.3}\" stroke-width=\"{:.2}\" \
             stroke-linejoin=\"round\" paint-order=\"stroke\"",
            hex(t.outline.1),
            f32::from(t.outline.1[3]) / 255.0,
            fit.outline_px * 2.0
        );
    }
    let style = format!(
        "font-family: {};font-size: {:.2};font-weight: {};font-style: {};white-space: pre",
        esc(&family.0),
        fit.px,
        if family.1 { 700 } else { 400 },
        if family.2 { "italic" } else { "normal" }
    );
    let body = if let [only] = fit.lines.as_slice() {
        let y = rect.1 as f32 + baseline_y(font, fit.px, 0);
        attrs += &format!(" x=\"{x:.2}\" y=\"{y:.2}\"");
        esc(only)
    } else {
        fit.lines
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let y = rect.1 as f32 + baseline_y(font, fit.px, i);
                format!("<tspan x=\"{x:.2}\" y=\"{y:.2}\">{}</tspan>", esc(l))
            })
            .collect()
    };
    format!(
        "<?xml version=\"1.0\" standalone=\"no\"?>\n\
         <svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}pt\" height=\"{h}pt\" \
         viewBox=\"0 0 {w} {h}\">\n<text {attrs} style=\"{style}\">{body}</text>\n</svg>\n",
        w = canvas.0,
        h = canvas.1
    )
}

/// Builds the layered `.kra` of the series' layout for the episode, next to
/// the JPG ([`kra_path`]), using the same inputs as
/// [`crate::thumb::render::export_layout_jpg`] (the frame and its placement).
/// `work` is a scratch folder for the layer files, the script and Krita's
/// own config; nothing is written to the final path unless Krita succeeded.
pub fn export_layout_kra(
    req: &LayoutExport<'_>,
    work: &Path,
    cancel: Option<&AtomicBool>,
) -> Result<ExportedKra> {
    // With the series logo the episode chose.
    let series = crate::logos::for_episode(req.series, req.paths);
    let req = &LayoutExport {
        series: &series,
        ..*req
    };
    let layout = req
        .series
        .thumbnail_layout
        .as_ref()
        .ok_or_else(|| invalid(format!("series {} has no thumbnail layout", req.series.id)))?;
    if kritarunner().is_none() {
        return Err(invalid(
            "kritarunner (part of Krita) was not found on PATH; install Krita or set \
             VODSMITH_KRITARUNNER to the kritarunner binary",
        ));
    }
    let frame = image::open(req.frame)
        .map_err(|e| invalid(format!("{}: {e}", req.frame.display())))?
        .to_rgba8();
    let title_override = req.title_override.map(str::trim).filter(|t| !t.is_empty());
    let values = EpisodeValues {
        episode: Some(req.episode),
        title: title_override.or(req.title).map(str::to_string),
    };
    let size = layout.size;
    let layers_dir = work.join("layers");
    std::fs::create_dir_all(&layers_dir).map_err(|e| MediaError::io(&layers_dir, e))?;

    let mut warnings = Vec::new();
    let mut specs: Vec<Spec> = Vec::new();
    let mut fonts = Fonts {
        dir: req.series_dir,
        loaded: Default::default(),
    };
    let mut families: Option<Option<Vec<String>>> = None;
    let mut count = 0usize;
    let mut paint = |name: String, img: &RgbaImage, specs: &mut Vec<Spec>| -> Result<()> {
        count += 1;
        let raw = layers_dir.join(format!("{count:02}.bgra"));
        std::fs::write(&raw, bgra(img)).map_err(|e| MediaError::io(&raw, e))?;
        specs.push(Spec::Paint { name, raw });
        Ok(())
    };

    for slot in layout.draw_order() {
        match &slot.kind {
            SlotKind::Frame => {
                let (x, y, w, h) = slot.rect(size, None).to_px();
                if w == 0 || h == 0 {
                    continue;
                }
                let mut canvas = RgbaImage::new(size.0, size.1);
                imageops::overlay(&mut canvas, &place_frame(&frame, req.placement, w, h), x, y);
                paint(layer_name_for(req.frame), &canvas, &mut specs)?;
            }
            SlotKind::Image(asset) => {
                let Some(rel) = asset.relative_path(req.series) else {
                    warnings.push(format!(
                        "slot {}: the {} is not set",
                        slot.id,
                        asset_label(asset)
                    ));
                    continue;
                };
                let loaded = safe_join(req.series_dir, &rel)
                    .ok_or_else(|| "path leaves the series folder".to_string())
                    .and_then(|p| image::open(p).map_err(|e| e.to_string()));
                let img = match loaded {
                    Ok(i) => i.to_rgba8(),
                    Err(e) => {
                        warnings.push(format!("slot {}: {rel} cannot be read ({e})", slot.id));
                        continue;
                    }
                };
                let aspect = f64::from(img.width()) / f64::from(img.height().max(1));
                let (x, y, w, h) = slot.rect(size, Some(aspect)).to_px();
                if w == 0 || h == 0 {
                    continue;
                }
                let scaled = imageops::resize(&img, w, h, imageops::FilterType::Lanczos3);
                let mut canvas = RgbaImage::new(size.0, size.1);
                imageops::overlay(&mut canvas, &scaled, x, y);
                paint(slot.id.clone(), &canvas, &mut specs)?;
            }
            SlotKind::Panel {
                colour,
                opacity,
                radius,
            } => {
                let mut canvas = RgbaImage::new(size.0, size.1);
                draw_panel(
                    &mut canvas,
                    slot.rect(size, None).to_px(),
                    *colour,
                    *opacity,
                    *radius,
                );
                paint(slot.id.clone(), &canvas, &mut specs)?;
            }
            SlotKind::Text(t) => {
                let text = t.expand(req.series, &values);
                if text.trim().is_empty() {
                    continue;
                }
                let (x, y, w, h) = slot.rect(size, None).to_px();
                if w == 0 || h == 0 {
                    continue;
                }
                let Some(font) = fonts.get(&t.font, req.series, &mut warnings) else {
                    warnings.push(format!("slot {}: skipped, no font", slot.id));
                    continue;
                };
                let fit = fit_text(font, t, &text, w, h, size.1);
                if t.shadow.is_some() {
                    let layer = text_layer_parts(font, t, &text, w, h, size.1, true);
                    let mut canvas = RgbaImage::new(size.0, size.1);
                    imageops::overlay(&mut canvas, &layer, x, y);
                    paint(format!("{} shadow", slot.id), &canvas, &mut specs)?;
                }
                let bytes = t
                    .font
                    .relative_path(req.series)
                    .and_then(|rel| safe_join(req.series_dir, &rel))
                    .and_then(|p| std::fs::read(p).ok());
                let Some(family) = bytes.as_deref().and_then(family_of) else {
                    warnings.push(format!("slot {}: the font has no family name", slot.id));
                    continue;
                };
                let known = families.get_or_insert_with(crate::fonts::installed_families);
                match known {
                    Some(list) if !list.contains(&family.0.to_lowercase()) => {
                        warnings.push(format!(
                            "slot {}: font \"{}\" is not installed, so Krita shows the text \
                             in a fallback font until it is",
                            slot.id, family.0
                        ))
                    }
                    None => warnings.push("fc-list is missing; cannot check the fonts".into()),
                    _ => {}
                }
                specs.push(Spec::Vector {
                    name: slot.id.clone(),
                    svg: text_svg(font, &family, t, &fit, (x, y), size),
                });
            }
        }
    }

    let stem = episode_stem(req.name, req.episode);
    let out = work.join(format!("{stem}.kra"));
    let _ = std::fs::remove_file(&out);
    let layer_json: Vec<_> = specs
        .iter()
        .map(|s| match s {
            Spec::Paint { name, raw } => json!({"kind": "paint", "name": name, "raw": raw}),
            Spec::Vector { name, svg } => json!({"kind": "vector", "name": name, "svg": svg}),
        })
        .collect();
    let job = json!({
        "output": out,
        "name": stem,
        "width": size.0,
        "height": size.1,
        "background": layout.background,
        "layers": layer_json,
    });
    run_script(MODULE, LAYOUT_SCRIPT, job, work, cancel)?;
    if !out.is_file() {
        return Err(invalid(format!("Krita did not write {}", out.display())));
    }
    let bytes = std::fs::read(&out).map_err(|e| MediaError::io(&out, e))?;
    let path = kra_path(req.paths, req.name, req.episode);
    crate::library::write_atomic(&path, &bytes)?;
    let mut layers = vec!["Background".to_string()];
    layers.extend(specs.iter().map(|s| match s {
        Spec::Paint { name, .. } | Spec::Vector { name, .. } => name.clone(),
    }));

    Ok(ExportedKra {
        path,
        layers,
        warnings,
    })
}

#[cfg(test)]
mod tests;
