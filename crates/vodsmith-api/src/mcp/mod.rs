//! The MCP server: every read and write operation as a
//! tool with the names from the brief.
//!
//! The tools call the same operation functions as the HTTP handlers
//! (`read.rs`, `write.rs`), so there is no HTTP round trip when the server
//! lives inside the app (Streamable HTTP at `/mcp`, behind the same bearer
//! token and Host check as `/v1`).
//!
//! The tools are grouped by subject, each group in its own submodule with
//! its own router (`timeline`, `media`, `effects`, `shorts`, `thumbnails`,
//! `episode`, `library`); `VodsmithMcp::tool_router` combines them. The
//! transports are in `transport`.
//!
//! `vodsmith mcp` runs the same tools over stdio ([`McpServer::serve_stdio`]).
//! It either proxies each call to the running app's HTTP API (lock file and
//! token, decision Q13) or, with no app running, owns the project through its
//! own [`SharedSession`](crate::shared::SharedSession).
//!
//! Tool results are the API envelope as JSON text: `{ "revision": n, "data":
//! ... }`, or `{ "revision": n, "error": { code, message } }` with the MCP
//! `isError` flag set, so the agent sees the reason and can adjust.

use std::future::Future;
use std::sync::Arc;

use axum::http::{Method, StatusCode};
use rmcp::handler::server::common::FromContextPart;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::{ServerHandler, tool_handler};
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::library::run_library;
use crate::remote::Remote;
use crate::server::{ApiError, AppState, OpResult, envelope, envelope_op};

mod effects;
mod episode;
mod library;
mod media;
mod params;
mod shorts;
mod thumbnails;
mod timeline;
mod transport;

pub use params::{AddRecordingsArgs, OpenInEditorParams, SetDefaultPresetParams, TranscribeArgs};
pub(crate) use transport::http_service;
pub use transport::{McpError, McpServer};

/// A tool's answer: the envelope as text, `isError` unless it succeeded.
fn tool_result(status: StatusCode, body: serde_json::Value) -> CallToolResult {
    let text = body.to_string();
    if status.is_success() {
        CallToolResult::success(vec![ContentBlock::text(text)])
    } else {
        CallToolResult::error(vec![ContentBlock::text(text)])
    }
}

/// Where the tools run.
enum Backend {
    /// In process: the operation functions on the shared session.
    Local(AppState),
    /// Another process (the running app) over its HTTP API.
    Remote(Remote),
}

impl Drop for Backend {
    fn drop(&mut self) {
        // The agent went away: do not leave its undo group open.
        if let Backend::Local(st) = self {
            st.shared.end_agent_group(None);
        }
    }
}

#[derive(Clone)]
pub struct VodsmithMcp {
    backend: Arc<Backend>,
    /// Prepares the episodes the agent sets up.
    preparer: crate::preparer::Preparer,
    /// Renders outros (`render_outro`), when the app gave one.
    outro_render: Option<crate::OutroRenderHook>,
    /// The app's render queue for the library tools, whatever the
    /// backend.
    render_queue: Option<crate::render_queue::RenderQueueHook>,
    /// The running editor's request box.
    editor: Option<crate::editor::Channel>,
}

/// Tool arguments, like rmcp's `Parameters<T>` (the `#[tool]` macro finds the
/// schema through the type name), except that a deserialization failure does
/// not become a JSON-RPC error: it is kept so [`VodsmithMcp::exec`] can answer
/// with the same `bad_request` envelope as every other error (B39).
pub struct Parameters<P>(pub Result<P, String>);

impl<P: JsonSchema> JsonSchema for Parameters<P> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        P::schema_name()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        P::json_schema(generator)
    }
}

impl<S, P: DeserializeOwned> FromContextPart<ToolCallContext<'_, S>> for Parameters<P> {
    fn from_context_part(context: &mut ToolCallContext<S>) -> Result<Self, rmcp::ErrorData> {
        let arguments = context.arguments.take().unwrap_or_default();
        Ok(Parameters(
            serde_json::from_value(serde_json::Value::Object(arguments))
                .map_err(|e| format!("invalid arguments: {e}")),
        ))
    }
}

