//! Series assets: reusable files that belong to the
//! series, not an episode. They are copied into
//! `<series>/assets/{images,fonts,audio,video}/` so the series folder stays
//! self-contained (as logos are).
//!
//! Files are checked by content: images are decoded, fonts parsed with
//! `ab_glyph`, audio and video probed. SVG is refused with the `logos.rs`
//! message. Nothing here writes outside the series folder, and none of it
//! is an `EditCommand` (the series is not the project).

use std::path::{Path, PathBuf};

use vodsmith_core::time::Ns;

use crate::error::{MediaError, Result};

/// Subfolder of the series folder that holds the assets.
pub const ASSETS_DIR: &str = "assets";
/// Largest still image or font accepted. Audio and video are not capped.
const MAX_SMALL_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AssetKind {
    Image,
    Font,
    Audio,
    Video,
}

impl AssetKind {
    /// The order the tab shows them in.
    pub const ALL: [AssetKind; 4] = [
        AssetKind::Image,
        AssetKind::Font,
        AssetKind::Audio,
        AssetKind::Video,
    ];

    /// Folder under `assets/`.
    pub fn folder(self) -> &'static str {
        match self {
            AssetKind::Image => "images",
            AssetKind::Font => "fonts",
            AssetKind::Audio => "audio",
            AssetKind::Video => "video",
        }
    }

    /// Plural heading.
    pub fn title(self) -> &'static str {
        match self {
            AssetKind::Image => "Images",
            AssetKind::Font => "Fonts",
            AssetKind::Audio => "Audio",
            AssetKind::Video => "Video",
        }
    }

    /// Series-relative path of a file of this kind: `assets/fonts/x.ttf`.
    pub fn relative(self, name: &str) -> String {
        format!("{ASSETS_DIR}/{}/{name}", self.folder())
    }
}

/// One asset file in a series.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeriesAsset {
    pub kind: AssetKind,
    /// File name inside the kind's folder (what a template refers to).
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
}

/// What is worth showing about an asset; read from the file, so it is
/// separate from [`list`] (probing is slow).
#[derive(Clone, Debug, PartialEq)]
pub enum Detail {
    Image { width: u32, height: u32 },
    Font { family: String, style: String },
    Media { duration: Ns },
    Unreadable,
}

fn invalid(msg: impl Into<String>) -> MediaError {
    MediaError::Invalid(msg.into())
}

fn kind_dir(series_dir: &Path, kind: AssetKind) -> PathBuf {
    series_dir.join(ASSETS_DIR).join(kind.folder())
}

/// Every asset of the series, grouped by kind (images, fonts, audio, video)
/// and by name inside a kind. Cheap: it only reads the folders.
pub fn list(series_dir: &Path) -> Vec<SeriesAsset> {
    let mut out = Vec::new();
    for kind in AssetKind::ALL {
        let Ok(rd) = std::fs::read_dir(kind_dir(series_dir, kind)) else {
            continue;
        };
        let mut found: Vec<SeriesAsset> = rd
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let meta = e.metadata().ok()?;
                // Skip our own temp files and anything not a plain file.
                (meta.is_file() && !name.starts_with('.') && !name.ends_with(".tmp")).then(|| {
                    SeriesAsset {
                        kind,
                        name,
                        path: e.path(),
                        bytes: meta.len(),
                    }
                })
            })
            .collect();
        found.sort_by_key(|a| a.name.to_lowercase());
        out.extend(found);
    }
    out
}

/// Reads the display details of one asset.
pub fn describe(asset: &SeriesAsset) -> Detail {
    match asset.kind {
        AssetKind::Image => match image::image_dimensions(&asset.path) {
            Ok((width, height)) => Detail::Image { width, height },
            Err(_) => Detail::Unreadable,
        },
        AssetKind::Font => match std::fs::read(&asset.path).ok().and_then(|b| font_names(&b)) {
            Some((family, style)) => Detail::Font { family, style },
            None => Detail::Unreadable,
        },
        AssetKind::Audio | AssetKind::Video => match crate::probe::probe(&asset.path) {
            Ok(p) => Detail::Media {
                duration: p.duration,
            },
            Err(_) => Detail::Unreadable,
        },
    }
}

