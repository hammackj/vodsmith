//! What the series gallery shows: every series with its episodes,
//! each episode's cover image and media status. Everything here reads files
//! only (stat, a small JSON each), so callers run [`scan`] on a worker.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use vodsmith_core::io::{self, ProjectPaths};
use vodsmith_core::series::Series;

use crate::library::write_atomic;
use crate::logos::{self, LogoKind};
use crate::proxy::{proxy_dir, video_path};
use crate::relink::{self, MediaState};
use crate::series::{EPISODES_DIR, SeriesList, parse_episode_folder};
use crate::thumb::candidates::FrameGrabber;
use crate::{MediaError, Result};
use vodsmith_core::model::Project;
use vodsmith_core::time::Ns;

/// The small frame VODsmith saves from the proxy when an episode is saved.
pub const COVER_FILE: &str = "cover.jpg";

/// An image file and its modified time: the texture cache key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImageRef {
    pub path: PathBuf,
    pub mtime: Option<SystemTime>,
}

impl ImageRef {
    pub fn of(path: PathBuf) -> ImageRef {
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        ImageRef { path, mtime }
    }
}

/// The image on a card, in the order of preference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cover {
    /// The exported thumbnail JPG (`thumbnails/*_ep<NN>.jpg`).
    Thumbnail(ImageRef),
    /// The frame saved with the project (`.vodsmith/cover.jpg`).
    Frame(ImageRef),
    /// The series logo.
    Logo(ImageRef),
    Placeholder,
}

impl Cover {
    pub fn image(&self) -> Option<&ImageRef> {
        match self {
            Cover::Thumbnail(i) | Cover::Frame(i) | Cover::Logo(i) => Some(i),
            Cover::Placeholder => None,
        }
    }
}

/// Online state of an episode's recordings, worst asset wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpisodeMedia {
    /// Every original is there (or the project has no recordings).
    Online,
    /// Some originals are gone but all of those have proxies.
    OfflineWithProxies,
    /// Some originals are gone and have no proxy.
    Missing,
    /// The project could not be read.
    Unknown,
}

impl EpisodeMedia {
    pub fn label(self) -> &'static str {
        match self {
            EpisodeMedia::Online => "media online",
            EpisodeMedia::OfflineWithProxies => "originals offline, proxies available",
            EpisodeMedia::Missing => "originals offline, no proxies",
            EpisodeMedia::Unknown => "media status unknown",
        }
    }
}

#[derive(Clone, Debug)]
pub struct EpisodeEntry {
    pub number: u32,
    pub dir: PathBuf,
    pub title: String,
    pub subtitle: Option<String>,
    /// Modified time of the project file.
    pub edited: Option<SystemTime>,
    pub cover: Cover,
    pub media: EpisodeMedia,
    /// Another episode of the series has the same number.
    pub duplicate: bool,
    /// Another process (the agent) is making its editing copies.
    pub preparing: bool,
    pub rendered: Rendered,
    /// Its video on YouTube, when linked.
    pub youtube: Option<crate::ytlink::Badge>,
    /// The agent's episode title ideas, not yet dismissed.
    pub title_options: Vec<String>,
}

/// Whether a project was exported (`.vodsmith/last-export.json`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rendered {
    #[default]
    No,
    /// At its current revision.
    Current,
    /// Edited since.
    Changed,
}

/// The project's last export of the whole video, in `.vodsmith/`.
pub const LAST_EXPORT_FILE: &str = "last-export.json";
/// The project's last export of a range only (an excerpt), in `.vodsmith/`.
/// It is kept apart from [`LAST_EXPORT_FILE`] so an excerpt never counts as
/// the episode rendered.
pub const LAST_RANGE_EXPORT_FILE: &str = "last-range-export.json";

/// The project's last export of the whole video, as JSON. A
/// `last-export.json` written before range exports were kept apart may
/// record a range: that one does not count.
pub fn last_full_export(dir: &Path) -> Option<serde_json::Value> {
    let path = ProjectPaths::new(dir).state_dir().join(LAST_EXPORT_FILE);
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    v.pointer("/request/range")
        .is_none_or(serde_json::Value::is_null)
        .then_some(v)
}

