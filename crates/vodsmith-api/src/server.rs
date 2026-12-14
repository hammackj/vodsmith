//! The HTTP transport: axum on `127.0.0.1`, a random bearer
//! token in `.vodsmith/api-token` (mode 0600) required on every request, a
//! `Host` check against DNS rebinding, and a JSON envelope on every response:
//! `{ "revision": n, "data": ... }` or `{ "revision": n, "error": { code,
//! message } }`.
//!
//! The token file stays in the project (every reader, and the HTTP setup
//! users copy from the guide, finds it there); it is new on every start and
//! removed on exit, so one left by a crash grants nothing. `.vodsmith/` must
//! not be shared while the editor runs; the guide says so.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde::Serialize;
use serde_json::json;
use vodsmith_core::edit::EditError;
use vodsmith_core::session::SessionError;

use crate::shared::SharedSession;
use crate::{
    cli, effects, episode, gain_preset, jlcut, jobs, mcp, overlay, read, recordings, relink,
    series_logo, shorts, speed, thumbnail, thumbtemplate, track_roles, transitions, trim_ends,
    write, zoom,
};
use vodsmith_media::cache::CacheDb;
use vodsmith_media::jobs::JobQueue;

/// Server settings.
#[derive(Clone, Default)]
pub struct ApiConfig {
    /// TCP port on 127.0.0.1; 0 picks a free one.
    pub port: u16,
    /// The app's job queue: proxy and waveform jobs started over the API run
    /// on it, so the editor shows them. `None`: a queue of the API's own.
    pub jobs: Option<JobQueue>,
    /// How to render shorts; `None`: the render tool says it is
    /// not available.
    pub short_render: Option<crate::shorts::ShortRenderHook>,
    /// The app's render queue; `None`: its tools say it is not
    /// available.
    pub render_queue: Option<crate::render_queue::RenderQueueHook>,
}

impl std::fmt::Debug for ApiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiConfig")
            .field("port", &self.port)
            .field("jobs", &self.jobs.is_some())
            .field("short_render", &self.short_render.is_some())
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("cannot bind the API server: {0}")]
    Bind(std::io::Error),
    #[error("cannot write the API token: {0}")]
    Token(std::io::Error),
    #[error(transparent)]
    Session(#[from] SessionError),
}

/// What a request can fail with; becomes the error envelope.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("missing or wrong bearer token")]
    Unauthorized,
    #[error("the Host header must be 127.0.0.1 or localhost")]
    BadHost,
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    NotFound(String),
    /// A file that would be replaced exists; `replace` allows it.
    #[error("{0}")]
    Conflict(String),
    /// A raw `RelinkAsset` names a file that is not the asset's recording;
    /// `force` allows it.
    #[error("{0}")]
    MediaMismatch(String),
    /// The editor (or another process holding the project) said no:
    /// rendering already, nothing waiting, open elsewhere.
    #[error("{0}")]
    Refused(String),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("{0}")]
    Internal(String),
}

impl ApiError {
    fn status_code(&self) -> (StatusCode, &'static str) {
        match self {
            ApiError::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            ApiError::BadHost => (StatusCode::FORBIDDEN, "forbidden_host"),
            ApiError::BadRequest(_) => (StatusCode::BAD_REQUEST, "bad_request"),
            ApiError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            ApiError::Conflict(_) => (StatusCode::CONFLICT, "already_exists"),
            ApiError::MediaMismatch(_) => (StatusCode::CONFLICT, "media_mismatch"),
            ApiError::Refused(_) => (StatusCode::CONFLICT, "refused"),
            ApiError::Session(SessionError::Edit(EditError::RevisionMismatch { .. })) => {
                (StatusCode::CONFLICT, "revision_mismatch")
            }
            ApiError::Session(SessionError::GroupAlreadyOpen { .. }) => {
                (StatusCode::CONFLICT, "group_already_open")
            }
            ApiError::Session(SessionError::GroupNotOpen(_)) => {
                (StatusCode::CONFLICT, "group_not_open")
            }
            ApiError::Session(SessionError::Edit(
                EditError::NotAudioClip(_) | EditError::NotAudioTrack { .. },
            )) => (StatusCode::BAD_REQUEST, "bad_request"),
            ApiError::Session(SessionError::Edit(_) | SessionError::Stack(_)) => {
                (StatusCode::UNPROCESSABLE_ENTITY, "edit_rejected")
            }
            ApiError::Session(_) | ApiError::Internal(_) => {
                (StatusCode::INTERNAL_SERVER_ERROR, "internal")
            }
        }
    }
}

