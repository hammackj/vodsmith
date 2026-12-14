//! API mode (decision Q13): when a running VODsmith app has the project
//! open, the CLI talks to its HTTP API (port from the lock file, token from
//! `.vodsmith/api-token`) instead of opening the file, so edits show up live
//! in the editor and land in the app's undo journal.
//!
//! [`Api`] is one handle for both modes: against the app if there is one,
//! otherwise against a session this process opens (the same operations run in
//! process), so read subcommands print identical output either way.

use std::future::Future;

use anyhow::{Context, Result};
use serde::Serialize;
use serde::de::DeserializeOwned;
use vodsmith_api::{
    ApiAnswer, ApiClient, ApiFault, EditParams, ProjectView, SharedSession, StepParams,
};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::lock::read_live_lock;
use vodsmith_core::model::Author;

use super::{Common, project};

/// What a write answers with (the API's `WriteResult`).
#[derive(serde::Deserialize)]
pub struct Written {
    pub summary: String,
    pub notes: Vec<String>,
    pub diff_summary: String,
    pub diff: serde_json::Value,
}

pub struct Api {
    client: ApiClient,
    rt: tokio::runtime::Runtime,
    /// Keeps a directly opened session alive (and its lock held).
    _shared: Option<SharedSession>,
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")
}

fn fault(f: ApiFault) -> anyhow::Error {
    anyhow::Error::new(super::CodedError {
        code: f.code,
        message: f.message,
    })
}

/// The running app's API, if the project is open in one that listens.
fn running_app(common: &Common) -> Result<Option<ApiClient>> {
    let dir = project::find_dir(common.project.as_deref())?;
    let paths = ProjectPaths::new(&dir);
    let Some(port) = read_live_lock(&paths).and_then(|l| l.port) else {
        return Ok(None);
    };
    let token_path = paths.state_dir().join("api-token");
    // No token (the app is still starting, or it is not a VODsmith of ours):
    // fall through to the "open in a running VODsmith" error.
    let Ok(token) = std::fs::read_to_string(&token_path) else {
        tracing::warn!("cannot read the API token {}", token_path.display());
        return Ok(None);
    };
    tracing::info!("using the running VODsmith app on port {port}");
    Ok(Some(ApiClient::remote(port, token.trim().to_string())))
}

impl Api {
    /// The running app if there is one, else the project opened directly.
    pub fn connect(common: &Common) -> Result<Api> {
        let rt = runtime()?;
        match running_app(common)? {
            Some(client) => Ok(Api {
                client,
                rt,
                _shared: None,
            }),
            None => {
                let shared = SharedSession::new(project::open_read(common.project.as_deref())?);
                Ok(Api {
                    client: ApiClient::local(shared.clone()),
                    rt,
                    _shared: Some(shared),
                })
            }
        }
    }

    /// The running app if there is one, else the project opened for writing
    /// (taking its lock). For commands whose request may change the project.
    pub fn connect_writable(common: &Common) -> Result<Api> {
        let rt = runtime()?;
        match running_app(common)? {
            Some(client) => Ok(Api {
                client,
                rt,
                _shared: None,
            }),
            None => {
                let shared = SharedSession::new(project::open(common.project.as_deref())?);
                Ok(Api {
                    client: ApiClient::local(shared.clone()),
                    rt,
                    _shared: Some(shared),
                })
            }
        }
    }

    /// The running app if there is one, else the project opened directly
    /// with the means to render shorts in this process. Rendering
    /// does not change the project, so it takes no lock.
    pub fn connect_for_shorts(common: &Common) -> Result<Api> {
        let rt = runtime()?;
        match running_app(common)? {
            Some(client) => Ok(Api {
                client,
                rt,
                _shared: None,
            }),
            None => {
                let session = project::open_read(common.project.as_deref())?;
                let hook = crate::export::short_render_hook(session.paths().clone());
                let shared = SharedSession::new(session);
                Ok(Api {
                    client: ApiClient::local_with(shared.clone(), Some(hook)),
                    rt,
                    _shared: Some(shared),
                })
            }
        }
    }

    /// Only the running app; `None` when the project is not open in one.
    pub fn running(common: &Common) -> Result<Option<Api>> {
        let Some(client) = running_app(common)? else {
            return Ok(None);
        };
        Ok(Some(Api {
            client,
            rt: runtime()?,
            _shared: None,
        }))
    }

    fn block<T>(&self, f: impl Future<Output = T>) -> T {
        self.rt.block_on(f)
    }

    /// `GET path`: the typed data, with the project revision it describes.
    pub fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &impl Serialize,
    ) -> Result<(u64, T)> {
        let a: ApiAnswer = self.block(self.client.get(path, params));
        a.into_typed().map_err(fault)
    }

    /// `POST path` for the ingest endpoints. `waiting`: the app holds the
    /// answer until its background jobs are done, so the wait has no 60 s limit.
    pub fn post_typed<T: DeserializeOwned>(
        &self,
        path: &str,
        params: &impl Serialize,
        waiting: bool,
    ) -> Result<(u64, T)> {
        let a: ApiAnswer = if waiting {
            self.block(self.client.post_waiting(path, params))
        } else {
            self.block(self.client.post(path, params))
        };
        let (revision, v) = a.into_typed().map_err(fault)?;
        Ok((revision, v))
    }

    pub fn project(&self) -> Result<ProjectView> {
        Ok(self.get::<ProjectView>("/v1/project", &())?.1)
    }

    /// Runs one command as `author`. Returns the new revision.
    pub fn edit(
        &self,
        command: EditCommand,
        author: Author,
        expected_revision: Option<u64>,
    ) -> Result<(u64, Written)> {
        self.edit_forced(command, author, expected_revision, false)
    }

    /// [`Self::edit`]; `force` skips the check that a `RelinkAsset` names the
    /// asset's recording (the caller already planned a forced relink).
    pub fn edit_forced(
        &self,
        command: EditCommand,
        author: Author,
        expected_revision: Option<u64>,
        force: bool,
    ) -> Result<(u64, Written)> {
        let params = EditParams {
            command,
            author: Some(author),
            expected_revision,
            force,
        };
        let a = self.block(self.client.post("/v1/edit", &params));
        a.into_typed().map_err(fault)
    }

    /// `Ok(None)`: nothing to undo or redo (the revision is returned too).
    pub fn step(
        &self,
        undo: bool,
        author: Author,
        expected_revision: Option<u64>,
    ) -> Result<(u64, Option<Written>)> {
        let path = if undo { "/v1/undo" } else { "/v1/redo" };
        let params = StepParams {
            author: Some(author),
            expected_revision,
        };
        let a = self.block(self.client.post(path, &params));
        a.into_typed().map_err(fault)
    }
}
