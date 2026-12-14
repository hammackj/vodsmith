//! Shorts over the API: list, add, edit, crop,
//! remove and render, plus highlight suggestions the user accepts.
//!
//! - `GET /v1/shorts`, `POST /v1/add_short`, `edit_short`, `set_crop_keys`,
//!   `remove_short`, `render_short`, `suggest_shorts`,
//!   `accept_short_suggestions` and `reject_short_suggestions`, with the MCP
//!   tools `list_shorts`, `add_short`, `edit_short`, `set_short_crop`,
//!   `remove_short`, `render_short`, `suggest_shorts`,
//!   `accept_short_suggestions` and `reject_short_suggestions`.
//! - The `build_*` functions are public so the command line builds the very
//!   same commands (and gives the same errors) in both of its modes.
//! - Suggestions are held in memory by the
//!   [`SharedSession`](crate::shared::SharedSession) (they are not part of
//!   the project file and do not survive the process): `suggest` replaces
//!   the list, `accept` turns suggestions into shorts (one undo step) and
//!   forgets them, `reject` just forgets them. The editor's Shorts panel
//!   reads the same list with
//!   [`SharedSession::short_suggestions`](crate::shared::SharedSession::short_suggestions)
//!   and accepts through [`accept_command`]. They live in `shorts/suggest.rs`.
//! - Rendering needs the video engine, which this crate does not link: the
//!   app passes a [`ShortRenderHook`]. With the editor's job queue the render
//!   is queued there (the Jobs panel shows it) and the call returns at once
//!   unless `wait`; without a queue it runs on a queue of its own and the
//!   call returns when it is done.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::{CaptionsEdit, EditCommand};
use vodsmith_core::model::{Author, CaptionLayout, CaptionStyle, CropKey, Project, Short, ShortId};
use vodsmith_core::time::{Ns, Range};
use vodsmith_media::jobs::{JobQueue, JobState};
use vodsmith_media::shorts::{ShortJob, ShortRenderer, short_outputs};

use crate::read::parse_ns;
use crate::server::{ApiError, AppState, OpResult, Reply, respond_op};
use crate::write::{WriteResult, handle, write_op};

mod suggest;

pub use suggest::{
    AcceptShortSuggestionsParams, AcceptShortSuggestionsResult, RejectShortSuggestionsParams,
    RejectShortSuggestionsResult, SuggestShortsParams, SuggestShortsResult, Suggested, suggest,
};
pub(crate) use suggest::{
    accept_short_suggestions_op, gather, project_keywords, reject_short_suggestions_op,
    suggest_shorts_op,
};

/// Longest list of suggestions one call may ask for.
pub const MAX_SUGGESTIONS: usize = 40;
/// Highlights asked for by default.
pub const DEFAULT_SUGGESTIONS: usize = 10;

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

/// What the app gives the API so shorts can be rendered: the renderer (the
/// engine's) and where the project's exports go (`<exports>/<name>`).
#[derive(Clone)]
pub struct ShortRenderHook {
    pub renderer: ShortRenderer,
    pub export_dir: Arc<dyn Fn(&Project) -> PathBuf + Send + Sync>,
}

