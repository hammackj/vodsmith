//! Punch-in zooms over the API: `punch_in`, and
//! suggestions from the highlight scorer that the user accepts.
//!
//! - `POST /v1/punch_in`, `suggest_punch_ins`, `accept_punch_in_suggestions`
//!   and `reject_punch_in_suggestions`, with the MCP tools of the same names.
//! - The zoom itself is an ordinary `zoom` effect (`add_effect`,
//!   `set_effect_keys` and the rest of the generic effect tools work on it:
//!   `zoom_scale`, `zoom_cx` and `zoom_cy` are its parameters); `punch_in` is
//!   the one-call shortcut that adds the eased keys of a punch-in, creating
//!   the clip's zoom if it has none.
//! - Suggestions are held in memory by the [`SharedSession`] like the Shorts
//!   suggestions (`z1`, ...): `suggest` replaces the list, `accept` turns
//!   them into punch-ins (one undo step) and forgets them, `reject` just
//!   forgets them. The editor reads the same list with
//!   [`SharedSession::punch_in_suggestions`] and accepts through
//!   [`accept_command`].

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ClipId, Project};
use vodsmith_core::time::Ns;
use vodsmith_core::zoom;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::highlights::{PunchInParams, suggest_punch_ins as score_punch_ins};

use crate::read::parse_ns;
use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::shared::SharedSession;
use crate::thumbnail::AuthorParam;
use crate::write::{WriteResult, handle, write_op, written};

/// Most suggestions one call may ask for.
pub const MAX_PUNCH_INS: usize = 20;

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

