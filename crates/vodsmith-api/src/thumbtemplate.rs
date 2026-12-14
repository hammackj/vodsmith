//! The thumbnail from the series' layout over the API:
//! `POST /v1/thumbnail/render` (MCP `render_thumbnail`) and
//! `GET /v1/thumbnail/layout` (MCP `get_thumbnail_layout`).
//!
//! `render_thumbnail` uses the series' thumbnail layout when it has one and
//! falls back to the Krita route (`make_thumbnail`) when it has not.
//! The layout route is `vodsmith_media::thumbepisode::export_episode`, the
//! very call the editor's template window makes, with the placement and
//! title the editor saved in the sidecar, so the same inputs give the same
//! JPG. Editing the layout stays a user action: there is no tool for it.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use vodsmith_core::series::Series;
use vodsmith_core::thumblayout::{
    Anchor, AssetRef, FramePlacement, Preset, Slot, SlotKind, ThumbLayout,
};
use vodsmith_media::kra::ExportedJpg;
use vodsmith_media::thumbepisode::{self, EpisodeThumb};

use crate::server::{ApiError, AppState, OpResult, Reply, respond_op};
use crate::thumbnail::{
    AuthorParam, MakeResult, MakeThumbnailParams, make_op, media_error, series_list,
};
use crate::write::handle;

/// Which way to make the thumbnail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThumbRoute {
    /// The layout when the series has one and no Krita template, else Krita
    /// (what the editor offers by default).
    #[default]
    Auto,
    /// The series' thumbnail layout; an error when it has none.
    Layout,
    /// The Krita template.
    Krita,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenderThumbnailParams {
    /// The background frame: an image file (a frame from `grab_frame`, or a
    /// game screenshot). Without it the frame the episode's thumbnail was last
    /// made from is used (layout route), else this is an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<String>,
    /// Replaces `{ep_title}` on the thumbnail only (layout route). Without
    /// it the title saved with the episode's last thumbnail, else the
    /// project's subtitle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// `auto` (default), `layout` or `krita`.
    #[serde(default)]
    pub route: ThumbRoute,
    /// Krita route: a `.kra` to start from (see `make_thumbnail`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Krita route: replace the episode's `.kra` when it exists.
    #[serde(default)]
    pub replace: bool,
    /// Krita route: save an assumed episode number to the project.
    #[serde(default)]
    pub save_episode: bool,
    /// Who the episode write is recorded as (Krita route); default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// What `render_thumbnail` answers with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RenderResult {
    /// The route taken: `layout` or `krita`.
    pub route: ThumbRoute,
    pub jpg: ExportedJpg,
    /// Layout route: the frame used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<PathBuf>,
    /// Layout route: the title override in effect, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Layout route: where the frame sits (zoom and pan).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement: Option<FramePlacement>,
    /// Layout route: the file with those choices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidecar: Option<PathBuf>,
    /// Layout route: things that did not draw (a missing font or logo).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// The series counter moved.
    pub series_recorded: bool,
    /// Krita route: everything `make_thumbnail` reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub krita: Option<MakeResult>,
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

fn absolute(p: &str) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| PathBuf::from(p))
}

pub(crate) async fn render_op(st: AppState, q: RenderThumbnailParams) -> OpResult<RenderResult> {
    // Decide the route first (cheap), then run the one that applies.
    let probe = st.clone();
    let (auto_layout, has_layout, revision) = tokio::task::spawn_blocking(move || {
        let (meta, dir) = probe
            .shared
            .read(|s| (s.project().metadata.clone(), s.paths().root().to_path_buf()));
        let series = meta
            .series
            .as_deref()
            .and_then(|id| series_list(&probe, &dir).get(id).cloned());
        let has = series
            .as_ref()
            .is_some_and(|s| s.thumbnail_layout.is_some());
        let auto = thumbepisode::auto_route(series.as_ref()) == thumbepisode::AutoRoute::Layout;
        (auto, has, probe.shared.revision())
    })
    .await
    .map_err(|e| ApiError::Internal(format!("task failed: {e}")))?;
    let layout = match q.route {
        ThumbRoute::Layout if !has_layout => {
            return Err(bad(
                "the project's series has no thumbnail layout (set one up in the editor, or use route `krita`)",
            ));
        }
        ThumbRoute::Layout => true,
        ThumbRoute::Krita => false,
        ThumbRoute::Auto => auto_layout,
    };
    if !layout {
        let image = q
            .frame
            .clone()
            .ok_or_else(|| bad("give `frame`, the image for the Krita thumbnail"))?;
        let made = make_op(
            st,
            MakeThumbnailParams {
                from_frame: None,
                image: Some(image),
                template: q.template,
                replace: q.replace,
                save_episode: q.save_episode,
                author: q.author,
                expected_revision: q.expected_revision,
            },
        )
        .await?;
        let m = made.data;
        return Ok(Reply {
            revision: made.revision,
            data: RenderResult {
                route: ThumbRoute::Krita,
                jpg: m.made.jpg.clone(),
                frame: None,
                title: None,
                placement: None,
                sidecar: None,
                warnings: Vec::new(),
                series_recorded: m.series_recorded,
                krita: Some(m),
            },
        });
    }
    tokio::task::spawn_blocking(move || render_layout(&st, &q, revision))
        .await
        .map_err(|e| ApiError::Internal(format!("task failed: {e}")))?
}

