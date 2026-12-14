//! The live file: which episode the running editor has open and how
//! to reach its API.
//!
//! The editor writes it when an episode opens and removes it when the episode
//! closes or the editor exits; `vodsmith mcp` without `--project` reads it on
//! every tool call, so the agent follows the user from episode to episode.
//! It lives in the per-user runtime directory (`$XDG_RUNTIME_DIR/vodsmith/
//! live.json`), or the config directory when there is none. A file whose pid
//! is gone (the editor crashed), or now belongs to another process, is
//! ignored. The folder is 0700 and the files 0600 (they name the token).

use std::path::{Path, PathBuf};

use crate::private_fs::{pid_alive, write_private_atomic};
use vodsmith_core::time::unix_secs as unix_now;

use serde::{Deserialize, Serialize};

/// The contents of `live.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveInfo {
    /// The editor's process id.
    pub pid: u32,
    /// The open episode's API port on 127.0.0.1.
    pub port: u16,
    /// Where the bearer token for that API is (`<episode>/.vodsmith/api-token`).
    pub token_path: PathBuf,
    /// The open episode's folder.
    pub episode_dir: PathBuf,
    /// When it was written (Unix seconds; 0 in older files): tells a
    /// recycled pid from the editor's.
    #[serde(default)]
    pub started: u64,
}

/// The default place of the live file for this user, if any directory exists.
pub fn default_path() -> Option<PathBuf> {
    Some(vodsmith_media::dirs::runtime_dir()?.join("live.json"))
}

/// Why there is no editor to follow.
#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error(
        "no episode is open in the VODsmith editor; open one in the editor (the library \
         tools list_series, create_series, list_episodes and create_episode work without one)"
    )]
    NotRunning,
    #[error("cannot read the editor's API token {0}: {1}")]
    Token(PathBuf, std::io::Error),
}

/// The live file at `path` if its editor is still running.
pub fn read_live(path: &Path) -> Option<LiveInfo> {
    let info: LiveInfo = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    pid_alive(info.pid, info.started).then_some(info)
}

/// The editor's side: writes and removes the live file.
#[derive(Debug, Default)]
pub struct LiveFile {
    path: Option<PathBuf>,
}

impl LiveFile {
    /// The user's live file.
    pub fn user() -> LiveFile {
        LiveFile {
            path: default_path(),
        }
    }

    /// A live file at `path` (tests).
    pub fn at(path: PathBuf) -> LiveFile {
        LiveFile { path: Some(path) }
    }

