//! Series and game logos.
//!
//! A logo is copied into the series folder as `logos/series.<ext>` or
//! `logos/game.<ext>` so the folder stays self-contained when it is moved,
//! and the file name is recorded in `series.vodsmith.json`. Files are checked
//! by decoding them (PNG, JPEG or WebP, judged by content, not by name).
//!
//! SVG is refused: rendering it needs `resvg` (usvg, tiny-skia, fontdb), which
//! is not in the dependency tree and is not cheap to add. The message tells
//! the user to export a PNG instead.

use std::path::{Path, PathBuf};

use image::ImageFormat;
use vodsmith_core::series::Series;

use crate::error::{MediaError, Result};
use crate::library::write_atomic;
use crate::series::SeriesList;

/// Subfolder of the series folder that holds the logos.
pub const LOGOS_DIR: &str = "logos";
/// Largest logo file accepted.
const MAX_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LogoKind {
    Series,
    Game,
}

impl LogoKind {
    /// File stem (`logos/<stem>.<ext>`) and the word used in messages.
    pub fn stem(self) -> &'static str {
        match self {
            LogoKind::Series => "series",
            LogoKind::Game => "game",
        }
    }

    pub fn parse(s: &str) -> Option<LogoKind> {
        match s {
            "series" => Some(LogoKind::Series),
            "game" => Some(LogoKind::Game),
            _ => None,
        }
    }

    /// The recorded file name of this logo.
    pub fn of(self, s: &Series) -> Option<&str> {
        match self {
            LogoKind::Series => s.series_logo.as_deref(),
            LogoKind::Game => s.game_logo.as_deref(),
        }
    }

    fn set(self, s: &mut Series, value: Option<String>) {
        match self {
            LogoKind::Series => s.series_logo = value,
            LogoKind::Game => s.game_logo = value,
        }
    }
}

fn invalid(msg: impl Into<String>) -> MediaError {
    MediaError::Invalid(msg.into())
}

/// Which image format the bytes are, if it is one logos may use.
fn check_format(path: &Path, bytes: &[u8]) -> Result<(ImageFormat, &'static str)> {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_lowercase();
    let svg_name = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"));
    // A raster signature wins: PNGs can embed SVG text in their metadata
    // (C2PA content credentials carry an SVG icon).
    let raster = matches!(
        image::guess_format(bytes),
        Ok(ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP)
    );
    if svg_name || (!raster && head.contains("<svg")) {
        return Err(invalid(format!(
            "{} is an SVG; SVG logos are not supported, export it as a PNG first",
            path.display()
        )));
    }
    match image::guess_format(bytes) {
        Ok(ImageFormat::Png) => Ok((ImageFormat::Png, "png")),
        Ok(ImageFormat::Jpeg) => Ok((ImageFormat::Jpeg, "jpg")),
        Ok(ImageFormat::WebP) => Ok((ImageFormat::WebP, "webp")),
        _ => Err(invalid(format!(
            "{} is not a PNG, JPG or WebP image",
            path.display()
        ))),
    }
}

/// A real PNG whose first chunk after the header holds SVG text, like the
/// C2PA content credentials AI image tools embed (they carry an SVG icon).
#[cfg(test)]
pub(crate) fn png_with_embedded_svg(path: &Path) {
    fn crc32(data: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &b in data {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        30,
        20,
        image::Rgba([20, 160, 220, 255]),
    ))
    .write_to(&mut std::io::Cursor::new(&mut png), ImageFormat::Png)
    .unwrap();
    let text = b"icon\0image/svg+xml <svg width=\"716\" height=\"716\"></svg>";
    let mut chunk = Vec::new();
    chunk.extend_from_slice(&(text.len() as u32).to_be_bytes());
    let mut body = b"tEXt".to_vec();
    body.extend_from_slice(text);
    chunk.extend_from_slice(&body);
    chunk.extend_from_slice(&crc32(&body).to_be_bytes());
    // Signature (8) + IHDR chunk (25).
    png.splice(33..33, chunk);
    std::fs::write(path, png).unwrap();
}

/// Attaches `src` as the series' logo of this kind: validates it by decoding,
/// copies it into `<series>/logos/` (atomically, replacing a previous logo of
/// any extension) and records the name. Returns the recorded name
/// (`logos/series.png`). The source may be deleted afterwards.
pub fn attach(list: &mut SeriesList, id: &str, kind: LogoKind, src: &Path) -> Result<String> {
    let dir = list
        .dir_of(id)
        .ok_or_else(|| invalid(format!("no series {id:?}")))?
        .to_owned();
    let (bytes, ext) = read_logo(src)?;
    let name = format!("{LOGOS_DIR}/{}.{ext}", kind.stem());
    write_atomic(&dir.join(&name), &bytes)?;
    list.edit(id, |s| kind.set(s, Some(name.clone())))?;
    remove_files(&dir, kind, Some(ext));
    Ok(name)
}

