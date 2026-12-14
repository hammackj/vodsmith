//! The episode thumbnail from the series' layout: renders and exports the JPG and sidecar like
//! [`render::export_layout_jpg`], then moves the series counters the way
//! the Krita route does (`SeriesList::record_completed`), so the gallery
//! finds `<name>_ep<NN>.jpg` as the episode's cover.
//!
//! Unlike the Krita route there is no `.kra`, so `last_episode_kra` is left
//! alone: the next Krita thumbnail still starts from the last real `.kra`.

use std::path::Path;

use vodsmith_core::io::ProjectPaths;
use vodsmith_core::series::Series;
use vodsmith_core::thumblayout::FramePlacement;

use super::render::{self, ExportedLayout, LayoutExport, ThumbSidecar};
use crate::error::{MediaError, Result};
use crate::series::SeriesList;

/// What to export for one episode.
pub struct EpisodeThumb<'a> {
    pub paths: &'a ProjectPaths,
    /// The series id (the file stem part).
    pub series_id: &'a str,
    pub episode: u32,
    /// The episode's own title (`{ep_title}`), e.g. the project subtitle.
    pub title: Option<&'a str>,
    pub title_override: Option<&'a str>,
    pub frame: &'a Path,
    pub placement: FramePlacement,
}

/// What was done.
#[derive(Clone, Debug)]
pub struct EpisodeExported {
    pub layout: ExportedLayout,
    /// The series record changed (counter moved).
    pub series_recorded: bool,
}

/// Exports the episode thumbnail from the layout of `series_id` in `list`
/// and records the episode as completed. Runs a render: call it on a worker.
pub fn export_episode(list: &mut SeriesList, req: &EpisodeThumb<'_>) -> Result<EpisodeExported> {
    let series = list
        .get(req.series_id)
        .cloned()
        .ok_or_else(|| MediaError::Invalid(format!("no series {:?}", req.series_id)))?;
    let series_dir = list
        .dir_of(req.series_id)
        .map(Path::to_path_buf)
        .ok_or_else(|| MediaError::Invalid(format!("no folder for series {:?}", req.series_id)))?;
    let layout = render::export_layout_jpg(&LayoutExport {
        paths: req.paths,
        name: req.series_id,
        series: &series,
        series_dir: &series_dir,
        episode: req.episode,
        title: req.title,
        title_override: req.title_override,
        frame: req.frame,
        placement: req.placement,
    })?;
    let series_recorded = match list.record_completed(req.series_id, req.episode, None) {
        Ok(changed) => changed,
        Err(e) => {
            tracing::warn!("could not update the series record: {e}");
            false
        }
    };
    Ok(EpisodeExported {
        layout,
        series_recorded,
    })
}

/// Which way an episode thumbnail is made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoRoute {
    Layout,
    Krita,
}

/// The series names a Krita template (relative or absolute, see
/// [`crate::thumb::make::stored_path`]); a blank entry counts as none. Whether
/// the file still exists is checked where it is used.
pub fn has_krita_template(series: &Series) -> bool {
    series
        .thumbnail_template
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty())
}

/// The default route for a series: the layout only when the series
/// has one and no Krita template (an existing Krita flow stays the
/// default when both exist); Krita otherwise, also for no series. The CLI,
/// the API and the editor's thumbnail picker share this decision.
pub fn auto_route(series: Option<&Series>) -> AutoRoute {
    match series {
        Some(s) if s.thumbnail_layout.is_some() && !has_krita_template(s) => AutoRoute::Layout,
        _ => AutoRoute::Krita,
    }
}

/// The saved choices of the episode's thumbnail, if it was made from the
/// layout.
pub fn saved_choices(paths: &ProjectPaths, series_id: &str, episode: u32) -> Option<ThumbSidecar> {
    render::read_sidecar(&render::sidecar_path(paths, series_id, episode)).ok()
}

#[cfg(test)]
mod tests;