/// The JSON envelope: `{ revision, data }` or `{ revision, error }`. Shared
/// by the HTTP responses and the MCP tool results.
pub(crate) fn envelope<T: Serialize>(
    revision: u64,
    result: Result<T, &ApiError>,
) -> (StatusCode, serde_json::Value) {
    match result {
        Ok(data) => (
            StatusCode::OK,
            json!({ "revision": revision, "data": data }),
        ),
        Err(e) => {
            let (status, code) = e.status_code();
            (
                status,
                json!({ "revision": revision, "error": { "code": code, "message": e.to_string() } }),
            )
        }
    }
}

fn respond(revision: u64, status: StatusCode, body: serde_json::Value) -> Response {
    let mut body = body;
    body["revision"] = json!(revision);
    (status, axum::Json(body)).into_response()
}

pub(crate) fn ok<T: Serialize>(revision: u64, data: T) -> Response {
    respond(revision, StatusCode::OK, json!({ "data": data }))
}

pub(crate) fn fail(revision: u64, e: &ApiError) -> Response {
    let (status, code) = e.status_code();
    respond(
        revision,
        status,
        json!({ "error": { "code": code, "message": e.to_string() } }),
    )
}

/// What an operation returns: the data and the project revision it describes
/// (for a write, the revision after it).
pub(crate) struct Reply<T> {
    pub(crate) revision: u64,
    pub(crate) data: T,
}

pub(crate) type OpResult<T> = Result<Reply<T>, ApiError>;

/// An operation's result as an HTTP response. Failures carry the current
/// revision.
pub(crate) fn respond_op<T: Serialize>(st: &AppState, r: OpResult<T>) -> Response {
    match r {
        Ok(Reply { revision, data }) => ok(revision, data),
        Err(e) => fail(st.shared.revision(), &e),
    }
}

/// The same as a JSON envelope, for MCP tool results.
pub(crate) fn envelope_op<T: Serialize>(
    st: &AppState,
    r: OpResult<T>,
) -> (StatusCode, serde_json::Value) {
    match r {
        Ok(Reply { revision, data }) => envelope(revision, Ok(data)),
        Err(e) => envelope::<()>(st.shared.revision(), Err(&e)),
    }
}

#[derive(Clone)]
pub(crate) struct AppState {
    pub(crate) shared: SharedSession,
    token: String,
    /// The analysis cache (`None` if it could not be opened; the analysis
    /// endpoints then report an internal error).
    pub(crate) cache: Option<CacheDb>,
    /// The job queue ingest endpoints submit to (`None`: one per request).
    pub(crate) jobs: Option<JobQueue>,
    /// The series library folder; `None`: the user's setting.
    /// Tests inject a temp folder here.
    pub(crate) library: Option<PathBuf>,
    /// The media search folders; `None`: the user's setting.
    /// Tests inject temp folders here.
    pub(crate) media_dirs: Option<Vec<PathBuf>>,
    /// Renders shorts (`None`: not available).
    pub(crate) short_render: Option<crate::shorts::ShortRenderHook>,
    /// The app's render queue (`None`: not available).
    pub(crate) render_queue: Option<crate::render_queue::RenderQueueHook>,
}

impl AppState {
    pub(crate) fn new(shared: SharedSession, token: String, jobs: Option<JobQueue>) -> AppState {
        let cache = match shared.read(|s| CacheDb::open(s.paths())) {
            Ok(db) => Some(db),
            Err(e) => {
                tracing::warn!("API cannot open the analysis cache: {e}");
                None
            }
        };
        AppState {
            shared,
            token,
            cache,
            jobs,
            library: None,
            media_dirs: None,
            short_render: None,
            render_queue: None,
        }
    }
}

/// The router (public so handler tests and later tickets can mount it).
pub fn router(shared: SharedSession, token: String) -> Router {
    router_with_jobs(shared, token, None)
}

