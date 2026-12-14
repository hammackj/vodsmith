//! Write endpoints. Every write is one `EditCommand` run
//! as the **agent**; it is its own undo group unless the agent opened an
//! explicit one with `groups/begin` (decision Q5), so "undo last agent
//! group" always takes back exactly one request, or one explicit group.
//!
//! Each operation is a typed function `fn(AppState, Params) -> OpResult<T>`
//! shared by the HTTP handlers here and the MCP tools (`mcp/`). Writes
//! validate their input before anything runs, take an optional
//! `expected_revision` (a mismatch changes nothing and answers 409), and
//! answer `{ summary, notes, diff_summary, diff }` with the new revision.

use std::future::Future;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use serde::Serialize;
use serde::de::DeserializeOwned;
use vodsmith_core::diff::ProjectDiff;
use vodsmith_core::edit::{Edge, EditCommand};
use vodsmith_core::journal::GroupId;
use vodsmith_core::model::{
    AssetId, ClipContent, ClipId, CutId, CutStatus, MarkerKind, NewSuggestedCut, Project,
    SourceRange, TitleStyle, TrackId, TrackKind,
};
use vodsmith_core::session::Outcome;
use vodsmith_core::time::Range;

use crate::read::parse_ns;
use crate::server::{ApiError, AppState, OpResult, Reply, fail, respond_op};

mod params;

pub use params::{
    AddTitleParams, ApplyCutsParams, BeginGroupParams, EdgeParam, EditTitleParams, EndGroupParams,
    GroupEnded, GroupStarted, MarkerParams, MoveClipParams, ProposeCutsParams, RippleDeleteParams,
    SetMetadataParams, SetVolumeParams, SplitParams, TrimParams,
};

// ------------------------------------------------------------------ plumbing

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

/// What every write answers with. The new revision is in the envelope.
#[derive(Clone, Debug, Serialize)]
pub struct WriteResult {
    /// One line, e.g. `Split c12 at 0:04:12.300`.
    pub summary: String,
    /// What the command adjusted on the way (a trim clamped, a cut skipped).
    pub notes: Vec<String>,
    /// The change as text: `+` added, `-` removed, `~` changed lines.
    pub diff_summary: String,
    /// The id of the clip a command created (`add_title`), like `c12`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<String>,
    pub diff: ProjectDiff,
}

pub(crate) fn written(out: Outcome) -> Reply<WriteResult> {
    Reply {
        revision: out.revision,
        data: WriteResult {
            summary: out.summary,
            notes: out.notes,
            diff_summary: out.diff.summary(),
            clip: None,
            diff: out.diff,
        },
    }
}

/// Builds a command from the current project and runs it as the agent. The
/// session fsyncs, so this stays off the async workers.
pub(crate) async fn write_op<F>(
    st: &AppState,
    expected: Option<u64>,
    build: F,
) -> OpResult<WriteResult>
where
    F: FnOnce(&Project) -> Result<EditCommand, ApiError> + Send + 'static,
{
    write_op_noted(st, expected, move |p| build(p).map(|c| (c, Vec::new()))).await
}

/// Like [`write_op`], for builders that have notes of their own (what they
/// adjusted while turning the request into a command).
async fn write_op_noted<F>(st: &AppState, expected: Option<u64>, build: F) -> OpResult<WriteResult>
where
    F: FnOnce(&Project) -> Result<(EditCommand, Vec<String>), ApiError> + Send + 'static,
{
    let shared = st.shared.clone();
    let done = tokio::task::spawn_blocking(move || {
        let (cmd, mut notes) = build(&shared.snapshot())?;
        shared
            .execute_as_agent(cmd, expected)
            .map(|out| {
                let mut r = written(out);
                notes.append(&mut r.data.notes);
                r.data.notes = notes;
                r
            })
            .map_err(ApiError::Session)
    })
    .await;
    done.unwrap_or_else(|e| Err(ApiError::Internal(format!("edit task failed: {e}"))))
}

fn track_id(v: &str, field: &str) -> Result<TrackId, ApiError> {
    v.parse().map_err(|e| bad(format!("`{field}`: {e}")))
}

fn clip_ids(v: &[String], field: &str) -> Result<Vec<ClipId>, ApiError> {
    if v.is_empty() {
        return Err(bad(format!("`{field}` must not be empty")));
    }
    v.iter()
        .map(|c| c.parse().map_err(|e| bad(format!("`{field}`: {e}"))))
        .collect()
}

/// A start/end pair, checked to be a non-empty forward range.
fn span(p: &Project, start: &str, end: &str) -> Result<Range, ApiError> {
    let (s, e) = (parse_ns(p, "start", start)?, parse_ns(p, "end", end)?);
    if e <= s {
        return Err(bad("`end` must be after `start`"));
    }
    Ok(Range::new(s, e))
}

// ---------------------------------------------------------------- operations

/// A timeline span as the parts of the recordings that video clips show
/// there, merged where source-contiguous.
fn timeline_to_source(p: &Project, r: Range) -> Vec<SourceRange> {
    let mut out: Vec<SourceRange> = Vec::new();
    let video = |c: &&vodsmith_core::model::Clip| {
        p.track(c.track).is_some_and(|t| t.kind == TrackKind::Video)
    };
    for c in p.clips.iter().filter(video) {
        let Some(i) = c.timeline_range().intersect(r) else {
            continue;
        };
        let start = c.timeline_to_source(i.start);
        let end = c.timeline_to_source(i.end);
        match out.last_mut() {
            Some(last) if last.asset == c.asset && last.range.end == start => {
                last.range.end = end;
            }
            _ => out.push(SourceRange {
                asset: c.asset,
                range: Range::new(start, end),
            }),
        }
    }
    out
}