/// Family and style names of a font file (first face), from its name table.
/// `None` when it does not parse as a font.
pub fn font_names(bytes: &[u8]) -> Option<(String, String)> {
    use read_fonts::types::NameId;
    ab_glyph::FontRef::try_from_slice(bytes).ok()?;
    let font = read_fonts::FontRef::from_index(bytes, 0).ok()?;
    // Typographic names (16, 17) first, then the legacy ones (1, 2).
    let family = font_name(
        &font,
        &[NameId::TYPOGRAPHIC_FAMILY_NAME, NameId::FAMILY_NAME],
    )?;
    let style = font_name(
        &font,
        &[NameId::TYPOGRAPHIC_SUBFAMILY_NAME, NameId::SUBFAMILY_NAME],
    )
    .unwrap_or_else(|| "Regular".into());
    Some((family, style))
}

/// The first non-empty entry of a font's name table with one of `ids`,
/// trying them in order.
pub(crate) fn font_name(
    font: &read_fonts::FontRef<'_>,
    ids: &[read_fonts::types::NameId],
) -> Option<String> {
    use read_fonts::TableProvider;
    let name = font.name().ok()?;
    let data = name.string_data();
    ids.iter().find_map(|id| {
        name.name_record()
            .iter()
            .filter(|r| r.name_id() == *id)
            .filter_map(|r| r.string(data).ok())
            .map(|s| s.to_string())
            .find(|s| !s.trim().is_empty())
    })
}

/// What a file turned out to be: its kind and the extension to store it with.
struct Detected {
    kind: AssetKind,
    ext: Option<String>,
}