fn render_layout(
    st: &AppState,
    q: &RenderThumbnailParams,
    revision: u64,
) -> OpResult<RenderResult> {
    let (meta, root) = st
        .shared
        .read(|s| (s.project().metadata.clone(), s.paths().clone()));
    let paths = vodsmith_core::io::ProjectPaths::new(
        std::path::absolute(root.root()).unwrap_or_else(|_| root.root().to_path_buf()),
    );
    let series_id = meta
        .series
        .clone()
        .ok_or_else(|| bad("the project has no series (`set_episode`)"))?;
    let episode = meta
        .episode
        .ok_or_else(|| bad("the project has no episode number (`set_episode`)"))?;
    let mut list = series_list(st, paths.root());
    let saved = thumbepisode::saved_choices(&paths, &series_id, episode);
    // The frame: given, else the one the episode was last made from.
    let frame = match (&q.frame, &saved) {
        (Some(f), _) => absolute(f),
        (None, Some(s)) if s.frame.is_file() => s.frame.clone(),
        _ => return Err(bad("give `frame`, an image file for the thumbnail")),
    };
    if !frame.is_file() {
        return Err(bad(format!("`frame` {} does not exist", frame.display())));
    }
    // As the editor does: the placement only carries over for the same frame.
    let placement = saved
        .as_ref()
        .filter(|s| s.frame == frame)
        .map_or_else(FramePlacement::default, |s| s.placement);
    let title_override = q
        .title
        .clone()
        .or_else(|| saved.as_ref().and_then(|s| s.title_override.clone()));
    let done = thumbepisode::export_episode(
        &mut list,
        &EpisodeThumb {
            paths: &paths,
            series_id: &series_id,
            episode,
            title: meta.subtitle.as_deref(),
            title_override: title_override.as_deref(),
            frame: &frame,
            placement,
        },
    )
    .map_err(media_error)?;
    let title = title_override.filter(|t| !t.trim().is_empty());
    Ok(Reply {
        revision,
        data: RenderResult {
            route: ThumbRoute::Layout,
            jpg: done.layout.jpg,
            frame: Some(frame),
            title,
            placement: Some(placement),
            sidecar: Some(done.layout.sidecar),
            warnings: done.layout.warnings,
            series_recorded: done.series_recorded,
            krita: None,
        },
    })
}

// ------------------------------------------------------------ the layout

/// One asset a slot draws with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotAsset {
    /// `series_logo`, `game_logo`, `image` or `font`.
    pub kind: String,
    /// Series-relative path; `None` when the logo is not set.
    pub path: Option<String>,
    /// The file exists.
    pub present: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SlotOut {
    pub id: String,
    /// `frame`, `image`, `text` or `panel`.
    pub kind: String,
    pub visible: bool,
    pub z: i32,
    pub anchor: Anchor,
    pub offset: (f64, f64),
    pub width: f64,
    pub height: Option<f64>,
    /// Text slots: the pattern, and what it expands to for this episode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The files this slot references (a font, a logo or an image).
    pub assets: Vec<SlotAsset>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayoutInfo {
    pub series: Option<String>,
    /// False: the series has no layout (the Krita route is used).
    pub has_layout: bool,
    /// Canvas size in pixels.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<(u32, u32)>,
    /// The preset this layout started from, when its slots still match one
    /// (`corner_badge`, `big_title`, `split`, `clean` or `title_game`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    pub slots: Vec<SlotOut>,
    /// The episode's thumbnail JPG, when it exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jpg: Option<PathBuf>,
    /// The frame and title choices saved with that JPG.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_frame: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_title: Option<String>,
    /// Plain words for the agent: what the thumbnail will show.
    pub summary: String,
}

fn preset_key(p: Preset) -> &'static str {
    match p {
        Preset::CornerBadge => "corner_badge",
        Preset::BigTitle => "big_title",
        Preset::Split => "split",
        Preset::Clean => "clean",
        Preset::TitleGame => "title_game",
    }
}

fn slot_ids(l: &ThumbLayout) -> Vec<&str> {
    l.slots.iter().map(|s| s.id.as_str()).collect()
}

/// The preset whose slots (by id) the layout still has.
fn preset_of(layout: &ThumbLayout) -> Option<&'static str> {
    Preset::ALL
        .into_iter()
        .find(|p| {
            let built = p.build(AssetRef::Font(String::new()));
            slot_ids(&built) == slot_ids(layout)
        })
        .map(preset_key)
}