/// The project in `dir` at `revision`: rendered as it is (or with only
/// edits that do not change the video since), rendered before its last
/// edits, or never. Only an export of the whole video counts.
pub fn rendered_state(dir: &Path, revision: u64) -> Rendered {
    let Some(v) = last_full_export(dir) else {
        return Rendered::No;
    };
    match v["revision"].as_u64() {
        Some(r) if r >= revision => Rendered::Current,
        // Edits since that do not reach the video (a title, the release
        // date, a short, a marker) leave it rendered.
        Some(r) => {
            match vodsmith_core::journal::commands_between(&ProjectPaths::new(dir), r, revision) {
                Some(cmds) if !cmds.iter().any(|c| c.changes_render()) => Rendered::Current,
                _ => Rendered::Changed,
            }
        }
        None => Rendered::No,
    }
}

impl EpisodeEntry {
    /// `#35 subtitle`, else the title, else `Episode 35`.
    pub fn label(&self) -> String {
        episode_label(self.number, self.subtitle.as_deref(), &self.title)
    }
}

#[derive(Clone, Debug)]
pub struct SeriesEntry {
    pub series: Series,
    pub dir: PathBuf,
    /// The number "New episode" would create.
    pub next_episode: u32,
    /// Newest first (by episode number).
    pub episodes: Vec<EpisodeEntry>,
    /// Modified time of the most recently edited episode's project.
    pub activity: Option<SystemTime>,
    pub cover: Cover,
    pub series_logo: Option<ImageRef>,
    pub game_logo: Option<ImageRef>,
}

impl SeriesEntry {
    /// The highest episode number, shown as the badge.
    pub fn latest_episode(&self) -> Option<u32> {
        self.episodes.iter().map(|e| e.number).max()
    }

    /// Episodes not on YouTube yet (no linked or uploaded video): the
    /// drafts the library card marks.
    pub fn drafts(&self) -> usize {
        self.episodes.iter().filter(|e| e.youtube.is_none()).count()
    }
}

#[derive(Clone, Debug, Default)]
pub struct LibraryScan {
    pub series: Vec<SeriesEntry>,
    /// The library's outros, by name.
    pub outros: Vec<OutroEntry>,
    /// The standalone videos, newest first.
    pub videos: Vec<VideoEntry>,
}

/// One standalone video on the library page.
#[derive(Clone, Debug)]
pub struct VideoEntry {
    pub video: crate::videos::Video,
    pub dir: PathBuf,
    /// Modified time of its project file.
    pub edited: Option<SystemTime>,
    /// An exported thumbnail, else the frame saved when it was closed.
    pub cover: Cover,
    pub rendered: Rendered,
    /// Its video on YouTube, when linked.
    pub youtube: Option<crate::ytlink::Badge>,
}

/// The standalone videos of the library.
pub fn scan_videos(list: &SeriesList) -> Vec<VideoEntry> {
    let Some(root) = list.root() else {
        return Vec::new();
    };
    let Ok(videos) = crate::videos::VideoList::load_from(root) else {
        return Vec::new();
    };
    videos
        .videos
        .iter()
        .map(|v| {
            let dir = videos.dir_of(&v.id);
            let paths = ProjectPaths::new(&dir);
            let edited = std::fs::metadata(paths.project_file())
                .and_then(|m| m.modified())
                .ok();
            let frame = paths.state_dir().join(COVER_FILE);
            let cover = if frame.is_file() {
                Cover::Frame(ImageRef::of(frame))
            } else {
                Cover::Placeholder
            };
            let (rendered, youtube) = match io::load(&paths) {
                Ok(p) => (
                    rendered_state(&dir, p.revision),
                    crate::ytlink::badge(&dir, &p),
                ),
                Err(_) => (Rendered::No, None),
            };
            VideoEntry {
                video: v.clone(),
                dir,
                edited,
                cover,
                rendered,
                youtube,
            }
        })
        .collect()
}

