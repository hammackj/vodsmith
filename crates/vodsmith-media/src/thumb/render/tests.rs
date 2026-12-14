use vodsmith_core::thumblayout::{Anchor, Preset, Shadow};

use super::*;

/// A bold system font copied into `<dir>/assets/fonts/test.ttf`; `None`
/// (skip the test) when fontconfig finds none.
fn font_fixture(dir: &Path) -> Option<AssetRef> {
    let out = std::process::Command::new("fc-match")
        .args(["-f", "%{file}", "sans-serif:bold"])
        .output()
        .ok()?;
    let src = PathBuf::from(String::from_utf8(out.stdout).ok()?);
    let bytes = std::fs::read(&src).ok()?;
    FontVec::try_from_vec(bytes.clone()).ok()?;
    let ext = src.extension()?.to_str()?.to_string();
    let name = format!("test.{ext}");
    std::fs::create_dir_all(dir.join("assets/fonts")).ok()?;
    std::fs::write(dir.join("assets/fonts").join(&name), bytes).ok()?;
    Some(AssetRef::Font(name))
}

fn solid_png(path: &Path, w: u32, h: u32, rgba: [u8; 4]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    RgbaImage::from_pixel(w, h, image::Rgba(rgba))
        .save_with_format(path, image::ImageFormat::Png)
        .unwrap();
}

fn series_with_logos(dir: &Path) -> Series {
    solid_png(&dir.join("logos/series.png"), 100, 50, [255, 0, 0, 255]);
    solid_png(&dir.join("logos/game.png"), 40, 40, [0, 255, 0, 255]);
    Series {
        id: "s".into(),
        name: "Series".into(),
        series_logo: Some("logos/series.png".into()),
        game_logo: Some("logos/game.png".into()),
        ..Series::default()
    }
}

fn text_slot(font: AssetRef) -> TextSlot {
    TextSlot {
        pattern: "{ep_title}".into(),
        font,
        size: 120.0,
        fill: [255, 255, 255, 255],
        outline: (0.0, [0, 0, 0, 255]),
        shadow: None,
        uppercase: false,
        max_lines: 2,
        align: Align::Left,
    }
}

fn layout_of(slots: Vec<Slot>) -> ThumbLayout {
    ThumbLayout {
        size: (1920, 1080),
        slots,
        background: [0, 0, 0, 255],
    }
}

fn slot(id: &str, kind: SlotKind, anchor: Anchor, offset: (f64, f64), width: f64) -> Slot {
    Slot {
        id: id.into(),
        kind,
        anchor,
        offset,
        width,
        height: None,
        z: 0,
        visible: true,
    }
}

fn title(t: &str) -> EpisodeValues {
    EpisodeValues {
        episode: Some(3),
        title: Some(t.into()),
    }
}

#[test]
fn logo_lands_in_its_rectangle() {
    let dir = tempfile::tempdir().unwrap();
    let series = series_with_logos(dir.path());
    let l = layout_of(vec![slot(
        "logo",
        SlotKind::Image(AssetRef::SeriesLogo),
        Anchor::TopLeft,
        (0.1, 0.1),
        0.25,
    )]);
    let r = render_layout(&l, &series, dir.path(), &title("x"), None, (640, 360));
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    // 0.25 * 640 = 160 wide, 80 high (aspect 2:1), at (64, 36).
    let px = |x, y| r.image.get_pixel(x, y).0;
    assert_eq!(px(64, 36), [255, 0, 0, 255]);
    assert_eq!(px(64 + 159, 36 + 79), [255, 0, 0, 255]);
    assert_eq!(px(63, 36), [0, 0, 0, 255]);
    assert_eq!(px(64, 35), [0, 0, 0, 255]);
    assert_eq!(px(64 + 160, 36), [0, 0, 0, 255]);
    assert_eq!(px(64, 36 + 80), [0, 0, 0, 255]);
}