    /// Writes nothing, ever (tests and headless runs).
    pub fn disabled() -> LiveFile {
        LiveFile { path: None }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Records the open episode (atomic: temp file, fsync, rename).
    pub fn publish(&self, port: u16, token_path: PathBuf, episode_dir: PathBuf) {
        let Some(path) = &self.path else { return };
        let info = LiveInfo {
            pid: std::process::id(),
            port,
            token_path,
            episode_dir,
            started: unix_now(),
        };
        let written = serde_json::to_vec_pretty(&info)
            .map_err(std::io::Error::other)
            .and_then(|b| write_private_atomic(path, &b));
        if let Err(e) = written {
            tracing::warn!("cannot write the live file {}: {e}", path.display());
        }
    }

    /// Removes the file, unless another editor has taken it over.
    pub fn clear(&self) {
        let Some(path) = &self.path else { return };
        let ours = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<LiveInfo>(&b).ok())
            .is_none_or(|i| i.pid == std::process::id());
        if ours {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for LiveFile {
    fn drop(&mut self) {
        self.clear();
    }
}

// ----- the agents -----

/// An agent's own file, `<runtime>/vodsmith/agents/<pid>.json`: the running
/// `vodsmith mcp` says it is there and what it is doing in the background,
/// whether or not an episode is open, so the editor can show it on the
/// library page and in its Tasks window. Rewritten every few seconds;
/// removed when the agent goes. A file whose pid is gone, or that has not
/// been rewritten for [`AGENT_STALE_SECS`], is ignored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub pid: u32,
    /// Unix seconds.
    pub started: u64,
    pub updated: u64,
    /// The background work it was asked for, in order.
    #[serde(default)]
    pub work: Vec<AgentWork>,
}

/// One project the agent prepares (or an outro it renders).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentWork {
    pub path: PathBuf,
    /// `waiting`, `running`, `ready`, `failed`, `skipped` or `stopped`.
    pub state: String,
    /// 0..100 while running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u32>,
    /// What runs now, the errors, or why it was skipped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// An agent file not rewritten for this long is stale.
pub const AGENT_STALE_SECS: u64 = 30;

/// The folder of the agent files, beside the live file.
pub fn agents_dir() -> Option<PathBuf> {
    default_path().and_then(|p| p.parent().map(|d| d.join("agents")))
}

/// The agents running now, from the files in `dir`.
pub fn read_agents(dir: &Path) -> Vec<AgentInfo> {
    let now = unix_now();
    let mut out: Vec<AgentInfo> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .filter_map(|e| serde_json::from_slice::<AgentInfo>(&std::fs::read(e.path()).ok()?).ok())
        .filter(|a| {
            pid_alive(a.pid, a.started) && now.saturating_sub(a.updated) <= AGENT_STALE_SECS
        })
        .collect();
    out.sort_by_key(|a| a.started);
    out
}

/// This process's agent file; removed on drop.
#[derive(Debug)]
pub struct AgentFile {
    path: PathBuf,
    started: u64,
}

impl AgentFile {
    /// The file for this process in `dir` (nothing is written yet).
    pub fn in_dir(dir: &Path) -> AgentFile {
        AgentFile {
            path: dir.join(format!("{}.json", std::process::id())),
            started: unix_now(),
        }
    }

    /// Writes the file now, with `work`.
    pub fn write(&self, work: Vec<AgentWork>) {
        let info = AgentInfo {
            pid: std::process::id(),
            started: self.started,
            updated: unix_now(),
            work,
        };
        let bytes = match serde_json::to_vec_pretty(&info) {
            Ok(b) => b,
            Err(_) => return,
        };
        if let Err(e) = write_private_atomic(&self.path, &bytes) {
            tracing::debug!("cannot write the agent file {}: {e}", self.path.display());
        }
    }
}

impl Drop for AgentFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_read_clear_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("rt").join("live.json");
        let live = LiveFile::at(path.clone());
        assert!(read_live(&path).is_none());
        live.publish(4000, "/e/.vodsmith/api-token".into(), "/e".into());
        let info = read_live(&path).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
        }
        assert_eq!(info.port, 4000);
        assert_eq!(info.episode_dir, PathBuf::from("/e"));
        live.clear();
        assert!(!path.exists());
    }

    #[test]
    fn a_dead_pid_is_ignored_and_not_removed_by_someone_else() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("live.json");
        let stale = LiveInfo {
            pid: u32::MAX - 1,
            port: 1,
            token_path: "/t".into(),
            episode_dir: "/e".into(),
            started: 0,
        };
        std::fs::write(&path, serde_json::to_vec(&stale).unwrap()).unwrap();
        assert!(read_live(&path).is_none());
        // Another pid's file is not ours to remove.
        let other = LiveInfo { pid: 1, ..stale };
        std::fs::write(&path, serde_json::to_vec(&other).unwrap()).unwrap();
        LiveFile::at(path.clone()).clear();
        assert!(path.exists());
    }

    #[test]
    fn disabled_writes_nothing() {
        let live = LiveFile::disabled();
        live.publish(1, "/t".into(), "/e".into());
        live.clear();
        assert!(live.path().is_none());
    }

    #[test]
    fn an_agent_file_is_seen_while_it_lives() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("agents");
        assert!(read_agents(&dir).is_empty());
        let file = AgentFile::in_dir(&dir);
        file.write(vec![AgentWork {
            path: "/l/nome/episodes/ep008".into(),
            state: "running".into(),
            percent: Some(40),
            detail: None,
        }]);
        let seen = read_agents(&dir);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].pid, std::process::id());
        assert_eq!(seen[0].work[0].percent, Some(40));
        // A dead pid and a stale file are not agents.
        let dead = AgentInfo {
            pid: u32::MAX - 1,
            updated: unix_now(),
            ..Default::default()
        };
        std::fs::write(dir.join("1.json"), serde_json::to_vec(&dead).unwrap()).unwrap();
        let stale = AgentInfo {
            pid: 1,
            updated: unix_now() - AGENT_STALE_SECS - 5,
            ..Default::default()
        };
        std::fs::write(dir.join("2.json"), serde_json::to_vec(&stale).unwrap()).unwrap();
        assert_eq!(read_agents(&dir).len(), 1);
        drop(file);
        assert!(read_agents(&dir).is_empty());
    }
}
