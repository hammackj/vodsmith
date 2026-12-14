//! Frame grab: the frame at a timeline time as a full-resolution
//! JPG, from the original recording (never the proxy), video only.
//!
//! The frame comes from [`FrameGrabber`] (the shared extraction: GStreamer
//! decode, BT.709 limited-range YUV to full-range sRGB in `videoconvert`),
//! is encoded as JPG quality [`JPG_QUALITY`] and saved with a JSON sidecar
//! next to it. File names are `<project>_<HH-MM-SS-FF>.jpg` in
//! `<project>/thumbnails/frames/`; an existing file is never overwritten (a
//! `-2`, `-3`, ... suffix is added).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{AssetId, Project};
use vodsmith_core::time::{FrameRate, Ns};

use crate::error::{MediaError, Result};
use crate::library::write_atomic;
use crate::thumb::candidates::FrameGrabber;

/// JPG quality of a grabbed frame.
pub const JPG_QUALITY: u8 = 95;
/// `<project>/thumbnails`
pub const THUMBNAILS_DIR: &str = "thumbnails";
/// `<project>/thumbnails/frames`
pub const FRAMES_DIR: &str = "frames";

/// `<project>/thumbnails`
pub fn thumbnails_dir(paths: &ProjectPaths) -> PathBuf {
    paths.root().join(THUMBNAILS_DIR)
}

/// `<project>/thumbnails/frames`
pub fn frames_dir(paths: &ProjectPaths) -> PathBuf {
    thumbnails_dir(paths).join(FRAMES_DIR)
}

/// The sidecar written next to a frame (`<name>.json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FrameSidecar {
    /// Timeline time of the frame, in nanoseconds (snapped to a frame).
    pub timeline_ns: i64,
    /// The same as a clock, `H:MM:SS.mmm`.
    pub timeline: String,
    /// The asset id (`a1`) the frame comes from.
    pub asset: String,
    /// The original recording the frame was decoded from.
    pub source: PathBuf,
    /// Time in the source file, in nanoseconds.
    pub source_ns: i64,
    pub width: u32,
    pub height: u32,
    /// The project revision the grab was made at.
    pub project_revision: u64,
}

/// One grabbed frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GrabbedFrame {
    /// The JPG.
    pub path: PathBuf,
    /// The JSON sidecar.
    pub sidecar: PathBuf,
    #[serde(flatten)]
    pub info: FrameSidecar,
    /// Size of the JPG in bytes.
    pub bytes: u64,
}

/// File-name safe version of a project name: letters, digits, `-`, `_`, `.`;
/// anything else becomes `_`.
pub fn safe_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if s.is_empty() { "frame".to_string() } else { s }
}

/// `HH-MM-SS-FF` of timeline frame `frame` at `fps` (non-drop: `FF` counts
/// within the nominal whole frame rate).
pub fn frame_code(fps: FrameRate, frame: i64) -> String {
    let nominal =
        ((i64::from(fps.num) + i64::from(fps.den) / 2) / i64::from(fps.den.max(1))).max(1);
    let frame = frame.max(0);
    let (secs, ff) = (frame / nominal, frame % nominal);
    format!(
        "{:02}-{:02}-{:02}-{ff:02}",
        secs / 3600,
        (secs / 60) % 60,
        secs % 60
    )
}

/// The file stem for a frame of `project_name` at timeline time `at`.
pub fn frame_stem(project_name: &str, fps: FrameRate, at: Ns) -> String {
    format!(
        "{}_{}",
        safe_name(project_name),
        frame_code(fps, fps.ns_to_frame_round(at))
    )
}

/// `dir/<stem>.<ext>`, or `dir/<stem>-2.<ext>`, `-3`, ... for the first name
/// that is free (also checking `siblings`, extensions that must be free too).
pub fn unique_path(dir: &Path, stem: &str, ext: &str, siblings: &[&str]) -> PathBuf {
    let free = |name: &str| {
        !dir.join(format!("{name}.{ext}")).exists()
            && siblings
                .iter()
                .all(|s| !dir.join(format!("{name}.{s}")).exists())
    };
    if free(stem) {
        return dir.join(format!("{stem}.{ext}"));
    }
    let mut n = 2u32;
    loop {
        let name = format!("{stem}-{n}");
        if free(&name) {
            return dir.join(format!("{name}.{ext}"));
        }
        n += 1;
    }
}