#[test]
fn text_stays_inside_the_slot() {
    let dir = tempfile::tempdir().unwrap();
    let Some(font) = font_fixture(dir.path()) else {
        eprintln!("no system font, skipping");
        return;
    };
    let series = series_with_logos(dir.path());
    let mut t = text_slot(font);
    t.outline = (10.0, [0, 0, 255, 255]);
    t.shadow = Some(Shadow {
        offset: (12.0, 12.0),
        blur: 14.0,
        colour: [255, 0, 255, 255],
    });
    let s = slot("t", SlotKind::Text(t), Anchor::Center, (0.0, 0.0), 0.5);
    let l = layout_of(vec![s.clone()]);
    for text in [
        "Hi",
        "A fairly long title that has to shrink and wrap around",
        &"Long ".repeat(60),
    ] {
        let r = render_layout(&l, &series, dir.path(), &title(text), None, (1280, 720));
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
        let (x, y, w, h) = s.rect((1280, 720), None).to_px();
        let mut inside = 0;
        for (px, py, p) in r.image.enumerate_pixels() {
            let in_rect = i64::from(px) >= x
                && i64::from(px) < x + i64::from(w)
                && i64::from(py) >= y
                && i64::from(py) < y + i64::from(h);
            if in_rect {
                inside += usize::from(p.0 != [0, 0, 0, 255]);
            } else {
                assert_eq!(
                    p.0,
                    [0, 0, 0, 255],
                    "pixel {px},{py} outside the slot for {text:?}"
                );
            }
        }
        assert!(inside > 50, "no text drawn for {text:?}");
    }
}

#[test]
fn outline_colour_surrounds_the_fill() {
    let dir = tempfile::tempdir().unwrap();
    let Some(font) = font_fixture(dir.path()) else {
        return;
    };
    let series = series_with_logos(dir.path());
    let mut t = text_slot(font);
    t.outline = (8.0, [255, 0, 0, 255]);
    let l = layout_of(vec![slot(
        "t",
        SlotKind::Text(t),
        Anchor::Center,
        (0.0, 0.0),
        0.8,
    )]);
    let img = render_layout(&l, &series, dir.path(), &title("OOO"), None, (1280, 720)).image;
    let white = |p: &image::Rgba<u8>| p.0[..3] == [255, 255, 255];
    let red = |p: &image::Rgba<u8>| p.0[0] > 100 && p.0[1] < 60 && p.0[2] < 60;
    assert!(img.pixels().any(white));
    // Next to every white pixel that borders a non-white one, outline red
    // is within 4 px (the outline surrounds the glyph).
    let (w, h) = img.dimensions();
    let mut checked = 0;
    for y in 4..h - 4 {
        for x in 4..w - 4 {
            if white(img.get_pixel(x, y)) && !white(img.get_pixel(x - 1, y)) {
                let near =
                    (y - 4..=y + 4).any(|yy| (x - 4..=x + 4).any(|xx| red(img.get_pixel(xx, yy))));
                assert!(near, "no outline near {x},{y}");
                checked += 1;
            }
        }
    }
    assert!(checked > 10);
}

#[test]
fn text_fits_at_the_largest_size_then_ellipsizes() {
    let dir = tempfile::tempdir().unwrap();
    let Some(AssetRef::Font(name)) = font_fixture(dir.path()) else {
        return;
    };
    let font =
        FontVec::try_from_vec(std::fs::read(dir.path().join("assets/fonts").join(name)).unwrap())
            .unwrap();
    let base = 100.0;
    let w = |px: f32, s: &str| text_width(&font, px, s);
    let one = w(base, "Short");
    // Fits: unchanged.
    let (px, lines) = fit(&font, base, "Short", one + 5.0, 2);
    assert_eq!((px, lines.len()), (base, 1));
    // Slightly too wide for one line, one line only: shrinks, but not to half.
    let (px, lines) = fit(&font, base, "Short", one * 0.8, 1);
    assert!(px < base && px > base * 0.5, "{px}");
    assert_eq!(lines, vec!["Short"]);
    assert!(w(px, "Short") <= one * 0.8);
    // Fits on 2 lines at full size: full size, 2 lines (no shrinking).
    let text = "alpha beta gamma delta";
    let avail = w(base, "alpha beta").max(w(base, "gamma delta")) + 1.0;
    assert!(w(base, text) > avail);
    let (px, lines) = fit(&font, base, text, avail, 2);
    assert_eq!(px, base);
    assert_eq!(lines, vec!["alpha beta", "gamma delta"]);
    // Needs 3 lines at full size but only 2 allowed: shrinks, still 2 lines.
    let avail = w(base, "alpha beta") * 0.75;
    let (px, lines) = fit(&font, base, text, avail, 2);
    assert!(px < base && px >= base * 0.5, "{px}");
    assert_eq!(lines.len(), 2);
    assert!(lines.iter().all(|l| w(px, l) <= avail), "{lines:?}");
    // The size is the largest: 2 % bigger would not fit.
    let bigger = px / 0.98;
    if px > base * 0.5 {
        let l = wrap_words(&font, bigger, text, avail);
        assert!(l.len() > 2 || l.iter().any(|x| w(bigger, x) > avail));
    }
    // Too long even at half size: half size, last line ends with "…".
    let long = "the quick brown fox jumps over the lazy dog again and again and again";
    let avail = w(base * 0.5, "the quick brown") + 1.0;
    let (px, lines) = fit(&font, base, long, avail, 2);
    assert_eq!(px, base * 0.5);
    assert_eq!(lines.len(), 2);
    assert!(lines[1].ends_with('…'), "{lines:?}");
    assert!(lines.iter().all(|l| w(px, l) <= avail));
    // One line only.
    let (_, lines) = fit(&font, base, long, avail, 1);
    assert_eq!(lines.len(), 1);
    assert!(lines[0].ends_with('…'));
    // A single word wider than the slot at half size is cut.
    let (px, lines) = fit(
        &font,
        base,
        "Supercalifragilistic",
        w(base * 0.5, "Super"),
        2,
    );
    assert_eq!(px, base * 0.5);
    assert!(lines[0].ends_with('…') && w(px, &lines[0]) <= w(base * 0.5, "Super"));
}

