//! The CLI's way in: endpoints a command-line client needs on top of
//! the agent tools, and [`ApiClient`], which runs the same calls either
//! against the running app over HTTP or in process.
//!
//! - `GET /v1/project`: the whole project plus undo depths and its path, so
//!   `status` and `timeline` print identically in both modes and edit
//!   arguments (`90s`, `5400f`) are parsed at the project's frame rate.
//! - `POST /v1/edit`: one `EditCommand` as the given author (default: the
//!   agent, as its own undo group).
//! - `POST /v1/undo`, `POST /v1/redo`: step the journal as the given author.
//!
//! The author is self-declared, as `--agent` is in direct mode: the token
//! grants the same power either way.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, StatusCode};
use axum::response::Response;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, Project};
use vodsmith_media::relink::{Verdict, refusal_message, verify};

use crate::read;
use crate::remote::Remote;
use crate::server::{ApiError, AppState, OpResult, Reply, envelope_op, respond_op};
use crate::shared::SharedSession;
use crate::write::{WriteResult, handle, written};

/// `GET /v1/project`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectView {
    /// The project directory.
    pub path: String,
    pub project: Project,
    pub undo_depth: usize,
    pub redo_depth: usize,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EditParams {
    pub command: EditCommand,
    /// Default: the agent.
    #[serde(default)]
    pub author: Option<Author>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
    /// Apply a `RelinkAsset` (also inside a `Batch`) even when its file is not
    /// the asset's recording. Only when the user said so.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub force: bool,
}

/// Refuses a `RelinkAsset` in `cmd` whose file is not the asset's recording.
/// The core does no file I/O, so the check lives here. Commands
/// naming an unknown asset are left to fail in the core as usual.
fn check_relinks(project: &Project, cmd: &EditCommand) -> Result<(), ApiError> {
    match cmd {
        EditCommand::Batch { commands } => {
            commands.iter().try_for_each(|c| check_relinks(project, c))
        }
        EditCommand::RelinkAsset { asset, path } => {
            let Some(a) = project.asset(*asset) else {
                return Ok(());
            };
            match verify(a, path).map_err(|e| ApiError::BadRequest(e.to_string()))? {
                Verdict::Same { .. } => Ok(()),
                Verdict::Different(why) | Verdict::Unverified(why) => {
                    Err(ApiError::MediaMismatch(format!(
                        "{}; send `\"force\": true` to relink anyway",
                        refusal_message(a, path, &why)
                    )))
                }
            }
        }
        _ => Ok(()),
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StepParams {
    #[serde(default)]
    pub author: Option<Author>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

pub(crate) async fn project_op(st: AppState) -> OpResult<ProjectView> {
    let shared = st.shared.clone();
    let view = tokio::task::spawn_blocking(move || {
        shared.read(|s| ProjectView {
            path: s.paths().root().display().to_string(),
            project: s.project().clone(),
            undo_depth: s.stack().undo_steps(),
            redo_depth: s.stack().redo_steps(),
        })
    })
    .await
    .map_err(|e| ApiError::Internal(format!("project task failed: {e}")))?;
    Ok(Reply {
        revision: view.project.revision,
        data: view,
    })
}

pub(crate) async fn edit_op(st: AppState, q: EditParams) -> OpResult<WriteResult> {
    let shared = st.shared.clone();
    let done = tokio::task::spawn_blocking(move || {
        if !q.force {
            check_relinks(&shared.snapshot(), &q.command)?;
        }
        let out = match q.author.unwrap_or(Author::Agent) {
            Author::Agent => shared.execute_as_agent(q.command, q.expected_revision),
            Author::User => shared.execute(q.command, Author::User, None, q.expected_revision),
        };
        out.map(written).map_err(ApiError::Session)
    })
    .await;
    done.unwrap_or_else(|e| Err(ApiError::Internal(format!("edit task failed: {e}"))))
}

async fn step_op(st: AppState, q: StepParams, undo: bool) -> OpResult<Option<WriteResult>> {
    let shared = st.shared.clone();
    let done = tokio::task::spawn_blocking(move || {
        let author = q.author.unwrap_or(Author::Agent);
        let out = if undo {
            shared.undo(author, q.expected_revision)
        } else {
            shared.redo(author, q.expected_revision)
        };
        match out {
            Ok(Some(o)) => {
                let r = written(o);
                Ok(Reply {
                    revision: r.revision,
                    data: Some(r.data),
                })
            }
            Ok(None) => Ok(Reply {
                revision: shared.revision(),
                data: None,
            }),
            Err(e) => Err(ApiError::Session(e)),
        }
    })
    .await;
    done.unwrap_or_else(|e| Err(ApiError::Internal(format!("undo task failed: {e}"))))
}

pub(crate) async fn undo_op(st: AppState, q: StepParams) -> OpResult<Option<WriteResult>> {
    step_op(st, q, true).await
}

pub(crate) async fn redo_op(st: AppState, q: StepParams) -> OpResult<Option<WriteResult>> {
    step_op(st, q, false).await
}

pub(crate) async fn project(State(st): State<AppState>) -> Response {
    respond_op(&st, project_op(st.clone()).await)
}

pub(crate) async fn edit(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, edit_op).await
}

pub(crate) async fn undo(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, undo_op).await
}

pub(crate) async fn redo(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, redo_op).await
}