/// [`router`] with the job queue that ingest endpoints submit to.
pub fn router_with_jobs(shared: SharedSession, token: String, jobs: Option<JobQueue>) -> Router {
    build_router(AppState::new(shared, token, jobs))
}

/// [`router`] with the series library folder to read instead of the user's
/// setting (tests, portable setups).
pub fn router_with_library(shared: SharedSession, token: String, library: PathBuf) -> Router {
    let mut state = AppState::new(shared, token, None);
    state.library = Some(library);
    build_router(state)
}

/// [`router`] with the media search folders to use instead of the user's
/// setting (tests, portable setups).
pub fn router_with_media_dirs(
    shared: SharedSession,
    token: String,
    media_dirs: Vec<PathBuf>,
) -> Router {
    let mut state = AppState::new(shared, token, None);
    state.media_dirs = Some(media_dirs);
    build_router(state)
}

fn build_router(state: AppState) -> Router {
    let mcp = mcp::http_service(state.clone());
    Router::new()
        .route("/v1/health", get(health))
        .route("/v1/heartbeat", post(heartbeat))
        .route("/v1/release_date", post(crate::episode::set_release_date))
        .route("/v1/summary", post(crate::episode::set_summary))
        .route("/v1/guide_url", post(crate::episode::set_guide_url))
        .route("/v1/title_options", post(crate::episode::suggest_titles))
        .route("/v1/keyword_hits", post(crate::keywords::keyword_hits))
        .route(
            "/v1/suggest_keywords",
            post(crate::keywords::suggest_keywords),
        )
        .route(
            "/v1/keyword_chapters",
            post(crate::keywords::keyword_chapters),
        )
        .route("/v1/update_outro", post(crate::library::update_open_outro))
        .route("/v1/status", get(read::status))
        .route("/v1/timeline", get(read::timeline))
        .route("/v1/transcript", get(read::transcript))
        .route("/v1/events", get(read::events))
        .route("/v1/suggested_cuts", get(read::suggested_cuts))
        .route("/v1/find", get(read::find))
        .route("/v1/project", get(cli::project))
        .route("/v1/edit", post(cli::edit))
        .route("/v1/undo", post(cli::undo))
        .route("/v1/redo", post(cli::redo))
        .route("/v1/add_recordings", post(recordings::add_recordings))
        .route("/v1/add_streams", post(recordings::add_streams))
        .route("/v1/proxies", post(recordings::proxies))
        .route("/v1/transcribe", post(recordings::transcribe))
        .route("/v1/propose_cuts", post(write::propose_cuts))
        .route("/v1/apply_cuts", post(write::apply_cuts))
        .route("/v1/split", post(write::split))
        .route("/v1/ripple_delete", post(write::ripple_delete))
        .route("/v1/trim", post(write::trim))
        .route("/v1/move_clip", post(write::move_clip))
        .route("/v1/set_volume", post(write::set_volume))
        .route("/v1/add_marker", post(write::add_marker))
        .route("/v1/add_chapter", post(write::add_chapter))
        .route("/v1/add_title", post(write::add_title))
        .route("/v1/edit_title", post(write::edit_title))
        .route("/v1/add_overlay", post(overlay::add_overlay))
        .route("/v1/edit_overlay", post(overlay::edit_overlay))
        .route("/v1/set_metadata", post(write::set_metadata))
        .route("/v1/add_transition", post(transitions::add_transition))
        .route("/v1/set_transition", post(transitions::set_transition))
        .route(
            "/v1/remove_transition",
            post(transitions::remove_transition),
        )
        .route("/v1/set_clip_fades", post(transitions::set_clip_fades))
        .route(
            "/v1/episode",
            get(episode::get_episode).post(episode::set_episode),
        )
        .route("/v1/series/{id}/logo", post(series_logo::set_series_logo))
        // The same with the series id in the body (what MCP forwards to).
        .route("/v1/series/logo", post(series_logo::set_series_logo_body))
        .route("/v1/trim_ends", post(trim_ends::trim_ends))
        .route("/v1/track_roles", post(track_roles::track_roles))
        .route("/v1/gain_preset", post(gain_preset::gain_preset))
        .route(
            "/v1/credit_roll",
            get(crate::credit_roll::credit_roll_status).post(crate::credit_roll::credit_roll),
        )
        .route("/v1/outros", get(crate::credit_roll::list_outros))
        .route(
            "/v1/render_queue",
            get(crate::render_queue::list).post(crate::render_queue::add),
        )
        .route("/v1/set_speed", post(speed::set_speed))
        .route("/v1/set_audio_cut", post(jlcut::set_audio_cut))
        .route("/v1/effect_kinds", get(effects::kinds))
        .route("/v1/effects", get(effects::list))
        .route("/v1/add_effect", post(effects::add_effect))
        .route("/v1/edit_effect", post(effects::edit_effect))
        .route("/v1/set_effect_keys", post(effects::set_effect_keys))
        .route("/v1/remove_effect", post(effects::remove_effect))
        .route("/v1/move_effect", post(effects::move_effect))
        .route("/v1/shorts", get(shorts::list))
        .route("/v1/add_short", post(shorts::add_short))
        .route("/v1/edit_short", post(shorts::edit_short))
        .route("/v1/set_crop_keys", post(shorts::set_crop_keys))
        .route("/v1/remove_short", post(shorts::remove_short))
        .route("/v1/render_short", post(shorts::render_short))
        .route("/v1/suggest_shorts", post(shorts::suggest_shorts))
        .route(
            "/v1/accept_short_suggestions",
            post(shorts::accept_short_suggestions),
        )
        .route(
            "/v1/reject_short_suggestions",
            post(shorts::reject_short_suggestions),
        )
        .route("/v1/punch_in", post(zoom::punch_in))
        .route("/v1/suggest_punch_ins", post(zoom::suggest_punch_ins))
        .route(
            "/v1/accept_punch_in_suggestions",
            post(zoom::accept_punch_in_suggestions),
        )
        .route(
            "/v1/reject_punch_in_suggestions",
            post(zoom::reject_punch_in_suggestions),
        )
        .route("/v1/frame", post(thumbnail::frame))
        .route("/v1/thumbnail/make", post(thumbnail::make))
        .route("/v1/thumbnail/render", post(thumbtemplate::render))
        .route("/v1/thumbnail/layout", get(thumbtemplate::layout))
        .route("/v1/media/status", get(relink::media_status_route))
        .route("/v1/jobs", get(jobs::jobs_route))
        .route("/v1/jobs/cancel", post(jobs::cancel_route))
        .route("/v1/jobs/retry", post(jobs::retry_route))
        .route("/v1/relink", post(relink::relink_route))
        .route("/v1/groups/begin", post(write::begin_group))
        .route("/v1/groups/end", post(write::end_group))
        .route(
            "/v1/undo_last_agent_group",
            post(write::undo_last_agent_group),
        )
        .nest_service("/mcp", mcp)
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

/// Host check first (a rebinding page cannot even learn whether a token is
/// needed), then the bearer token.
async fn guard(State(st): State<AppState>, req: Request, next: Next) -> Response {
    let check = host_ok(req.headers())
        .then_some(())
        .ok_or(ApiError::BadHost)
        .and_then(|()| {
            if token_ok(req.headers(), &st.token) {
                Ok(())
            } else {
                Err(ApiError::Unauthorized)
            }
        });
    match check {
        Ok(()) => {
            // A heartbeat says the agent is there, not that it is working.
            if req.uri().path() == "/v1/heartbeat" {
                st.shared.note_agent_heartbeat();
            } else {
                st.shared.note_agent_request();
            }
            next.run(req).await
        }
        Err(e) => fail(st.shared.revision(), &e),
    }
}

fn host_ok(headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    let name = host.rsplit_once(':').map_or(host, |(n, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) {
            n
        } else {
            host
        }
    });
    name.eq_ignore_ascii_case("127.0.0.1") || name.eq_ignore_ascii_case("localhost")
}