fn build_propose(
    p: &Project,
    q: &ProposeCutsParams,
) -> Result<(EditCommand, Vec<String>), ApiError> {
    if q.reason.trim().is_empty() {
        return Err(bad("`reason` is required"));
    }
    if q.ranges.is_empty() {
        return Err(bad("`ranges` must not be empty"));
    }
    let confidence = q.confidence.unwrap_or(0.5);
    if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
        return Err(bad("`confidence` must be between 0.0 and 1.0"));
    }
    let mut cuts = Vec::new();
    let mut notes = Vec::new();
    let timeline_end = p.timeline_duration();
    for r in &q.ranges {
        let range = span(p, &r.start, &r.end)?;
        if range.start.0 < 0 {
            return Err(bad(format!(
                "range {} - {} is before the start of the timeline; times must not be negative",
                range.start.to_clock(),
                range.end.to_clock()
            )));
        }
        let sources = match &r.asset {
            Some(a) => {
                let asset: AssetId = a.parse().map_err(|e| bad(format!("`asset`: {e}")))?;
                let mut range = range;
                if let Some(a) = p.asset(asset) {
                    if range.start >= a.duration {
                        return Err(bad(format!(
                            "range starts past the end of asset {asset} ({})",
                            a.duration.to_clock()
                        )));
                    }
                    if range.end > a.duration {
                        notes.push(format!(
                            "range {} - {} extends past the end of asset {asset} ({}); clipped to the end of the recording",
                            range.start.to_clock(),
                            range.end.to_clock(),
                            a.duration.to_clock()
                        ));
                        range = Range::new(range.start, a.duration);
                    }
                }
                vec![SourceRange { asset, range }]
            }
            None => {
                let s = timeline_to_source(p, range);
                if s.is_empty() {
                    return Err(bad(format!(
                        "nothing is on the video track between {} and {}",
                        range.start.to_clock(),
                        range.end.to_clock()
                    )));
                }
                if range.end > timeline_end {
                    notes.push(format!(
                        "range {} - {} extends past the end of the timeline ({}); clipped",
                        range.start.to_clock(),
                        range.end.to_clock(),
                        timeline_end.to_clock()
                    ));
                }
                s
            }
        };
        cuts.extend(sources.into_iter().map(|source| NewSuggestedCut {
            source,
            reason: q.reason.trim().to_string(),
            confidence,
        }));
    }
    Ok((EditCommand::ProposeCuts { cuts }, notes))
}

pub(crate) async fn propose_cuts_op(st: AppState, q: ProposeCutsParams) -> OpResult<WriteResult> {
    let expected = q.expected_revision;
    write_op_noted(&st, expected, move |p| build_propose(p, &q)).await
}

fn build_apply(p: &Project, q: &ApplyCutsParams) -> Result<EditCommand, ApiError> {
    let ids: Vec<CutId> = match (&q.ids, &q.ranges) {
        (Some(_), Some(_)) | (None, None) => {
            return Err(bad("give exactly one of `ids` and `ranges`"));
        }
        (Some(ids), None) => {
            if ids.is_empty() {
                return Err(bad("`ids` must not be empty"));
            }
            ids.iter()
                .map(|i| i.parse().map_err(|e| bad(format!("`ids`: {e}"))))
                .collect::<Result<_, _>>()?
        }
        (None, Some(ranges)) => {
            let mut ids = Vec::new();
            for r in ranges {
                let range = span(p, &r.start, &r.end)?;
                for id in p.cuts_in_range(range) {
                    let pending = p
                        .suggested_cuts
                        .iter()
                        .any(|c| c.id == id && c.status == CutStatus::Pending);
                    if pending && !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
            if ids.is_empty() {
                return Err(bad("no pending suggested cuts touch those ranges"));
            }
            ids
        }
    };
    Ok(EditCommand::AcceptCuts { ids })
}

pub(crate) async fn apply_cuts_op(st: AppState, q: ApplyCutsParams) -> OpResult<WriteResult> {
    let expected = q.expected_revision;
    write_op(&st, expected, move |p| build_apply(p, &q)).await
}

pub(crate) async fn split_op(st: AppState, q: SplitParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        let clips = q
            .clips
            .as_deref()
            .map(|c| clip_ids(c, "clips"))
            .transpose()?;
        Ok(EditCommand::Split {
            at: parse_ns(p, "at", &q.at)?,
            clips,
        })
    })
    .await
}

pub(crate) async fn ripple_delete_op(st: AppState, q: RippleDeleteParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        Ok(EditCommand::RippleDelete {
            range: span(p, &q.start, &q.end)?,
        })
    })
    .await
}

pub(crate) async fn trim_op(st: AppState, q: TrimParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        Ok(EditCommand::Trim {
            clip: q.clip.parse().map_err(|e| bad(format!("`clip`: {e}")))?,
            edge: match q.edge {
                EdgeParam::In => Edge::In,
                EdgeParam::Out => Edge::Out,
            },
            to: parse_ns(p, "to", &q.to)?,
            ripple: q.ripple.unwrap_or(false),
        })
    })
    .await
}

pub(crate) async fn move_clip_op(st: AppState, q: MoveClipParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        Ok(EditCommand::MoveClips {
            ids: clip_ids(&q.clips, "clips")?,
            delta: parse_ns(p, "by", &q.by)?,
            to_track: q
                .to_track
                .as_deref()
                .map(|t| track_id(t, "to_track"))
                .transpose()?,
        })
    })
    .await
}