fn lower_ext(path: &Path) -> Option<String> {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 8 && e.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// Decides what `src` is by looking inside it.
fn detect(src: &Path) -> Result<Detected> {
    let meta = std::fs::metadata(src).map_err(|e| MediaError::io(src, e))?;
    if !meta.is_file() {
        return Err(invalid(format!("{} is not a file", src.display())));
    }
    // The first bytes decide SVG, images and fonts without reading it all.
    let mut head = vec![0u8; 4096];
    let n = {
        use std::io::Read;
        let mut f = std::fs::File::open(src).map_err(|e| MediaError::io(src, e))?;
        f.read(&mut head).map_err(|e| MediaError::io(src, e))?
    };
    head.truncate(n);
    let lower = String::from_utf8_lossy(&head[..head.len().min(1024)]).to_lowercase();
    let svg_name = lower_ext(src).is_some_and(|e| e == "svg");
    // A raster signature wins: PNGs can embed SVG text in their metadata
    // (C2PA content credentials carry an SVG icon).
    let raster = matches!(
        image::guess_format(&head),
        Ok(image::ImageFormat::Png | image::ImageFormat::Jpeg | image::ImageFormat::WebP)
    );
    if svg_name || (!raster && lower.contains("<svg")) {
        return Err(invalid(format!(
            "{} is an SVG; SVG logos are not supported, export it as a PNG first",
            src.display()
        )));
    }
    if head.is_empty() {
        return Err(invalid(format!("{} is empty", src.display())));
    }

    use image::ImageFormat;
    let image_ext = match image::guess_format(&head) {
        Ok(ImageFormat::Png) => Some("png"),
        Ok(ImageFormat::Jpeg) => Some("jpg"),
        Ok(ImageFormat::WebP) => Some("webp"),
        _ => None,
    };
    if let Some(ext) = image_ext {
        if meta.len() > MAX_SMALL_BYTES {
            return Err(invalid(format!(
                "{} is too large for an image",
                src.display()
            )));
        }
        let bytes = std::fs::read(src).map_err(|e| MediaError::io(src, e))?;
        // Read again: the file may have changed since its head was read.
        let format = image::guess_format(&bytes)
            .map_err(|_| invalid(format!("{} changed while it was read", src.display())))?;
        image::load_from_memory_with_format(&bytes, format)
            .map_err(|e| invalid(format!("{} cannot be decoded: {e}", src.display())))?;
        return Ok(Detected {
            kind: AssetKind::Image,
            ext: Some(ext.into()),
        });
    }

    let font_ext = match &head[..head.len().min(4)] {
        b"OTTO" => Some("otf"),
        b"ttcf" => Some("ttc"),
        [0, 1, 0, 0] | b"true" => Some("ttf"),
        _ => None,
    };
    if let Some(ext) = font_ext {
        if meta.len() > MAX_SMALL_BYTES {
            return Err(invalid(format!(
                "{} is too large for a font",
                src.display()
            )));
        }
        let bytes = std::fs::read(src).map_err(|e| MediaError::io(src, e))?;
        if font_names(&bytes).is_none() {
            return Err(invalid(format!("{} is not a usable font", src.display())));
        }
        return Ok(Detected {
            kind: AssetKind::Font,
            ext: Some(ext.into()),
        });
    }

    // Anything else must be audio or video the engine can read.
    let probed = crate::probe::probe(src).map_err(|_| {
        invalid(format!(
            "{} is not an image, font, audio or video file",
            src.display()
        ))
    })?;
    if probed.video.is_some() {
        Ok(Detected {
            kind: AssetKind::Video,
            ext: lower_ext(src),
        })
    } else if !probed.audio.is_empty() {
        Ok(Detected {
            kind: AssetKind::Audio,
            ext: lower_ext(src),
        })
    } else {
        Err(invalid(format!(
            "{} has no audio or video in it",
            src.display()
        )))
    }
}

/// A file stem that is safe as a single path component.
fn clean_stem(src: &Path) -> String {
    let stem = src
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let s: String = stem
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let s = s.trim().trim_start_matches('.').trim().to_owned();
    if s.is_empty() { "asset".into() } else { s }
}

/// `name.ext`, `name-2.ext`, `name-3.ext`... the first that is free in `dir`.
fn free_name(dir: &Path, stem: &str, ext: Option<&str>) -> String {
    let make = |n: u32| {
        let stem = if n == 1 {
            stem.to_owned()
        } else {
            format!("{stem}-{n}")
        };
        match ext {
            Some(e) => format!("{stem}.{e}"),
            None => stem,
        }
    };
    (1..)
        .map(make)
        .find(|n| !dir.join(n).exists())
        .expect("an unused name exists")
}

/// Adds `src` to the series: checks it by content, copies it into the
/// folder for its kind (a clash gets `-2`, `-3`) and returns the new asset.
/// Nothing is written when the check fails.
pub fn add(series_dir: &Path, src: &Path) -> Result<SeriesAsset> {
    if !series_dir.is_dir() {
        return Err(invalid(format!(
            "the series folder {} does not exist",
            series_dir.display()
        )));
    }
    let found = detect(src)?;
    add_detected(series_dir, src, found)
}

/// The copy half of [`add`], for a file already checked by [`detect`].
fn add_detected(series_dir: &Path, src: &Path, found: Detected) -> Result<SeriesAsset> {
    let dir = kind_dir(series_dir, found.kind);
    let name = free_name(&dir, &clean_stem(src), found.ext.as_deref());
    let path = dir.join(&name);
    crate::library::copy_atomic(src, &path)?;
    let bytes = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    Ok(SeriesAsset {
        kind: found.kind,
        name,
        path,
        bytes,
    })
}

/// Like [`add`], for a clip that must be a video (the series intro or
/// outro): anything else is refused before it is copied.
/// The file is probed once (a GStreamer pipeline, slow for big clips).
pub fn add_video(series_dir: &Path, src: &Path) -> Result<SeriesAsset> {
    if !series_dir.is_dir() {
        return Err(invalid(format!(
            "the series folder {} does not exist",
            series_dir.display()
        )));
    }
    let found = detect(src)?;
    if found.kind != AssetKind::Video {
        return Err(invalid(format!("{} is not a video", src.display())));
    }
    add_detected(series_dir, src, found)
}

/// Deletes one asset file. `name` must be a bare file name. Returns whether
/// there was such a file.
pub fn remove(series_dir: &Path, kind: AssetKind, name: &str) -> Result<bool> {
    let bare = Path::new(name).file_name().is_some_and(|n| n == name);
    if !bare || name.starts_with('.') {
        return Err(invalid(format!("{name:?} is not an asset name")));
    }
    let path = kind_dir(series_dir, kind).join(name);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(MediaError::io(&path, e)),
    }
}