/// One outro on the library page.
#[derive(Clone, Debug)]
pub struct OutroEntry {
    pub outro: crate::outros::Outro,
    pub dir: PathBuf,
    /// The frame from the middle of its current render.
    pub cover: Cover,
    /// When its current render was made.
    pub rendered: Option<std::time::SystemTime>,
    /// "EverQuest, Spirit of Brightvale" or "Not linked".
    pub serves: String,
}

/// The outros of the library at `root` (after moving a Phase 14 outro
/// project in, once).
pub fn scan_outros(list: &SeriesList) -> Vec<OutroEntry> {
    let Some(root) = list.root() else {
        return Vec::new();
    };
    if let Err(e) = crate::outros::migrate_library_outro(root) {
        tracing::warn!("could not move the library outro project: {e}");
    }
    let Ok(outros) = crate::outros::OutroList::load_from(root) else {
        return Vec::new();
    };
    let mut out: Vec<OutroEntry> = outros
        .outros
        .iter()
        .map(|o| {
            let dir = outros.dir_of(&o.id);
            let cover_path = crate::outro::cover_path(&dir);
            let cover = if cover_path.is_file() {
                Cover::Frame(ImageRef::of(cover_path))
            } else {
                Cover::Placeholder
            };
            let rendered = outros
                .current(&o.id)
                .and_then(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok());
            let mut parts: Vec<String> = o
                .games
                .iter()
                .map(|g| vodsmith_core::series::game_display_name(g))
                .collect();
            parts.extend(
                o.series
                    .iter()
                    .map(|id| list.get(id).map_or(id.clone(), |s| s.name.clone())),
            );
            let serves = if parts.is_empty() {
                "Not linked".to_string()
            } else {
                parts.join(", ")
            };
            OutroEntry {
                outro: o.clone(),
                dir,
                cover,
                rendered,
                serves,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.outro
            .name
            .to_lowercase()
            .cmp(&b.outro.name.to_lowercase())
    });
    out
}

pub fn episode_label(number: u32, subtitle: Option<&str>, title: &str) -> String {
    match (
        subtitle.map(str::trim).filter(|s| !s.is_empty()),
        title.trim(),
    ) {
        (Some(s), _) => format!("#{number} {s}"),
        (None, t) if !t.is_empty() => t.to_string(),
        _ => format!("Episode {number}"),
    }
}

/// The first existing of: exported thumbnail JPG for episode `number`
/// (`<project>/thumbnails/*_ep<NN>.jpg`, the newest when several), the saved
/// frame, the series logo, a placeholder.
pub fn choose_cover(project_dir: &Path, number: u32, series_logo: Option<&ImageRef>) -> Cover {
    if let Some(p) = exported_thumbnail(project_dir, number) {
        return Cover::Thumbnail(ImageRef::of(p));
    }
    let frame = ProjectPaths::new(project_dir).state_dir().join(COVER_FILE);
    if frame.is_file() {
        return Cover::Frame(ImageRef::of(frame));
    }
    match series_logo {
        Some(l) => Cover::Logo(l.clone()),
        None => Cover::Placeholder,
    }
}

/// `<project>/thumbnails/<anything>_ep<NN>.jpg` whose `NN` equals `number`
/// (`ep2` and `ep02` both match 2); the newest file wins.
fn exported_thumbnail(project_dir: &Path, number: u32) -> Option<PathBuf> {
    let mut found: Vec<(Option<SystemTime>, PathBuf)> =
        std::fs::read_dir(project_dir.join("thumbnails"))
            .ok()?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_file())
            .filter(|e| thumbnail_episode(&e.file_name().to_string_lossy()) == Some(number))
            .map(|e| (e.metadata().and_then(|m| m.modified()).ok(), e.path()))
            .collect();
    found.sort();
    found.pop().map(|(_, p)| p)
}

/// The episode number in `<series>_ep<NN>.jpg`.
fn thumbnail_episode(name: &str) -> Option<u32> {
    let lower = name.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".jpg")
        .or_else(|| lower.strip_suffix(".jpeg"))?;
    let digits = stem.rsplit_once("_ep")?.1;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Series with the latest activity first; series without episodes last, by