fn token_ok(headers: &HeaderMap, token: &str) -> bool {
    let given = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "));
    given.is_some_and(|g| constant_time_eq(g.as_bytes(), token.as_bytes()))
}

/// Compares without an early exit on the first differing byte. (The length is
/// not secret: tokens are always 64 hex characters.)
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `POST /v1/heartbeat`: a connected agent following the editor
/// says it is there (see `guard`).
async fn heartbeat(State(st): State<AppState>) -> Response {
    ok(st.shared.revision(), json!({ "status": "ok" }))
}

async fn health(State(st): State<AppState>) -> Response {
    ok(
        st.shared.revision(),
        json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION") }),
    )
}

/// A running server. Dropping it stops the server and removes the token file.
pub struct ApiServer {
    port: u16,
    token: String,
    token_path: PathBuf,
    task: tokio::task::JoinHandle<()>,
}

impl ApiServer {
    /// Binds `127.0.0.1`, writes the token and the lock-file port, and serves
    /// on `rt`. Returns once it is listening.
    pub fn start(
        rt: &tokio::runtime::Handle,
        shared: SharedSession,
        config: &ApiConfig,
    ) -> Result<ApiServer, StartError> {
        let listener =
            std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, config.port)))
                .map_err(StartError::Bind)?;
        listener.set_nonblocking(true).map_err(StartError::Bind)?;
        let port = listener.local_addr().map_err(StartError::Bind)?.port();

        let token = new_token().map_err(StartError::Token)?;
        let token_path = shared.read(|s| s.paths().state_dir().join("api-token"));
        write_token(&token_path, &token).map_err(StartError::Token)?;
        shared.set_api_port(port)?;

        let mut state = AppState::new(shared, token.clone(), config.jobs.clone());
        state.short_render = config.short_render.clone();
        state.render_queue = config.render_queue.clone();
        let app = build_router(state);
        let task = rt.spawn(async move {
            let listener = match tokio::net::TcpListener::from_std(listener) {
                Ok(l) => l,
                Err(e) => {
                    tracing::error!("API server cannot start: {e}");
                    return;
                }
            };
            if let Err(e) = axum::serve(listener, app).await {
                tracing::error!("API server stopped: {e}");
            }
        });
        tracing::info!("API listening on 127.0.0.1:{port}");
        Ok(ApiServer {
            port,
            token,
            token_path,
            task,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn token(&self) -> &str {
        &self.token
    }
}

impl Drop for ApiServer {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.token_path);
    }
}