/// What in the series uses this asset, as short descriptions ("the
/// thumbnail layout"). The Assets tab's Remove asks about what it returns.
pub fn used_by(series_dir: &Path, kind: AssetKind, name: &str) -> Vec<String> {
    use vodsmith_core::thumblayout::AssetRef;
    let Ok(Some(series)) = crate::series::read_record(series_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(layout) = &series.thumbnail_layout
        && layout.assets_used().iter().any(|a| match (a, kind) {
            (AssetRef::Image(n), AssetKind::Image) | (AssetRef::Font(n), AssetKind::Font) => {
                n == name
            }
            _ => false,
        })
    {
        out.push("the thumbnail layout".to_string());
    }
    if kind == AssetKind::Video {
        if series.intro.as_deref() == Some(name) {
            out.push("the series intro".to_string());
        }
        if series.outro.as_deref() == Some(name) {
            out.push("the series outro".to_string());
        }
    }
    out
}

/// A font installed on the system, as `fc-list` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemFont {
    pub family: String,
    pub style: String,
    pub path: PathBuf,
}

/// Parses `fc-list -f '%{file}\t%{family}\t%{style}\n'` output. The family
/// and style may list several comma-separated names; the first is kept.
/// Entries that are not `.ttf` or `.otf` files are dropped, and
/// the result is sorted by family and style, without duplicates.
pub fn parse_fc_list(output: &str) -> Vec<SystemFont> {
    let first = |s: &str| s.split(',').next().unwrap_or("").trim().to_owned();
    let mut fonts: Vec<SystemFont> = output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let file = parts.next()?.trim();
            let family = first(parts.next()?);
            let style = first(parts.next().unwrap_or(""));
            let ext = lower_ext(Path::new(file))?;
            (matches!(ext.as_str(), "ttf" | "otf") && !family.is_empty()).then(|| SystemFont {
                family,
                style,
                path: PathBuf::from(file),
            })
        })
        .collect();
    fonts.sort_by(|a, b| {
        (a.family.to_lowercase(), &a.style, &a.path).cmp(&(
            b.family.to_lowercase(),
            &b.style,
            &b.path,
        ))
    });
    fonts.dedup();
    fonts
}

/// The installed fonts, from `fc-list`. Empty when it is not installed.
pub fn system_fonts() -> Vec<SystemFont> {
    crate::fonts::fc_list(&["-f", "%{file}\t%{family}\t%{style}\n"])
        .map(|out| parse_fc_list(&out))
        .unwrap_or_default()
}

