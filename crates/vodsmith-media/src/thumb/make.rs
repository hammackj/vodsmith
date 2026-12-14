//! Make a thumbnail from a Krita template.
//!
//! The series' `.kra` is never modified. Each episode gets its own copy,
//! `<project>/thumbnails/<name>_ep<NN>.kra`, made from the previous
//! episode's `.kra` when the series knows it (`last_episode_kra`), else from
//! the series' `thumbnail_template`. On that copy:
//! 1. the frame (or any image) is added as a paint layer directly above the
//!    top background layer, scaled to cover the document and centred;
//! 2. the vector layer whose only text is a number gets the episode number;
//! 3. the `.kra` is saved and `<name>_ep<NN>.jpg` (at most 2 MB) is
//!    exported next to it.
//!
//! `<name>` is the series id, or the project folder name without a series;
//! the gallery finds the cover by `*_ep<NN>.jpg`.
//! The split between Rust and headless Krita is described in [`crate::kra`].

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::series::Series;

use crate::error::{MediaError, Result};
use crate::framegrab::{safe_name, thumbnails_dir};
use crate::kra::{self, ExportedJpg};

/// Where the `.kra` to start from came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TemplateSource {
    /// Given on the command line.
    Chosen,
    /// The previous episode's `.kra` (`last_episode_kra`), so the tweaks
    /// made in Krita last time carry forward.
    PreviousEpisode,
    /// The series' `thumbnail_template`.
    SeriesTemplate,
}

impl TemplateSource {
    pub fn label(self) -> &'static str {
        match self {
            TemplateSource::Chosen => "the chosen template",
            TemplateSource::PreviousEpisode => "the previous episode's thumbnail",
            TemplateSource::SeriesTemplate => "the series template",
        }
    }
}

/// The `.kra` the episode copy is made from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateChoice {
    pub path: PathBuf,
    pub source: TemplateSource,
}

fn invalid(msg: impl Into<String>) -> MediaError {
    MediaError::Invalid(msg.into())
}

/// The file a stored series path names: absolute paths as they are
/// (e.g. a `.kra` outside the series folder), relative ones against the
/// series folder. Without a folder a relative path stays relative.
pub fn resolve_stored_path(series_dir: Option<&Path>, stored: &str) -> PathBuf {
    let p = Path::new(stored);
    match series_dir {
        Some(dir) if !p.is_absolute() => dir.join(p),
        _ => p.to_path_buf(),
    }
}

/// How to store `file` in the series record: relative to the series
/// folder with `/` separators when it is inside it (so a moved or relinked
/// folder keeps working, as logos do), the absolute path otherwise.
pub fn stored_path(series_dir: &Path, file: &Path) -> String {
    let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let (dir, file) = (abs(series_dir), abs(file));
    let rel = file
        .strip_prefix(&dir)
        .map(Path::to_path_buf)
        .ok()
        .or_else(|| {
            // The folder or the file reached through a symlink.
            let (d, f) = (dir.canonicalize().ok()?, file.canonicalize().ok()?);
            f.strip_prefix(&d).map(Path::to_path_buf).ok()
        })
        .filter(|r| !r.as_os_str().is_empty());
    match rel {
        Some(rel) => rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/"),
        None => file.display().to_string(),
    }
}

/// The series' Krita template as a path, whichever way it is stored.
pub fn series_template_path(series: &Series, series_dir: Option<&Path>) -> Option<PathBuf> {
    series
        .thumbnail_template
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(|t| resolve_stored_path(series_dir, t))
}

/// Picks the `.kra` to copy: `chosen` (which must exist), else the previous
/// episode's file when it exists and is not `target` itself, else the
/// series template.
pub fn resolve_template(
    series: Option<&Series>,
    series_dir: Option<&Path>,
    target: &Path,
    chosen: Option<&Path>,
) -> Result<TemplateChoice> {
    if let Some(p) = chosen {
        if !p.is_file() {
            return Err(invalid(format!(
                "the template {} does not exist",
                p.display()
            )));
        }
        return Ok(TemplateChoice {
            path: p.to_path_buf(),
            source: TemplateSource::Chosen,
        });
    }
    let series = series.ok_or_else(|| {
        invalid(
            "the project has no series, so there is no thumbnail template; \
             give one with --template",
        )
    })?;
    let existing = |s: &Option<String>| {
        s.as_deref()
            .map(|s| resolve_stored_path(series_dir, s))
            .filter(|p| p.is_file() && p != target)
    };
    if let Some(path) = existing(&series.last_episode_kra) {
        return Ok(TemplateChoice {
            path,
            source: TemplateSource::PreviousEpisode,
        });
    }
    if let Some(path) = existing(&series.thumbnail_template) {
        return Ok(TemplateChoice {
            path,
            source: TemplateSource::SeriesTemplate,
        });
    }
    Err(invalid(format!(
        "series {:?} has no usable thumbnail template (set it with `vodsmith series edit {} \
         --thumbnail-template FILE.kra`) and no previous episode's thumbnail; \
         or give one with --template",
        series.id, series.id
    )))
}