/// The bytes of a logo file and the extension to store it under, after
/// checking its size and decoding it.
fn read_logo(src: &Path) -> Result<(Vec<u8>, &'static str)> {
    let len = std::fs::metadata(src)
        .map_err(|e| MediaError::io(src, e))?
        .len();
    if len > MAX_BYTES {
        return Err(invalid(format!(
            "{} is too large for a logo",
            src.display()
        )));
    }
    let bytes = std::fs::read(src).map_err(|e| MediaError::io(src, e))?;
    let (format, ext) = check_format(src, &bytes)?;
    image::load_from_memory_with_format(&bytes, format)
        .map_err(|e| invalid(format!("{} cannot be decoded: {e}", src.display())))?;
    Ok((bytes, ext))
}

/// Adds `src` as another series logo (`logos/series-<n>.<ext>`, the first
/// free `n` from 2), so episodes can alternate between them. Returns its
/// number: logo 1 is the series logo, so the first added is 2.
pub fn add_alt(list: &mut SeriesList, id: &str, src: &Path) -> Result<u32> {
    let dir = list
        .dir_of(id)
        .ok_or_else(|| invalid(format!("no series {id:?}")))?
        .to_owned();
    let (bytes, ext) = read_logo(src)?;
    let taken = |n: u32| {
        std::fs::read_dir(dir.join(LOGOS_DIR))
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                e.path()
                    .file_stem()
                    .is_some_and(|s| s == format!("series-{n}").as_str())
            })
    };
    let n = (2..).find(|n| !taken(*n)).expect("a free number");
    let name = format!("{LOGOS_DIR}/series-{n}.{ext}");
    write_atomic(&dir.join(&name), &bytes)?;
    list.edit(id, |s| s.series_logo_alts.push(name.clone()))?;
    Ok(list
        .get(id)
        .map_or(2, |s| s.series_logo_alts.len() as u32 + 1))
}

/// Removes series logo `number` (2 or more: logo 1 is cleared with
/// [`clear`]), its file and record. The logos after it move up one.
pub fn remove_alt(list: &mut SeriesList, id: &str, number: u32) -> Result<()> {
    let dir = list
        .dir_of(id)
        .ok_or_else(|| invalid(format!("no series {id:?}")))?
        .to_owned();
    let alts = list
        .get(id)
        .map(|s| s.series_logo_alts.clone())
        .unwrap_or_default();
    let Some(name) = number
        .checked_sub(2)
        .and_then(|i| alts.get(i as usize))
        .cloned()
    else {
        return Err(invalid(format!(
            "series {id:?} has no logo {number} (it has {}; logo 1 is cleared with clear)",
            alts.len() + 1
        )));
    };
    list.edit(id, |s| s.series_logo_alts.retain(|a| *a != name))?;
    let _ = std::fs::remove_file(dir.join(&name));
    Ok(())
}

/// Removes the logo of this kind (file and record). Returns whether there was
/// one.
pub fn clear(list: &mut SeriesList, id: &str, kind: LogoKind) -> Result<bool> {
    let dir = list
        .dir_of(id)
        .ok_or_else(|| invalid(format!("no series {id:?}")))?
        .to_owned();
    let had = list.get(id).and_then(|s| kind.of(s)).is_some();
    if had {
        list.edit(id, |s| kind.set(s, None))?;
    }
    remove_files(&dir, kind, None);
    Ok(had)
}