/// name (ignoring case).
pub fn sort_series(series: &mut [SeriesEntry]) {
    series.sort_by(|a, b| {
        b.activity.cmp(&a.activity).then_with(|| {
            a.series
                .name
                .to_lowercase()
                .cmp(&b.series.name.to_lowercase())
                .then_with(|| a.series.id.cmp(&b.series.id))
        })
    });
}

/// Episodes newest first: highest number first.
pub fn sort_episodes(episodes: &mut [EpisodeEntry]) {
    episodes.sort_by_key(|e| std::cmp::Reverse(e.number));
}

fn episode_media(project: &vodsmith_core::model::Project, paths: &ProjectPaths) -> EpisodeMedia {
    let mut worst = EpisodeMedia::Online;
    for a in relink::media_status(project, paths) {
        match a.state {
            MediaState::Online => {}
            _ if !a.has_proxy => return EpisodeMedia::Missing,
            _ => worst = EpisodeMedia::OfflineWithProxies,
        }
    }
    worst
}

/// `folder` is the number in the folder name, used only when the project has
/// no episode number or cannot be read.
fn scan_episode(dir: PathBuf, folder: u32, series_logo: Option<&ImageRef>) -> Option<EpisodeEntry> {
    let paths = ProjectPaths::new(&dir);
    let file = paths.project_file();
    let edited = std::fs::metadata(&file).ok()?.modified().ok();
    let (number, title, subtitle, media, rendered, youtube, title_options) = match io::load(&paths)
    {
        Ok(p) => (
            p.metadata.episode.filter(|n| *n > 0).unwrap_or(folder),
            p.metadata.title.clone(),
            p.metadata.subtitle.clone(),
            episode_media(&p, &paths),
            rendered_state(&dir, p.revision),
            crate::ytlink::badge(&dir, &p),
            p.metadata.title_options.clone(),
        ),
        Err(e) => {
            tracing::warn!("gallery: cannot read {}: {e}", file.display());
            (
                folder,
                String::new(),
                None,
                EpisodeMedia::Unknown,
                Rendered::No,
                None,
                Vec::new(),
            )
        }
    };
    let cover = choose_cover(&dir, number, series_logo);
    Some(EpisodeEntry {
        number,
        dir,
        title,
        subtitle,
        edited,
        cover,
        media,
        duplicate: false,
        preparing: crate::prepare::claimed_by_other(&paths).is_some(),
        rendered,
        youtube,
        title_options,
    })
}

/// Flags every episode whose number another episode of the series also has.
fn mark_duplicates(episodes: &mut [EpisodeEntry]) {
    let numbers: Vec<u32> = episodes.iter().map(|e| e.number).collect();
    for e in episodes.iter_mut() {
        e.duplicate = numbers.iter().filter(|n| **n == e.number).count() > 1;
    }
}

/// Reads one series' episodes.
fn scan_series(list: &SeriesList, series: &Series) -> SeriesEntry {
    let dir = list
        .dir_of(&series.id)
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let logo = |kind| logos::path(list, &series.id, kind).map(ImageRef::of);
    let (series_logo, game_logo) = (logo(LogoKind::Series), logo(LogoKind::Game));
    let mut episodes: Vec<EpisodeEntry> = std::fs::read_dir(dir.join(EPISODES_DIR))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let n = parse_episode_folder(&e.file_name().to_string_lossy())?;
            scan_episode(e.path(), n, series_logo.as_ref())
        })
        .collect();
    sort_episodes(&mut episodes);
    mark_duplicates(&mut episodes);
    let latest = episodes.iter().max_by_key(|e| e.edited);
    let (activity, cover) = match latest {
        // An episode with no image of its own shows the series logo.
        Some(e) if e.cover == Cover::Placeholder => (
            e.edited,
            series_logo.clone().map_or(Cover::Placeholder, Cover::Logo),
        ),
        Some(e) => (e.edited, e.cover.clone()),
        None => (
            None,
            series_logo.clone().map_or(Cover::Placeholder, Cover::Logo),
        ),
    };
    SeriesEntry {
        series: series.clone(),
        next_episode: series
            .last_episode
            .max(list.highest_episode_folder(&series.id))
            .max(episodes.iter().map(|e| e.number).max().unwrap_or(0))
            .saturating_add(1),
        dir,
        episodes,
        activity,
        cover,
        series_logo,
        game_logo,
    }
}

