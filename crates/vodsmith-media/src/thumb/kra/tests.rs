use vodsmith_core::io::ProjectPaths;
use vodsmith_core::series::Series;
use vodsmith_core::thumblayout::{AssetRef, FramePlacement, Preset, ThumbLayout};

use super::*;
use crate::kra;

/// A bold system font copied into `<dir>/assets/fonts/`; `None` (skip) when
/// fontconfig finds none.
fn font_fixture(dir: &Path) -> Option<AssetRef> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}", "sans-serif:bold"])
        .output()
        .ok()?;
    let src = PathBuf::from(String::from_utf8(out.stdout).ok()?);
    let bytes = std::fs::read(&src).ok()?;
    FontVec::try_from_vec(bytes.clone()).ok()?;
    let name = format!("test.{}", src.extension()?.to_str()?);
    std::fs::create_dir_all(dir.join("assets/fonts")).ok()?;
    std::fs::write(dir.join("assets/fonts").join(&name), bytes).ok()?;
    Some(AssetRef::Font(name))
}

fn solid(path: &Path, w: u32, h: u32, rgba: [u8; 4]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    RgbaImage::from_pixel(w, h, image::Rgba(rgba))
        .save(path)
        .unwrap();
}

#[test]
fn svg_of_the_number_slot_is_found_as_the_number() {
    let dir = tempfile::tempdir().unwrap();
    let Some(font) = font_fixture(dir.path()) else {
        return;
    };
    let layout = Preset::CornerBadge.build(font.clone());
    let slot = layout.slots.iter().find(|s| s.id == "number").unwrap();
    let SlotKind::Text(t) = &slot.kind else {
        panic!()
    };
    let bytes = std::fs::read(
        dir.path()
            .join(font.relative_path(&Series::default()).unwrap()),
    )
    .unwrap();
    let family = family_of(&bytes).unwrap();
    let fv = FontVec::try_from_vec(bytes).unwrap();
    let (x, y, w, h) = slot.rect(layout.size, None).to_px();
    let fit = fit_text(&fv, t, "12", w, h, layout.size.1);
    let svg = text_svg(&fv, &family, t, &fit, (x, y), layout.size);
    assert_eq!(kra::svg_number(&svg), Some(12));
    assert!(svg.contains("stroke-width"));
    assert!(svg.contains("text-anchor=\"end\""));
}

#[test]
fn multi_line_titles_become_tspans_of_one_text() {
    let dir = tempfile::tempdir().unwrap();
    let Some(font) = font_fixture(dir.path()) else {
        return;
    };
    let layout = Preset::BigTitle.build(font.clone());
    let slot = layout.slots.iter().find(|s| s.id == "title").unwrap();
    let SlotKind::Text(t) = &slot.kind else {
        panic!()
    };
    let bytes = std::fs::read(
        dir.path()
            .join(font.relative_path(&Series::default()).unwrap()),
    )
    .unwrap();
    let family = family_of(&bytes).unwrap();
    let fv = FontVec::try_from_vec(bytes).unwrap();
    let (x, y, w, h) = slot.rect(layout.size, None).to_px();
    let text = "A LONG TITLE THAT NEEDS TWO LINES BECAUSE IT IS LONG & LOUD";
    let fit = fit_text(&fv, t, text, w, h, layout.size.1);
    let svg = text_svg(&fv, &family, t, &fit, (x, y), layout.size);
    assert_eq!(svg.matches("<text ").count(), 1);
    assert!(svg.matches("<tspan").count() >= 2, "{svg}");
    assert!(svg.contains("&amp;"));
    assert_eq!(kra::svg_number(&svg), None);
}

/// Runs the real `kritarunner` (headless, own XDG dirs); skipped when it is
/// not installed.
#[test]
fn corner_badge_exports_a_template_krita_accepts() {
    if kritarunner().is_none() {
        eprintln!("kritarunner not installed, skipping");
        return;
    }
    let series_dir = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let Some(font) = font_fixture(series_dir.path()) else {
        eprintln!("no system font, skipping");
        return;
    };
    solid(
        &series_dir.path().join("logos/series.png"),
        100,
        50,
        [255, 0, 0, 255],
    );
    solid(
        &series_dir.path().join("logos/game.png"),
        40,
        40,
        [0, 255, 0, 255],
    );
    let mut layout: ThumbLayout = Preset::CornerBadge.build(font);
    layout.size = (1280, 720);
    let series = Series {
        id: "s".into(),
        name: "Series".into(),
        series_logo: Some("logos/series.png".into()),
        game_logo: Some("logos/game.png".into()),
        thumbnail_layout: Some(layout),
        ..Series::default()
    };
    let frame = project.path().join("EQ000099.png");
    solid(&frame, 640, 360, [30, 90, 160, 255]);
    let paths = ProjectPaths::new(project.path());
    let out = export_layout_kra(
        &LayoutExport {
            paths: &paths,
            name: "Series",
            series: &series,
            series_dir: series_dir.path(),
            episode: 3,
            title: Some("Title"),
            title_override: None,
            frame: &frame,
            placement: FramePlacement::default(),
        },
        work.path(),
        None,
    )
    .unwrap();
    assert_eq!(out.path, project.path().join("thumbnails/Series_ep03.kra"));

    let insp = kra::inspect(&out.path).unwrap();
    assert_eq!((insp.doc.width, insp.doc.height), (1280, 720));
    // Top first: number text, its shadow, game logo, series logo, frame, background.
    let top_first: Vec<&str> = insp.doc.layers.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(
        top_first,
        [
            "number",
            "number shadow",
            "game_logo",
            "series_logo",
            "EQ000099.jpg",
            "Background"
        ]
    );
    let bottom_first: Vec<&str> = out.layers.iter().map(String::as_str).collect();
    assert_eq!(
        bottom_first,
        top_first.iter().rev().copied().collect::<Vec<_>>()
    );
    assert_eq!(insp.doc.layers[0].nodetype, "shapelayer");
    assert_eq!(insp.doc.layers[4].nodetype, "paintlayer");
    // The thumbnail maker can use it as a template.
    assert_eq!(kra::insertion_point(&insp.doc), Some(4));
    let n = insp.number.expect("a number layer");
    assert_eq!((n.layer_name.as_str(), n.number), ("number", 3));
    // Krita saved a flattened picture of the right size.
    let png = kra::merged_image(&out.path).unwrap();
    let merged = image::load_from_memory(&png).unwrap().to_rgba8();
    assert_eq!(merged.dimensions(), (1280, 720));
    assert_eq!(merged.get_pixel(640, 500).0[..3], [30, 90, 160]);

    // Scratch holds Krita's own config; nothing escaped to the project.
    assert!(work.path().join("krita-home/config").is_dir());
    if let Ok(dir) = std::env::var("VODSMITH_P12005_OUT") {
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(&out.path, dir.join("Series_ep03.kra")).unwrap();
        std::fs::write(dir.join("Series_ep03_flattened.png"), &png).unwrap();
        eprintln!("warnings: {:?}", out.warnings);
    }
}