fn describe_asset(a: &AssetRef, series: &Series, dir: &Path) -> SlotAsset {
    let path = a.relative_path(series);
    SlotAsset {
        kind: match a {
            AssetRef::SeriesLogo => "series_logo",
            AssetRef::GameLogo => "game_logo",
            AssetRef::Image(_) => "image",
            AssetRef::Font(_) => "font",
        }
        .to_string(),
        present: path.as_deref().is_some_and(|p| dir.join(p).is_file()),
        path,
    }
}

fn slot_out(
    s: &Slot,
    series: &Series,
    dir: &Path,
    values: &vodsmith_core::thumblayout::EpisodeValues,
) -> SlotOut {
    let (kind, pattern, text, assets) = match &s.kind {
        SlotKind::Frame => ("frame", None, None, Vec::new()),
        SlotKind::Panel { .. } => ("panel", None, None, Vec::new()),
        SlotKind::Image(a) => ("image", None, None, vec![describe_asset(a, series, dir)]),
        SlotKind::Text(t) => (
            "text",
            Some(t.pattern.clone()),
            Some(t.expand(series, values)),
            vec![describe_asset(&t.font, series, dir)],
        ),
    };
    SlotOut {
        id: s.id.clone(),
        kind: kind.to_string(),
        visible: s.visible,
        z: s.z,
        anchor: s.anchor,
        offset: s.offset,
        width: s.width,
        height: s.height,
        pattern,
        text,
        assets,
    }
}

fn layout_info(st: &AppState) -> LayoutInfo {
    use vodsmith_core::thumblayout::EpisodeValues;
    let (meta, root) = st
        .shared
        .read(|s| (s.project().metadata.clone(), s.paths().clone()));
    let paths = vodsmith_core::io::ProjectPaths::new(
        std::path::absolute(root.root()).unwrap_or_else(|_| root.root().to_path_buf()),
    );
    let none = |series: Option<String>, why: &str| LayoutInfo {
        series,
        has_layout: false,
        size: None,
        preset: None,
        slots: Vec::new(),
        jpg: None,
        saved_frame: None,
        saved_title: None,
        summary: why.to_string(),
    };
    let Some(id) = meta.series.clone() else {
        return none(None, "The project has no series, so there is no layout.");
    };
    let list = series_list(st, paths.root());
    let (Some(series), Some(dir)) = (list.get(&id), list.dir_of(&id)) else {
        return none(Some(id), "The series is not in the library.");
    };
    let Some(layout) = &series.thumbnail_layout else {
        return none(
            Some(id),
            "This series has no thumbnail layout; render_thumbnail uses the Krita template.",
        );
    };
    let saved = meta
        .episode
        .and_then(|ep| thumbepisode::saved_choices(&paths, &id, ep));
    let title = saved
        .as_ref()
        .and_then(|s| s.title_override.clone())
        .filter(|t| !t.trim().is_empty())
        .or_else(|| meta.subtitle.clone());
    let values = EpisodeValues {
        episode: meta.episode,
        title,
    };
    let slots: Vec<SlotOut> = layout
        .draw_order()
        .into_iter()
        .chain(layout.slots.iter().filter(|s| !s.visible))
        .map(|s| slot_out(s, series, dir, &values))
        .collect();
    let shown: Vec<String> = slots
        .iter()
        .filter(|s| s.visible)
        .map(|s| match (&s.text, s.kind.as_str()) {
            (Some(t), _) => format!("text {t:?}"),
            (None, "frame") => "the frame".to_string(),
            (None, k) => format!("{k} {}", s.id),
        })
        .collect();
    let jpg = meta
        .episode
        .map(|ep| vodsmith_media::thumbrender::jpg_path(&paths, &id, ep))
        .filter(|p| p.is_file());
    LayoutInfo {
        size: Some(layout.size),
        preset: preset_of(layout).map(str::to_string),
        summary: format!(
            "{}x{} thumbnail, bottom to top: {}.",
            layout.size.0,
            layout.size.1,
            shown.join(", ")
        ),
        has_layout: true,
        series: Some(id),
        slots,
        jpg,
        saved_frame: saved.as_ref().map(|s| s.frame.clone()),
        saved_title: saved.and_then(|s| s.title_override),
    }
}

pub(crate) async fn layout_op(st: AppState) -> OpResult<LayoutInfo> {
    let revision = st.shared.revision();
    let data = tokio::task::spawn_blocking(move || layout_info(&st))
        .await
        .map_err(|e| ApiError::Internal(format!("task failed: {e}")))?;
    Ok(Reply { revision, data })
}

pub(crate) async fn render(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, render_op).await
}

pub(crate) async fn layout(State(st): State<AppState>) -> Response {
    respond_op(&st, layout_op(st.clone()).await)
}

#[cfg(test)]
mod tests;