/// A proposed punch-in, as the session holds it.
#[derive(Clone, Debug, PartialEq)]
pub struct PunchInSuggestionItem {
    /// `z1`, numbered for the life of the session.
    pub id: String,
    /// Timeline time the zoom starts.
    pub at: Ns,
    pub len: Ns,
    pub score: f32,
    pub reason: String,
    /// The project revision it was made for.
    pub revision: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PunchInSuggestionView {
    pub id: String,
    pub at: String,
    pub at_ns: i64,
    pub duration: String,
    pub duration_ns: i64,
    pub score: f32,
    pub reason: String,
    /// The clip it would go on now, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clip: Option<String>,
    /// The timeline changed since it was made; it may no longer fit.
    pub stale: bool,
}

pub fn suggestion_view(
    s: &PunchInSuggestionItem,
    p: &Project,
    revision: u64,
) -> PunchInSuggestionView {
    PunchInSuggestionView {
        id: s.id.clone(),
        at: s.at.to_clock(),
        at_ns: s.at.0,
        duration: s.len.to_clock(),
        duration_ns: s.len.0,
        score: s.score,
        reason: s.reason.clone(),
        clip: zoom::clip_at(p, s.at).map(|c| c.to_string()),
        stale: s.revision != revision,
    }
}

/// The command that turns a suggestion into a punch-in on the clip under
/// its peak (the default scale, around the middle of the frame). Fails when
/// no video clip is there any more.
pub fn accept_command(p: &Project, s: &PunchInSuggestionItem) -> Result<EditCommand, String> {
    zoom::punch_in_command(p, None, s.at, Some(s.len), None, None)
}

// ------------------------------------------------------------- punch_in

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PunchInRequest {
    /// Timeline time the zoom starts: `1:02:03.5`, `90s`, `5400f`.
    pub at: String,
    /// The clip to zoom (`c12`). Default: the video clip under `at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<String>,
    /// How long it lasts, ease in and out included (default 3 s, at least
    /// 0.1 s). Shortened, with a note, to end with the clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    /// The zoom factor, above 1 and at most 4 (default 1.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    /// The point to look at, a fraction of the frame width, `0.0` left to
    /// `1.0` right (default 0.5). The window stops at the frame's edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cx: Option<f64>,
    /// The point to look at, a fraction of the frame height, `0.0` top to
    /// `1.0` bottom (default 0.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cy: Option<f64>,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// Builds the `PunchIn` of a request.
pub fn build_punch_in(p: &Project, q: &PunchInRequest) -> Result<EditCommand, ApiError> {
    let at = parse_ns(p, "at", &q.at)?;
    let clip: Option<ClipId> = q
        .clip
        .as_deref()
        .map(|c| c.parse().map_err(|e| bad(format!("`clip`: {e}"))))
        .transpose()?;
    let duration = q
        .duration
        .as_deref()
        .map(|d| parse_ns(p, "duration", d))
        .transpose()?;
    let centre = match (q.cx, q.cy) {
        (None, None) => None,
        (x, y) => Some((x.unwrap_or(0.5), y.unwrap_or(0.5))),
    };
    zoom::punch_in_command(p, clip, at, duration, q.scale, centre).map_err(bad)
}

pub(crate) async fn punch_in_op(st: AppState, q: PunchInRequest) -> OpResult<WriteResult> {
    let author = q.author.unwrap_or_default();
    if Author::from(author) == Author::User {
        let shared = st.shared.clone();
        let expected = q.expected_revision;
        let done = tokio::task::spawn_blocking(move || {
            let cmd = build_punch_in(&shared.snapshot(), &q)?;
            shared
                .execute(cmd, Author::User, None, expected)
                .map(written)
                .map_err(ApiError::Session)
        })
        .await
        .unwrap_or_else(|e| Err(ApiError::Internal(format!("edit task failed: {e}"))))?;
        return Ok(done);
    }
    write_op(&st, q.expected_revision, move |p| build_punch_in(p, &q)).await
}

// ------------------------------------------------------------ suggestions

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuggestPunchInsParams {
    /// How many to propose at most (default 6, at most 20).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
    /// How long each lasts, e.g. `3s` (default 3 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SuggestPunchInsResult {
    /// Best first. They replace the earlier suggestions.
    pub suggestions: Vec<PunchInSuggestionView>,
    /// Which signals were missing, and why there may be none.
    pub warnings: Vec<String>,
}

fn score(
    p: &Project,
    db: &CacheDb,
    params: &PunchInParams,
) -> Result<
    (
        Vec<vodsmith_media::highlights::PunchInSuggestion>,
        Vec<String>,
    ),
    ApiError,
> {
    let mut warnings = Vec::new();
    let inputs = crate::shorts::gather(p, db, &[], &mut warnings)?;
    if inputs.events.is_none() && inputs.speech.is_none() {
        warnings.push(
            "nothing to score: attach a game log and analyze it, or transcribe the recordings"
                .into(),
        );
    }
    let found = score_punch_ins(&inputs, params);
    if found.is_empty() && (inputs.events.is_some() || inputs.speech.is_some()) {
        warnings.push("no moment stood out enough for a punch-in".into());
    }
    Ok((found, warnings))
}

/// What [`suggest`] stored.
#[derive(Clone, Debug)]
pub struct Suggested {
    pub suggestions: Vec<PunchInSuggestionItem>,
    pub warnings: Vec<String>,
}

/// `suggest_punch_ins` for the editor: blocking, with the default settings.
/// Replaces the open suggestions of `shared`, like the API call does.
pub fn suggest(shared: &SharedSession, db: &CacheDb) -> Result<Suggested, ApiError> {
    let snap = shared.snapshot();
    let revision = snap.revision;
    let (found, warnings) = score(&snap, db, &PunchInParams::default())?;
    Ok(Suggested {
        suggestions: shared.replace_punch_in_suggestions(found, revision),
        warnings,
    })
}

pub(crate) async fn suggest_punch_ins_op(
    st: AppState,
    q: SuggestPunchInsParams,
) -> OpResult<SuggestPunchInsResult> {
    let snap = st.shared.snapshot();
    let revision = snap.revision;
    let mut params = PunchInParams::default();
    if let Some(d) = q.duration.as_deref() {
        let d = parse_ns(&snap, "duration", d)?;
        if d < zoom::PUNCH_MIN {
            return Err(bad("`duration` must be at least 0.1 s"));
        }
        params.len = d;
    }
    let count = q.count.unwrap_or(params.max_count);
    if !(1..=MAX_PUNCH_INS).contains(&count) {
        return Err(bad(format!("`count` must be 1 to {MAX_PUNCH_INS}")));
    }
    params.max_count = count;
    let cache = st.cache.clone();
    let shot = snap.clone();
    let (found, warnings) = tokio::task::spawn_blocking(move || {
        let db = cache
            .ok_or_else(|| ApiError::Internal("the analysis cache is unavailable".to_string()))?;
        score(&shot, &db, &params)
    })
    .await
    .unwrap_or_else(|e| Err(ApiError::Internal(format!("suggest task failed: {e}"))))?;
    let stored = st.shared.replace_punch_in_suggestions(found, revision);
    Ok(Reply {
        revision,
        data: SuggestPunchInsResult {
            suggestions: stored
                .iter()
                .map(|s| suggestion_view(s, &snap, revision))
                .collect(),
            warnings,
        },
    })
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AcceptPunchInsParams {
    /// Suggestion ids (`z1`) from `suggest_punch_ins`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    /// Accept every suggestion.
    #[serde(default)]
    pub all: bool,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AcceptPunchInsResult {
    /// The suggestions that became punch-ins.
    pub accepted: Vec<String>,
    pub edit: WriteResult,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectPunchInsParams {
    /// Suggestion ids (`z1`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    /// Reject every suggestion.
    #[serde(default)]
    pub all: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RejectPunchInsResult {
    pub rejected: Vec<String>,
}

fn pick(
    shared: &SharedSession,
    ids: &[String],
    all: bool,
) -> Result<Vec<PunchInSuggestionItem>, ApiError> {
    let have = shared.punch_in_suggestions();
    if all {
        if !ids.is_empty() {
            return Err(bad("give `ids` or `all`, not both"));
        }
        if have.is_empty() {
            return Err(bad(
                "there are no suggestions; call `suggest_punch_ins` first",
            ));
        }
        return Ok(have);
    }
    if ids.is_empty() {
        return Err(bad("give `ids` (like `z1`) or `all`"));
    }
    ids.iter()
        .map(|id| {
            have.iter()
                .find(|s| s.id.eq_ignore_ascii_case(id.trim()))
                .cloned()
                .ok_or_else(|| {
                    ApiError::NotFound(format!(
                        "no punch-in suggestion {id}; the suggestions are {}",
                        if have.is_empty() {
                            "gone (call `suggest_punch_ins` again)".to_string()
                        } else {
                            have.iter()
                                .map(|s| s.id.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        }
                    ))
                })
        })
        .collect()
}

pub(crate) async fn accept_punch_in_suggestions_op(
    st: AppState,
    q: AcceptPunchInsParams,
) -> OpResult<AcceptPunchInsResult> {
    let picked = pick(&st.shared, &q.ids, q.all)?;
    let shared = st.shared.clone();
    let author = q.author.unwrap_or_default();
    let expected = q.expected_revision;
    let items = picked.clone();
    let out = tokio::task::spawn_blocking(move || {
        let p = shared.snapshot();
        // Later suggestions see the project as the earlier ones left it, so
        // build the batch against a scratch copy.
        let mut scratch = (*p).clone();
        let mut commands = Vec::new();
        for s in &items {
            let cmd = accept_command(&scratch, s).map_err(|m| bad(format!("{}: {m}", s.id)))?;
            vodsmith_core::edit::Executor::execute(&mut scratch, cmd.clone(), Author::User)
                .map_err(|e| bad(format!("{}: {e}", s.id)))?;
            commands.push(cmd);
        }
        let cmd = match commands.len() {
            1 => commands.remove(0),
            _ => EditCommand::Batch { commands },
        };
        match Author::from(author) {
            Author::Agent => shared.execute_as_agent(cmd, expected),
            Author::User => shared.execute(cmd, Author::User, None, expected),
        }
        .map_err(ApiError::Session)
    })
    .await
    .unwrap_or_else(|e| Err(ApiError::Internal(format!("edit task failed: {e}"))))?;
    let accepted: Vec<String> = picked.iter().map(|s| s.id.clone()).collect();
    st.shared.discard_punch_in_suggestions(&accepted);
    let reply = written(out);
    Ok(Reply {
        revision: reply.revision,
        data: AcceptPunchInsResult {
            accepted,
            edit: reply.data,
        },
    })
}

pub(crate) async fn reject_punch_in_suggestions_op(
    st: AppState,
    q: RejectPunchInsParams,
) -> OpResult<RejectPunchInsResult> {
    let picked = pick(&st.shared, &q.ids, q.all)?;
    let rejected: Vec<String> = picked.into_iter().map(|s| s.id).collect();
    st.shared.discard_punch_in_suggestions(&rejected);
    Ok(Reply {
        revision: st.shared.revision(),
        data: RejectPunchInsResult { rejected },
    })
}

macro_rules! endpoint {
    ($name:ident, $op:ident) => {
        pub(crate) async fn $name(State(st): State<AppState>, body: Bytes) -> Response {
            handle(st, body, $op).await
        }
    };
}

endpoint!(punch_in, punch_in_op);
endpoint!(suggest_punch_ins, suggest_punch_ins_op);
endpoint!(accept_punch_in_suggestions, accept_punch_in_suggestions_op);
endpoint!(reject_punch_in_suggestions, reject_punch_in_suggestions_op);

#[cfg(test)]
mod tests {
    use crate::shorts::tests::{call, rig_with_signals};
    use axum::http::StatusCode;
    use serde_json::json;
    use vodsmith_core::effect::{EffectKind, EffectParam};
    use vodsmith_core::zoom::{PUNCH_LEN, PUNCH_SCALE};

    #[tokio::test]
    async fn punch_in_adds_a_zoom_as_one_agent_step_and_undoes() {
        let (_tmp, shared, app) = rig_with_signals();
        let (s, v) = call(
            &app,
            "POST",
            "/v1/punch_in",
            json!({ "at": "10s", "cx": 0.25, "cy": 0.75 }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let p = shared.snapshot();
        assert_eq!(p.effects.len(), 1);
        let z = &p.effects[0];
        assert_eq!(z.kind(), EffectKind::Zoom);
        let keys = z.keys_of(EffectParam::ZoomScale).unwrap();
        assert_eq!(keys.len(), 4);
        assert_eq!(keys[1].value, PUNCH_SCALE);
        assert_eq!(keys[3].at - keys[0].at, PUNCH_LEN);
        assert_eq!(z.keys_of(EffectParam::ZoomX).unwrap()[0].value, 0.25);
        assert_eq!(z.keys_of(EffectParam::ZoomY).unwrap()[0].value, 0.75);
        // It is the agent's.
        let (s, v) = call(&app, "POST", "/v1/undo", json!({})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(shared.snapshot().effects.is_empty());
    }

    #[tokio::test]
    async fn bad_punch_ins_change_nothing() {
        let (_tmp, shared, app) = rig_with_signals();
        let rev = shared.revision();
        for body in [
            json!({ "at": "10s", "scale": 1.0 }),
            json!({ "at": "10s", "scale": 9.0 }),
            json!({ "at": "10s", "cx": 2.0 }),
            json!({ "at": "500s" }),
            json!({ "at": "10s", "clip": "c999" }),
            json!({ "at": "10s", "duration": "0.01s" }),
            json!({ "at": "nope" }),
            json!({}),
        ] {
            let (s, v) = call(&app, "POST", "/v1/punch_in", body.clone()).await;
            // 400 for a request that makes no command, 422 for one the
            // edit refuses.
            assert!(
                s == StatusCode::BAD_REQUEST || s == StatusCode::UNPROCESSABLE_ENTITY,
                "{body}: {s} {v}"
            );
        }
        assert_eq!(shared.revision(), rev);
        assert!(shared.snapshot().effects.is_empty());
    }

    #[tokio::test]
    async fn suggestions_come_from_the_scorer_and_are_accepted_in_one_step() {
        let (_tmp, shared, app) = rig_with_signals();
        let (s, v) = call(&app, "POST", "/v1/suggest_punch_ins", json!({})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let items = v["data"]["suggestions"].as_array().unwrap();
        // The death (40 s) and the loot (42 s) are 2 s apart: one punch-in
        // (the gap keeps them apart); laughter at 40 s is the same moment.
        assert_eq!(items.len(), 1, "{v}");
        assert_eq!(items[0]["id"], "z1");
        assert_eq!(items[0]["at_ns"], 39_000_000_000i64);
        assert_eq!(items[0]["duration_ns"], 3_000_000_000i64);
        assert!(items[0]["reason"].as_str().unwrap().contains("death"));
        assert_eq!(items[0]["clip"], "c10");
        // Asking again replaces the list and never reuses an id.
        let (_, v) = call(&app, "POST", "/v1/suggest_punch_ins", json!({})).await;
        assert_eq!(v["data"]["suggestions"][0]["id"], "z2");
        assert_eq!(shared.punch_in_suggestions().len(), 1);
        // Accepting is one undo step and forgets the suggestion.
        let undo_before = shared.snapshot().effects.len();
        let (s, v) = call(
            &app,
            "POST",
            "/v1/accept_punch_in_suggestions",
            json!({ "ids": ["z2"] }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(undo_before, 0);
        let p = shared.snapshot();
        assert_eq!(p.effects.len(), 1);
        let keys = p.effects[0].keys_of(EffectParam::ZoomScale).unwrap();
        assert_eq!(keys[0].at.0, 39_000_000_000);
        assert!(shared.punch_in_suggestions().is_empty());
        let (s, _) = call(&app, "POST", "/v1/undo", json!({})).await;
        assert_eq!(s, StatusCode::OK);
        assert!(shared.snapshot().effects.is_empty());
    }

    #[tokio::test]
    async fn reject_forgets_and_unknown_ids_are_refused() {
        let (_tmp, shared, app) = rig_with_signals();
        let (_, _) = call(&app, "POST", "/v1/suggest_punch_ins", json!({})).await;
        let (s, _) = call(
            &app,
            "POST",
            "/v1/reject_punch_in_suggestions",
            json!({ "ids": ["z99"] }),
        )
        .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
        let (s, v) = call(
            &app,
            "POST",
            "/v1/reject_punch_in_suggestions",
            json!({ "all": true }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(shared.punch_in_suggestions().is_empty());
        let (s, _) = call(
            &app,
            "POST",
            "/v1/accept_punch_in_suggestions",
            json!({ "all": true }),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        assert!(shared.snapshot().effects.is_empty());
    }
}