/// What a timeline time shows: the asset and the time in its file.
/// The time is snapped to a project frame first.
pub fn locate(project: &Project, at: Ns) -> Result<(AssetId, Ns, Ns)> {
    let fps = project.settings.fps;
    let snapped = fps.snap(at);
    project
        .timeline_to_source(snapped)
        .map(|(asset, src)| (asset, src, snapped))
        .ok_or_else(|| {
            MediaError::Invalid(format!(
                "nothing on the video tracks at {} (a gap or past the end)",
                at.to_clock()
            ))
        })
}

/// Encodes a PNG frame as a JPG of `quality`. Returns the JPG and the size.
pub fn png_to_jpg(png: &[u8], quality: u8) -> Result<(Vec<u8>, u32, u32)> {
    let bad = |e: image::ImageError| MediaError::Invalid(format!("frame: {e}"));
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).map_err(bad)?;
    let rgb = img.to_rgb8();
    let (w, h) = rgb.dimensions();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality)
        .encode_image(&rgb)
        .map_err(bad)?;
    Ok((out, w, h))
}

/// Where the grabbed frames go.
#[derive(Clone, Debug, Default)]
pub struct GrabOptions {
    /// A `.jpg`/`.jpeg` file name (one time only) or a folder; default
    /// `<project>/thumbnails/frames`.
    pub out: Option<PathBuf>,
}

/// Grabs the frames at the timeline times `ats` (video only, from the
/// originals). Decodes with GStreamer: call it on a worker. Stops at the
/// first failure; frames already written stay.
pub fn grab_frames(
    project: &Project,
    paths: &ProjectPaths,
    ats: &[Ns],
    opts: &GrabOptions,
) -> Result<Vec<GrabbedFrame>> {
    if ats.is_empty() {
        return Err(MediaError::Invalid("no time given".into()));
    }
    let fps = project.settings.fps;
    let file_out = opts.out.as_deref().filter(|p| is_jpg_name(p));
    if file_out.is_some() && ats.len() > 1 {
        return Err(MediaError::Invalid(
            "-o names a single file but several times were given; give a folder".into(),
        ));
    }
    // Resolve everything first so a bad time fails before any decoding.
    let mut plan = Vec::new();
    for &at in ats {
        let (asset_id, source_at, snapped) = locate(project, at)?;
        let asset = project
            .asset(asset_id)
            .ok_or_else(|| MediaError::Invalid(format!("unknown asset {asset_id}")))?;
        crate::relink::require_originals([asset], "grab a frame")
            .map_err(|e| MediaError::Invalid(e.to_string()))?;
        plan.push((asset, source_at, snapped));
    }
    let dir = match (&opts.out, file_out) {
        (_, Some(f)) => f.parent().map(Path::to_path_buf).unwrap_or_default(),
        (Some(d), None) => d.clone(),
        (None, None) => frames_dir(paths),
    };
    let dir = if dir.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        dir
    };
    std::fs::create_dir_all(&dir).map_err(|e| MediaError::io(&dir, e))?;
    let project_name = paths.root().file_name().map_or_else(
        || "project".to_string(),
        |n| n.to_string_lossy().into_owned(),
    );

    let mut grabbers: HashMap<AssetId, FrameGrabber> = HashMap::new();
    let mut out = Vec::new();
    for (asset, source_at, snapped) in plan {
        let grabber = match grabbers.entry(asset.id) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(FrameGrabber::open(&asset.path)?)
            }
        };
        // Seek to the middle of the source frame so that rounding of the
        // timestamps can never select the frame before it.
        let half = asset
            .video
            .as_ref()
            .map_or(Ns::ZERO, |v| Ns(v.fps.frame_duration_approx().0 / 2));
        let frame = grabber.grab(source_at + half)?;
        let (jpg, width, height) = png_to_jpg(&frame.png, JPG_QUALITY)?;

        let path = match file_out {
            Some(f) => {
                let stem = f
                    .file_stem()
                    .map_or_else(|| "frame".into(), |s| s.to_string_lossy().into_owned());
                let ext = f
                    .extension()
                    .map_or_else(|| "jpg".into(), |s| s.to_string_lossy().into_owned());
                unique_path(&dir, &stem, &ext, &["json"])
            }
            None => unique_path(
                &dir,
                &frame_stem(&project_name, fps, snapped),
                "jpg",
                &["json"],
            ),
        };
        let info = FrameSidecar {
            timeline_ns: snapped.0,
            timeline: snapped.to_clock(),
            asset: asset.id.to_string(),
            source: asset.path.clone(),
            source_ns: source_at.0,
            width,
            height,
            project_revision: project.revision,
        };
        let sidecar = path.with_extension("json");
        write_atomic(&path, &jpg)?;
        write_atomic(&sidecar, &serde_json::to_vec_pretty(&info)?)?;
        out.push(GrabbedFrame {
            bytes: jpg.len() as u64,
            path,
            sidecar,
            info,
        });
    }
    Ok(out)
}