/// `<name>_ep<NN>`: the stem of the episode's `.kra` and `.jpg`.
pub fn episode_stem(name: &str, episode: u32) -> String {
    format!("{}_ep{episode:02}", safe_name(name))
}

/// `<exports>/<name>-<NN>/<name>-<NN>.jpg`: the episode's thumbnail beside
/// its rendered video, in the export folder setting (else the project's
/// `.vodsmith/exports`), named like the render.
pub fn beside_video_jpg(paths: &ProjectPaths, name: &str, episode: u32) -> PathBuf {
    let render = vodsmith_core::series::render_file_name(&safe_name(name), episode);
    let stem = render.trim_end_matches(".mp4");
    // This crate's tests never write to the user's export folder.
    let root = if cfg!(test) {
        None
    } else {
        crate::library::exports_root()
    };
    root.unwrap_or_else(|| paths.exports_dir())
        .join(stem)
        .join(format!("{stem}.jpg"))
}

/// Copies the exported thumbnail (and its PNG) beside the episode's
/// rendered video, so everything to upload is in one folder, and records
/// where in `jpg`. Failing does not fail the export: returns the warning.
pub fn copy_beside_video(
    paths: &ProjectPaths,
    name: &str,
    episode: u32,
    jpg: &mut ExportedJpg,
) -> Option<String> {
    let target = beside_video_jpg(paths, name, episode);
    let copy = || -> Result<()> {
        let dir = target.parent().unwrap_or(&target);
        std::fs::create_dir_all(dir).map_err(|e| MediaError::io(dir, e))?;
        let bytes = std::fs::read(&jpg.path).map_err(|e| MediaError::io(&jpg.path, e))?;
        crate::library::write_atomic(&target, &bytes)?;
        let png = target.with_extension("png");
        match &jpg.png {
            Some(src) => {
                let bytes = std::fs::read(src).map_err(|e| MediaError::io(src, e))?;
                crate::library::write_atomic(&png, &bytes)?;
            }
            // An older PNG would be a different picture.
            None => {
                let _ = std::fs::remove_file(&png);
            }
        }
        Ok(())
    };
    match copy() {
        Ok(()) => {
            jpg.beside_video = Some(target);
            None
        }
        Err(e) => Some(format!(
            "the thumbnail was not copied beside the video ({}): {e}",
            target.display()
        )),
    }
}

/// `(<project>/thumbnails/<stem>.kra, <project>/thumbnails/<stem>.jpg)`
pub fn episode_files(paths: &ProjectPaths, name: &str, episode: u32) -> (PathBuf, PathBuf) {
    let stem = episode_stem(name, episode);
    let dir = thumbnails_dir(paths);
    (
        dir.join(format!("{stem}.kra")),
        dir.join(format!("{stem}.jpg")),
    )
}

/// The number change made in the template copy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NumberChange {
    pub layer: String,
    pub old: u32,
    pub new: u32,
}

/// What [`make`] needs.
#[derive(Clone, Debug)]
pub struct MakeRequest<'a> {
    pub paths: &'a ProjectPaths,
    /// The series id, or the project folder name when there is no series.
    pub name: String,
    /// The episode number; `None`: the template's number plus one.
    pub episode: Option<u32>,
    /// The picture for the background layer (a grabbed frame, a screenshot).
    pub image: PathBuf,
    pub template: TemplateChoice,
    /// Replace the episode's `.kra` when it already exists.
    pub replace: bool,
}

/// What [`make`] did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Made {
    pub kra: PathBuf,
    pub jpg: ExportedJpg,
    pub episode: u32,
    /// The episode number was not given and came from the template (+ 1).
    pub episode_assumed: bool,
    pub template: TemplateChoice,
    /// The name of the new layer.
    pub layer: String,
    /// The layer the new one sits directly above.
    pub above: String,
    /// `None` when the template has no number layer.
    pub number: Option<NumberChange>,
    pub notes: Vec<String>,
}

/// Removes the scratch folder when done.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Makes the episode's `.kra` and JPG. Runs headless Krita (several
/// seconds): call it on a worker.
pub fn make(req: &MakeRequest) -> Result<Made> {
    make_cancellable(req, None)
}