/// Adds a system font: copies its file into the series' fonts.
pub fn add_system_font(series_dir: &Path, font: &SystemFont) -> Result<SeriesAsset> {
    let asset = add(series_dir, &font.path)?;
    if asset.kind != AssetKind::Font {
        let _ = remove(series_dir, asset.kind, &asset.name);
        return Err(invalid(format!("{} is not a font", font.path.display())));
    }
    Ok(asset)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn png(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        image::RgbaImage::from_pixel(8, 4, image::Rgba([1, 2, 3, 255]))
            .save_with_format(&p, image::ImageFormat::Png)
            .unwrap();
        p
    }

    fn wav(dir: &Path, name: &str) -> PathBuf {
        let p = dir.join(name);
        let rate = 8000u32;
        let samples = rate / 2; // 0.5 s of silence, 16-bit mono
        let data_len = samples * 2;
        let mut b = Vec::new();
        b.extend(b"RIFF");
        b.extend((36 + data_len).to_le_bytes());
        b.extend(b"WAVEfmt ");
        b.extend(16u32.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(1u16.to_le_bytes());
        b.extend(rate.to_le_bytes());
        b.extend((rate * 2).to_le_bytes());
        b.extend(2u16.to_le_bytes());
        b.extend(16u16.to_le_bytes());
        b.extend(b"data");
        b.extend(data_len.to_le_bytes());
        b.extend(vec![0u8; data_len as usize]);
        std::fs::write(&p, b).unwrap();
        p
    }

    fn video(dir: &Path, name: &str) -> Option<PathBuf> {
        crate::testsupport_video(dir, name)
    }

    /// A system TrueType font to use as a fixture, when there is one.
    fn system_font() -> Option<PathBuf> {
        let fonts = system_fonts();
        fonts.into_iter().map(|f| f.path).find(|p| {
            lower_ext(p).is_some_and(|e| e == "ttf")
                && p.metadata().is_ok_and(|m| m.len() < 8_000_000)
        })
    }

    #[test]
    fn images_go_to_images_and_clashes_count_up() {
        let (s, src) = (series(), series());
        let p = png(src.path(), "overlay.PNG");
        let a = add(s.path(), &p).unwrap();
        assert_eq!(a.kind, AssetKind::Image);
        assert_eq!(a.name, "overlay.png");
        assert_eq!(a.path, s.path().join("assets/images/overlay.png"));
        assert_eq!(add(s.path(), &p).unwrap().name, "overlay-2.png");
        assert_eq!(add(s.path(), &p).unwrap().name, "overlay-3.png");
        let names: Vec<_> = list(s.path()).into_iter().map(|a| a.name).collect();
        assert_eq!(names, ["overlay-2.png", "overlay-3.png", "overlay.png"]);
        assert_eq!(
            describe(&list(s.path())[0]),
            Detail::Image {
                width: 8,
                height: 4
            }
        );
    }

    #[test]
    fn kind_is_decided_by_content_not_name() {
        let (s, src) = (series(), series());
        // A PNG named .txt is still an image, stored with its real extension.
        let p = png(src.path(), "pic.txt");
        let a = add(s.path(), &p).unwrap();
        assert_eq!((a.kind, a.name.as_str()), (AssetKind::Image, "pic.png"));
    }

    #[test]
    fn text_svg_empty_and_missing_are_refused_and_write_nothing() {
        let (s, src) = (series(), series());
        let txt = src.path().join("notes.png");
        std::fs::write(&txt, b"just some words, renamed").unwrap();
        assert!(add(s.path(), &txt).is_err());
        let txt2 = src.path().join("song.wav");
        std::fs::write(&txt2, b"not audio either").unwrap();
        assert!(add(s.path(), &txt2).is_err());
        let svg = src.path().join("logo.svg");
        std::fs::write(&svg, b"<svg xmlns='http://www.w3.org/2000/svg'/>").unwrap();
        let e = add(s.path(), &svg).unwrap_err();
        assert!(e.to_string().contains("SVG"), "{e}");
        // An SVG with a misleading name is caught by content.
        let svg2 = src.path().join("logo.dat");
        std::fs::write(&svg2, b"<?xml version='1.0'?><svg/>").unwrap();
        assert!(
            add(s.path(), &svg2)
                .unwrap_err()
                .to_string()
                .contains("SVG")
        );
        let empty = src.path().join("empty.ttf");
        std::fs::write(&empty, b"").unwrap();
        assert!(add(s.path(), &empty).is_err());
        // Truncated PNG: right signature, undecodable.
        let bad = src.path().join("bad.png");
        std::fs::write(&bad, b"\x89PNG\r\n\x1a\nxxxx").unwrap();
        assert!(add(s.path(), &bad).is_err());
        // A font signature with garbage after it.
        let badfont = src.path().join("bad.ttf");
        std::fs::write(&badfont, b"\0\x01\0\0garbage").unwrap();
        assert!(add(s.path(), &badfont).is_err());
        assert!(add(s.path(), &src.path().join("nope.png")).is_err());
        assert!(!s.path().join("assets").exists(), "nothing was written");
    }

    #[test]
    fn a_png_with_svg_text_in_its_metadata_is_an_image() {
        let (s, src) = (series(), series());
        // A PNG with SVG text in its metadata (C2PA) is an image, not an SVG.
        let c2pa = src.path().join("Spirit Logo.png");
        crate::logos::png_with_embedded_svg(&c2pa);
        let a = add(s.path(), &c2pa).expect("a PNG with SVG metadata");
        assert_eq!(a.kind, AssetKind::Image);
        assert!(remove(s.path(), a.kind, &a.name).unwrap());
    }

    #[test]
    fn audio_is_probed_and_listed_with_its_duration() {
        crate::init().unwrap();
        let (s, src) = (series(), series());
        let a = add(s.path(), &wav(src.path(), "bed.wav")).unwrap();
        assert_eq!(a.kind, AssetKind::Audio);
        assert_eq!(a.path, s.path().join("assets/audio/bed.wav"));
        match describe(&a) {
            Detail::Media { duration } => {
                assert!(
                    (400_000_000..=600_000_000).contains(&duration.0),
                    "{duration:?}"
                )
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn video_is_probed_and_filed_under_video() {
        let (s, src) = (series(), series());
        let Some(v) = video(src.path(), "intro.avi") else {
            eprintln!("skipping: cannot make a test video");
            return;
        };
        let a = add(s.path(), &v).unwrap();
        assert_eq!(a.kind, AssetKind::Video);
        assert_eq!(a.path, s.path().join("assets/video/intro.avi"));
        assert!(matches!(describe(&a), Detail::Media { .. }));
    }

    #[test]
    fn add_video_takes_videos_only() {
        let (s, src) = (series(), series());
        let p = png(src.path(), "logo.png");
        assert!(add_video(s.path(), &p).is_err());
        assert!(list(s.path()).is_empty(), "nothing copied");
        let Some(v) = video(src.path(), "outro.avi") else {
            eprintln!("skipping: cannot make a test video");
            return;
        };
        let a = add_video(s.path(), &v).unwrap();
        assert_eq!(a.path, s.path().join("assets/video/outro.avi"));
    }

    #[test]
    fn fonts_are_parsed_and_named() {
        let Some(font) = system_font() else {
            eprintln!("skipping: no system TrueType font found");
            return;
        };
        let (s, _) = (series(), ());
        let a = add_system_font(
            s.path(),
            &SystemFont {
                family: "x".into(),
                style: "x".into(),
                path: font.clone(),
            },
        )
        .unwrap();
        assert_eq!(a.kind, AssetKind::Font);
        assert!(s.path().join("assets/fonts").join(&a.name).is_file());
        assert!(matches!(describe(&a), Detail::Font { family, .. } if !family.is_empty()));
    }

    #[test]
    fn remove_deletes_only_the_named_file() {
        let (s, src) = (series(), series());
        let a = add(s.path(), &png(src.path(), "a.png")).unwrap();
        let b = add(s.path(), &png(src.path(), "b.png")).unwrap();
        assert!(remove(s.path(), AssetKind::Image, &a.name).unwrap());
        assert!(!a.path.exists() && b.path.exists());
        assert!(!remove(s.path(), AssetKind::Image, &a.name).unwrap());
        assert!(remove(s.path(), AssetKind::Image, "../images/b.png").is_err());
        assert!(remove(s.path(), AssetKind::Image, "..").is_err());
        assert!(b.path.exists());
        assert!(used_by(s.path(), AssetKind::Image, "b.png").is_empty());
    }

    #[test]
    fn hostile_names_stay_inside_the_series_folder() {
        let (s, src) = (series(), series());
        let p = png(src.path(), "..:x?.png");
        let a = add(s.path(), &p).unwrap();
        assert!(a.path.starts_with(s.path().join("assets/images")));
        assert_eq!(a.path.parent().unwrap(), s.path().join("assets/images"));
    }

    #[test]
    fn fc_list_output_is_parsed() {
        let out = "/usr/share/fonts/TTF/Impact.ttf\tImpact\tRegular\n\
                   /usr/share/fonts/noto/NotoSans-Bold.ttf\tNoto Sans,Noto Sans Display\tBold,Fett\n\
                   /usr/share/fonts/x/thing.pcf.gz\tFixed\tRegular\n\
                   /usr/share/fonts/OTF/A.otf\tAbel\tRegular\n\
                   /usr/share/fonts/OTF/A.otf\tAbel\tRegular\n\
                   \n\
                   /broken line\n";
        let f = parse_fc_list(out);
        let names: Vec<_> = f
            .iter()
            .map(|f| (f.family.as_str(), f.style.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("Abel", "Regular"),
                ("Impact", "Regular"),
                ("Noto Sans", "Bold")
            ]
        );
        assert_eq!(
            f[2].path,
            Path::new("/usr/share/fonts/noto/NotoSans-Bold.ttf")
        );
    }
}
