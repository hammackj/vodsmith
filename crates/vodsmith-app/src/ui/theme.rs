//! Design tokens and the egui `Style` built from them. No other
//! module uses literal colors.

use egui::{Color32, CornerRadius, FontId, Margin, Stroke, TextStyle, Visuals, vec2};

use super::fonts;

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const BG: Color32 = rgb(0x0E1014);
pub const SURFACE: Color32 = rgb(0x161920);
pub const SURFACE_2: Color32 = rgb(0x1C2029);
pub const SURFACE_3: Color32 = rgb(0x262B35);
pub const HEADER: Color32 = rgb(0x12151B);
pub const BORDER: Color32 = rgb(0x2A303C);
pub const TEXT: Color32 = rgb(0xE7E9EE);
pub const TEXT_MUTED: Color32 = rgb(0xA3ABB9);
pub const ACCENT: Color32 = rgb(0x5B9DFF);
pub const PLAYHEAD: Color32 = rgb(0xFF9A4A);
pub const CLIP_VIDEO_FILL: Color32 = rgb(0x2B4C8C);
pub const CLIP_VIDEO_BORDER: Color32 = rgb(0x5B9DFF);
pub const WAVE_MIC: Color32 = rgb(0x2FB5A3);
pub const WAVE_GAME: Color32 = rgb(0x9C7BFF);
pub const WAVE_MUSIC: Color32 = rgb(0xE5739F);
pub const WAVE_OTHER: Color32 = rgb(0xE2A93B);
pub const WAVE_MIX: Color32 = rgb(0x8E97A8);
pub const EV_FIGHT: Color32 = rgb(0xFF9A4A);
pub const EV_LEVEL: Color32 = rgb(0xE8C547);
pub const EV_LOOT: Color32 = rgb(0x4FD18B);
/// Warnings that do not block (always paired with text saying why).
pub const WARN: Color32 = WAVE_OTHER;
pub const EV_DEATH: Color32 = rgb(0xF25C6B);
/// Translucent accent for range selection overlays.
pub const ACCENT_TINT: Color32 = Color32::from_rgba_unmultiplied_const(0x5B, 0x9D, 0xFF, 40);
const fn mix_u8(x: u8, y: u8, t: u8) -> u8 {
    ((x as u16 * (255 - t as u16) + y as u16 * t as u16) / 255) as u8
}
/// Linear blend of `a` toward `b`; `t` = 0 gives `a`, 255 gives `b`.
pub const fn mix(a: Color32, b: Color32, t: u8) -> Color32 {
    Color32::from_rgb(
        mix_u8(a.r(), b.r(), t),
        mix_u8(a.g(), b.g(), t),
        mix_u8(a.b(), b.b(), t),
    )
}
// Clip fills for audio and overlay lanes: the lane color over the surface.
pub const CLIP_MIC_FILL: Color32 = mix(SURFACE, WAVE_MIC, 90);
pub const CLIP_GAME_FILL: Color32 = mix(SURFACE, WAVE_GAME, 90);
pub const CLIP_MUSIC_FILL: Color32 = mix(SURFACE, WAVE_MUSIC, 80);
pub const CLIP_OTHER_FILL_AMBER: Color32 = mix(SURFACE, WAVE_OTHER, 80);
/// The edge of an audio clip: a neutral grey, so the clip's bounds read
/// apart from its waveform (which keeps the role colour).
pub const CLIP_AUDIO_EDGE: Color32 = mix(SURFACE, TEXT, 110);
/// Mix and unassigned audio: muted neutral.
pub const CLIP_OTHER_FILL: Color32 = SURFACE_3;
/// Text on accent-filled (primary) buttons.
pub const ON_ACCENT: Color32 = BG;

// Spacing scale (px).
pub const SP_4: f32 = 4.0;
pub const SP_6: f32 = 6.0;
pub const SP_8: f32 = 8.0;
pub const SP_10: f32 = 10.0;
pub const SP_12: f32 = 12.0;
pub const SP_16: f32 = 16.0;

// Radii (px).
pub const R_SMALL: u8 = 6;
pub const R_BUTTON: u8 = 8;
pub const R_PREVIEW: u8 = 10;
pub const R_CLIP: u8 = 4;

// Sizes (px).
pub const TOP_BAR_H: f32 = 48.0;
pub const LEFT_W: f32 = 260.0;
pub const RIGHT_W: f32 = 340.0;
pub const BUTTON_H: f32 = 32.0;
pub const BUTTON_H_PRIMARY: f32 = 36.0;

pub const BASE_PX: f32 = 13.0;
pub const LABEL_PX: f32 = 11.0;

/// Text style for 11 px uppercase section headers.
pub fn label_style() -> TextStyle {
    TextStyle::Name("Label".into())
}

/// Text style for 600-weight headings.
pub fn heading_style() -> TextStyle {
    TextStyle::Name("Heading600".into())
}

/// Monospace (tabular) font for timecodes and numbers.
pub fn mono() -> FontId {
    FontId::monospace(BASE_PX)
}

fn radius(r: u8) -> CornerRadius {
    CornerRadius::same(r)
}