// ------------------------------------------------------------------ views

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CropKeyView {
    /// Time into the short, `H:MM:SS.mmm`.
    pub at: String,
    pub at_ns: i64,
    /// Centre of the 9:16 window as a fraction of the frame width.
    pub x: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CaptionsView {
    pub lines: u8,
    pub chars: u8,
    pub size: u32,
    /// `lines` or `words` (highlighted word groups).
    pub style: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShortView {
    /// `h5`.
    pub id: String,
    pub name: String,
    pub start: String,
    pub end: String,
    pub start_ns: i64,
    pub end_ns: i64,
    pub duration: String,
    pub duration_ns: i64,
    /// Empty: the window is centred.
    pub crop: Vec<CropKeyView>,
    /// `None`: no captions.
    pub captions: Option<CaptionsView>,
    pub hide_titles: bool,
    pub created_by: String,
}

pub fn short_view(s: &Short) -> ShortView {
    ShortView {
        id: s.id.to_string(),
        name: s.name.clone(),
        start: s.range.start.to_clock(),
        end: s.range.end.to_clock(),
        start_ns: s.range.start.0,
        end_ns: s.range.end.0,
        duration: s.range.len().to_clock(),
        duration_ns: s.range.len().0,
        crop: s
            .crop
            .iter()
            .map(|k| CropKeyView {
                at: k.at.to_clock(),
                at_ns: k.at.0,
                x: k.x,
            })
            .collect(),
        captions: s.captions.map(|c| CaptionsView {
            lines: c.max_lines,
            chars: c.max_chars,
            size: c.size,
            style: c.style.name().to_string(),
        }),
        hide_titles: s.hide_titles,
        created_by: match s.created_by {
            Author::User => "user",
            Author::Agent => "agent",
        }
        .to_string(),
    }
}

/// A proposed short (see `vodsmith_media::highlights`).
#[derive(Clone, Debug, PartialEq)]
pub struct ShortSuggestion {
    /// `g1`, numbered for the life of the session.
    pub id: String,
    /// Timeline time.
    pub range: Range,
    pub score: f32,
    pub reason: String,
    /// The project revision it was made for.
    pub revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SuggestionView {
    pub id: String,
    pub start: String,
    pub end: String,
    pub start_ns: i64,
    pub end_ns: i64,
    pub duration: String,
    pub duration_ns: i64,
    pub score: f32,
    pub reason: String,
    /// The timeline changed since it was made; the range may no longer fit.
    pub stale: bool,
}

pub fn suggestion_view(s: &ShortSuggestion, revision: u64) -> SuggestionView {
    SuggestionView {
        id: s.id.clone(),
        start: s.range.start.to_clock(),
        end: s.range.end.to_clock(),
        start_ns: s.range.start.0,
        end_ns: s.range.end.0,
        duration: s.range.len().to_clock(),
        duration_ns: s.range.len().0,
        score: s.score,
        reason: s.reason.clone(),
        stale: s.revision != revision,
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShortsList {
    pub shorts: Vec<ShortView>,
    /// Highlights proposed by `suggest_shorts` and not yet accepted or
    /// rejected.
    pub suggestions: Vec<SuggestionView>,
}

pub(crate) async fn list_op(st: AppState) -> OpResult<ShortsList> {
    let snap = st.shared.snapshot();
    let revision = snap.revision;
    Ok(Reply {
        revision,
        data: ShortsList {
            shorts: snap.shorts.iter().map(short_view).collect(),
            suggestions: st
                .shared
                .short_suggestions()
                .iter()
                .map(|s| suggestion_view(s, revision))
                .collect(),
        },
    })
}

pub(crate) async fn list(State(st): State<AppState>) -> Response {
    let r = list_op(st.clone()).await;
    respond_op(&st, r)
}

// ----------------------------------------------------------------- params

/// Captions of a short: a flat request, shared by add and edit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CaptionsReq {
    /// `Some(true)`: burn captions in; `Some(false)`: no captions. Leave out
    /// to keep (edit) or to have none (add), unless a style field is given.
    pub on: Option<bool>,
    pub lines: Option<u8>,
    pub chars: Option<u8>,
    pub size: Option<u32>,
    pub style: Option<CaptionLayout>,
}

/// Parses `lines` or `words` (the `caption_style` of the tools).
pub fn parse_caption_style(s: &str) -> Result<CaptionLayout, ApiError> {
    match s.trim().to_ascii_lowercase().as_str() {
        "lines" => Ok(CaptionLayout::Lines),
        "words" => Ok(CaptionLayout::Words),
        other => Err(bad(format!(
            "caption_style must be `lines` or `words`, not `{other}`"
        ))),
    }
}

impl CaptionsReq {
    fn style_given(&self) -> bool {
        self.lines.is_some() || self.chars.is_some() || self.size.is_some() || self.style.is_some()
    }

    fn style(&self, base: CaptionStyle) -> CaptionStyle {
        CaptionStyle {
            max_lines: self.lines.unwrap_or(base.max_lines),
            max_chars: self.chars.unwrap_or(base.max_chars),
            size: self.size.unwrap_or(base.size),
            style: self.style.unwrap_or(base.style),
        }
    }

    /// For `AddShort`: the style, or none.
    pub fn for_add(&self) -> Result<Option<CaptionStyle>, ApiError> {
        if self.on == Some(false) {
            if self.style_given() {
                return Err(bad(
                    "`captions` is false but a caption style was given; leave one out",
                ));
            }
            return Ok(None);
        }
        Ok((self.on == Some(true) || self.style_given())
            .then(|| self.style(CaptionStyle::default())))
    }

    /// For `EditShort`: what to do to the captions of `current`.
    pub fn for_edit(
        &self,
        current: Option<CaptionStyle>,
    ) -> Result<Option<CaptionsEdit>, ApiError> {
        if self.on == Some(false) {
            if self.style_given() {
                return Err(bad(
                    "`captions` is false but a caption style was given; leave one out",
                ));
            }
            return Ok(Some(CaptionsEdit::Off));
        }
        if self.on == Some(true) || self.style_given() {
            return Ok(Some(CaptionsEdit::Set(
                self.style(current.unwrap_or_default()),
            )));
        }
        Ok(None)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddShortParams {
    /// The short's name; it becomes the output file name (no slashes). Default:
    /// `Short <start time>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Timeline start: `1:02:03.5`, `90s`, `5400f` (frames).
    pub start: String,
    /// Timeline end, same formats; at most `max_len` after `start`.
    pub end: String,
    /// Burn captions (from the mic transcript) into the render. Default: no.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captions: Option<bool>,
    /// Caption lines shown at a time, 1 to 3 (default 2). Implies `captions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_lines: Option<u8>,
    /// Caption characters per line, 8 to 60 (default 32). Implies `captions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_chars: Option<u8>,
    /// Caption font size in pixels of the 1080x1920 output, 16 to 200
    /// (default 72). Implies `captions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_size: Option<u32>,
    /// `lines` (default) or `words`: groups of 1 to 3 words with the spoken
    /// word highlighted. Implies `captions`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_style: Option<String>,
    /// The longest allowed short, e.g. `60s` (default 60 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_len: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditShortParams {
    /// Short id (`h5`), from `list_shorts`.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// New timeline start (the end stays unless `end` is given too).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// New timeline end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// `true`: burn captions in; `false`: no captions. A caption style field
    /// below also turns them on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captions: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_lines: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_chars: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_size: Option<u32>,
    /// `lines` or `words` (highlighted word groups).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption_style: Option<String>,
    /// Leave the episode's title clips out of the render.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hide_titles: Option<bool>,
    /// The longest allowed short when `start`/`end` change (default 60 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_len: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// One keyframe of the crop window.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CropKeyParam {
    /// Time into the short (not the timeline): `0s`, `4.5s`, `90f`.
    pub at: String,
    /// Centre of the 9:16 window as a fraction of the frame width, `0.0` left
    /// to `1.0` right. Clamped, with a note, so the window stays in the frame.
    pub x: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetCropKeysParams {
    /// Short id (`h5`).
    pub id: String,
    /// All the keys, replacing the old ones. The window moves in a straight
    /// line between keys, stays at the first key before it and at the last
    /// after it. Empty: centred. Any order.
    pub keys: Vec<CropKeyParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveShortParams {
    /// Short id (`h5`).
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

fn short_id(v: &str) -> Result<ShortId, ApiError> {
    v.parse().map_err(|e| bad(format!("`id`: {e}")))
}

fn known(p: &Project, id: ShortId) -> Result<&Short, ApiError> {
    p.short(id)
        .ok_or_else(|| ApiError::NotFound(format!("unknown short {id}")))
}

fn opt_ns(p: &Project, name: &str, v: &Option<String>) -> Result<Option<Ns>, ApiError> {
    v.as_deref().map(|s| parse_ns(p, name, s)).transpose()
}

// ------------------------------------------------------------- the builders

/// The default name of a short starting at `start`.
pub fn default_name(start: Ns) -> String {
    format!("Short {}", start.to_clock().replace(':', "-"))
}

/// `AddShort` for `start..end`. The name defaults to `Short <start>`.
pub fn build_add_short(
    name: Option<String>,
    start: Ns,
    end: Ns,
    captions: &CaptionsReq,
    max_len: Option<Ns>,
) -> Result<EditCommand, ApiError> {
    if end <= start {
        return Err(bad("`end` must be after `start`"));
    }
    Ok(EditCommand::AddShort {
        name: name.unwrap_or_else(|| default_name(start)),
        range: Range::new(start, end),
        captions: captions.for_add()?,
        max_len,
    })
}

/// `EditShort`; with only one of `start` and `end` the other end stays.
#[allow(clippy::too_many_arguments)] // one per field of the request
pub fn build_edit_short(
    p: &Project,
    id: ShortId,
    name: Option<String>,
    start: Option<Ns>,
    end: Option<Ns>,
    captions: &CaptionsReq,
    hide_titles: Option<bool>,
    max_len: Option<Ns>,
) -> Result<EditCommand, ApiError> {
    let s = known(p, id)?;
    let range = match (start, end) {
        (None, None) => None,
        (a, b) => {
            let r = Range::new(a.unwrap_or(s.range.start), b.unwrap_or(s.range.end));
            if r.end <= r.start {
                return Err(bad("the end must be after the start"));
            }
            Some(r)
        }
    };
    let captions = captions.for_edit(s.captions)?;
    if name.is_none() && range.is_none() && captions.is_none() && hide_titles.is_none() {
        return Err(bad(
            "give something to change: `name`, `start`/`end`, `captions` or `hide_titles`",
        ));
    }
    Ok(EditCommand::EditShort {
        id,
        name,
        range,
        captions,
        max_len,
        hide_titles,
    })
}

/// `SetCropKeys` with `keys` as `(time into the short, x)`.
pub fn build_set_crop_keys(
    p: &Project,
    id: ShortId,
    keys: Vec<(Ns, f64)>,
) -> Result<EditCommand, ApiError> {
    known(p, id)?;
    if let Some((_, x)) = keys.iter().find(|(_, x)| !x.is_finite()) {
        return Err(bad(format!("crop `x` {x} is not a number")));
    }
    Ok(EditCommand::SetCropKeys {
        id,
        keys: keys.into_iter().map(|(at, x)| CropKey { at, x }).collect(),
    })
}

pub fn build_remove_short(p: &Project, id: ShortId) -> Result<EditCommand, ApiError> {
    known(p, id)?;
    Ok(EditCommand::RemoveShort { id })
}

/// `AddShort` for an accepted suggestion; `name` defaults to
/// `Highlight <start>`. The suggestion's own length is the limit.
pub fn accept_command(s: &ShortSuggestion, name: Option<String>, captions: bool) -> EditCommand {
    EditCommand::AddShort {
        name: name
            .unwrap_or_else(|| format!("Highlight {}", s.range.start.to_clock().replace(':', "-"))),
        range: s.range,
        captions: captions.then(CaptionStyle::default),
        max_len: Some(s.range.len().max(Ns(1))),
    }
}

// --------------------------------------------------------------- write ops

pub(crate) async fn add_short_op(st: AppState, q: AddShortParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        build_add_short(
            q.name.clone(),
            parse_ns(p, "start", &q.start)?,
            parse_ns(p, "end", &q.end)?,
            &CaptionsReq {
                on: q.captions,
                lines: q.caption_lines,
                chars: q.caption_chars,
                size: q.caption_size,
                style: q
                    .caption_style
                    .as_deref()
                    .map(parse_caption_style)
                    .transpose()?,
            },
            opt_ns(p, "max_len", &q.max_len)?,
        )
    })
    .await
}

pub(crate) async fn edit_short_op(st: AppState, q: EditShortParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        build_edit_short(
            p,
            short_id(&q.id)?,
            q.name.clone(),
            opt_ns(p, "start", &q.start)?,
            opt_ns(p, "end", &q.end)?,
            &CaptionsReq {
                on: q.captions,
                lines: q.caption_lines,
                chars: q.caption_chars,
                size: q.caption_size,
                style: q
                    .caption_style
                    .as_deref()
                    .map(parse_caption_style)
                    .transpose()?,
            },
            q.hide_titles,
            opt_ns(p, "max_len", &q.max_len)?,
        )
    })
    .await
}

pub(crate) async fn set_crop_keys_op(st: AppState, q: SetCropKeysParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        let keys = q
            .keys
            .iter()
            .map(|k| Ok((parse_ns(p, "keys.at", &k.at)?, k.x)))
            .collect::<Result<Vec<_>, ApiError>>()?;
        build_set_crop_keys(p, short_id(&q.id)?, keys)
    })
    .await
}

pub(crate) async fn remove_short_op(st: AppState, q: RemoveShortParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        build_remove_short(p, short_id(&q.id)?)
    })
    .await
}

macro_rules! endpoint {
    ($name:ident, $op:ident) => {
        pub(crate) async fn $name(State(st): State<AppState>, body: Bytes) -> Response {
            handle(st, body, $op).await
        }
    };
}

endpoint!(add_short, add_short_op);
endpoint!(edit_short, edit_short_op);
endpoint!(set_crop_keys, set_crop_keys_op);
endpoint!(remove_short, remove_short_op);
endpoint!(render_short, render_short_op);
endpoint!(suggest_shorts, suggest_shorts_op);
endpoint!(accept_short_suggestions, accept_short_suggestions_op);
endpoint!(reject_short_suggestions, reject_short_suggestions_op);

// ------------------------------------------------------------------ render

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenderShortParams {
    /// Short id (`h5`).
    pub id: String,
    /// Normalize the loudness to this many LUFS (e.g. `-14`). Default: as is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lufs: Option<f64>,
    /// Return when the render is done (`state` is then `done`, `failed` or
    /// `cancelled`). Default: with the editor open the render is queued in
    /// its Jobs panel and the call returns at once (`state: queued`);
    /// without it the call always waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RenderShortResult {
    pub short: String,
    /// The job in the editor's queue (`GET /v1/jobs`), if it has one.
    pub job: Option<u64>,
    /// `queued`, `running`, `done`, `failed` or `cancelled`.
    pub state: String,
    pub error: Option<String>,
    /// The MP4 the render writes.
    pub video: String,
    /// The cover JPG next to it.
    pub cover: String,
}

fn state_text(s: &JobState) -> &'static str {
    match s {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Done | JobState::Skipped => "done",
        JobState::Failed(_) => "failed",
        JobState::Cancelled => "cancelled",
    }
}