// ------------------------------------------------------------------ client

/// What a call failed with: the API's error code and message, or
/// `app_unreachable` if the running app did not answer.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{message}")]
pub struct ApiFault {
    pub status: u16,
    pub code: String,
    pub message: String,
}

/// An answer: the project revision it describes and the data or the fault.
#[derive(Clone, Debug)]
pub struct ApiAnswer {
    pub revision: u64,
    pub data: Result<Value, ApiFault>,
}

impl ApiAnswer {
    fn from_envelope(status: StatusCode, body: Value) -> ApiAnswer {
        let revision = body["revision"].as_u64().unwrap_or(0);
        let data = if status.is_success() && body.get("data").is_some() {
            Ok(body["data"].clone())
        } else {
            Err(ApiFault {
                status: status.as_u16(),
                code: body["error"]["code"]
                    .as_str()
                    .unwrap_or("error")
                    .to_string(),
                message: body["error"]["message"]
                    .as_str()
                    .unwrap_or("the request failed")
                    .to_string(),
            })
        };
        ApiAnswer { revision, data }
    }

    /// The typed data with the revision, or the fault.
    pub fn into_typed<T: DeserializeOwned>(self) -> Result<(u64, T), ApiFault> {
        let v = self.data?;
        let t = serde_json::from_value(v).map_err(|e| ApiFault {
            status: 502,
            code: "bad_answer".into(),
            message: format!("unexpected answer shape: {e}"),
        })?;
        Ok((self.revision, t))
    }
}

/// The API as a function call: against the running app over HTTP, or in
/// process on a session this process owns (the same operations the HTTP
/// handlers run, so both give the same answers).
pub struct ApiClient(Target);

enum Target {
    Local(Box<AppState>),
    Remote(Remote),
}

impl ApiClient {
    pub fn local(shared: SharedSession) -> ApiClient {
        ApiClient::local_with(shared, None)
    }

    /// [`local`](Self::local) that can also render shorts: the
    /// render runs in this process, on a job queue of its own.
    pub fn local_with(
        shared: SharedSession,
        short_render: Option<crate::shorts::ShortRenderHook>,
    ) -> ApiClient {
        // The token is never checked in process.
        let mut st = AppState::new(shared, String::new(), None);
        st.short_render = short_render;
        ApiClient(Target::Local(Box::new(st)))
    }

    pub fn remote(port: u16, token: String) -> ApiClient {
        ApiClient(Target::Remote(Remote::new(port, token)))
    }

    /// `GET path` with `params` as the query.
    pub async fn get(&self, path: &str, params: &impl Serialize) -> ApiAnswer {
        self.call(Method::GET, path, params).await
    }

    /// `POST path` with `params` as the JSON body.
    pub async fn post(&self, path: &str, params: &impl Serialize) -> ApiAnswer {
        self.call(Method::POST, path, params).await
    }

    /// Like [`post`](Self::post) for requests that hold the answer until
    /// background jobs finish (no 60 s limit on the wait).
    pub async fn post_waiting(&self, path: &str, params: &impl Serialize) -> ApiAnswer {
        self.call_for(Method::POST, path, params, crate::remote::LONG_TIMEOUT)
            .await
    }

    async fn call(&self, method: Method, path: &str, params: &impl Serialize) -> ApiAnswer {
        self.call_for(method, path, params, crate::remote::TIMEOUT)
            .await
    }

    async fn call_for(
        &self,
        method: Method,
        path: &str,
        params: &impl Serialize,
        timeout: std::time::Duration,
    ) -> ApiAnswer {
        let (status, body) = match &self.0 {
            Target::Remote(r) => match r.call_for(method, path, params, timeout).await {
                Ok(v) => v,
                Err(e) => (
                    StatusCode::BAD_GATEWAY,
                    json!({ "error": { "code": "app_unreachable", "message": e } }),
                ),
            },
            Target::Local(st) => {
                let params = serde_json::to_value(params).unwrap_or(Value::Null);
                local_call(st, &method, path, params).await
            }
        };
        ApiAnswer::from_envelope(status, body)
    }
}

fn parse<P: DeserializeOwned>(params: Value) -> Result<P, ApiError> {
    // GET with no parameters serializes `()` as null.
    let params = if params.is_null() { json!({}) } else { params };
    serde_json::from_value(params).map_err(|e| ApiError::BadRequest(format!("bad parameters: {e}")))
}