#[test]
fn missing_assets_skip_the_slot_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let mut series = series_with_logos(dir.path());
    series.game_logo = Some("logos/gone.png".into());
    series.series_logo = None;
    let l = layout_of(vec![
        slot(
            "a",
            SlotKind::Image(AssetRef::SeriesLogo),
            Anchor::TopLeft,
            (0.0, 0.0),
            0.2,
        ),
        slot(
            "b",
            SlotKind::Image(AssetRef::GameLogo),
            Anchor::TopRight,
            (0.0, 0.0),
            0.2,
        ),
        slot(
            "c",
            SlotKind::Image(AssetRef::Image("nope.png".into())),
            Anchor::Center,
            (0.0, 0.0),
            0.2,
        ),
        slot(
            "d",
            SlotKind::Text(text_slot(AssetRef::Font("nope.ttf".into()))),
            Anchor::Center,
            (0.0, 0.0),
            0.5,
        ),
    ]);
    let r = render_layout(&l, &series, dir.path(), &title("Hello"), None, (320, 180));
    assert!(r.warnings.len() >= 4, "{:?}", r.warnings);
    // A missing font falls back to the default one: the text is still
    // drawn, with a warning naming the file.
    assert!(
        r.warnings.iter().any(|w| w.contains("nope.ttf")),
        "{:?}",
        r.warnings
    );
    for id in ["slot a", "slot b", "slot c"] {
        assert!(
            r.warnings.iter().any(|w| w.contains(id)),
            "{id}: {:?}",
            r.warnings
        );
    }
}

#[test]
fn frame_is_covered_and_panned() {
    let dir = tempfile::tempdir().unwrap();
    let series = series_with_logos(dir.path());
    // 400x100: left half red, right half blue.
    let mut frame = RgbaImage::new(400, 100);
    for (x, _, p) in frame.enumerate_pixels_mut() {
        *p = image::Rgba(if x < 200 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 255]
        });
    }
    let l = layout_of(vec![slot(
        "f",
        SlotKind::Frame,
        Anchor::Center,
        (0.0, 0.0),
        1.0,
    )]);
    let render = |p: FramePlacement| {
        render_layout(
            &l,
            &series,
            dir.path(),
            &title("x"),
            Some(FrameInput {
                image: &frame,
                placement: p,
            }),
            (320, 180),
        )
        .image
    };
    let centred = render(FramePlacement::default());
    // Covers the whole canvas (no background showing); the seam is centred.
    assert_eq!(centred.get_pixel(0, 0).0, [255, 0, 0, 255]);
    assert_eq!(centred.get_pixel(319, 179).0, [0, 0, 255, 255]);
    // Zoomed 2x and panned fully left: only red remains.
    let left = render(FramePlacement {
        zoom: 2.0,
        pan: (-1.0, 0.0),
    });
    assert!(left.pixels().filter(|p| p.0 == [255, 0, 0, 255]).count() > 160 * 180 / 2);
    assert_eq!(left.get_pixel(0, 0).0, [255, 0, 0, 255]);
}

#[test]
fn panel_is_translucent_and_rounded() {
    let dir = tempfile::tempdir().unwrap();
    let series = series_with_logos(dir.path());
    let mut p = slot(
        "p",
        SlotKind::Panel {
            colour: [255, 255, 255, 255],
            opacity: 0.5,
            radius: 60.0,
        },
        Anchor::Center,
        (0.0, 0.0),
        0.5,
    );
    p.height = Some(0.5);
    let r = render_layout(
        &layout_of(vec![p]),
        &series,
        dir.path(),
        &title("x"),
        None,
        (640, 360),
    );
    let mid = r.image.get_pixel(320, 180).0;
    assert!((i32::from(mid[0]) - 128).abs() <= 2, "{mid:?}");
    // The corner is cut away, the middle of an edge is not.
    assert_eq!(r.image.get_pixel(160, 90).0, [0, 0, 0, 255]);
    assert!(r.image.get_pixel(320, 91).0[0] > 100);
}

