//! How the tools are served: Streamable HTTP inside the app, stdio for
//! `vodsmith mcp`.

use std::sync::Arc;

use axum::http::Method;
use rmcp::ServiceExt;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde_json::json;

use super::{Backend, VodsmithMcp};
use crate::remote::Remote;
use crate::server::AppState;
use crate::shared::SharedSession;

/// Sends a heartbeat to the episode open in the followed editor every
/// [`HEARTBEAT_EVERY`](crate::shared::HEARTBEAT_EVERY), and at once when a
/// new one opens. Runs until aborted; errors are ignored (no
/// episode open, an older editor).
async fn heartbeats(backend: Arc<Backend>) {
    use std::time::{Duration, Instant};
    let Backend::Remote(r) = &*backend else {
        return;
    };
    let mut last: Option<(std::path::PathBuf, Instant)> = None;
    loop {
        let open = r.followed_episode().await;
        let due = match (&open, &last) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(e), Some((was, at))) => {
                e != was || at.elapsed() >= crate::shared::HEARTBEAT_EVERY
            }
        };
        if due {
            let _ = r.call(Method::POST, "/v1/heartbeat", &json!({})).await;
        }
        last = match (open, last) {
            (Some(e), _) if due => Some((e, Instant::now())),
            (Some(_), kept) => kept,
            (None, _) => None,
        };
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// The Streamable HTTP transport for `/mcp`, mounted by the router.
pub(crate) fn http_service(
    state: AppState,
) -> StreamableHttpService<VodsmithMcp, LocalSessionManager> {
    StreamableHttpService::new(
        move || Ok(VodsmithMcp::with(Backend::Local(state.clone()))),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    )
}

#[derive(Debug, thiserror::Error)]
pub enum McpError {
    #[error("cannot start the MCP server: {0}")]
    Start(String),
    #[error("the MCP connection failed: {0}")]
    Serve(String),
}

/// The MCP server for `vodsmith mcp` (stdio).
pub struct McpServer(VodsmithMcp);

impl McpServer {
    /// Owns the project through `shared`: used when no app is running.
    pub fn local(shared: SharedSession) -> McpServer {
        McpServer::local_with(shared, None)
    }

    /// [`local`](Self::local) that can also render shorts.
    pub fn local_with(
        shared: SharedSession,
        short_render: Option<crate::shorts::ShortRenderHook>,
    ) -> McpServer {
        McpServer::local_with_queue(shared, short_render, None)
    }

    /// Gives the library tools the app's render queue and presets.
    pub fn with_render_queue(mut self, hook: crate::render_queue::RenderQueueHook) -> McpServer {
        self.0.render_queue = Some(hook);
        self
    }

    /// Uses the editor request box in `dir` (tests).
    pub fn with_editor_channel(mut self, dir: std::path::PathBuf) -> McpServer {
        self.0.editor = Some(crate::editor::Channel::at(dir));
        self
    }

    /// Lets the agent render outros (`render_outro`).
    pub fn with_outro_render(mut self, hook: crate::OutroRenderHook) -> McpServer {
        self.0.outro_render = Some(hook);
        self
    }

    /// [`local_with`](Self::local_with) with the render queue.
    pub fn local_with_queue(
        shared: SharedSession,
        short_render: Option<crate::shorts::ShortRenderHook>,
        render_queue: Option<crate::render_queue::RenderQueueHook>,
    ) -> McpServer {
        // The token is never checked: nothing is served over HTTP.
        let mut st = AppState::new(shared, String::new(), None);
        st.short_render = short_render;
        st.render_queue = render_queue;
        McpServer(VodsmithMcp::with(Backend::Local(st)))
    }

    /// Proxies to the running app's API on `127.0.0.1:port`.
    pub fn remote(port: u16, token: String) -> McpServer {
        McpServer(VodsmithMcp::with(Backend::Remote(Remote::new(port, token))))
    }

    /// Follows the editor through the live file at `live_file`: every tool
    /// call goes to whichever episode the editor has open at that moment, and
    /// the answer names it (`"episode"`). It starts with no editor or episode
    /// open: the library tools work, the others say what to open.
    pub fn follow(live_file: std::path::PathBuf) -> McpServer {
        McpServer(VodsmithMcp::with(Backend::Remote(Remote::follow(
            live_file,
        ))))
    }

    /// Serves MCP over stdin/stdout until the client disconnects. Do not
    /// write anything else to stdout while this runs.
    pub async fn serve_stdio(self) -> Result<(), McpError> {
        let backend = self.0.backend.clone();
        let preparer = self.0.preparer.clone();
        // Following the editor needs nothing open at the start: the library
        // tools work without it, and each episode tool finds the editor then.
        // Whichever episode is open hears a heartbeat, so its agent pill
        // shows the connection for as long as this runs.
        // The agent file: the editor sees this agent, and its
        // background work, with or without an episode open.
        let presence = crate::live::agents_dir().map(|dir| {
            let work = preparer.clone();
            tokio::spawn(async move {
                let file = crate::live::AgentFile::in_dir(&dir);
                loop {
                    file.write(work.agent_work());
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            })
        });
        let mut beating = None;
        if let Backend::Remote(r) = &*backend
            && r.follows()
        {
            beating = Some(tokio::spawn(heartbeats(backend.clone())));
        } else if let Backend::Remote(r) = &*backend {
            let health = r.call(Method::GET, "/v1/health", &json!(null)).await;
            match health {
                Ok((status, _)) if status.is_success() => {}
                Ok((status, _)) => {
                    return Err(McpError::Start(format!(
                        "the VODsmith app refused the API token or request ({status}); \
                         restart the app or check .vodsmith/api-token"
                    )));
                }
                Err(e) => return Err(McpError::Start(e)),
            }
        }
        let running = self
            .0
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|e| McpError::Start(e.to_string()))?;
        let quit = running.waiting().await;
        if let Some(task) = beating {
            task.abort();
        }
        if let Some(task) = presence {
            // Dropping the task drops the file, which removes it.
            task.abort();
        }
        // Leave the project being prepared in a state the editor resumes.
        let _ =
            tokio::task::spawn_blocking(move || preparer.stop(std::time::Duration::from_secs(10)))
                .await;
        // The agent is gone: close its undo group in the app, too.
        if let Backend::Remote(r) = &*backend {
            let _ = r.call(Method::POST, "/v1/groups/end", &json!({})).await;
        }
        quit.map(|_| ()).map_err(|e| McpError::Serve(e.to_string()))
    }
}