async fn local_call(
    st: &AppState,
    method: &Method,
    path: &str,
    params: Value,
) -> (StatusCode, Value) {
    macro_rules! run {
        ($op:expr) => {
            match parse(params) {
                Ok(q) => envelope_op(st, $op(st.clone(), q).await),
                Err(e) => envelope_op::<()>(st, Err(e)),
            }
        };
    }
    match (method, path) {
        (&Method::GET, "/v1/status") => envelope_op(st, read::status_op(st.clone()).await),
        (&Method::GET, "/v1/project") => envelope_op(st, project_op(st.clone()).await),
        (&Method::GET, "/v1/media/status") => {
            envelope_op(st, crate::relink::media_status_op(st.clone()).await)
        }
        (&Method::GET, "/v1/jobs") => envelope_op(st, crate::jobs::jobs_op(st.clone()).await),
        (&Method::POST, "/v1/jobs/cancel") => run!(crate::jobs::cancel_op),
        (&Method::POST, "/v1/jobs/retry") => run!(crate::jobs::retry_op),
        (&Method::GET, "/v1/timeline") => run!(read::timeline_op),
        (&Method::GET, "/v1/transcript") => run!(read::transcript_op),
        (&Method::GET, "/v1/events") => run!(read::events_op),
        (&Method::GET, "/v1/suggested_cuts") => run!(read::suggested_cuts_op),
        (&Method::GET, "/v1/find") => run!(read::find_op),
        (&Method::POST, "/v1/frame") => run!(crate::thumbnail::frame_op),
        (&Method::POST, "/v1/thumbnail/make") => run!(crate::thumbnail::make_op),
        (&Method::POST, "/v1/thumbnail/render") => run!(crate::thumbtemplate::render_op),
        (&Method::GET, "/v1/thumbnail/layout") => {
            envelope_op(st, crate::thumbtemplate::layout_op(st.clone()).await)
        }
        (&Method::POST, "/v1/trim_ends") => run!(crate::trim_ends::trim_ends_op),
        (&Method::POST, "/v1/track_roles") => run!(crate::track_roles::track_roles_op),
        (&Method::POST, "/v1/gain_preset") => run!(crate::gain_preset::gain_preset_op),
        (&Method::POST, "/v1/credit_roll") => run!(crate::credit_roll::credit_roll_op),
        (&Method::GET, "/v1/credit_roll") => envelope_op(
            st,
            crate::credit_roll::credit_roll_status_op(st.clone()).await,
        ),
        (&Method::GET, "/v1/render_queue") => {
            envelope_op(st, crate::render_queue::list_op(st.clone()).await)
        }
        (&Method::POST, "/v1/render_queue") => run!(crate::render_queue::add_op),
        (&Method::GET, "/v1/outros") => {
            envelope_op(st, crate::credit_roll::list_outros_op(st.clone()).await)
        }
        (&Method::POST, "/v1/set_speed") => run!(crate::speed::set_speed_op),
        (&Method::POST, "/v1/set_audio_cut") => run!(crate::jlcut::set_audio_cut_op),
        (&Method::POST, "/v1/add_overlay") => run!(crate::overlay::add_overlay_op),
        (&Method::POST, "/v1/edit_overlay") => run!(crate::overlay::edit_overlay_op),
        (&Method::GET, "/v1/shorts") => envelope_op(st, crate::shorts::list_op(st.clone()).await),
        (&Method::POST, "/v1/add_short") => run!(crate::shorts::add_short_op),
        (&Method::POST, "/v1/edit_short") => run!(crate::shorts::edit_short_op),
        (&Method::POST, "/v1/set_crop_keys") => run!(crate::shorts::set_crop_keys_op),
        (&Method::POST, "/v1/remove_short") => run!(crate::shorts::remove_short_op),
        (&Method::POST, "/v1/render_short") => run!(crate::shorts::render_short_op),
        (&Method::POST, "/v1/suggest_shorts") => run!(crate::shorts::suggest_shorts_op),
        (&Method::POST, "/v1/accept_short_suggestions") => {
            run!(crate::shorts::accept_short_suggestions_op)
        }
        (&Method::POST, "/v1/reject_short_suggestions") => {
            run!(crate::shorts::reject_short_suggestions_op)
        }
        (&Method::POST, "/v1/punch_in") => run!(crate::zoom::punch_in_op),
        (&Method::POST, "/v1/suggest_punch_ins") => run!(crate::zoom::suggest_punch_ins_op),
        (&Method::POST, "/v1/accept_punch_in_suggestions") => {
            run!(crate::zoom::accept_punch_in_suggestions_op)
        }
        (&Method::POST, "/v1/reject_punch_in_suggestions") => {
            run!(crate::zoom::reject_punch_in_suggestions_op)
        }
        (&Method::POST, "/v1/edit") => run!(edit_op),
        (&Method::POST, "/v1/undo") => run!(undo_op),
        (&Method::POST, "/v1/redo") => run!(redo_op),
        _ => envelope_op::<()>(
            st,
            Err(ApiError::BadRequest(format!(
                "{method} {path} is not available without the running app"
            ))),
        ),
    }
}