fn write_series(dir: &Path, s: &Series) {
    std::fs::write(
        crate::series::series_file(dir),
        serde_json::to_vec(s).unwrap(),
    )
    .unwrap();
}

#[test]
fn export_writes_jpg_and_sidecar_within_2mb() {
    let series_dir = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let Some(font) = font_fixture(series_dir.path()) else {
        return;
    };
    let mut series = series_with_logos(series_dir.path());
    series.thumbnail_layout = Some(Preset::CornerBadge.build(font));
    // A noisy 1920x1080 frame: hard to compress.
    let mut seed = 12345u32;
    let noise = RgbaImage::from_fn(1920, 1080, |_, _| {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let b = seed.to_be_bytes();
        image::Rgba([b[0], b[1], b[2], 255])
    });
    let frame_path = project.path().join("frame.png");
    noise.save(&frame_path).unwrap();
    let paths = ProjectPaths::new(project.path());
    let out = export_layout_jpg(&LayoutExport {
        paths: &paths,
        name: "Tanaan",
        series: &series,
        series_dir: series_dir.path(),
        episode: 7,
        title: Some("Orig"),
        title_override: Some("  Thumb title "),
        frame: &frame_path,
        placement: FramePlacement::default(),
    })
    .unwrap();
    assert_eq!(
        out.jpg.path,
        project.path().join("thumbnails/Tanaan_ep07.jpg")
    );
    assert_eq!((out.jpg.width, out.jpg.height), (1920, 1080));
    assert!(out.jpg.bytes <= 2_000_000, "{}", out.jpg.bytes);
    assert!(out.jpg.quality < 92, "noise should force a lower quality");
    assert_eq!(
        std::fs::metadata(&out.jpg.path).unwrap().len(),
        out.jpg.bytes
    );
    let side = read_sidecar(&out.sidecar).unwrap();
    assert_eq!(
        out.sidecar,
        project.path().join("thumbnails/Tanaan_ep07.thumb.json")
    );
    assert_eq!(side.frame, frame_path);
    assert_eq!(side.title_override.as_deref(), Some("Thumb title"));
}

#[test]
fn export_needs_a_layout() {
    let series_dir = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let frame = project.path().join("f.png");
    solid_png(&frame, 16, 9, [1, 2, 3, 255]);
    let series = Series::default();
    let paths = ProjectPaths::new(project.path());
    let err = export_layout_jpg(&LayoutExport {
        paths: &paths,
        name: "p",
        series: &series,
        series_dir: series_dir.path(),
        episode: 1,
        title: None,
        title_override: None,
        frame: &frame,
        placement: FramePlacement::default(),
    });
    assert!(err.is_err());
}

#[test]
fn used_by_reports_the_layout() {
    use crate::series_assets::{AssetKind, used_by};
    let dir = tempfile::tempdir().unwrap();
    let s = Series {
        thumbnail_layout: Some(Preset::Clean.build(AssetRef::Font("f.ttf".into()))),
        ..Series::default()
    };
    write_series(dir.path(), &s);
    assert_eq!(
        used_by(dir.path(), AssetKind::Font, "f.ttf"),
        vec!["the thumbnail layout"]
    );
    assert!(used_by(dir.path(), AssetKind::Font, "other.ttf").is_empty());
    assert!(used_by(dir.path(), AssetKind::Image, "f.ttf").is_empty());
}

/// Renders every preset at both sizes into `$VODSMITH_THUMB_PNG_DIR`, for a
/// human to look at. Skipped when the variable is not set.
#[test]
fn render_presets_for_review() {
    let Some(out) = std::env::var_os("VODSMITH_THUMB_PNG_DIR").map(PathBuf::from) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let Some(font) = font_fixture(dir.path()) else {
        return;
    };
    let mut series = series_with_logos(dir.path());
    series.game = Some("eq".into());
    let frame = RgbaImage::from_fn(1920, 1080, |x, y| {
        image::Rgba([(x * 255 / 1919) as u8, (y * 255 / 1079) as u8, 120, 255])
    });
    std::fs::create_dir_all(&out).unwrap();
    for p in Preset::ALL {
        let layout = p.build(font.clone());
        for (w, h) in [(1920, 1080), (1280, 720)] {
            let r = render_layout(
                &layout,
                &series,
                dir.path(),
                &title("The Crypt of Dalnir and a very long name"),
                Some(FrameInput {
                    image: &frame,
                    placement: FramePlacement::default(),
                }),
                (w, h),
            );
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            let name = format!("{:?}_{w}x{h}.png", p).to_lowercase();
            r.image.save(out.join(name)).unwrap();
        }
    }
}