/// `0.5`, `1.5` (linear) or `-6db` / `3dB`.
///
/// dB values are rounded to 0.01 dB, the precision every summary shows, and a
/// value within 0.005 dB of unity or of the maximum is exactly that, so
/// look-alike gains compare equal (and a repeat is `nothing_to_do`).
pub fn parse_gain(text: &str) -> Result<f64, ApiError> {
    const MAX_GAIN: f64 = 4.0;
    let t = text.trim().to_ascii_lowercase();
    let invalid = || bad(format!("invalid gain {text:?}: expected 0.5 or -6db"));
    let gain = match t.strip_suffix("db") {
        Some(db) => {
            let db: f64 = db.trim().parse().map_err(|_| invalid())?;
            10f64.powf((db * 100.0).round() / 100.0 / 20.0)
        }
        None => t.parse::<f64>().map_err(|_| invalid())?,
    };
    if !gain.is_finite() {
        return Err(invalid());
    }
    if gain < 0.0 {
        return Err(bad(format!(
            "gain {text:?} must not be negative: 0.0 to 4.0 linear, or a dB value such as -6db"
        )));
    }
    let near = |anchor: f64| gain > 0.0 && (20.0 * (gain / anchor).log10()).abs() < 0.005;
    if near(1.0) {
        return Ok(1.0);
    }
    if near(MAX_GAIN) {
        return Ok(MAX_GAIN);
    }
    // Below -120 dB is silence: store exactly 0 so look-alike steps (-96 dB
    // vs -1000 dB, both shown as 0.00) cannot exist. `-0` parses as -0.0,
    // which passes the range check; `+ 0.0` stores plain 0.0.
    if gain < 1e-6 {
        return Ok(0.0);
    }
    Ok(gain + 0.0)
}

pub(crate) async fn set_volume_op(st: AppState, q: SetVolumeParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |_| {
        let gain = parse_gain(&q.gain)?;
        let t = q.target.trim();
        if t.starts_with('t') {
            match t.parse::<TrackId>() {
                Ok(id) => {
                    return Ok(EditCommand::SetTrackMix {
                        id,
                        muted: None,
                        solo: None,
                        gain: Some(gain),
                    });
                }
                Err(e) if e.overflow => return Err(bad(format!("`target`: {e}"))),
                Err(_) => {}
            }
        }
        if t.starts_with('c') {
            match t.parse::<ClipId>() {
                Ok(id) => {
                    return Ok(EditCommand::SetClipAudio {
                        ids: vec![id],
                        gain: Some(gain),
                        fade_in: None,
                        fade_out: None,
                    });
                }
                Err(e) if e.overflow => return Err(bad(format!("`target`: {e}"))),
                Err(_) => {}
            }
        }
        Err(bad(format!(
            "`target` {t:?} must be a track (t3) or an audio clip (c12) id"
        )))
    })
    .await
}

async fn marker(st: AppState, q: MarkerParams, kind: MarkerKind) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        Ok(EditCommand::AddMarker {
            at: parse_ns(p, "at", &q.at)?,
            name: q.name,
            kind,
        })
    })
    .await
}

pub(crate) async fn add_marker_op(st: AppState, q: MarkerParams) -> OpResult<WriteResult> {
    marker(st, q, MarkerKind::Note).await
}

pub(crate) async fn add_chapter_op(st: AppState, q: MarkerParams) -> OpResult<WriteResult> {
    marker(st, q, MarkerKind::Chapter).await
}

pub(crate) async fn add_title_op(st: AppState, q: AddTitleParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        let track = match q.track.as_deref() {
            Some(t) => track_id(t, "track")?,
            None => p
                .tracks
                .iter()
                .find(|t| t.kind == TrackKind::Overlay)
                .map(|t| t.id)
                .ok_or_else(|| bad("the project has no overlay track; pass `track`"))?,
        };
        let start = parse_ns(p, "start", &q.start)?;
        let end = match (&q.end, &q.duration) {
            (Some(e), None) => parse_ns(p, "end", e)?,
            (None, Some(d)) => start + parse_ns(p, "duration", d)?,
            _ => return Err(bad("give exactly one of `end` and `duration`")),
        };
        if end <= start {
            return Err(bad("the title must end after it starts"));
        }
        let mut style = TitleStyle::default();
        if let Some(s) = q.style {
            style.preset = s.into();
        }
        if let Some(size) = q.size {
            style.size = size;
        }
        Ok(EditCommand::AddTitle {
            track,
            range: Range::new(start, end),
            text: q.text,
            style,
        })
    })
    .await
    .map(|mut r| {
        r.data.clip = r.data.diff.clips.added.first().map(|c| c.id.to_string());
        r
    })
}

pub(crate) async fn edit_title_op(st: AppState, q: EditTitleParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        let id: ClipId = q.clip.parse().map_err(|e| bad(format!("`clip`: {e}")))?;
        let style = if q.style.is_some() || q.size.is_some() {
            // Fields left out keep the title's current look.
            let mut style = match p.clip(id).map(|c| &c.content) {
                Some(ClipContent::Title { style, .. }) => *style,
                _ => TitleStyle::default(),
            };
            if let Some(s) = q.style {
                style.preset = s.into();
            }
            if let Some(size) = q.size {
                style.size = size;
            }
            Some(style)
        } else {
            None
        };
        Ok(EditCommand::EditTitle {
            clip: id,
            text: q.text,
            style,
        })
    })
    .await
}

pub(crate) async fn set_metadata_op(st: AppState, q: SetMetadataParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |_| {
        Ok(EditCommand::SetMetadata {
            title: q.title,
            description: q.description,
            tags: q.tags,
        })
    })
    .await
}

pub(crate) async fn begin_group_op(st: AppState, q: BeginGroupParams) -> OpResult<GroupStarted> {
    let label = q.label.trim().to_string();
    if label.is_empty() {
        return Err(bad("`label` is required"));
    }
    let shared = st.shared.clone();
    let id = tokio::task::spawn_blocking(move || shared.begin_agent_group(&label))
        .await
        .map_err(|e| ApiError::Internal(format!("group task failed: {e}")))?
        .map_err(ApiError::Session)?;
    Ok(Reply {
        revision: st.shared.revision(),
        data: GroupStarted {
            group_id: id.to_string(),
        },
    })
}