/// 32 random bytes from the OS, hex encoded.
fn new_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// The token file: 0600, written atomically.
fn write_token(path: &Path, token: &str) -> std::io::Result<()> {
    crate::private_fs::write_private_atomic(path, token.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::tests::shared;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use tower::ServiceExt;

    const TOKEN: &str = "t0ken";

    struct Rig {
        _tmp: tempfile::TempDir,
        shared: SharedSession,
        app: Router,
    }

    fn rig() -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let shared = shared(tmp.path());
        let app = router(shared.clone(), TOKEN.into());
        Rig {
            _tmp: tmp,
            shared,
            app,
        }
    }

    async fn call(
        app: &Router,
        method: &str,
        uri: &str,
        host: Option<&str>,
        auth: Option<&str>,
        body: Option<serde_json::Value>,
    ) -> (StatusCode, serde_json::Value) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(h) = host {
            req = req.header("host", h);
        }
        if let Some(a) = auth {
            req = req.header("authorization", a);
        }
        let body = body.map_or_else(Body::empty, |b| {
            req = std::mem::take(&mut req).header("content-type", "application/json");
            Body::from(b.to_string())
        });
        let resp = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn get_ok(app: &Router, uri: &str) -> (StatusCode, serde_json::Value) {
        call(
            app,
            "GET",
            uri,
            Some("127.0.0.1:1"),
            Some("Bearer t0ken"),
            None,
        )
        .await
    }

    #[tokio::test]
    async fn health_has_the_envelope() {
        let r = rig();
        let (status, v) = get_ok(&r.app, "/v1/health").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["revision"], r.shared.revision());
        assert_eq!(v["data"]["status"], "ok");
        assert!(v.get("error").is_none());
    }

    #[tokio::test]
    async fn missing_or_wrong_token_is_401() {
        let r = rig();
        for auth in [
            None,
            Some("Bearer nope"),
            Some("t0ken"),
            Some("Bearer t0ken2"),
        ] {
            let (status, v) =
                call(&r.app, "GET", "/v1/health", Some("localhost"), auth, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{auth:?}");
            assert_eq!(v["error"]["code"], "unauthorized");
            assert!(v["revision"].is_u64());
        }
    }

    #[tokio::test]
    async fn wrong_or_missing_host_is_403() {
        let r = rig();
        for host in [
            Some("evil.example"),
            Some("evil.example:80"),
            Some("127.0.0.1.evil.com"),
            None,
        ] {
            let (status, v) = call(
                &r.app,
                "GET",
                "/v1/health",
                host,
                Some("Bearer t0ken"),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{host:?}");
            assert_eq!(v["error"]["code"], "forbidden_host");
        }
        // The host is checked before the token.
        let (status, _) = call(
            &r.app,
            "GET",
            "/v1/health",
            Some("evil.example"),
            None,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for host in ["localhost", "LOCALHOST:8080", "127.0.0.1", "127.0.0.1:5"] {
            let (status, _) = call(
                &r.app,
                "GET",
                "/v1/health",
                Some(host),
                Some("Bearer t0ken"),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{host}");
        }
    }

    #[test]
    fn constant_time_eq_compares() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }

    #[tokio::test]
    async fn agent_requests_drive_presence_and_the_change_feed() {
        use crate::shared::AgentPresence;
        use vodsmith_core::model::Author;
        let r = rig();
        let mut rx = r.shared.subscribe();
        assert_eq!(r.shared.agent_presence(), AgentPresence::Disconnected);
        // A rejected request (wrong token) is not the agent.
        let (status, _) = call(&r.app, "GET", "/v1/health", Some("localhost"), None, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(r.shared.agent_presence(), AgentPresence::Disconnected);

        let (status, v) = call(
            &r.app,
            "POST",
            "/v1/add_marker",
            Some("127.0.0.1:1"),
            Some("Bearer t0ken"),
            Some(json!({ "at": "5s", "name": "look" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(r.shared.agent_presence(), AgentPresence::Working);
        let later = std::time::Instant::now() + std::time::Duration::from_secs(10);
        assert_eq!(r.shared.agent_presence_at(later), AgentPresence::Connected);

        let c = rx.try_recv().unwrap();
        assert_eq!(c.author, Author::Agent);
        assert_eq!(c.revision, r.shared.revision());
        assert!(!c.summary.is_empty());
        // The edit is one agent group that "undo last agent group" takes back.
        assert!(r.shared.undo_last_agent_group().is_ok());
        assert!(r.shared.snapshot().markers.is_empty());
    }

    /// A heartbeat shows the agent as connected, never as working,
    /// and the connection lapses once the heartbeats stop.
    #[tokio::test]
    async fn a_heartbeat_is_connected_but_not_working() {
        use crate::shared::{AgentPresence, HEARTBEAT_WINDOW};
        let r = rig();
        let (status, v) = call(
            &r.app,
            "POST",
            "/v1/heartbeat",
            Some("127.0.0.1:1"),
            Some("Bearer t0ken"),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(r.shared.agent_presence(), AgentPresence::Connected);
        let gone = std::time::Instant::now() + HEARTBEAT_WINDOW;
        assert_eq!(
            r.shared.agent_presence_at(gone),
            AgentPresence::Disconnected
        );
    }

    #[tokio::test]
    async fn server_listens_on_localhost_and_writes_token_and_port() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = shared(tmp.path());
        let rt = tokio::runtime::Handle::current();
        let server = ApiServer::start(&rt, shared.clone(), &ApiConfig::default()).unwrap();
        assert_ne!(server.port(), 0);

        let path = shared.read(|s| s.paths().state_dir().join("api-token"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), server.token());
        assert_eq!(server.token().len(), 64);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let lock = shared.read(|s| vodsmith_core::lock::read_lock(s.paths()));
        assert_eq!(lock.unwrap().port, Some(server.port()));

        // A real request over TCP.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", server.port()))
            .await
            .unwrap();
        let req = format!(
            "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nAuthorization: Bearer {}\r\nConnection: close\r\n\r\n",
            server.port(),
            server.token()
        );
        s.write_all(req.as_bytes()).await.unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).await.unwrap();
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");

        drop(server);
        assert!(!path.exists());
    }
}