pub(crate) async fn render_short_op(
    st: AppState,
    q: RenderShortParams,
) -> OpResult<RenderShortResult> {
    let Some(hook) = st.short_render.clone() else {
        return Err(bad(
            "rendering shorts needs the video engine, which is not available here; \
             use `vodsmith short render` or the editor",
        ));
    };
    let id = short_id(&q.id)?;
    if let Some(l) = q.lufs
        && !(-70.0..=0.0).contains(&l)
    {
        return Err(bad("`lufs` must be between -70 and 0"));
    }
    let project = st.shared.snapshot();
    let revision = project.revision;
    let short = known(&project, id)?.clone();
    let db = st
        .cache
        .clone()
        .ok_or_else(|| ApiError::Internal("the analysis cache is unavailable".into()))?;
    let key = ShortJob::key(id);
    if let Some(jobs) = &st.jobs
        && jobs
            .statuses()
            .iter()
            .any(|s| s.asset == key && !s.state.is_finished())
    {
        return Err(bad(format!("{id} is already rendering")));
    }
    let dir = (hook.export_dir)(&project);
    let out = short_outputs(&dir, &project, &short);
    let job = ShortJob::new(project, id, dir, q.lufs, db, hook.renderer.clone())
        .map_err(|e| bad(e.to_string()))?;
    let own = st.jobs.is_none();
    let queue = match &st.jobs {
        Some(j) => j.clone(),
        None => JobQueue::new(tokio::runtime::Handle::current(), st.cache.clone()),
    };
    let job_id = queue.submit(job);
    let wait = q.wait.unwrap_or(own);
    let mut status = queue.statuses().into_iter().find(|s| s.id == job_id);
    while wait && status.as_ref().is_some_and(|s| !s.state.is_finished()) {
        tokio::time::sleep(Duration::from_millis(100)).await;
        status = queue.statuses().into_iter().find(|s| s.id == job_id);
    }
    if own {
        queue.shutdown();
    }
    let (state, error) = match status {
        Some(s) => (
            state_text(&s.state),
            match s.state {
                JobState::Failed(m) => Some(m),
                _ => None,
            },
        ),
        None => ("queued", None),
    };
    Ok(Reply {
        revision,
        data: RenderShortResult {
            short: id.to_string(),
            job: Some(job_id),
            state: state.to_string(),
            error,
            video: out.video.display().to_string(),
            cover: out.cover.display().to_string(),
        },
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::server::router;
    use crate::shared::SharedSession;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vodsmith_core::session::ProjectSession;
    use vodsmith_core::testutil::project_with_assets;
    use vodsmith_media::cache::CacheDb;

    /// A project with the test recordings and 120 s of clips (the recording
    /// twice).
    fn rig() -> (tempfile::TempDir, SharedSession, axum::Router) {
        let tmp = tempfile::tempdir().unwrap();
        let settings = vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(30, 1),
            1920,
            1080,
        );
        let shared =
            SharedSession::new(ProjectSession::create(tmp.path().join("proj"), settings).unwrap());
        let seed = project_with_assets();
        for asset in seed.assets.clone() {
            shared
                .execute(EditCommand::AddAsset { asset }, Author::User, None, None)
                .unwrap();
        }
        shared
            .execute(
                EditCommand::InsertClips {
                    clips: (0..2)
                        .map(|i| {
                            vodsmith_core::testutil::clip(
                                10 + i,
                                vodsmith_core::testutil::V1,
                                vodsmith_core::testutil::secs(60 * i as i64),
                                vodsmith_core::testutil::secs(60),
                            )
                        })
                        .collect(),
                },
                Author::User,
                None,
                None,
            )
            .unwrap();
        let app = router(shared.clone(), "t0ken".into());
        (tmp, shared, app)
    }

    pub(crate) async fn call(
        app: &axum::Router,
        method: &str,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:1")
            .header("authorization", "Bearer t0ken")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[test]
    fn captions_requests_resolve_like_the_commands_expect() {
        let none = CaptionsReq::default();
        assert_eq!(none.for_add().unwrap(), None);
        assert_eq!(none.for_edit(None).unwrap(), None);
        let on = CaptionsReq {
            on: Some(true),
            ..Default::default()
        };
        assert_eq!(on.for_add().unwrap(), Some(CaptionStyle::default()));
        let size = CaptionsReq {
            size: Some(90),
            ..Default::default()
        };
        let cur = CaptionStyle {
            max_lines: 3,
            max_chars: 20,
            size: 50,
            style: CaptionLayout::Lines,
        };
        assert_eq!(
            size.for_edit(Some(cur)).unwrap(),
            Some(CaptionsEdit::Set(CaptionStyle { size: 90, ..cur }))
        );
        let words = CaptionsReq {
            style: Some(parse_caption_style("Words").unwrap()),
            ..Default::default()
        };
        assert_eq!(
            words.for_edit(Some(cur)).unwrap(),
            Some(CaptionsEdit::Set(CaptionStyle {
                style: CaptionLayout::Words,
                ..cur
            }))
        );
        assert_eq!(
            words.for_add().unwrap().map(|c| c.style),
            Some(CaptionLayout::Words)
        );
        assert!(parse_caption_style("karaoke").is_err());
        let off = CaptionsReq {
            on: Some(false),
            ..Default::default()
        };
        assert_eq!(off.for_edit(Some(cur)).unwrap(), Some(CaptionsEdit::Off));
        let clash = CaptionsReq {
            on: Some(false),
            size: Some(90),
            ..Default::default()
        };
        assert!(clash.for_add().is_err() && clash.for_edit(None).is_err());
    }

    #[tokio::test]
    async fn add_edit_crop_remove_are_one_agent_step_each() {
        let (_tmp, shared, app) = rig();
        let depth = shared.read(|s| s.stack().cursor());
        let (s, v) = call(
            &app,
            "POST",
            "/v1/add_short",
            json!({ "name": "Boss kill", "start": "10s", "end": "30s", "captions": true }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let (_, v) = call(&app, "GET", "/v1/shorts", json!({})).await;
        let short = &v["data"]["shorts"][0];
        assert_eq!(short["name"], "Boss kill");
        assert_eq!(short["duration_ns"], 20_000_000_000i64);
        assert_eq!(short["captions"]["size"], 72);
        assert_eq!(short["created_by"], "agent");
        let id = short["id"].as_str().unwrap().to_string();

        let (s, v) = call(
            &app,
            "POST",
            "/v1/set_crop_keys",
            json!({ "id": id, "keys": [{"at": "0s", "x": 0.3}, {"at": "10s", "x": 0.7}] }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let (s, v) = call(
            &app,
            "POST",
            "/v1/edit_short",
            json!({ "id": id, "end": "35s", "captions": false, "hide_titles": true }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let p = shared.snapshot();
        let sh = p.short(id.parse().unwrap()).unwrap();
        assert_eq!(sh.range.end, Ns(35_000_000_000));
        assert!(sh.captions.is_none() && sh.hide_titles);
        assert_eq!(sh.crop.len(), 2);

        let (s, _) = call(&app, "POST", "/v1/remove_short", json!({ "id": id })).await;
        assert_eq!(s, StatusCode::OK);
        assert!(shared.snapshot().shorts.is_empty());
        let entries = shared.read(|s| s.stack().entries().to_vec());
        assert_eq!(entries.len(), depth + 4);
        assert!(
            entries
                .iter()
                .rev()
                .take(4)
                .all(|e| e.author == Author::Agent)
        );
    }

    #[tokio::test]
    async fn bad_requests_change_nothing() {
        let (_tmp, shared, app) = rig();
        let rev = shared.snapshot().revision;
        for (path, body) in [
            // End before start, over the limit, unknown field, unknown short.
            ("/v1/add_short", json!({ "start": "20s", "end": "10s" })),
            ("/v1/add_short", json!({ "start": "0s", "end": "90s" })),
            (
                "/v1/add_short",
                json!({ "start": "0s", "end": "5s", "bogus": 1 }),
            ),
            (
                "/v1/add_short",
                json!({ "name": "a/b", "start": "0s", "end": "5s" }),
            ),
            ("/v1/edit_short", json!({ "id": "h99", "name": "x" })),
            ("/v1/edit_short", json!({ "id": "h99" })),
            ("/v1/set_crop_keys", json!({ "id": "h99", "keys": [] })),
            ("/v1/remove_short", json!({ "id": "h99" })),
            ("/v1/remove_short", json!({ "id": "nope" })),
            ("/v1/accept_short_suggestions", json!({ "ids": ["g1"] })),
            ("/v1/accept_short_suggestions", json!({})),
            ("/v1/reject_short_suggestions", json!({ "all": true })),
            ("/v1/suggest_shorts", json!({ "count": 0 })),
            ("/v1/suggest_shorts", json!({ "max_len": "0s" })),
            ("/v1/render_short", json!({ "id": "h1" })),
        ] {
            let (s, v) = call(&app, "POST", path, body.clone()).await;
            assert!(s.is_client_error(), "{path} {body}: {s} {v}");
        }
        assert_eq!(shared.snapshot().revision, rev);
    }

    #[tokio::test]
    async fn suggestions_are_held_in_memory_accepted_and_rejected() {
        let (_tmp, shared, app) = rig();
        let rev = shared.snapshot().revision;
        let found = vec![
            vodsmith_media::highlights::Highlight {
                range: Range::new(Ns(5_000_000_000), Ns(25_000_000_000)),
                score: 6.0,
                reason: "1 death".into(),
            },
            vodsmith_media::highlights::Highlight {
                range: Range::new(Ns(30_000_000_000), Ns(40_000_000_000)),
                score: 4.0,
                reason: "2 loot drops".into(),
            },
        ];
        let stored = shared.replace_short_suggestions(found, rev);
        assert_eq!(
            stored.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["g1", "g2"]
        );
        let (_, v) = call(&app, "GET", "/v1/shorts", json!({})).await;
        assert_eq!(v["data"]["suggestions"][0]["reason"], "1 death");
        assert_eq!(v["data"]["suggestions"][0]["stale"], false);

        // Accept one: a short appears (one undo step), the other stays.
        let depth = shared.read(|s| s.stack().cursor());
        let (s, v) = call(
            &app,
            "POST",
            "/v1/accept_short_suggestions",
            json!({ "ids": ["g1"], "name": "Boss" }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["accepted"][0], "g1");
        assert_eq!(v["data"]["shorts"].as_array().unwrap().len(), 1);
        assert_eq!(shared.read(|s| s.stack().cursor()), depth + 1);
        let p = shared.snapshot();
        assert_eq!(p.shorts[0].name, "Boss");
        assert_eq!(p.shorts[0].range.len(), Ns(20_000_000_000));
        assert_eq!(shared.short_suggestions().len(), 1);
        // The timeline moved on: the other one is marked stale.
        let (_, v) = call(&app, "GET", "/v1/shorts", json!({})).await;
        assert_eq!(v["data"]["suggestions"][0]["stale"], true);

        // Reject the rest; accepting it now is a not-found.
        let (s, v) = call(
            &app,
            "POST",
            "/v1/reject_short_suggestions",
            json!({ "all": true }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(shared.short_suggestions().is_empty());
        let (s, _) = call(
            &app,
            "POST",
            "/v1/accept_short_suggestions",
            json!({ "ids": ["g2"] }),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn suggest_without_signals_says_why() {
        let (_tmp, shared, app) = rig();
        let (s, v) = call(&app, "POST", "/v1/suggest_shorts", json!({})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["suggestions"].as_array().unwrap().len(), 0);
        let warnings = v["data"]["warnings"].to_string();
        assert!(warnings.contains("nothing to score"), "{warnings}");
        assert!(shared.short_suggestions().is_empty());
    }

    /// A project whose recording has a cached transcript and cached log
    /// events (fixture lines, not a real log).
    pub(crate) fn rig_with_signals() -> (tempfile::TempDir, SharedSession, axum::Router) {
        use vodsmith_media::cache::{Artifact, ArtifactKind};
        use vodsmith_media::gamelog::{GameEvent, GameEventKind, LogTime};
        use vodsmith_media::logevents::{
            CachedEvents, anchor_for_asset, events_params_hash, select_for_asset,
        };
        use vodsmith_media::transcript::{Segment, Transcript};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut asset = project_with_assets().assets[0].clone();
        asset.path = dir.join("2026-10-22 21-14-03.mkv");
        let log = dir.join("eqlog_Fixture_srv.txt");
        std::fs::write(&log, "x").unwrap();
        let settings = vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(30, 1),
            1920,
            1080,
        );
        let shared =
            SharedSession::new(ProjectSession::create(dir.join("proj"), settings).unwrap());
        let run = |cmd| shared.execute(cmd, Author::User, None, None).unwrap();
        run(EditCommand::AddAsset {
            asset: asset.clone(),
        });
        run(EditCommand::InsertClips {
            clips: vec![vodsmith_core::testutil::clip(
                10,
                vodsmith_core::testutil::V1,
                Ns::ZERO,
                vodsmith_core::testutil::secs(60),
            )],
        });
        run(EditCommand::AttachLog {
            path: log.clone(),
            parser_id: "eq".into(),
            character: None,
            offset: Ns::ZERO,
            applies_to: vec![asset.id],
        });
        let db = shared.read(|s| CacheDb::open(s.paths())).unwrap();
        let seg = |a: i64, b: i64, t: &str| Segment {
            start: a * 1_000_000_000,
            end: b * 1_000_000_000,
            text: format!(" {t}"),
            words: vec![],
        };
        let tr = Transcript {
            model: "tiny".into(),
            language: "en".into(),
            segments: vec![seg(40, 43, "we did it!!! haha"), seg(5, 8, "ok then")],
        };
        db.put_artifact(&Artifact::ready(
            &asset.cache_key,
            ArtifactKind::Transcript,
            "h",
            None,
            Some(tr.to_json().unwrap()),
        ))
        .unwrap();
        let anchor = anchor_for_asset(&asset).unwrap();
        let ev = |at: i64, kind| GameEvent {
            kind,
            start: LogTime(anchor.local_secs + at),
            end: None,
            label: "fixture".into(),
            raw: String::new(),
        };
        let cached: CachedEvents = select_for_asset(
            vec![
                ev(40, GameEventKind::Death),
                ev(42, GameEventKind::Loot),
                ev(20, GameEventKind::Zone),
            ],
            anchor,
            asset.duration,
        );
        let hash = events_params_hash("eq", &log, anchor).unwrap();
        db.put_artifact(&Artifact::ready(
            &asset.cache_key,
            ArtifactKind::Events,
            &hash,
            None,
            Some(serde_json::to_vec(&cached).unwrap()),
        ))
        .unwrap();
        let app = router(shared.clone(), "t0ken".into());
        (tmp, shared, app)
    }

    /// Keyword hits, chapters at them and suggestions over the API.
    #[tokio::test]
    async fn keywords_are_found_and_make_chapters() {
        let (_tmp, shared, app) = rig_with_signals();
        let (s, v) = call(
            &app,
            "POST",
            "/v1/keyword_hits",
            json!({ "keywords": ["did it", "nope"] }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let hits = v["data"]["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1, "{v}");
        assert_eq!(hits[0]["keyword"], "did it");
        let t = hits[0]["t_ns"].as_i64().unwrap();
        assert!((40_000_000_000..43_000_000_000).contains(&t), "{v}");
        assert_eq!(v["data"]["counts"][1]["count"], 0, "{v}");

        let (s, v) = call(
            &app,
            "POST",
            "/v1/keyword_chapters",
            json!({ "keywords": ["ok then", "did it"], "min_gap_secs": 10 }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let names: Vec<String> = shared
            .snapshot()
            .markers
            .iter()
            .filter(|m| m.kind == vodsmith_core::model::MarkerKind::Chapter)
            .map(|m| m.name.clone())
            .collect();
        assert_eq!(names, ["ok then", "did it"]);
        // Again: nothing left to place.
        let (s, _) = call(
            &app,
            "POST",
            "/v1/keyword_chapters",
            json!({ "keywords": ["ok then"] }),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);

        let (s, v) = call(&app, "POST", "/v1/suggest_keywords", json!({})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(v["data"].is_array(), "{v}");
    }

    #[tokio::test]
    async fn suggestions_come_from_cached_events_and_transcript() {
        let (_tmp, shared, app) = rig_with_signals();
        let (s, v) = call(
            &app,
            "POST",
            "/v1/suggest_shorts",
            json!({ "max_len": "30s" }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let items = v["data"]["suggestions"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{v}");
        let (a, b) = (
            items[0]["start_ns"].as_i64().unwrap(),
            items[0]["end_ns"].as_i64().unwrap(),
        );
        assert!(a <= 40_000_000_000 && b >= 43_000_000_000, "{v}");
        assert!(b - a <= 30_000_000_000, "{v}");
        let reason = items[0]["reason"].as_str().unwrap();
        for part in ["1 death", "1 loot drop", "laughter", "exclamations"] {
            assert!(reason.contains(part), "{reason}");
        }
        assert_eq!(items[0]["id"], "g1");
        // Asking again replaces the list and never reuses an id.
        let (_, v) = call(&app, "POST", "/v1/suggest_shorts", json!({})).await;
        assert_eq!(v["data"]["suggestions"][0]["id"], "g2");
        assert_eq!(shared.short_suggestions().len(), 1);
        // The user takes it: it becomes a short of the same range.
        let (s, v) = call(
            &app,
            "POST",
            "/v1/accept_short_suggestions",
            json!({ "all": true }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let p = shared.snapshot();
        assert_eq!(p.shorts.len(), 1);
        assert_eq!(p.shorts[0].range.start.0, a);
    }

    fn fake_hook(seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> ShortRenderHook {
        let renderer: ShortRenderer = std::sync::Arc::new(move |req, ctx| {
            seen.lock().unwrap().push(req.short.name.clone());
            ctx.progress(0.5, "fake");
            std::fs::create_dir_all(req.out.parent().unwrap()).unwrap();
            // A real (tiny) video, so the cover can be grabbed from it.
            let ok = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
                .arg("color=c=blue:s=64x64:d=2:r=10")
                .args(["-pix_fmt", "yuv420p"])
                .arg(&req.out)
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                Ok(())
            } else {
                Err(vodsmith_media::jobs::JobError::Failed("no ffmpeg".into()))
            }
        });
        ShortRenderHook {
            renderer,
            export_dir: std::sync::Arc::new(|_| std::env::temp_dir().join("never-written")),
        }
    }

    #[tokio::test]
    async fn render_queues_a_job_and_reports_the_outputs() {
        // The fake renderer writes `req.out`, so point the export folder at
        // a temp folder through the hook.
        let (tmp, shared, _app) = rig();
        let (_, shared2) = (&tmp, shared.clone());
        shared2
            .execute(
                EditCommand::AddShort {
                    name: "Boss kill".into(),
                    range: Range::new(Ns(10_000_000_000), Ns(20_000_000_000)),
                    captions: None,
                    max_len: None,
                },
                Author::User,
                None,
                None,
            )
            .unwrap();
        let id = shared.snapshot().shorts[0].id.to_string();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let export = tmp.path().join("exports");
        let mut hook = fake_hook(seen.clone());
        let ex = export.clone();
        hook.export_dir = std::sync::Arc::new(move |_| ex.clone());
        let mut st = AppState::new(shared.clone(), String::new(), None);
        st.short_render = Some(hook);
        // No queue of our own: the call waits for the render.
        let r = render_short_op(
            st.clone(),
            RenderShortParams {
                id: id.clone(),
                ..Default::default()
            },
        )
        .await;
        let r = r.unwrap();
        let have_ffmpeg = std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok();
        assert_eq!(
            r.data.state,
            if have_ffmpeg { "done" } else { "failed" },
            "{:?}",
            r.data
        );
        assert!(
            r.data.video.ends_with("shorts/boss-kill.mp4"),
            "{}",
            r.data.video
        );
        assert!(r.data.cover.ends_with("shorts/boss-kill.jpg"));
        assert_eq!(seen.lock().unwrap().as_slice(), ["Boss kill"]);
        // An unknown short and a missing hook are refused.
        let bad_id = render_short_op(
            st.clone(),
            RenderShortParams {
                id: "h99".into(),
                ..Default::default()
            },
        )
        .await;
        assert!(matches!(bad_id, Err(ApiError::NotFound(_))));
        let no_hook = AppState::new(shared.clone(), String::new(), None);
        let r = render_short_op(
            no_hook,
            RenderShortParams {
                id: "h1".into(),
                ..Default::default()
            },
        )
        .await;
        assert!(matches!(r, Err(ApiError::BadRequest(_))));
    }
}