/// Deletes `logos/<stem>.*` except the one with extension `keep`.
fn remove_files(series_dir: &Path, kind: LogoKind, keep: Option<&str>) {
    let Ok(rd) = std::fs::read_dir(series_dir.join(LOGOS_DIR)) else {
        return;
    };
    for e in rd.filter_map(|e| e.ok()) {
        let p = e.path();
        let same_stem = p.file_stem().is_some_and(|s| s == kind.stem());
        let ext = p.extension().and_then(|e| e.to_str());
        if same_stem && ext != keep {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// One logo change request, as the CLI, API and MCP take it: clear some
/// logos, then attach new ones. At least one part must be given. Returns the
/// updated series.
pub fn apply(
    list: &mut SeriesList,
    id: &str,
    series_logo: Option<&Path>,
    game_logo: Option<&Path>,
    clear_kinds: &[LogoKind],
) -> Result<Series> {
    if series_logo.is_none() && game_logo.is_none() && clear_kinds.is_empty() {
        return Err(invalid(
            "give a series logo, a game logo or something to clear",
        ));
    }
    if list.get(id).is_none() {
        return Err(invalid(format!("no series {id:?}")));
    }
    // Check both files before changing anything.
    for (src, _) in [(series_logo, LogoKind::Series), (game_logo, LogoKind::Game)] {
        if let Some(src) = src {
            let bytes = std::fs::read(src).map_err(|e| MediaError::io(src, e))?;
            let (fmt, _) = check_format(src, &bytes)?;
            image::load_from_memory_with_format(&bytes, fmt)
                .map_err(|e| invalid(format!("{} cannot be decoded: {e}", src.display())))?;
        }
    }
    for k in clear_kinds {
        clear(list, id, *k)?;
    }
    if let Some(p) = series_logo {
        attach(list, id, LogoKind::Series, p)?;
    }
    if let Some(p) = game_logo {
        attach(list, id, LogoKind::Game, p)?;
    }
    Ok(list.get(id).expect("checked above").clone())
}

/// The series as the episode in `paths` uses it: with the series logo it
/// chose (`VideoMetadata::series_logo`). An unreadable project uses logo 1.
pub fn for_episode(series: &Series, paths: &vodsmith_core::io::ProjectPaths) -> Series {
    let choice = vodsmith_core::io::load(paths)
        .ok()
        .and_then(|p| p.metadata.series_logo);
    series.with_series_logo(choice)
}

/// The logo file of a series, when one is recorded and still exists.
pub fn path(list: &SeriesList, id: &str, kind: LogoKind) -> Option<PathBuf> {
    let name = kind.of(list.get(id)?)?;
    let p = list.dir_of(id)?.join(name);
    p.is_file().then_some(p)
}

/// The game logo another series (not `except`) already has for `game`
/// (compared ignoring case).
pub fn game_logo_for(list: &SeriesList, game: &str, except: &str) -> Option<PathBuf> {
    let game = game.trim();
    if game.is_empty() {
        return None;
    }
    list.series
        .iter()
        .filter(|s| s.id != except)
        .filter(|s| {
            s.game
                .as_deref()
                .is_some_and(|g| g.eq_ignore_ascii_case(game))
        })
        .find_map(|s| path(list, &s.id, LogoKind::Game))
}

/// For a new series without a game logo: copies the game logo another series
/// of the same game has. Returns the recorded name, or `None` when nothing
/// applied.
pub fn inherit_game_logo(list: &mut SeriesList, id: &str) -> Result<Option<String>> {
    let Some(s) = list.get(id) else {
        return Ok(None);
    };
    if s.game_logo.is_some() {
        return Ok(None);
    }
    let Some(game) = s.game.clone() else {
        return Ok(None);
    };
    match game_logo_for(list, &game, id) {
        Some(src) => attach(list, id, LogoKind::Game, &src).map(Some),
        None => Ok(None),
    }
}

/// A decoded logo for display.
#[derive(Clone, Debug)]
pub struct LogoImage {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// Decodes the logo at `path`, scaled down to fit `max_px` on its longer side.
pub fn load_preview(path: &Path, max_px: u32) -> Result<LogoImage> {
    let img = image::open(path)
        .map_err(|e| invalid(format!("{} cannot be decoded: {e}", path.display())))?;
    let img = if img.width() > max_px || img.height() > max_px {
        img.thumbnail(max_px, max_px)
    } else {
        img
    };
    let rgba = img.to_rgba8();
    Ok(LogoImage {
        width: rgba.width() as usize,
        height: rgba.height() as usize,
        rgba: rgba.into_raw(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    fn list() -> (tempfile::TempDir, SeriesList) {
        let t = tempfile::tempdir().unwrap();
        let mut l = SeriesList::load_from(&t.path().join("lib")).unwrap();
        for (id, game) in [("a", Some("eq")), ("b", Some("EQ")), ("c", None)] {
            l.add(Series {
                id: id.into(),
                name: id.to_uppercase(),
                game: game.map(String::from),
                ..Default::default()
            })
            .unwrap();
        }
        (t, l)
    }

    fn make(dir: &Path, name: &str, fmt: ImageFormat) -> PathBuf {
        let img = image::DynamicImage::ImageRgba8(RgbaImage::from_pixel(
            40,
            20,
            Rgba([200, 30, 30, 255]),
        ));
        let img = if fmt == ImageFormat::Jpeg {
            image::DynamicImage::ImageRgb8(img.to_rgb8())
        } else {
            img
        };
        let p = dir.join(name);
        img.save_with_format(&p, fmt).unwrap();
        p
    }

    #[test]
    fn more_series_logos_are_added_numbered_chosen_and_removed() {
        let (t, mut l) = list();
        let main = make(t.path(), "main.png", ImageFormat::Png);
        attach(&mut l, "a", LogoKind::Series, &main).unwrap();
        let two = make(t.path(), "two.jpg", ImageFormat::Jpeg);
        let three = make(t.path(), "three.png", ImageFormat::Png);
        assert_eq!(add_alt(&mut l, "a", &two).unwrap(), 2);
        assert_eq!(add_alt(&mut l, "a", &three).unwrap(), 3);
        let s = l.get("a").unwrap().clone();
        assert_eq!(
            s.series_logos(),
            vec![
                "logos/series.png",
                "logos/series-2.jpg",
                "logos/series-3.png"
            ]
        );
        let dir = l.dir_of("a").unwrap().to_path_buf();
        assert!(dir.join("logos/series-3.png").is_file());
        // An episode's choice: 2 is the first added, 1 and unknown ones are
        // the series logo.
        assert_eq!(
            s.with_series_logo(Some(2)).series_logo.as_deref(),
            Some("logos/series-2.jpg")
        );
        assert_eq!(s.with_series_logo(Some(1)), s);
        assert_eq!(s.with_series_logo(Some(9)), s);
        // Replacing logo 1 keeps the others.
        attach(&mut l, "a", LogoKind::Series, &two).unwrap();
        assert_eq!(l.get("a").unwrap().series_logo_alts.len(), 2);
        // Removing 2: 3 moves up; its file goes; a new one takes the free name.
        remove_alt(&mut l, "a", 2).unwrap();
        assert_eq!(
            l.get("a").unwrap().series_logo_alts,
            vec!["logos/series-3.png"]
        );
        assert!(!dir.join("logos/series-2.jpg").exists());
        assert!(
            remove_alt(&mut l, "a", 1).is_err(),
            "logo 1 is cleared, not removed"
        );
        assert!(remove_alt(&mut l, "a", 5).is_err());
        assert_eq!(add_alt(&mut l, "a", &main).unwrap(), 3);
        assert_eq!(
            l.get("a").unwrap().series_logo_alts,
            vec!["logos/series-3.png", "logos/series-2.png"]
        );
        // A project's choice reaches the series it renders with.
        let ep = t.path().join("ep");
        let mut proj =
            vodsmith_core::model::Project::new(vodsmith_core::model::ProjectSettings::new(
                vodsmith_core::time::FrameRate::new(60, 1),
                1920,
                1080,
            ));
        proj.metadata.series_logo = Some(3);
        let paths = vodsmith_core::io::ProjectPaths::new(&ep);
        std::fs::create_dir_all(&ep).unwrap();
        vodsmith_core::io::save(&proj, &paths).unwrap();
        let s = l.get("a").unwrap();
        assert_eq!(
            for_episode(s, &paths).series_logo.as_deref(),
            Some("logos/series-2.png")
        );
    }

    #[test]
    fn attach_copies_records_and_survives_source_and_move() {
        let (t, mut l) = list();
        let src = make(t.path(), "pic.png", ImageFormat::Png);
        let name = attach(&mut l, "a", LogoKind::Series, &src).unwrap();
        assert_eq!(name, "logos/series.png");
        std::fs::remove_file(&src).unwrap();
        assert!(path(&l, "a", LogoKind::Series).unwrap().is_file());

        // Reloaded from disk, then the whole folder moved.
        let moved = t.path().join("moved");
        std::fs::rename(t.path().join("lib"), &moved).unwrap();
        let l2 = SeriesList::load_from(&moved).unwrap();
        assert_eq!(l2.get("a").unwrap().series_logo.as_deref(), Some(&*name));
        assert!(path(&l2, "a", LogoKind::Series).unwrap().is_file());
        assert!(path(&l2, "a", LogoKind::Game).is_none());
    }

    #[test]
    fn replacing_with_another_format_removes_the_old_file() {
        let (t, mut l) = list();
        let png = make(t.path(), "x.png", ImageFormat::Png);
        let jpg = make(t.path(), "x.bin", ImageFormat::Jpeg); // judged by content
        attach(&mut l, "a", LogoKind::Game, &png).unwrap();
        let dir = l.dir_of("a").unwrap().to_owned();
        assert!(dir.join("logos/game.png").is_file());
        assert_eq!(
            attach(&mut l, "a", LogoKind::Game, &jpg).unwrap(),
            "logos/game.jpg"
        );
        assert!(!dir.join("logos/game.png").exists());
        assert!(dir.join("logos/game.jpg").is_file());
        assert!(clear(&mut l, "a", LogoKind::Game).unwrap());
        assert!(!dir.join("logos/game.jpg").exists());
        assert!(l.get("a").unwrap().game_logo.is_none());
        assert!(!clear(&mut l, "a", LogoKind::Game).unwrap());
    }

    #[test]
    fn non_images_svg_and_missing_series_are_refused() {
        let (t, mut l) = list();
        let txt = t.path().join("a.png");
        std::fs::write(&txt, b"not an image at all").unwrap();
        let e = attach(&mut l, "a", LogoKind::Series, &txt).unwrap_err();
        assert!(e.to_string().contains("not a PNG"), "{e}");
        // Truncated PNG: right signature, undecodable.
        let bad = t.path().join("bad.png");
        std::fs::write(&bad, b"\x89PNG\r\n\x1a\nxxxx").unwrap();
        assert!(attach(&mut l, "a", LogoKind::Series, &bad).is_err());
        let svg = t.path().join("l.svg");
        std::fs::write(&svg, b"<svg xmlns='http://www.w3.org/2000/svg'/>").unwrap();
        let e = attach(&mut l, "a", LogoKind::Series, &svg).unwrap_err();
        assert!(e.to_string().contains("SVG"), "{e}");
        let ok = make(t.path(), "ok.png", ImageFormat::Png);
        assert!(attach(&mut l, "nope", LogoKind::Series, &ok).is_err());
        assert!(l.get("a").unwrap().series_logo.is_none());
        assert!(!l.dir_of("a").unwrap().join("logos").exists());
    }

    #[test]
    fn a_png_with_svg_text_in_its_metadata_is_a_png() {
        let (t, mut l) = list();
        let src = t.path().join("Spirit Logo.png");
        png_with_embedded_svg(&src);
        attach(&mut l, "a", LogoKind::Series, &src).expect("a PNG, not an SVG");
        assert!(l.get("a").unwrap().series_logo.is_some());
    }

    #[test]
    fn game_logo_default_comes_from_another_series_of_the_game() {
        let (t, mut l) = list();
        assert!(game_logo_for(&l, "eq", "b").is_none());
        let png = make(t.path(), "g.png", ImageFormat::Png);
        attach(&mut l, "a", LogoKind::Game, &png).unwrap();
        assert!(game_logo_for(&l, "EQ", "b").is_some());
        assert!(game_logo_for(&l, "eq", "a").is_none(), "not its own");
        assert!(game_logo_for(&l, "wow", "b").is_none());
        assert_eq!(
            inherit_game_logo(&mut l, "b").unwrap().as_deref(),
            Some("logos/game.png")
        );
        assert!(path(&l, "b", LogoKind::Game).is_some());
        assert_eq!(inherit_game_logo(&mut l, "b").unwrap(), None, "has one");
        assert_eq!(inherit_game_logo(&mut l, "c").unwrap(), None, "no game");
    }

    #[test]
    fn preview_scales_down() {
        let t = tempfile::tempdir().unwrap();
        let p = make(t.path(), "p.png", ImageFormat::Png);
        let v = load_preview(&p, 10).unwrap();
        assert!(v.width <= 10 && v.height <= 10);
        assert_eq!(v.rgba.len(), v.width * v.height * 4);
    }

    #[test]
    fn rewriting_a_record_keeps_unknown_keys() {
        let (_t, mut l) = list();
        let file = crate::series::series_file(l.dir_of("a").unwrap());
        let mut v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        v["from_the_future"] = serde_json::json!({"x": [1, 2]});
        std::fs::write(&file, serde_json::to_vec(&v).unwrap()).unwrap();
        let mut l2 = SeriesList::load_from(l.root().unwrap()).unwrap();
        l2.edit("a", |s| s.last_episode = 9).unwrap();
        let src = make(l.root().unwrap(), "z.png", ImageFormat::Png);
        attach(&mut l2, "a", LogoKind::Series, &src).unwrap();
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(after["from_the_future"]["x"][1], 2);
        assert_eq!(after["last_episode"], 9);
        assert_eq!(after["series_logo"], "logos/series.png");
        assert_eq!(after["schema_version"], 1);
        let _ = &mut l;
    }
}
