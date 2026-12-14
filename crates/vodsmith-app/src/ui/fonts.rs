//! Bundled fonts (Inter, JetBrains Mono; both SIL OFL, licenses in
//! `assets/fonts/`).

use egui::{FontData, FontDefinitions, FontFamily};
use std::sync::Arc;

const INTER_REGULAR: &[u8] = include_bytes!("../../assets/fonts/Inter-Regular.ttf");
const INTER_SEMIBOLD: &[u8] = include_bytes!("../../assets/fonts/Inter-SemiBold.ttf");
const MONO_REGULAR: &[u8] = include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf");

/// Family name for the 600 weight (headings, primary buttons).
pub const SEMIBOLD: &str = "inter-semibold";

pub fn semibold() -> FontFamily {
    FontFamily::Name(SEMIBOLD.into())
}

/// Installs the fonts. Inter is the proportional default; the egui built-ins
/// stay behind as fallback for glyphs the bundled fonts lack.
pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    for (name, bytes) in [
        ("inter", INTER_REGULAR),
        (SEMIBOLD, INTER_SEMIBOLD),
        ("jetbrains-mono", MONO_REGULAR),
    ] {
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    }
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "inter".to_owned());
    fonts
        .families
        .entry(FontFamily::Monospace)
        .or_default()
        .insert(0, "jetbrains-mono".to_owned());
    let mut semi = vec![SEMIBOLD.to_owned()];
    semi.extend(
        fonts
            .families
            .get(&FontFamily::Proportional)
            .cloned()
            .unwrap_or_default(),
    );
    fonts.families.insert(semibold(), semi);
    ctx.set_fonts(fonts);
}

/// Makes the bundled Inter SemiBold known to Pango so titles render in it
/// (the engine draws them with `vodsmith_engine::timeline::TITLE_FONT`). The
/// font is written once to the cache directory because fontconfig reads
/// files. Failure is not fatal: Pango falls back to its default sans font.
/// Call before any timeline is built.
pub fn register_title_font() {
    let Some(cache) = vodsmith_media::dirs::cache_dir() else {
        return;
    };
    let dir = cache.join("fonts");
    let file = dir.join("Inter-SemiBold.ttf");
    let current = std::fs::metadata(&file).is_ok_and(|m| m.len() == INTER_SEMIBOLD.len() as u64);
    // Atomically: test processes sharing a cache may write it at once.
    if !current && let Err(e) = vodsmith_media::library::write_atomic(&file, INTER_SEMIBOLD) {
        tracing::warn!("could not write {}: {e}", file.display());
        return;
    }
    if !vodsmith_engine::register_font_file(&file) {
        tracing::warn!("fontconfig rejected {}", file.display());
    }
}
