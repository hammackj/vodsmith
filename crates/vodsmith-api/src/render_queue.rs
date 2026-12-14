//! `GET /v1/render_queue`, `POST /v1/render_queue` and the MCP tools
//! `list_render_queue` / `add_to_render_queue`.
//!
//! The queue lives in the app (`vodsmith-app`'s `render_queue`, with its
//! export presets), so the app passes a [`RenderQueueHook`]; without one the
//! tools say the queue is not available. The agent can list the queue and
//! put the open project, or any saved episode, in it. Starting it
//! is the editor's: `start_render_queue` asks it through the request box
//! (`crate::editor`).

use std::path::Path;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::model::Project;

use crate::server::{ApiError, AppState, OpResult, Reply, respond_op};
use crate::write::handle;

/// What to render, as `vodsmith render` takes it. Everything is optional:
/// the default preset, the whole timeline, no normalisation, no captions.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddToQueueParams {
    /// Preset name (e.g. `2160p60-h264-crf15`, `1080p60-h264`); default the
    /// one chosen in the editor's Settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Range start (`1:02.5`, `90s`, `450f`); default the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Range end; default the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// Loudness target in LUFS; default -14 (YouTube).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lufs: Option<f64>,
    /// `false` keeps the mix's own loudness (no normalising); default true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub normalize: Option<bool>,
    /// Also write `.srt` captions from the transcript.
    #[serde(default)]
    pub srt: bool,
    /// Also write the 12 thumbnail candidates.
    #[serde(default)]
    pub thumbnails: bool,
    /// Upload it to YouTube once it rendered: private, with its thumbnail
    /// and metadata, no publish time. Only when the user asked for it.
    #[serde(default)]
    pub upload: bool,
    /// Queue this saved project folder (from list_episodes or list_videos)
    /// instead of the open one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<String>,
    /// Queue episode `number` of this series instead of the open one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
}

impl AddToQueueParams {
    /// The episode it names, when it names one.
    pub(crate) fn target(&self) -> Option<crate::agent_tools::EpisodeRef> {
        let r = crate::agent_tools::EpisodeRef {
            episode: self.episode.clone(),
            series: self.series.clone(),
            number: self.number,
        };
        r.is_set().then_some(r)
    }
}

/// Queues the saved project `target` names, as it is on disk.
pub(crate) fn add_saved(
    hook: &RenderQueueHook,
    target: &crate::agent_tools::EpisodeRef,
    q: &AddToQueueParams,
) -> Result<serde_json::Value, ApiError> {
    let dir = crate::agent_tools::resolve(target)?;
    let project = crate::agent_tools::load(&dir)?;
    (hook.add)(&project, &dir, q).map_err(ApiError::BadRequest)
}

/// What [`RenderQueueHook::list`] gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueView {
    /// The entries as the queue keeps them.
    Entries,
    /// The entries as `render_status` shows them, in order: `id`, `label`,
    /// `state` (with `seconds` or `reason`), `preset`, `lufs`, `out` and
    /// `out_bytes`. The queue's file format is the app's alone.
    Status,
}

type ListFn = dyn Fn(QueueView) -> Result<serde_json::Value, String> + Send + Sync;

type AddFn =
    dyn Fn(&Project, &Path, &AddToQueueParams) -> Result<serde_json::Value, String> + Send + Sync;

/// What the app gives the API for its render queue.
#[derive(Clone)]
pub struct RenderQueueHook {
    /// The queue's entries as JSON (an array), in either view.
    pub list: Arc<ListFn>,
    /// Queues a project (its snapshot and folder) and returns the entry.
    pub add: Arc<AddFn>,
    /// The export presets: `{ "presets": [...], "default": name }`.
    pub presets: Arc<dyn Fn() -> serde_json::Value + Send + Sync>,
}

fn hook(st: &AppState) -> Result<RenderQueueHook, ApiError> {
    st.render_queue
        .clone()
        .ok_or_else(|| ApiError::BadRequest("the render queue is not available here".into()))
}

pub(crate) async fn list_op(st: AppState) -> OpResult<serde_json::Value> {
    let h = hook(&st)?;
    let revision = st.shared.snapshot().revision;
    let data = tokio::task::spawn_blocking(move || (h.list)(QueueView::Entries))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map_err(ApiError::BadRequest)?;
    Ok(Reply { revision, data })
}

pub(crate) async fn add_op(st: AppState, q: AddToQueueParams) -> OpResult<serde_json::Value> {
    let h = hook(&st)?;
    if let Some(target) = q.target() {
        let revision = st.shared.snapshot().revision;
        let data = tokio::task::spawn_blocking(move || add_saved(&h, &target, &q))
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))??;
        return Ok(Reply { revision, data });
    }
    let project = st.shared.snapshot();
    let revision = project.revision;
    let dir = st.shared.read(|s| s.paths().root().to_path_buf());
    let data = tokio::task::spawn_blocking(move || (h.add)(&project, &dir, &q))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .map_err(ApiError::BadRequest)?;
    Ok(Reply { revision, data })
}

/// `render_status`: what renders now, with progress and ETA, and
/// the queue's entries in order (from `hook`; none without one). Reads the
/// files, so it needs no open episode and sees renders of any VODsmith
/// process.
pub fn status(hook: Option<&RenderQueueHook>) -> serde_json::Value {
    let active = vodsmith_media::render_status::read();
    let queue = match hook.map(|h| (h.list)(QueueView::Status)) {
        Some(Ok(entries)) => entries,
        Some(Err(e)) => {
            tracing::warn!("render queue: {e}");
            serde_json::json!([])
        }
        None => serde_json::json!([]),
    };
    serde_json::json!({
        "rendering": active,
        "queue": queue,
    })
}

pub(crate) async fn list(State(st): State<AppState>) -> Response {
    respond_op(&st, list_op(st.clone()).await)
}

pub(crate) async fn add(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, add_op).await
}