pub fn visuals() -> Visuals {
    let mut v = Visuals::dark();
    v.override_text_color = None;
    v.panel_fill = SURFACE;
    v.window_fill = SURFACE_2;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.window_corner_radius = radius(R_PREVIEW);
    v.menu_corner_radius = radius(R_BUTTON);
    v.extreme_bg_color = BG;
    v.faint_bg_color = SURFACE_2;
    v.code_bg_color = SURFACE_2;
    v.hyperlink_color = ACCENT;
    v.warn_fg_color = EV_LEVEL;
    v.error_fg_color = EV_DEATH;
    v.selection.bg_fill = CLIP_VIDEO_FILL;
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.window_shadow = egui::Shadow::NONE;
    v.popup_shadow = egui::Shadow::NONE;
    v.striped = false;

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.weak_bg_fill = SURFACE;
    w.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    w.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    w.noninteractive.corner_radius = radius(R_SMALL);

    w.inactive.bg_fill = SURFACE_2;
    w.inactive.weak_bg_fill = SURFACE_2;
    w.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    w.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    w.inactive.corner_radius = radius(R_BUTTON);

    w.hovered.bg_fill = SURFACE_3;
    w.hovered.weak_bg_fill = SURFACE_3;
    w.hovered.bg_stroke = Stroke::new(1.0, BORDER);
    w.hovered.fg_stroke = Stroke::new(1.0, TEXT);
    w.hovered.corner_radius = radius(R_BUTTON);
    w.hovered.expansion = 0.0;

    w.active.bg_fill = SURFACE_3;
    w.active.weak_bg_fill = SURFACE_3;
    w.active.bg_stroke = Stroke::new(1.0, ACCENT);
    w.active.fg_stroke = Stroke::new(1.0, TEXT);
    w.active.corner_radius = radius(R_BUTTON);
    w.active.expansion = 0.0;

    w.open.bg_fill = SURFACE_3;
    w.open.weak_bg_fill = SURFACE_3;
    w.open.bg_stroke = Stroke::new(1.0, BORDER);
    w.open.fg_stroke = Stroke::new(1.0, TEXT);
    w.open.corner_radius = radius(R_BUTTON);
    v
}

/// Installs fonts, text styles, spacing and visuals on the context.
pub fn apply(ctx: &egui::Context) {
    fonts::install(ctx);
    // Ctrl+= / Ctrl+- / Ctrl+0 zoom the timeline, not the whole UI.
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
    ctx.all_styles_mut(|style| {
        style.visuals = visuals();
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(LABEL_PX)),
            (TextStyle::Body, FontId::proportional(BASE_PX)),
            (TextStyle::Button, FontId::proportional(BASE_PX)),
            (TextStyle::Monospace, mono()),
            (TextStyle::Heading, FontId::new(16.0, fonts::semibold())),
            (label_style(), FontId::proportional(LABEL_PX)),
            (heading_style(), FontId::new(BASE_PX, fonts::semibold())),
        ]
        .into();
        let sp = &mut style.spacing;
        sp.item_spacing = vec2(SP_8, SP_6);
        sp.button_padding = vec2(SP_12, SP_6);
        sp.window_margin = Margin::same(SP_12 as i8);
        sp.menu_margin = Margin::same(SP_6 as i8);
        sp.interact_size = vec2(36.0, BUTTON_H);
        sp.indent = SP_16;
    });
}

#[cfg(test)]
/// WCAG relative luminance of an sRGB color.
pub fn luminance(c: Color32) -> f64 {
    let lin = |u: u8| {
        let s = f64::from(u) / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

#[cfg(test)]
/// WCAG contrast ratio between two colors (1.0 to 21.0).
pub fn contrast(a: Color32, b: Color32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_known_values() {
        assert!((contrast(Color32::BLACK, Color32::WHITE) - 21.0).abs() < 1e-9);
        assert!((contrast(Color32::WHITE, Color32::WHITE) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn text_muted_passes_aa_on_surfaces() {
        for (name, bg) in [
            ("bg", BG),
            ("surface", SURFACE),
            ("surface-2", SURFACE_2),
            ("surface-3", SURFACE_3),
            ("header", HEADER),
        ] {
            let ratio = contrast(TEXT_MUTED, bg);
            assert!(ratio >= 4.5, "text-muted on {name} is {ratio:.2}:1");
        }
    }

    #[test]
    fn wave_colors_are_visible_and_distinct() {
        let waves = [
            ("mic", WAVE_MIC, CLIP_MIC_FILL),
            ("game", WAVE_GAME, CLIP_GAME_FILL),
            ("music", WAVE_MUSIC, CLIP_MUSIC_FILL),
            ("other", WAVE_OTHER, CLIP_OTHER_FILL_AMBER),
            ("mix", WAVE_MIX, CLIP_OTHER_FILL),
        ];
        for (name, c, fill) in waves {
            let ratio = contrast(c, fill);
            assert!(ratio >= 3.0, "{name} wave on its clip is {ratio:.2}:1");
        }
        for (i, a) in waves.iter().enumerate() {
            for b in &waves[i + 1..] {
                let d = |x: u8, y: u8| (i32::from(x) - i32::from(y)).abs();
                let dist = d(a.1.r(), b.1.r()) + d(a.1.g(), b.1.g()) + d(a.1.b(), b.1.b());
                assert!(dist >= 90, "{} and {} are too alike ({dist})", a.0, b.0);
            }
        }
    }

    #[test]
    fn text_passes_aa_on_surfaces() {
        for bg in [BG, SURFACE, SURFACE_2, SURFACE_3, HEADER] {
            assert!(contrast(TEXT, bg) >= 4.5);
        }
    }
}