/// Reads the whole library.
pub fn scan(list: &SeriesList) -> LibraryScan {
    let mut series: Vec<SeriesEntry> = list.series.iter().map(|s| scan_series(list, s)).collect();
    sort_series(&mut series);
    LibraryScan {
        series,
        outros: scan_outros(list),
        videos: scan_videos(list),
    }
}

/// [`scan`] of the library folder `root`.
pub fn scan_dir(root: &Path) -> Result<LibraryScan> {
    Ok(scan(&SeriesList::load_from(root)?))
}

/// Size of `.vodsmith/cover.jpg`.
pub const COVER_SIZE: (u32, u32) = (480, 270);

/// A PNG frame as the 480x270 cover JPG (cropped to 16:9).
pub fn encode_cover(png: &[u8]) -> Result<Vec<u8>> {
    let bad = |e: image::ImageError| MediaError::Invalid(format!("cover frame: {e}"));
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png).map_err(bad)?;
    let rgb = img
        .resize_to_fill(
            COVER_SIZE.0,
            COVER_SIZE.1,
            image::imageops::FilterType::Triangle,
        )
        .to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&rgb)
        .map_err(bad)?;
    Ok(out)
}

/// Saves `.vodsmith/cover.jpg` from the proxy of the video showing at timeline
/// time `at`. `Ok(false)`: nothing to show there or no proxy yet. Decodes a
/// frame with GStreamer, so call it on a worker.
pub fn save_cover(project: &Project, paths: &ProjectPaths, at: Ns) -> Result<bool> {
    let Some((asset, source_t)) = project.timeline_to_source(at) else {
        return Ok(false);
    };
    let Some(asset) = project.assets.iter().find(|a| a.id == asset) else {
        return Ok(false);
    };
    let video = video_path(&proxy_dir(paths, &asset.cache_key));
    if !video.is_file() {
        return Ok(false);
    }
    let frame = FrameGrabber::open(&video)?.grab(source_t)?;
    let jpg = encode_cover(&frame.png)?;
    write_atomic(&paths.state_dir().join(COVER_FILE), &jpg)?;
    Ok(true)
}

/// "just now", "5 minutes ago", "yesterday", "3 days ago", ...
pub fn relative_time(now: SystemTime, then: SystemTime) -> String {
    let secs = now.duration_since(then).map_or(0, |d| d.as_secs());
    let plural = |n: u64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match secs {
        0..=59 => "just now".to_string(),
        60..=3599 => plural(secs / 60, "minute"),
        3600..=86_399 => plural(secs / 3600, "hour"),
        86_400..=172_799 => "yesterday".to_string(),
        172_800..=2_591_999 => plural(secs / 86_400, "day"),
        2_592_000..=31_535_999 => plural(secs / 2_592_000, "month"),
        _ => plural(secs / 31_536_000, "year"),
    }
}

