//! `vodsmith mcp`: the MCP server over stdio (decision Q13).
//!
//! If the project is open in a running app, every tool call is proxied to the
//! app's API (port from the lock file, token from `.vodsmith/api-token`), so
//! the agent's edits show up live in the editor. Otherwise the project is
//! opened directly and edited through this process's own session.
//!
//! With no project at all it follows the episode open in the running editor
//! (the live file, `vodsmith_api::live`). It starts even when no episode is
//! open: the library tools work then, and the episode tools say to
//! open one.
//!
//! stdout carries the protocol: nothing else may print to it.

use anyhow::{Context, Result};
use vodsmith_api::{McpServer, SharedSession};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::lock::read_live_lock;

use super::{Common, project};

pub fn run(common: &Common) -> Result<()> {
    // `--project`, or a project above the cwd: that episode. Neither:
    // whatever episode the running editor has open.
    let dir = match project::find_dir(common.project.as_deref()) {
        Ok(dir) => dir,
        Err(_) if common.project.is_none() => return run_following(),
        Err(e) => return Err(e),
    };
    let paths = ProjectPaths::new(&dir);
    let server = match read_live_lock(&paths).and_then(|l| l.port) {
        Some(port) => {
            let token_path = paths.state_dir().join("api-token");
            let token = std::fs::read_to_string(&token_path)
                .with_context(|| format!("cannot read the API token {}", token_path.display()))?;
            tracing::info!("proxying to the running VODsmith app on port {port}");
            McpServer::remote(port, token.trim().to_string())
                .with_outro_render(crate::outro_render::api_hook())
                .with_render_queue(crate::render_queue::api_hook())
        }
        None => {
            tracing::info!(
                "no running VODsmith app: opening {} directly",
                dir.display()
            );
            let session = project::open(Some(&dir))?;
            let hook = crate::export::short_render_hook(session.paths().clone());
            McpServer::local_with_queue(
                SharedSession::new(session),
                Some(hook),
                Some(crate::render_queue::api_hook()),
            )
            .with_outro_render(crate::outro_render::api_hook())
        }
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    rt.block_on(server.serve_stdio())?;
    Ok(())
}

/// No project given: follow the episode open in the running editor, resolved
/// again on every tool call through its live file.
fn run_following() -> Result<()> {
    let path = vodsmith_api::live::default_path()
        .context("cannot find a place for the editor's live file")?;
    match vodsmith_api::live::read_live(&path) {
        Some(live) => tracing::info!(
            "following the VODsmith editor (episode {})",
            live.episode_dir.display()
        ),
        None => tracing::info!("no episode open in the editor yet: the library tools work"),
    }
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
    rt.block_on(
        McpServer::follow(path)
            .with_outro_render(crate::outro_render::api_hook())
            .with_render_queue(crate::render_queue::api_hook())
            .serve_stdio(),
    )?;
    Ok(())
}