/// Every candidate through the series' layout, as a JPG beside it.
#[test]
fn candidates_get_a_layout_version_beside_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut series = series_with_logos(dir.path());
    let pngs = vec![dir.path().join("t/01-first-00h00m00s.png")];
    solid_png(&pngs[0], 320, 180, [0, 0, 255, 255]);
    let (jpgs, _) = layout_candidates(&pngs, &series, dir.path(), &title("x")).unwrap();
    assert!(jpgs.is_empty(), "no layout, nothing");
    series.thumbnail_layout = Some(layout_of(vec![
        slot("frame", SlotKind::Frame, Anchor::TopLeft, (0.0, 0.0), 1.0),
        slot(
            "logo",
            SlotKind::Image(AssetRef::SeriesLogo),
            Anchor::TopLeft,
            (0.0, 0.0),
            0.25,
        ),
    ]));
    let (jpgs, warnings) = layout_candidates(&pngs, &series, dir.path(), &title("x")).unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(jpgs, [dir.path().join("t/01-first-00h00m00s-layout.jpg")]);
    // A flat picture compresses well: the PNG fits and sits beside it.
    assert!(dir.path().join("t/01-first-00h00m00s-layout.png").is_file());
    assert!(pngs[0].is_file(), "the frame itself is kept");
    let img = image::open(&jpgs[0]).unwrap().to_rgb8();
    assert_eq!(img.dimensions(), (1920, 1080));
    let px = |x, y| img.get_pixel(x, y).0;
    assert!(px(20, 20)[0] > 200, "the logo: {:?}", px(20, 20));
    assert!(px(1500, 900)[2] > 200, "the frame: {:?}", px(1500, 900));
}

#[test]
fn a_text_slot_without_a_font_is_drawn_in_the_default_font() {
    let dir = tempfile::tempdir().unwrap();
    if font_fixture(dir.path()).is_none() {
        eprintln!("no system font, skipping");
        return;
    }
    let series = series_with_logos(dir.path());
    let s = slot(
        "t",
        SlotKind::Text(text_slot(AssetRef::Font(String::new()))),
        Anchor::Center,
        (0.0, 0.0),
        0.5,
    );
    let l = layout_of(vec![s.clone()]);
    let r = render_layout(&l, &series, dir.path(), &title("12"), None, (1280, 720));
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let blank = render_layout(&l, &series, dir.path(), &title(" "), None, (1280, 720));
    let drawn = r
        .image
        .pixels()
        .zip(blank.image.pixels())
        .filter(|(a, b)| a != b)
        .count();
    assert!(drawn > 100, "the text is drawn: {drawn} pixels");
}

/// The renderer reports where a text slot's letters landed: inside the
/// slot, narrower than it for a short word, and covering every lit pixel.
#[test]
fn text_bounds_hug_the_letters() {
    let dir = tempfile::tempdir().unwrap();
    let Some(font) = font_fixture(dir.path()) else {
        return;
    };
    let series = series_with_logos(dir.path());
    let mut t = text_slot(font);
    t.outline = (6.0, [0, 0, 255, 255]);
    t.shadow = None;
    let s = slot("t", SlotKind::Text(t), Anchor::Center, (0.0, 0.0), 0.8);
    let l = layout_of(vec![s.clone()]);
    let size = (1280, 720);
    let r = render_layout(&l, &series, dir.path(), &title("Hi"), None, size);
    let [bx, by, bw, bh] = r.text_bounds["t"];
    let (sx, sy, sw, sh) = s.rect(size, None).to_px();
    assert!(
        i64::from(bx) >= sx && i64::from(by) >= sy,
        "inside the slot"
    );
    assert!(
        bw < sw / 3 && bh <= sh,
        "{bw}x{bh} hugs \"Hi\" in a {sw}x{sh} slot"
    );
    for (x, y, p) in r.image.enumerate_pixels() {
        if p.0 != [0, 0, 0, 255] {
            assert!(
                x >= bx && x < bx + bw && y >= by && y < by + bh,
                "lit pixel ({x}, {y}) outside {:?}",
                [bx, by, bw, bh]
            );
        }
    }
}