/// [`make`] that stops headless Krita promptly once `cancel` is set.
pub fn make_cancellable(req: &MakeRequest, cancel: Option<&AtomicBool>) -> Result<Made> {
    let template = &req.template;
    let info = kra::inspect(&template.path)?;
    let doc = &info.doc;
    if doc.colorspace != "RGBA" {
        return Err(invalid(format!(
            "the template is {} ({}); only 8-bit RGBA documents are supported",
            doc.colorspace,
            template.path.display()
        )));
    }
    let (episode, episode_assumed) = match (req.episode, &info.number) {
        (Some(n), _) => (n, false),
        (None, Some(n)) => (n.number.saturating_add(1), true),
        (None, None) => {
            return Err(invalid(
                "no episode number is set and the template has no number layer to count on; \
                 set the episode (`vodsmith episode --number N`)",
            ));
        }
    };
    if episode == 0 {
        return Err(invalid("episode numbers start at 1"));
    }
    let (kra_path, jpg_path) = episode_files(req.paths, &req.name, episode);
    if kra_path.exists() && !req.replace {
        return Err(MediaError::AlreadyExists(kra_path));
    }
    let above_index = kra::insertion_point(doc)
        .ok_or_else(|| invalid(format!("{} has no layers", template.path.display())))?;
    let above_name = doc.layers[above_index].name.clone();

    let img = image::open(&req.image).map_err(|e| {
        invalid(format!(
            "cannot read the image {}: {e}",
            req.image.display()
        ))
    })?;
    let layer = kra::layer_name_for(&req.image);

    let work =
        req.paths
            .state_dir()
            .join("tmp")
            .join(format!("thumb-{}-{}", std::process::id(), episode));
    let _scratch = Scratch(work.clone());
    std::fs::create_dir_all(&work).map_err(|e| MediaError::io(&work, e))?;
    let raw_path = work.join("frame.bgra");
    std::fs::write(&raw_path, kra::cover_bgra(&img, doc.width, doc.height))
        .map_err(|e| MediaError::io(&raw_path, e))?;

    // 1. the copy with the new number (Rust, in the ZIP)
    let edited = work.join("in.kra");
    let mut notes = Vec::new();
    let number = match &info.number {
        Some(n) => {
            kra::copy_with_number(&template.path, &edited, Some((n, episode)))?;
            Some(NumberChange {
                layer: n.layer_name.clone(),
                old: n.number,
                new: episode,
            })
        }
        None => {
            kra::copy_with_number(&template.path, &edited, None)?;
            notes.push(
                "the template has no vector layer whose only text is a number; \
                 the episode number was not changed"
                    .to_string(),
            );
            None
        }
    };
    // 2. the new layer (headless Krita)
    let saved = work.join("out.kra");
    kra::add_layer_cancellable(
        &edited,
        &saved,
        &raw_path,
        &layer,
        (above_index, &above_name),
        &work,
        cancel,
    )?;
    // 3. the episode's files
    let dir = thumbnails_dir(req.paths);
    std::fs::create_dir_all(&dir).map_err(|e| MediaError::io(&dir, e))?;
    std::fs::rename(&saved, &kra_path).map_err(|e| MediaError::io(&kra_path, e))?;
    let mut jpg = kra::export_jpg(&kra_path, &jpg_path)?;
    notes.extend(copy_beside_video(req.paths, &req.name, episode, &mut jpg));
    if (jpg.width, jpg.height) != (doc.width, doc.height) {
        notes.push(format!(
            "the exported picture is {}x{}, the document is {}x{}",
            jpg.width, jpg.height, doc.width, doc.height
        ));
    }
    Ok(Made {
        kra: kra_path,
        jpg,
        episode,
        episode_assumed,
        template: template.clone(),
        layer,
        above: above_name,
        number,
        notes,
    })
}

/// Step 4 alone: exports the JPG again from the episode's `.kra` after it was
/// changed in Krita. `kra` defaults to `<project>/thumbnails/<stem>.kra`.
pub fn export_again(
    paths: &ProjectPaths,
    name: &str,
    episode: u32,
    kra: Option<&Path>,
) -> Result<ExportedJpg> {
    let (default_kra, jpg) = episode_files(paths, name, episode);
    let kra = kra.unwrap_or(&default_kra);
    if !kra.is_file() {
        return Err(invalid(format!(
            "{} does not exist; make the thumbnail first (`vodsmith thumbnail make`)",
            kra.display()
        )));
    }
    let mut jpg = kra::export_jpg(kra, &jpg)?;
    if let Some(w) = copy_beside_video(paths, name, episode, &mut jpg) {
        tracing::warn!("{w}");
    }
    Ok(jpg)
}

#[cfg(test)]
mod tests;