impl VodsmithMcp {
    fn with(backend: Backend) -> Self {
        VodsmithMcp {
            backend: Arc::new(backend),
            preparer: crate::preparer::Preparer::default(),
            outro_render: None,
            render_queue: None,
            editor: crate::editor::Channel::user(),
        }
    }

    /// Runs one operation: `local` in process, or `method path` with `params`
    /// as the query (GET) or JSON body (POST) against the running app.
    async fn exec<P, T, Fut>(
        &self,
        method: Method,
        path: &'static str,
        params: Result<P, String>,
        local: impl FnOnce(AppState, P) -> Fut,
    ) -> CallToolResult
    where
        P: Serialize,
        T: Serialize,
        Fut: Future<Output = OpResult<T>>,
    {
        let params = match params {
            Ok(p) => p,
            Err(message) => {
                let e = ApiError::BadRequest(message);
                let revision = match &*self.backend {
                    Backend::Local(st) => st.shared.revision(),
                    Backend::Remote(_) => 0,
                };
                let (_, mut body) = envelope::<()>(revision, Err(&e));
                if matches!(&*self.backend, Backend::Remote(_))
                    && let Some(o) = body.as_object_mut()
                {
                    o.remove("revision");
                }
                return CallToolResult::error(vec![ContentBlock::text(body.to_string())]);
            }
        };
        let (status, body) = match &*self.backend {
            Backend::Local(st) => {
                let r = local(st.clone(), params).await;
                envelope_op(st, r)
            }
            Backend::Remote(r) => match r.call(method, path, &params).await {
                Ok(v) => v,
                Err(e) => (
                    StatusCode::BAD_GATEWAY,
                    json!({ "error": { "code": "app_unreachable", "message": e } }),
                ),
            },
        };
        tool_result(status, body)
    }

    /// Runs a library operation in this process, whatever the
    /// backend: the library is folders, not the open episode, so it needs
    /// no episode open and no editor. The answer has no `revision`.
    async fn library<P, T>(
        &self,
        params: Result<P, String>,
        op: impl FnOnce(P) -> Result<T, ApiError> + Send + 'static,
    ) -> CallToolResult
    where
        P: Send + 'static,
        T: Serialize + Send + 'static,
    {
        library_reply(run_library(params, op).await)
    }
}

impl VodsmithMcp {
    /// The render queue: the one the app gave, else the local session's.
    fn queue_hook(&self) -> Option<crate::render_queue::RenderQueueHook> {
        self.render_queue.clone().or_else(|| match &*self.backend {
            Backend::Local(st) => st.render_queue.clone(),
            Backend::Remote(_) => None,
        })
    }

    /// Asks the running editor (`crate::editor`), off the async runtime.
    async fn ask_editor(&self, request: crate::editor::Request) -> CallToolResult {
        let Some(ch) = self.editor.clone() else {
            return library_reply::<()>(Err(ApiError::BadRequest(
                "cannot find the editor's request box".into(),
            )));
        };
        let r = tokio::task::spawn_blocking(move || {
            ch.ask(request, std::time::Duration::from_secs(10))
        })
        .await;
        library_reply(match r {
            Ok(Ok(a)) if a.ok => Ok(serde_json::json!({ "message": a.message, "data": a.data })),
            Ok(Ok(a)) => Err(ApiError::Refused(a.message)),
            Ok(Err(e)) => Err(ApiError::BadRequest(e.to_string())),
            Err(e) => Err(ApiError::Internal(e.to_string())),
        })
    }

    /// Where this server has an episode open, for the library tools that
    /// change an episode: its own session, or the followed editor's.
    fn open_at(&self) -> crate::library::OpenAt<'_> {
        match &*self.backend {
            Backend::Local(st) => crate::library::OpenAt::Here(st),
            Backend::Remote(r) => crate::library::OpenAt::Editor(r),
        }
    }
}

/// A library operation's answer: the envelope without a `revision`.
fn library_reply<T: Serialize>(result: Result<T, ApiError>) -> CallToolResult {
    let (status, mut body) = envelope(0, result.as_ref());
    if let Some(o) = body.as_object_mut() {
        o.remove("revision");
    }
    tool_result(status, body)
}