fn is_jpg_name(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_codes_count_frames_within_the_second() {
        let fps = FrameRate::new(60, 1);
        assert_eq!(frame_code(fps, 0), "00-00-00-00");
        assert_eq!(frame_code(fps, 59), "00-00-00-59");
        assert_eq!(frame_code(fps, 60), "00-00-01-00");
        assert_eq!(frame_code(fps, 60 * 3725 + 7), "01-02-05-07");
        // 59.94 counts in 60-frame seconds (non-drop).
        assert_eq!(frame_code(FrameRate::new(60000, 1001), 61), "00-00-01-01");
    }

    #[test]
    fn stems_use_the_project_name_and_the_snapped_frame() {
        let fps = FrameRate::new(60, 1);
        let at = fps.frame_to_ns(125);
        assert_eq!(frame_stem("ep035", fps, at), "ep035_00-00-02-05");
        // A time a hair before the frame still names that frame.
        assert_eq!(
            frame_stem("my project", fps, Ns(at.0 - 1000)),
            "my_project_00-00-02-05"
        );
    }

    #[test]
    fn names_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = unique_path(dir.path(), "a_00-00-01-00", "jpg", &["json"]);
        assert_eq!(p1, dir.path().join("a_00-00-01-00.jpg"));
        std::fs::write(&p1, b"x").unwrap();
        let p2 = unique_path(dir.path(), "a_00-00-01-00", "jpg", &["json"]);
        assert_eq!(p2, dir.path().join("a_00-00-01-00-2.jpg"));
        std::fs::write(&p2, b"x").unwrap();
        // A leftover sidecar alone also takes the name.
        std::fs::write(dir.path().join("a_00-00-01-00-3.json"), b"x").unwrap();
        let p4 = unique_path(dir.path(), "a_00-00-01-00", "jpg", &["json"]);
        assert_eq!(p4, dir.path().join("a_00-00-01-00-4.jpg"));
    }

    #[test]
    fn locate_maps_time_to_source_and_refuses_gaps() {
        use vodsmith_core::testutil::*;
        let mut p = project_with_assets();
        // Source 5 s.. shown from timeline 10 s.
        let mut c = clip(10, V1, secs(10), secs(4));
        c.source_in = secs(5);
        insert(&mut p, vec![c]);
        let (asset, src, at) = locate(&p, secs(11)).unwrap();
        assert_eq!(asset, GAME);
        assert_eq!(src, secs(6));
        assert_eq!(at, secs(11));
        assert!(locate(&p, secs(2)).is_err());
        assert!(locate(&p, secs(14)).is_err());
    }

    #[test]
    fn safe_names_drop_odd_characters() {
        assert_eq!(safe_name("My Project/1"), "My_Project_1");
        assert_eq!(safe_name(""), "frame");
    }

    #[test]
    fn png_becomes_a_jpg_of_the_same_size() {
        let img = image::RgbImage::from_pixel(64, 36, image::Rgb([200, 30, 30]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let (jpg, w, h) = png_to_jpg(&png, 95).unwrap();
        assert_eq!((w, h), (64, 36));
        assert_eq!(&jpg[..2], &[0xff, 0xd8]);
    }
}