pub(crate) async fn end_group_op(st: AppState, q: EndGroupParams) -> OpResult<GroupEnded> {
    let id = q
        .group_id
        .as_deref()
        .map(|g| {
            g.strip_prefix('g')
                .unwrap_or(g)
                .parse::<u64>()
                .map(GroupId)
                .map_err(|_| bad(format!("`group_id`: invalid group id {g:?}")))
        })
        .transpose()?;
    let shared = st.shared.clone();
    let closed = tokio::task::spawn_blocking(move || shared.end_agent_group(id))
        .await
        .map_err(|e| ApiError::Internal(format!("group task failed: {e}")))?;
    if let (false, Some(g)) = (closed, id) {
        let hint = match st.shared.agent_group_id() {
            Some(open) => format!("; the open group is {open}"),
            None => String::new(),
        };
        return Err(ApiError::NotFound(format!("no open group {g}{hint}")));
    }
    Ok(Reply {
        revision: st.shared.revision(),
        data: GroupEnded { closed },
    })
}

pub(crate) async fn undo_last_agent_group_op(st: AppState) -> OpResult<WriteResult> {
    let shared = st.shared.clone();
    let done = tokio::task::spawn_blocking(move || {
        shared
            .undo_last_agent_group()
            .map(written)
            .map_err(ApiError::Session)
    })
    .await;
    done.unwrap_or_else(|e| Err(ApiError::Internal(format!("undo task failed: {e}"))))
}

// ------------------------------------------------------------------ handlers

/// Parses the JSON body (empty counts as `{}`), runs `f`, answers with the
/// envelope.
pub(crate) async fn handle<P, T, Fut>(
    st: AppState,
    body: Bytes,
    f: impl FnOnce(AppState, P) -> Fut,
) -> Response
where
    P: DeserializeOwned,
    T: Serialize,
    Fut: Future<Output = OpResult<T>>,
{
    let body = if body.iter().all(u8::is_ascii_whitespace) {
        Bytes::from_static(b"{}")
    } else {
        body
    };
    match serde_json::from_slice::<P>(&body) {
        Ok(p) => {
            let r = f(st.clone(), p).await;
            respond_op(&st, r)
        }
        Err(e) => fail(
            st.shared.revision(),
            &bad(format!("invalid request body: {e}")),
        ),
    }
}

macro_rules! handlers {
    ($($name:ident => $op:ident),* $(,)?) => {$(
        pub(crate) async fn $name(State(st): State<AppState>, body: Bytes) -> Response {
            handle(st, body, $op).await
        }
    )*};
}

handlers! {
    propose_cuts => propose_cuts_op,
    apply_cuts => apply_cuts_op,
    split => split_op,
    ripple_delete => ripple_delete_op,
    trim => trim_op,
    move_clip => move_clip_op,
    set_volume => set_volume_op,
    add_marker => add_marker_op,
    add_chapter => add_chapter_op,
    add_title => add_title_op,
    edit_title => edit_title_op,
    set_metadata => set_metadata_op,
    begin_group => begin_group_op,
    end_group => end_group_op,
}

