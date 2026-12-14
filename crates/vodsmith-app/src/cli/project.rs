//! Locating and opening the project for a CLI command.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::lock::{LockError, LockKind, read_live_lock};
use vodsmith_core::session::{ProjectSession, SessionError};

/// `project.vodsmith.json` (or a legacy `project.cutline.json`) is there
/// (see `ProjectPaths::project_file`).
fn has_project(dir: &Path) -> bool {
    ProjectPaths::is_project(dir)
}

/// Finds the project directory: `-p` (a directory or the project file), else
/// the current directory; walks up until a project file is found.
pub fn find_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    let start = match explicit {
        Some(p) if p.is_file() => {
            if !p
                .file_name()
                .is_some_and(|n| vodsmith_core::io::is_record_file_name(n, "project"))
            {
                return Err(super::CodedError::new(
                    "not_found",
                    format!(
                        "{} is not a project directory or project file ({})",
                        p.display(),
                        ProjectPaths::new(".")
                            .project_file()
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    ),
                )
                .into());
            }
            match p.parent() {
                Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
                _ => PathBuf::from("."),
            }
        }
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().context("cannot read the current directory")?,
    };
    let start = std::fs::canonicalize(&start).map_err(|e| {
        let message = format!("cannot open {}: {e}", start.display());
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow::Error::new(super::CodedError::new("not_found", message))
        } else {
            anyhow::Error::new(e).context(message)
        }
    })?;
    let mut dir = Some(start.as_path());
    while let Some(d) = dir {
        if has_project(d) {
            return Ok(d.to_path_buf());
        }
        dir = d.parent();
    }
    Err(super::CodedError::new(
        "not_found",
        format!(
            "no project found at or above {} (create one with `vodsmith new <dir>`)",
            start.display()
        ),
    )
    .into())
}

/// How long a write waits for another short-lived `vodsmith` command to let go.
const LOCK_WAIT: Duration = Duration::from_secs(3);

/// Opens the project for writing through a session (taking the lock). A lock
/// held by another CLI command is waited for (up to 3 s); otherwise the error
/// names the actual holder.
pub fn open(explicit: Option<&Path>) -> Result<ProjectSession> {
    let dir = find_dir(explicit)?;
    let started = Instant::now();
    loop {
        match ProjectSession::open(&dir) {
            Ok(mut s) => {
                fill_identity_once(&mut s);
                return Ok(s);
            }
            Err(SessionError::Lock(LockError::Held {
                kind: LockKind::Cli,
                ..
            })) if started.elapsed() < LOCK_WAIT => {
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(SessionError::Lock(LockError::Held { pid, port, kind })) => {
                return Err(super::CodedError::new(
                    "lock_held",
                    held_message(&dir, pid, port, kind),
                )
                .into());
            }
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("cannot open the project in {}", dir.display()));
            }
        }
    }
}

/// The one-time step for a project from before schema 6. Its assets
/// get their content key and recording start from the files, as one `user`
/// step (`SetAssetIdentity`), the first time the project is opened for
/// writing. It is an edit (journaled, undoable, bumps the revision) because it
/// changes what the project file says; it is not a silent load-time
/// normalisation, which would leave the in-memory project different from
/// the file and the journal. Once filled it never runs again, and a project
/// that needs nothing is not touched. A failure only logs: the project opens
/// and behaves as before.
fn fill_identity_once(session: &mut ProjectSession) {
    match vodsmith_media::identity::fill_identity(session) {
        Ok(r) if r.filled > 0 => {
            tracing::info!("filled the identity of {} asset(s)", r.filled);
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("could not fill in asset identities: {e}"),
    }
}

/// Opens the project for reading only: no lock, so it works while anything
/// else has the project open.
pub fn open_read(explicit: Option<&Path>) -> Result<ProjectSession> {
    let dir = find_dir(explicit)?;
    ProjectSession::open_read_only(&dir)
        .with_context(|| format!("cannot open the project in {}", dir.display()))
}

fn held_message(dir: &Path, pid: u32, port: Option<u16>, kind: LockKind) -> String {
    match kind {
        LockKind::Cli => {
            format!("another vodsmith command (pid {pid}) is still editing this project; try again")
        }
        LockKind::Mcp => format!(
            "the project is held by `vodsmith mcp` (pid {pid}); stop it, or make the change \
             through the agent"
        ),
        LockKind::App | LockKind::Unknown => {
            let port = match port
                .or_else(|| read_live_lock(&ProjectPaths::new(dir)).and_then(|l| l.port))
            {
                Some(p) => format!("API port {p}"),
                None => "no API port yet".to_string(),
            };
            format!(
                "the project is open in a running VODsmith (pid {pid}, {port}) that \
                 cannot be reached for this command; close it and try again"
            )
        }
    }
}