impl VodsmithMcp {
    /// Every tool: the routers of the tool groups combined.
    fn tool_router() -> ToolRouter<Self> {
        Self::timeline_router()
            + Self::media_router()
            + Self::effects_router()
            + Self::shorts_router()
            + Self::thumbnails_router()
            + Self::episode_router()
            + Self::library_router()
    }
}

#[tool_handler(
    name = "vodsmith",
    instructions = "\
VODsmith is a video editor for gameplay videos. You edit the same project the user has open; \
they see your changes appear live and can undo them. Start with project_status and \
timeline_summary. The library tools (list_series, create_series, list_episodes, \
create_episode) work without an open episode: create_episode sets up a new video from \
recordings, which the user then opens from the library page. Times are strings: `1:02:03.5`, `90s`, `5400f` (frames) or integer \
nanoseconds; every response also gives exact `*_ns` values. Transcript lines and events are \
reported on the timeline (what is cut is left out). Prefer propose_cuts (suggestions the user \
reviews) over editing; only use apply_cuts or the editing tools when the user asked for the \
edit. Wrap several related edits in begin_group / end_group so the user can undo them in one \
step. Every response carries the project `revision`; pass it as `expected_revision` to refuse \
an edit if the project changed underneath you."
)]
impl ServerHandler for VodsmithMcp {}

#[cfg(test)]
mod tests {
    use crate::server::router;
    use crate::shared::tests::shared;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn post(
        app: &axum::Router,
        token: Option<&str>,
        session: Option<&str>,
        body: Value,
    ) -> (StatusCode, Option<String>, String) {
        let mut req = Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("host", "127.0.0.1:1")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        if let Some(s) = session {
            req = req.header("mcp-session-id", s);
        }
        let resp = app
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let sid = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            resp.into_body().collect(),
        )
        .await
        .expect("the response ends")
        .unwrap()
        .to_bytes();
        (status, sid, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The `data:` payload of a Server-Sent-Events or plain JSON body.
    fn payload(body: &str) -> Value {
        let json = body
            .lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .map(str::trim)
            .find(|d| d.starts_with('{'))
            .unwrap_or(body.trim());
        serde_json::from_str(json).unwrap_or_else(|e| panic!("{e}: {body}"))
    }

    /// The groups' routers are combined with `+`, which keeps the last of
    /// two tools with the same name: no tool may be in two groups.
    #[test]
    fn no_tool_is_in_two_groups() {
        use super::VodsmithMcp as M;
        let groups = [
            M::timeline_router(),
            M::media_router(),
            M::effects_router(),
            M::shorts_router(),
            M::thumbnails_router(),
            M::episode_router(),
            M::library_router(),
        ];
        let each: usize = groups.iter().map(|r| r.list_all().len()).sum();
        assert_eq!(M::tool_router().list_all().len(), each);
    }

    #[tokio::test]
    async fn mcp_over_http_needs_the_token_and_runs_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = shared(tmp.path());
        let app = router(shared.clone(), "t0ken".into());
        let init = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26", "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" }
            }
        });

        let (status, _, _) = post(&app, None, None, init.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, sid, body) = post(&app, Some("t0ken"), None, init).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let sid = sid.expect("a session id");
        assert_eq!(payload(&body)["result"]["serverInfo"]["name"], "vodsmith");

        let (status, _, _) = post(
            &app,
            Some("t0ken"),
            Some(&sid),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await;
        assert!(status.is_success(), "{status}");

        let call = |id, name: &str, args: Value| {
            json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": name, "arguments": args }
            })
        };
        let (status, _, body) = post(
            &app,
            Some("t0ken"),
            Some(&sid),
            call(2, "add_marker", json!({ "at": "3s", "name": "hello" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let result = &payload(&body)["result"];
        assert_ne!(result["isError"], true, "{result}");
        assert_eq!(shared.snapshot().markers.len(), 1);

        // Ungrouped: undoable as an agent group.
        shared.undo_last_agent_group().unwrap();
        assert!(shared.snapshot().markers.is_empty());
    }
}