pub(crate) async fn undo_last_agent_group(State(st): State<AppState>) -> Response {
    let r = undo_last_agent_group_op(st.clone()).await;
    respond_op(&st, r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::router;
    use crate::shared::SharedSession;
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vodsmith_core::model::Author;
    use vodsmith_core::session::ProjectSession;
    use vodsmith_core::testutil::{A1, GAME, V1, clip, project_with_assets, secs};

    struct Rig {
        _tmp: tempfile::TempDir,
        shared: SharedSession,
        app: Router,
    }

    /// V1: c10 = source 0..30 at 0, c11 = source 40..50 at 30; A1: c12 =
    /// source 0..30 at 0.
    fn rig() -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let settings = vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(30, 1),
            1920,
            1080,
        );
        let session = ProjectSession::create(tmp.path().join("proj"), settings).unwrap();
        let shared = SharedSession::new(session);
        let user = |cmd| shared.execute(cmd, Author::User, None, None).unwrap();
        user(EditCommand::AddAsset {
            asset: project_with_assets().assets[0].clone(),
        });
        let mut second = clip(11, V1, secs(30), secs(10));
        second.source_in = secs(40);
        user(EditCommand::InsertClips {
            clips: vec![
                clip(10, V1, secs(0), secs(30)),
                second,
                clip(12, A1, secs(0), secs(30)),
            ],
        });
        let app = router(shared.clone(), "t0ken".into());
        Rig {
            _tmp: tmp,
            shared,
            app,
        }
    }

    impl Rig {
        async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
            let req = Request::builder()
                .method("POST")
                .uri(path)
                .header("host", "127.0.0.1:1")
                .header("authorization", "Bearer t0ken")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let resp = self.app.clone().oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice(&bytes).unwrap())
        }

        async fn ok(&self, path: &str, body: Value) -> Value {
            let (status, v) = self.post(path, body).await;
            assert_eq!(status, StatusCode::OK, "{path}: {v}");
            v
        }

        fn undo_depth(&self) -> usize {
            self.shared.read(|s| s.stack().cursor())
        }
    }

    #[tokio::test]
    async fn begin_group_while_one_is_open_is_refused_naming_it() {
        let r = rig();
        let v = r.ok("/v1/groups/begin", json!({ "label": "A" })).await;
        let id = v["data"]["group_id"].as_str().unwrap().to_string();
        let (s, v) = r.post("/v1/groups/begin", json!({ "label": "B" })).await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["error"]["code"], "group_already_open");
        let msg = v["error"]["message"].as_str().unwrap();
        assert!(msg.contains("\"A\"") && msg.contains(&id), "{msg}");
        // After ending it, a new one can start.
        r.ok("/v1/groups/end", json!({})).await;
        r.ok("/v1/groups/begin", json!({ "label": "B" })).await;
    }

    #[tokio::test]
    async fn undo_redo_take_an_author_and_expected_revision_and_depth_counts_steps() {
        let r = rig();
        r.ok("/v1/groups/begin", json!({ "label": "G" })).await;
        r.ok("/v1/split", json!({ "at": "20s", "clips": ["c10"] }))
            .await;
        r.ok("/v1/split", json!({ "at": "5s", "clips": ["c10"] }))
            .await;
        r.ok("/v1/groups/end", json!({})).await;
        // Seed (2 user edits) + one group of 2 entries = 3 undoable steps.
        assert_eq!(r.shared.read(|s| s.stack().undo_steps()), 3);
        assert_eq!(r.shared.read(|s| s.stack().cursor()), 4);

        // A stale expected_revision is refused and nothing moves.
        let (s, v) = r
            .post(
                "/v1/undo",
                json!({ "author": "agent", "expected_revision": 1 }),
            )
            .await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["error"]["code"], "revision_mismatch");
        assert_eq!(r.shared.read(|s| s.stack().undo_steps()), 3);

        let rev = r.shared.revision();
        r.ok(
            "/v1/undo",
            json!({ "author": "agent", "expected_revision": rev }),
        )
        .await;
        assert_eq!(
            r.shared
                .read(|s| (s.stack().undo_steps(), s.stack().redo_steps())),
            (2, 1)
        );
        r.ok("/v1/redo", json!({ "author": "agent" })).await;

        let journal = std::fs::read_to_string(r.shared.read(|s| s.paths().journal_file())).unwrap();
        let undo_line = journal
            .lines()
            .find(|l| l.contains(r#""type":"undo""#))
            .unwrap();
        assert!(undo_line.contains(r#""author":"agent""#), "{undo_line}");
    }

    #[tokio::test]
    async fn propose_cuts_maps_timeline_ranges_to_source() {
        let r = rig();
        let v = r
            .ok(
                "/v1/propose_cuts",
                json!({ "ranges": [{ "start": "28s", "end": "32s" }], "reason": "boring" }),
            )
            .await;
        assert_eq!(v["revision"], r.shared.revision());
        assert!(v["data"]["summary"].as_str().unwrap().contains("Propose 2"));
        assert!(
            v["data"]["diff_summary"]
                .as_str()
                .unwrap()
                .starts_with("+ ")
        );
        let p = r.shared.snapshot();
        assert_eq!(p.suggested_cuts.len(), 2);
        let c = &p.suggested_cuts[0];
        assert_eq!(c.author, Author::Agent);
        assert_eq!(c.confidence, 0.5);
        assert_eq!(c.source.asset, GAME);
        assert_eq!(c.source.range, Range::new(secs(28), secs(30)));
        assert_eq!(
            p.suggested_cuts[1].source.range,
            Range::new(secs(40), secs(42))
        );

        // In source time, with a confidence.
        r.ok(
            "/v1/propose_cuts",
            json!({
                "ranges": [{ "start": "31s", "end": "33s", "asset": "a5" }],
                "reason": "x", "confidence": 0.9
            }),
        )
        .await;
        let p = r.shared.snapshot();
        assert_eq!(p.suggested_cuts.len(), 3);
        assert_eq!(p.suggested_cuts[2].confidence, 0.9);

        // One undo step per request.
        r.ok("/v1/undo_last_agent_group", json!({})).await;
        assert_eq!(r.shared.snapshot().suggested_cuts.len(), 2);
        r.ok("/v1/undo_last_agent_group", json!({})).await;
        assert!(r.shared.snapshot().suggested_cuts.is_empty());
    }

    #[tokio::test]
    async fn propose_cuts_validates() {
        let r = rig();
        let rev = r.shared.revision();
        for body in [
            json!({ "ranges": [], "reason": "x" }),
            json!({ "ranges": [{ "start": "1s", "end": "2s" }], "reason": " " }),
            json!({ "ranges": [{ "start": "5s", "end": "5s" }], "reason": "x" }),
            json!({ "ranges": [{ "start": "9s", "end": "2s" }], "reason": "x" }),
            json!({ "ranges": [{ "start": "1s", "end": "2s" }], "reason": "x", "confidence": 2.0 }),
            json!({ "ranges": [{ "start": "bogus", "end": "2s" }], "reason": "x" }),
            // Past the end of the video track.
            json!({ "ranges": [{ "start": "50s", "end": "60s" }], "reason": "x" }),
        ] {
            let (status, v) = r.post("/v1/propose_cuts", body.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {v}");
            assert_eq!(v["error"]["code"], "bad_request");
        }
        // Starting past the end of the asset.
        let (status, v) = r
            .post(
                "/v1/propose_cuts",
                json!({ "ranges": [{ "start": "70s", "end": "90s", "asset": "a5" }], "reason": "x" }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert_eq!(r.shared.revision(), rev);
    }

    #[tokio::test]
    async fn apply_cuts_by_id_and_by_range() {
        let r = rig();
        r.ok(
            "/v1/propose_cuts",
            json!({ "ranges": [
                { "start": "10s", "end": "12s" }, { "start": "20s", "end": "22s" }
            ], "reason": "x" }),
        )
        .await;
        let ids: Vec<String> = r
            .shared
            .snapshot()
            .suggested_cuts
            .iter()
            .map(|c| c.id.to_string())
            .collect();

        let (status, _) = r.post("/v1/apply_cuts", json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = r
            .post(
                "/v1/apply_cuts",
                json!({ "ids": [&ids[0]], "ranges": [{ "start": "0s", "end": "1s" }] }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, v) = r
            .post(
                "/v1/apply_cuts",
                json!({ "ranges": [{ "start": "0s", "end": "5s" }] }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");

        r.ok("/v1/apply_cuts", json!({ "ids": [&ids[0]] })).await;
        assert_eq!(r.shared.snapshot().timeline_duration(), secs(38));
        r.ok(
            "/v1/apply_cuts",
            json!({ "ranges": [{ "start": "15s", "end": "30s" }] }),
        )
        .await;
        let p = r.shared.snapshot();
        assert_eq!(p.timeline_duration(), secs(36));
        assert!(
            p.suggested_cuts
                .iter()
                .all(|c| c.status == CutStatus::Accepted)
        );

        // Applying again: the cuts are not pending any more.
        let (status, _) = r
            .post(
                "/v1/apply_cuts",
                json!({ "ranges": [{ "start": "0s", "end": "30s" }] }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Unknown id.
        let (status, v) = r.post("/v1/apply_cuts", json!({ "ids": ["s999"] })).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    }

    #[tokio::test]
    async fn typed_edits_apply_and_report_a_diff() {
        let r = rig();

        let v = r
            .ok("/v1/split", json!({ "at": "10s", "clips": ["c10"] }))
            .await;
        assert!(v["data"]["summary"].as_str().unwrap().starts_with("Split"));
        assert!(!v["data"]["diff_summary"].as_str().unwrap().is_empty());
        assert!(v["data"]["diff"].is_object());
        assert_eq!(r.shared.snapshot().clips.len(), 4);

        r.ok(
            "/v1/trim",
            json!({ "clip": "c11", "edge": "out", "to": "38s" }),
        )
        .await;
        assert_eq!(
            r.shared.snapshot().clip(ClipId(11)).unwrap().duration,
            secs(8)
        );

        r.ok("/v1/move_clip", json!({ "clips": ["c11"], "by": "-2s" }))
            .await;
        assert_eq!(
            r.shared.snapshot().clip(ClipId(11)).unwrap().timeline_start,
            secs(28)
        );

        r.ok("/v1/set_volume", json!({ "target": "t4", "gain": "-6db" }))
            .await;
        let g = r.shared.snapshot().track(TrackId(4)).unwrap().gain;
        assert!((g - 0.501).abs() < 0.001);
        r.ok("/v1/set_volume", json!({ "target": "c12", "gain": "0.5" }))
            .await;
        assert_eq!(r.shared.snapshot().clip(ClipId(12)).unwrap().gain, 0.5);

        r.ok("/v1/add_marker", json!({ "at": "5s", "name": "look" }))
            .await;
        r.ok(
            "/v1/add_chapter",
            json!({ "at": "0:00:07", "name": "Intro" }),
        )
        .await;
        let p = r.shared.snapshot();
        assert_eq!(p.markers.len(), 2);
        assert_eq!(p.markers[1].kind, MarkerKind::Chapter);
        let (status, _) = r
            .post("/v1/add_chapter", json!({ "at": "9s", "name": "  " }))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

        r.ok(
            "/v1/set_metadata",
            json!({ "title": "Raid night", "tags": ["eq", "raid"] }),
        )
        .await;
        let p = r.shared.snapshot();
        assert_eq!(p.metadata.title, "Raid night");
        assert_eq!(p.metadata.tags, ["eq", "raid"]);
        assert_eq!(p.metadata.description, "");

        let before = r.shared.snapshot().timeline_duration();
        r.ok("/v1/ripple_delete", json!({ "start": "0s", "end": "2s" }))
            .await;
        assert_eq!(r.shared.snapshot().timeline_duration(), before - secs(2));
    }

    #[tokio::test]
    async fn titles_are_added_and_edited_as_the_agent() {
        let r = rig();
        // Default track is the first overlay track (t2); end or duration.
        let v = r
            .ok(
                "/v1/add_title",
                json!({ "start": "5s", "duration": "3s", "text": "Raid night", "style": "center", "size": 80 }),
            )
            .await;
        assert!(
            v["data"]["summary"]
                .as_str()
                .unwrap()
                .contains("Raid night")
        );
        r.ok(
            "/v1/add_title",
            json!({ "track": "t2", "start": "10s", "end": "12s", "text": "Boss" }),
        )
        .await;
        let p = r.shared.snapshot();
        let titles: Vec<_> = p.clips.iter().filter(|c| c.is_title()).collect();
        assert_eq!(titles.len(), 2);
        assert_eq!(titles[0].track, TrackId(2));
        assert_eq!(titles[0].timeline_start, secs(5));
        assert_eq!(titles[0].duration, secs(3));
        assert_eq!(titles[1].duration, secs(2));
        let first = titles[0].id;

        // Unset style fields keep the current look.
        r.ok(
            "/v1/edit_title",
            json!({ "clip": first.to_string(), "text": "Wipe", "size": 100 }),
        )
        .await;
        let p = r.shared.snapshot();
        match &p.clip(first).unwrap().content {
            vodsmith_core::model::ClipContent::Title { text, style } => {
                assert_eq!(text, "Wipe");
                assert_eq!(style.size, 100);
                assert_eq!(style.preset, vodsmith_core::model::TitlePreset::Center);
            }
            other => panic!("{other:?}"),
        }
        // The timeline read shows the text.
        let req = Request::builder()
            .uri("/v1/timeline?track=t2")
            .header("host", "127.0.0.1:1")
            .header("authorization", "Bearer t0ken")
            .body(Body::empty())
            .unwrap();
        let resp = r.app.clone().oneshot(req).await.unwrap();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let tl: Value = serde_json::from_slice(&bytes).unwrap();
        let items = tl["data"]["clips"]["items"].as_array().unwrap();
        assert_eq!(items[0]["text"], "Wipe");
        assert_eq!(items[0]["style"], "center");
        assert_eq!(items[0]["label"], "Wipe");

        // Errors: both/neither of end and duration, wrong track kind, a
        // media clip, nothing to change.
        let bad = |status| assert_eq!(status, StatusCode::BAD_REQUEST);
        bad(r
            .post("/v1/add_title", json!({ "start": "1s", "text": "x" }))
            .await
            .0);
        bad(r
            .post(
                "/v1/add_title",
                json!({ "start": "1s", "end": "2s", "duration": "1s", "text": "x" }),
            )
            .await
            .0);
        let (status, _) = r
            .post(
                "/v1/add_title",
                json!({ "track": "t1", "start": "1s", "end": "2s", "text": "x" }),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let (status, _) = r
            .post("/v1/edit_title", json!({ "clip": "c10", "text": "x" }))
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        let (status, _) = r.post("/v1/edit_title", json!({ "clip": "c10" })).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

        // Agent-authored, one undo step each.
        let entries = r.shared.read(|s| s.stack().entries().to_vec());
        assert!(
            entries
                .iter()
                .rev()
                .take(3)
                .all(|e| e.author == Author::Agent)
        );
        r.ok("/v1/undo_last_agent_group", json!({})).await;
        assert!(match &r.shared.snapshot().clip(first).unwrap().content {
            vodsmith_core::model::ClipContent::Title { text, .. } => text == "Raid night",
            _ => false,
        });
    }

    #[tokio::test]
    async fn every_write_is_agent_authored_and_one_undo_step() {
        let r = rig();
        let base = r.undo_depth();
        for (path, body) in [
            ("/v1/split", json!({ "at": "10s" })),
            ("/v1/add_marker", json!({ "at": "5s", "name": "m" })),
            ("/v1/ripple_delete", json!({ "start": "0s", "end": "2s" })),
            ("/v1/set_metadata", json!({ "title": "t" })),
        ] {
            r.ok(path, body).await;
        }
        let entries = r.shared.read(|s| s.stack().entries().to_vec());
        let agent: Vec<_> = entries[base..].iter().collect();
        assert!(agent.len() >= 4);
        for e in &agent {
            assert_eq!(e.author, Author::Agent);
            assert!(e.group.is_some(), "{}", e.summary);
            assert!(e.group_label.as_deref().unwrap().starts_with("Agent: "));
        }
        // Four requests, four distinct groups, four undo steps.
        for _ in 0..4 {
            r.ok("/v1/undo_last_agent_group", json!({})).await;
        }
        assert_eq!(r.undo_depth(), base);
        // Back at the user's own edits: the agent endpoint refuses.
        let (status, v) = r.post("/v1/undo_last_agent_group", json!({})).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    }

    #[tokio::test]
    async fn explicit_groups_make_several_calls_one_undo_step() {
        let r = rig();
        let base = r.undo_depth();
        let v = r
            .ok("/v1/groups/begin", json!({ "label": "Tidy intro" }))
            .await;
        let gid = v["data"]["group_id"].as_str().unwrap().to_string();
        assert!(gid.starts_with('g'));
        r.ok("/v1/split", json!({ "at": "10s" })).await;
        r.ok("/v1/add_marker", json!({ "at": "5s", "name": "m" }))
            .await;
        r.ok("/v1/set_metadata", json!({ "title": "t" })).await;
        let v = r.ok("/v1/groups/end", json!({ "group_id": gid })).await;
        assert_eq!(v["data"]["closed"], true);
        let v = r.ok("/v1/groups/end", json!({})).await;
        assert_eq!(v["data"]["closed"], false, "closing twice is harmless");

        let label = r.shared.read(|s| s.stack().undo_label()).unwrap();
        assert_eq!(label, "Tidy intro");
        // After the group closed, a new write is its own step again.
        r.ok("/v1/add_marker", json!({ "at": "6s", "name": "n" }))
            .await;
        r.ok("/v1/undo_last_agent_group", json!({})).await;
        assert_eq!(r.shared.snapshot().markers.len(), 1);
        // c10 and its audio c12 were split.
        assert_eq!(r.shared.snapshot().clips.len(), 5);

        r.ok("/v1/undo_last_agent_group", json!({})).await;
        let p = r.shared.snapshot();
        assert_eq!(p.clips.len(), 3);
        assert!(p.markers.is_empty());
        assert!(p.metadata.title.is_empty());
        assert_eq!(r.undo_depth(), base);
    }

    #[tokio::test]
    async fn group_errors() {
        let r = rig();
        let (status, _) = r.post("/v1/groups/begin", json!({ "label": " " })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = r
            .post("/v1/groups/end", json!({ "group_id": "nope" }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // Ending a group that is not open is not_found.
        let (status, v) = r.post("/v1/groups/end", json!({ "group_id": "g99" })).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
        assert_eq!(v["error"]["code"], "not_found");
    }

    #[tokio::test]
    async fn revision_check_bad_ids_and_unknown_fields() {
        let r = rig();
        let rev = r.shared.revision();
        let (status, v) = r
            .post(
                "/v1/split",
                json!({ "at": "10s", "expected_revision": rev + 3 }),
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(v["error"]["code"], "revision_mismatch");
        assert_eq!(v["revision"], rev);
        assert_eq!(r.shared.revision(), rev);
        let v = r
            .ok(
                "/v1/split",
                json!({ "at": "10s", "expected_revision": rev }),
            )
            .await;
        assert!(v["revision"].as_u64().unwrap() > rev);

        for (path, body) in [
            ("/v1/split", json!({ "at": "10s", "clips": [] })),
            ("/v1/split", json!({ "at": "10s", "clips": ["nope"] })),
            ("/v1/split", json!({ "at": "ten" })),
            ("/v1/split", json!({ "at": "10s", "extra": 1 })),
            ("/v1/split", json!({})),
            (
                "/v1/trim",
                json!({ "clip": "c10", "edge": "middle", "to": "1s" }),
            ),
            ("/v1/set_volume", json!({ "target": "m1", "gain": "1" })),
            ("/v1/set_volume", json!({ "target": "t3", "gain": "loud" })),
            (
                "/v1/move_clip",
                json!({ "clips": ["c10"], "by": "1s", "to_track": "x" }),
            ),
        ] {
            let (status, v) = r.post(path, body.clone()).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path} {body}: {v}");
        }
        let (status, v) = r
            .post(
                "/v1/trim",
                json!({ "clip": "c999", "edge": "in", "to": "1s" }),
            )
            .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
        assert_eq!(v["error"]["code"], "edit_rejected");
        // A split at a clip boundary changes nothing.
        let (status, _) = r.post("/v1/split", json!({ "at": "0s" })).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn writes_need_the_token() {
        let r = rig();
        let req = Request::builder()
            .method("POST")
            .uri("/v1/split")
            .header("host", "127.0.0.1:1")
            .body(Body::from("{}"))
            .unwrap();
        let resp = r.app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn gain_forms() {
        assert_eq!(parse_gain("0.5").unwrap(), 0.5);
        assert!((parse_gain("-6db").unwrap() - 0.501).abs() < 0.001);
        assert!((parse_gain(" 0dB ").unwrap() - 1.0).abs() < 1e-12);
        assert!(parse_gain("-1").is_err());
        // Below -120 dB is exactly silence; -96 dB is still a real gain.
        assert_eq!(parse_gain("-1000db").unwrap(), 0.0);
        assert_eq!(parse_gain("-infdb").unwrap(), 0.0);
        assert!(parse_gain("-96db").unwrap() > 0.0);
        assert!(parse_gain("loud").is_err());
    }

    #[tokio::test]
    async fn r30_propose_cuts_rejects_negative_starts_and_notes_clipping() {
        let r = rig();
        let (status, v) = r
            .post(
                "/v1/propose_cuts",
                json!({ "ranges": [{ "start": "-1s", "end": "1s" }], "reason": "x" }),
            )
            .await;
        assert_ne!(status, StatusCode::OK, "{v}");
        assert!(v.to_string().contains("must not be negative"), "{v}");
        assert!(r.shared.snapshot().suggested_cuts.is_empty());

        // The timeline ends at 40 s.
        let v = r
            .ok(
                "/v1/propose_cuts",
                json!({ "ranges": [{ "start": "38s", "end": "50s" }], "reason": "x" }),
            )
            .await;
        let notes = v["data"]["notes"].to_string();
        assert!(notes.contains("past the end"), "{notes}");
    }

    #[tokio::test]
    async fn u11_asset_relative_ranges_past_the_asset_end_are_clamped() {
        let r = rig();
        // a5 is 60 s long.
        let v = r
            .ok(
                "/v1/propose_cuts",
                json!({ "ranges": [{ "start": "50s", "end": "90s", "asset": "a5" }], "reason": "x" }),
            )
            .await;
        let notes = v["data"]["notes"].to_string();
        assert!(
            notes.contains("clipped to the end of the recording"),
            "{notes}"
        );
        let p = r.shared.snapshot();
        assert_eq!(
            p.suggested_cuts[0].source.range,
            Range::new(secs(50), secs(60))
        );
        let (s, v) = r
            .post(
                "/v1/propose_cuts",
                json!({ "ranges": [{ "start": "70s", "end": "90s", "asset": "a5" }], "reason": "x" }),
            )
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        assert!(
            v.to_string().contains("starts past the end of asset a5"),
            "{v}"
        );
    }

    #[tokio::test]
    async fn u12_end_group_with_an_unknown_id_is_not_found_and_keeps_the_open_group() {
        let r = rig();
        let v = r.ok("/v1/groups/begin", json!({ "label": "A" })).await;
        let open = v["data"]["group_id"].as_str().unwrap().to_string();
        let (s, v) = r
            .post("/v1/groups/end", json!({ "group_id": "g999" }))
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
        assert!(v.to_string().contains(&open), "{v}");
        assert!(r.shared.agent_group_open());
        let v = r.ok("/v1/groups/end", json!({ "group_id": open })).await;
        assert_eq!(v["data"]["closed"], true);
    }

    #[test]
    fn u27_u28_gain_parsing_quantizes_and_names_ranges() {
        assert_eq!(parse_gain("-0.0001db").unwrap(), 1.0);
        assert_eq!(parse_gain("0.0002db").unwrap(), 1.0);
        assert_eq!(parse_gain("12.04db").unwrap(), 4.0);
        assert!(parse_gain("12.05db").unwrap() > 4.0);
        let e = parse_gain("-1").unwrap_err().to_string();
        assert!(e.contains("must not be negative"), "{e}");
    }

    #[tokio::test]
    async fn episode_endpoint_sets_merges_clears_and_is_an_agent_edit() {
        // A temp series library: never the user's real one.
        let lib = tempfile::tempdir().unwrap();
        let mut list = vodsmith_media::series::SeriesList::load_from(lib.path()).unwrap();
        list.add(vodsmith_core::series::Series {
            id: "zz_test_series".into(),
            name: "Test Series".into(),
            title_pattern: Some("{series} #{ep}".into()),
            ..Default::default()
        })
        .unwrap();
        let mut r = rig();
        r.app = crate::server::router_with_library(
            r.shared.clone(),
            "t0ken".into(),
            lib.path().to_path_buf(),
        );
        let get = || async {
            let req = Request::builder()
                .uri("/v1/episode")
                .header("host", "127.0.0.1:1")
                .header("authorization", "Bearer t0ken")
                .body(Body::empty())
                .unwrap();
            let resp = r.app.clone().oneshot(req).await.unwrap();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };
        assert_eq!(get().await["data"]["series"], Value::Null);

        r.ok(
            "/v1/episode",
            json!({ "series": "zz_test_series", "episode": 3, "subtitle": "Hi" }),
        )
        .await;
        let p = r.shared.snapshot();
        assert_eq!(p.metadata.series.as_deref(), Some("zz_test_series"));
        assert_eq!(p.metadata.episode, Some(3));
        assert_eq!(
            r.shared
                .read(|s| s.stack().entries().last().unwrap().author),
            Author::Agent
        );

        // Omitted fields are kept.
        r.ok("/v1/episode", json!({ "episode": 4 })).await;
        let d = get().await["data"].clone();
        assert_eq!(d["series"], "zz_test_series");
        assert_eq!(d["episode"], 4);
        assert_eq!(d["subtitle"], "Hi");
        assert_eq!(d["render_file_name"], "zz_test_series-04.mp4");
        assert_eq!(d["series_name"], "Test Series");
        assert_eq!(d["title"], "Test Series #4");

        // Empty string / 0 clear; bad values are refused.
        r.ok(
            "/v1/episode",
            json!({ "series": "", "episode": 0, "subtitle": "" }),
        )
        .await;
        assert_eq!(get().await["data"]["episode"], Value::Null);
        let (s, v) = r.post("/v1/episode", json!({ "series": "Bad Id" })).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
        let (s, _) = r.post("/v1/episode", json!({ "bogus": 1 })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn r14_negative_zero_gain_is_plain_zero() {
        let g = parse_gain("-0").unwrap();
        assert_eq!(g, 0.0);
        assert!(g.is_sign_positive());
    }
}