/// Makes a library id from a name: lowercase letters and digits, runs of
/// anything else become one `_`.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_end_matches('_').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn touch(p: &Path, age_secs: u64) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
        let t = SystemTime::now() - Duration::from_secs(age_secs);
        std::fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    fn logo() -> ImageRef {
        ImageRef {
            path: "/l.png".into(),
            mtime: None,
        }
    }

    #[test]
    fn cover_order_thumbnail_frame_logo_placeholder() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        assert_eq!(choose_cover(d, 2, None), Cover::Placeholder);
        assert_eq!(choose_cover(d, 2, Some(&logo())), Cover::Logo(logo()));
        touch(&d.join(".vodsmith/cover.jpg"), 5);
        assert!(matches!(choose_cover(d, 2, Some(&logo())), Cover::Frame(_)));
        // A thumbnail for another episode does not count.
        touch(&d.join("thumbnails/nj_ep03.jpg"), 5);
        touch(&d.join("thumbnails/nj_ep02.png"), 5);
        assert!(matches!(choose_cover(d, 2, Some(&logo())), Cover::Frame(_)));
        touch(&d.join("thumbnails/nj_ep02.jpg"), 50);
        touch(&d.join("thumbnails/nj_v2_ep2.jpg"), 5);
        match choose_cover(d, 2, Some(&logo())) {
            Cover::Thumbnail(i) => assert!(i.path.ends_with("nj_v2_ep2.jpg"), "newest wins"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn cover_is_480_by_270_jpeg() {
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            320,
            320,
            image::Rgb([9, 9, 9]),
        ))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
        let jpg = encode_cover(&png).unwrap();
        let img = image::load_from_memory_with_format(&jpg, image::ImageFormat::Jpeg).unwrap();
        assert_eq!((img.width(), img.height()), COVER_SIZE);
        assert!(encode_cover(b"nope").is_err());
    }

    #[test]
    fn thumbnail_names() {
        assert_eq!(thumbnail_episode("nj_ep02.jpg"), Some(2));
        assert_eq!(thumbnail_episode("NJ_EP123.JPG"), Some(123));
        assert_eq!(thumbnail_episode("nj_ep.jpg"), None);
        assert_eq!(thumbnail_episode("nj_ep2x.jpg"), None);
        assert_eq!(thumbnail_episode("ep2.jpg"), None);
    }

    fn entry(id: &str, name: &str, age: Option<u64>) -> SeriesEntry {
        SeriesEntry {
            series: Series {
                id: id.into(),
                name: name.into(),
                ..Default::default()
            },
            dir: PathBuf::new(),
            next_episode: 1,
            episodes: Vec::new(),
            activity: age.map(|a| SystemTime::now() - Duration::from_secs(a)),
            cover: Cover::Placeholder,
            series_logo: None,
            game_logo: None,
        }
    }

    #[test]
    fn series_sort_by_activity_then_name() {
        let mut v = vec![
            entry("z", "zeta", None),
            entry("a", "Alpha", None),
            entry("old", "Old", Some(1000)),
            entry("new", "New", Some(10)),
        ];
        sort_series(&mut v);
        let ids: Vec<&str> = v.iter().map(|s| s.series.id.as_str()).collect();
        assert_eq!(ids, ["new", "old", "a", "z"]);
    }

    #[test]
    fn the_last_export_says_whether_a_project_is_rendered() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path();
        assert_eq!(rendered_state(dir, 3), Rendered::No);
        std::fs::create_dir_all(dir.join(".vodsmith")).unwrap();
        std::fs::write(dir.join(".vodsmith/last-export.json"), r#"{"revision": 3}"#).unwrap();
        assert_eq!(rendered_state(dir, 3), Rendered::Current);
        assert_eq!(rendered_state(dir, 4), Rendered::Changed, "edited since");
    }

    /// A `last-export.json` from before range exports were kept apart may
    /// record an excerpt: the episode is not rendered.
    #[test]
    fn an_old_range_export_does_not_count_as_rendered() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path();
        std::fs::create_dir_all(dir.join(".vodsmith")).unwrap();
        let range = r#"{"start": 0, "end": 1000000000}"#;
        std::fs::write(
            dir.join(".vodsmith/last-export.json"),
            format!(r#"{{"request": {{"out": "/o/a.mp4", "range": {range}}}, "revision": 3}}"#),
        )
        .unwrap();
        assert_eq!(rendered_state(dir, 3), Rendered::No);
        assert!(last_full_export(dir).is_none());
        std::fs::write(
            dir.join(".vodsmith/last-export.json"),
            r#"{"request": {"out": "/o/a.mp4", "range": null}, "revision": 3}"#,
        )
        .unwrap();
        assert_eq!(rendered_state(dir, 3), Rendered::Current);
    }

    #[test]
    fn episodes_newest_first_and_labels() {
        let mk = |n| EpisodeEntry {
            number: n,
            dir: PathBuf::new(),
            title: String::new(),
            subtitle: None,
            edited: None,
            cover: Cover::Placeholder,
            media: EpisodeMedia::Online,
            duplicate: false,
            preparing: false,
            rendered: Rendered::No,
            youtube: None,
            title_options: Vec::new(),
        };
        let mut v = vec![mk(2), mk(10), mk(1)];
        sort_episodes(&mut v);
        assert_eq!(v.iter().map(|e| e.number).collect::<Vec<_>>(), [10, 2, 1]);
        assert_eq!(episode_label(35, Some(" The Gate "), "T"), "#35 The Gate");
        assert_eq!(episode_label(35, None, "Spirit #35"), "Spirit #35");
        assert_eq!(episode_label(35, Some(""), ""), "Episode 35");
    }

    #[test]
    fn relative_times_and_slugs() {
        let now = SystemTime::now();
        let ago = |s| relative_time(now, now - Duration::from_secs(s));
        assert_eq!(ago(5), "just now");
        assert_eq!(ago(120), "2 minutes ago");
        assert_eq!(ago(3600), "1 hour ago");
        assert_eq!(ago(100_000), "yesterday");
        assert_eq!(ago(5 * 86_400), "5 days ago");
        assert_eq!(slugify("Spirit of Brightvale!"), "spirit_of_brightvale");
        assert_eq!(slugify("  --A  b "), "a_b");
        assert_eq!(slugify("***"), "");
    }

    #[test]
    fn scan_reads_episodes_newest_first_with_activity() {
        let t = tempfile::tempdir().unwrap();
        let mut list = SeriesList::load_from(t.path()).unwrap();
        for id in ["a", "b", "c"] {
            list.add(Series {
                id: id.into(),
                name: id.to_uppercase(),
                ..Default::default()
            })
            .unwrap();
        }
        let ep = |id: &str, n: u32| list.episode_dir(id, n).unwrap();
        for (id, n, age) in [("a", 1, 900), ("a", 2, 800), ("b", 7, 10)] {
            let dir = ep(id, n);
            io::create(
                &dir,
                vodsmith_core::model::ProjectSettings::new(
                    vodsmith_core::time::FrameRate::new(60, 1),
                    1920,
                    1080,
                ),
            )
            .unwrap();
            let f = dir.join("project.vodsmith.json");
            std::fs::File::options()
                .write(true)
                .open(&f)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
        }
        // A folder without a project is not an episode.
        std::fs::create_dir_all(ep("c", 1)).unwrap();
        let scan = scan(&list);
        let ids: Vec<&str> = scan.series.iter().map(|s| s.series.id.as_str()).collect();
        assert_eq!(ids, ["b", "a", "c"]);
        assert_eq!(scan.series[0].latest_episode(), Some(7));
        assert_eq!(scan.series[0].next_episode, 8);
        let a: Vec<u32> = scan.series[1].episodes.iter().map(|e| e.number).collect();
        assert_eq!(a, [2, 1]);
        assert!(scan.series[2].episodes.is_empty());
        assert_eq!(scan.series[1].episodes[0].media, EpisodeMedia::Online);
        assert!(!scan.series[0].episodes[0].preparing);

        // Another live process (pid 1) preparing b #7.
        std::fs::write(ep("b", 7).join(".vodsmith/prepare.claim"), "1").unwrap();
        assert!(super::scan(&list).series[0].episodes[0].preparing);
    }

    /// A library from before the rename to VODsmith (`series.cutline.json`,
    /// `project.cutline.json` + `.cutline/`) lists next to new ones, and the
    /// old files keep their names when the app writes them.
    #[test]
    fn the_library_lists_legacy_and_new_series_and_episodes() {
        let t = tempfile::tempdir().unwrap();
        let mut list = SeriesList::load_from(t.path()).unwrap();
        for id in ["old", "new"] {
            list.add(Series {
                id: id.into(),
                name: id.to_uppercase(),
                ..Default::default()
            })
            .unwrap();
        }
        project_with(&list.episode_dir("old", 1).unwrap(), Some(1));
        project_with(&list.episode_dir("old", 2).unwrap(), Some(2));
        project_with(&list.episode_dir("new", 1).unwrap(), Some(1));
        // Make "old" (and its first episode) as an older build left them.
        let old = t.path().join("old");
        std::fs::rename(
            old.join("series.vodsmith.json"),
            old.join("series.cutline.json"),
        )
        .unwrap();
        let ep1 = list.episode_dir("old", 1).unwrap();
        std::fs::rename(
            ep1.join("project.vodsmith.json"),
            ep1.join("project.cutline.json"),
        )
        .unwrap();
        std::fs::rename(ep1.join(".vodsmith"), ep1.join(".cutline")).unwrap();
        touch(&ep1.join(".cutline/cover.jpg"), 5);

        let mut list = SeriesList::load_from(t.path()).unwrap();
        let mut ids: Vec<&str> = list.series.iter().map(|s| s.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["new", "old"]);
        let scan = scan(&list);
        let count = |id: &str| {
            scan.series
                .iter()
                .find(|s| s.series.id == id)
                .unwrap()
                .episodes
                .len()
        };
        assert_eq!((count("old"), count("new")), (2, 1));
        let e1 = scan
            .series
            .iter()
            .flat_map(|s| &s.episodes)
            .find(|e| e.dir == ep1)
            .unwrap();
        assert!(matches!(&e1.cover, Cover::Frame(i) if i.path.ends_with(".cutline/cover.jpg")));

        // Editing the series rewrites the old record in place.
        list.edit("old", |s| s.name = "Renamed".into()).unwrap();
        assert!(old.join("series.cutline.json").is_file());
        assert!(!old.join("series.vodsmith.json").exists());
        let again = SeriesList::load_from(t.path()).unwrap();
        assert_eq!(again.get("old").unwrap().name, "Renamed");
    }

    /// A project in `dir` with `episode` (None: no number).
    fn project_with(dir: &Path, episode: Option<u32>) {
        let (mut p, paths) = io::create(
            dir,
            vodsmith_core::model::ProjectSettings::new(
                vodsmith_core::time::FrameRate::new(60, 1),
                1920,
                1080,
            ),
        )
        .unwrap();
        p.metadata.episode = episode;
        io::save(&p, &paths).unwrap();
    }

    #[test]
    fn episode_number_comes_from_the_project_not_the_folder() {
        let t = tempfile::tempdir().unwrap();
        let mut list = SeriesList::load_from(t.path()).unwrap();
        list.add(Series {
            id: "demo".into(),
            name: "DEMO".into(),
            ..Default::default()
        })
        .unwrap();
        let ep = |n: u32| list.episode_dir("demo", n).unwrap();
        // ep001 holds episode 35; ep002 has no number; ep003 is a duplicate
        // pair of 35 in a suffixed folder.
        project_with(&ep(1), Some(35));
        project_with(&ep(2), None);
        let dup = ep(3).with_file_name("ep001-2");
        project_with(&dup, Some(35));
        touch(&ep(1).join("thumbnails/demo_ep35.jpg"), 5);
        touch(&ep(1).join("thumbnails/demo_ep01.jpg"), 5);
        let scan = scan(&list);
        let s = &scan.series[0];
        assert_eq!(s.latest_episode(), Some(35));
        assert_eq!(s.next_episode, 36);
        let mut nums: Vec<u32> = s.episodes.iter().map(|e| e.number).collect();
        nums.sort();
        assert_eq!(nums, [2, 35, 35]);
        let by = |d: &Path| s.episodes.iter().find(|e| e.dir == d).unwrap();
        match &by(&ep(1)).cover {
            Cover::Thumbnail(i) => assert!(i.path.ends_with("demo_ep35.jpg")),
            other => panic!("{other:?}"),
        }
        assert!(by(&ep(1)).duplicate && by(&dup).duplicate);
        assert!(!by(&ep(2)).duplicate, "folder number 2 is the fallback");
        assert_eq!(list.next_episode("demo"), Some(36));
    }
}
