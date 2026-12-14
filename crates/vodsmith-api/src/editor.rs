//! The editor's request box: how the agent asks the
//! running editor to do something that is the editor's to do (start the
//! render queue, open an episode), whether or not an episode is open.
//!
//! The editor says it is running in `editor.json` (its pid) beside the live
//! file, from start to exit. A request is a file in `requests/`
//! (`<id>.req.json`, written atomically) addressed to that pid; the editor
//! looks every half second, removes it, does it and writes the answer as
//! `<id>.ans.json`, which the asker reads and removes. A request nobody
//! answered in time is taken back (removed) and reported as such, so an
//! editor that comes up later does not act on something stale.
//!
//! The folder is 0700 and every file in it 0600 (see [`crate::private_fs`]);
//! a request id is digits and dashes only, as [`Channel::ask`] makes them,
//! so a planted request cannot steer the answer file out of `requests/`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// What the agent can ask of the editor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    /// Render the waiting queue entries, like the queue window's Render all.
    StartRenderQueue,
    /// Open this project folder (an episode, a video, an outro).
    Open {
        dir: PathBuf,
        /// Close another open project for it; otherwise that is refused.
        #[serde(default)]
        replace: bool,
    },
}

/// The editor's answer.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Answer {
    pub ok: bool,
    /// What happened, or why not.
    pub message: String,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub data: serde_json::Value,
}

impl Answer {
    pub fn done(message: impl Into<String>) -> Answer {
        Answer {
            ok: true,
            message: message.into(),
            data: serde_json::Value::Null,
        }
    }

    pub fn refused(message: impl Into<String>) -> Answer {
        Answer {
            ok: false,
            message: message.into(),
            data: serde_json::Value::Null,
        }
    }
}

/// A request as it is filed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Filed {
    pub id: String,
    /// The editor it is for.
    pub to: u32,
    /// Who asked.
    pub from: u32,
    #[serde(flatten)]
    pub request: Request,
}

/// `editor.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorInfo {
    pub pid: u32,
    /// Unix seconds.
    pub started: u64,
}

/// Why a request got no answer.
#[derive(Debug, thiserror::Error)]
pub enum AskError {
    #[error(
        "the VODsmith editor is not running; ask the user to start it (or to run it \
         themselves: `vodsmith queue run` renders the queue without the editor)"
    )]
    NoEditor,
    #[error("the VODsmith editor did not answer within {0} s (it may be busy or showing a dialog)")]
    NoAnswer(u64),
    #[error("cannot reach the editor: {0}")]
    Io(#[from] std::io::Error),
}

/// The request box in a folder: the per-user runtime folder (beside the
/// live file), or a test's.
#[derive(Clone, Debug)]
pub struct Channel {
    dir: PathBuf,
}

use crate::private_fs::{pid_alive, write_private_atomic as write_atomic};
use vodsmith_core::time::unix_secs as now;

/// Whether `id` is one [`Channel::ask`] could have made: digits and
/// dashes, nothing that reaches outside `requests/`.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

impl Channel {
    /// The user's: `$XDG_RUNTIME_DIR/vodsmith/` (else the config folder).
    pub fn user() -> Option<Channel> {
        let live = crate::live::default_path()?;
        Some(Channel::at(live.parent()?.to_path_buf()))
    }

    pub fn at(dir: PathBuf) -> Channel {
        Channel { dir }
    }

    fn editor_file(&self) -> PathBuf {
        self.dir.join("editor.json")
    }

    fn requests(&self) -> PathBuf {
        self.dir.join("requests")
    }

    /// The running editor, if one is.
    pub fn editor(&self) -> Option<EditorInfo> {
        let info: EditorInfo =
            serde_json::from_slice(&std::fs::read(self.editor_file()).ok()?).ok()?;
        pid_alive(info.pid, info.started).then_some(info)
    }

    /// Asks the running editor and waits up to `wait` for its answer.
    pub fn ask(&self, request: Request, wait: Duration) -> Result<Answer, AskError> {
        let editor = self.editor().ok_or(AskError::NoEditor)?;
        let id = format!(
            "{}-{}-{}",
            std::process::id(),
            now(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let filed = Filed {
            id: id.clone(),
            to: editor.pid,
            from: std::process::id(),
            request,
        };
        let req = self.requests().join(format!("{id}.req.json"));
        let ans = self.requests().join(format!("{id}.ans.json"));
        write_atomic(
            &req,
            &serde_json::to_vec(&filed).map_err(std::io::Error::other)?,
        )?;
        let until = Instant::now() + wait;
        loop {
            if let Ok(bytes) = std::fs::read(&ans) {
                let _ = std::fs::remove_file(&ans);
                return serde_json::from_slice(&bytes)
                    .map_err(|e| AskError::Io(std::io::Error::other(e)));
            }
            if Instant::now() >= until || !pid_alive(editor.pid, editor.started) {
                // Taken back. If the editor took it meanwhile, its answer
                // comes anyway: look once more.
                let taken_back = std::fs::remove_file(&req).is_ok();
                if !taken_back {
                    std::thread::sleep(Duration::from_millis(200));
                    if let Ok(bytes) = std::fs::read(&ans) {
                        let _ = std::fs::remove_file(&ans);
                        return serde_json::from_slice(&bytes)
                            .map_err(|e| AskError::Io(std::io::Error::other(e)));
                    }
                }
                return Err(if pid_alive(editor.pid, editor.started) {
                    AskError::NoAnswer(wait.as_secs())
                } else {
                    AskError::NoEditor
                });
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// The editor's side: says it runs, takes its requests, answers them.
/// Removes `editor.json` on drop (unless another editor took it over).
#[derive(Debug, Default)]
pub struct EditorBox {
    channel: Option<Channel>,
    last_look: Option<Instant>,
}

/// How often the editor looks for requests.
pub const LOOK_EVERY: Duration = Duration::from_millis(500);

impl EditorBox {
    /// Nothing, ever (tests, headless runs).
    pub fn disabled() -> EditorBox {
        EditorBox::default()
    }

    /// Announces this process as the editor in `channel`.
    pub fn open(channel: Channel) -> EditorBox {
        let info = EditorInfo {
            pid: std::process::id(),
            started: now(),
        };
        match serde_json::to_vec(&info)
            .map_err(std::io::Error::other)
            .and_then(|b| write_atomic(&channel.editor_file(), &b))
        {
            Ok(()) => {}
            Err(e) => tracing::warn!("cannot write {}: {e}", channel.editor_file().display()),
        }
        EditorBox {
            channel: Some(channel),
            last_look: None,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.channel.is_some()
    }

    /// The requests for this editor, at most every [`LOOK_EVERY`]. Each is
    /// removed from the box as it is taken; requests for an editor that is
    /// gone are cleared away.
    pub fn take(&mut self) -> Vec<Filed> {
        let Some(ch) = &self.channel else {
            return Vec::new();
        };
        if self.last_look.is_some_and(|t| t.elapsed() < LOOK_EVERY) {
            return Vec::new();
        }
        self.last_look = Some(Instant::now());
        let Ok(rd) = std::fs::read_dir(ch.requests()) else {
            return Vec::new();
        };
        let me = std::process::id();
        let mut out = Vec::new();
        for e in rd.flatten() {
            let path = e.path();
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if !name.ends_with(".req.json") || name.starts_with('.') {
                continue;
            }
            let Some(filed) = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Filed>(&b).ok())
            else {
                continue;
            };
            if !valid_id(&filed.id) {
                tracing::warn!("ignoring a request with a bad id in {}", path.display());
                let _ = std::fs::remove_file(&path);
                continue;
            }
            if filed.to != me {
                if !pid_alive(filed.to, 0) || !pid_alive(filed.from, 0) {
                    let _ = std::fs::remove_file(&path);
                }
                continue;
            }
            // Whoever removes it owns it: the asker may have taken it back.
            if std::fs::remove_file(&path).is_ok() {
                out.push(filed);
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Answers request `id`.
    pub fn answer(&self, id: &str, answer: &Answer) {
        let Some(ch) = &self.channel else { return };
        if !valid_id(id) {
            tracing::warn!("not answering a request with a bad id");
            return;
        }
        let path = ch.requests().join(format!("{id}.ans.json"));
        let r = serde_json::to_vec(answer)
            .map_err(std::io::Error::other)
            .and_then(|b| write_atomic(&path, &b));
        if let Err(e) = r {
            tracing::warn!("cannot answer the agent's request: {e}");
        }
    }
}

impl Drop for EditorBox {
    fn drop(&mut self) {
        let Some(ch) = &self.channel else { return };
        let path = ch.editor_file();
        let ours = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<EditorInfo>(&b).ok())
            .is_none_or(|i| i.pid == std::process::id());
        if ours {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_reaches_the_editor_and_its_answer_comes_back() {
        let t = tempfile::tempdir().unwrap();
        let ch = Channel::at(t.path().to_path_buf());
        assert!(matches!(
            ch.ask(Request::StartRenderQueue, Duration::from_millis(100)),
            Err(AskError::NoEditor)
        ));
        let mut ed = EditorBox::open(ch.clone());
        assert_eq!(ch.editor().unwrap().pid, std::process::id());
        let asker = {
            let ch = ch.clone();
            std::thread::spawn(move || {
                ch.ask(
                    Request::Open {
                        dir: "/x".into(),
                        replace: false,
                    },
                    Duration::from_secs(5),
                )
            })
        };
        let filed = loop {
            ed.last_look = None;
            let mut got = ed.take();
            if let Some(f) = got.pop() {
                break f;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(
            filed.request,
            Request::Open {
                dir: "/x".into(),
                replace: false
            }
        );
        ed.answer(&filed.id, &Answer::done("opened"));
        let a = asker.join().unwrap().unwrap();
        assert!(a.ok);
        assert_eq!(a.message, "opened");
        // Nothing is left behind.
        assert_eq!(
            std::fs::read_dir(t.path().join("requests"))
                .unwrap()
                .count(),
            0
        );
        drop(ed);
        assert!(ch.editor().is_none(), "editor.json goes with the editor");
    }

    #[test]
    fn an_unanswered_request_is_taken_back() {
        let t = tempfile::tempdir().unwrap();
        let ch = Channel::at(t.path().to_path_buf());
        let mut ed = EditorBox::open(ch.clone());
        let r = ch.ask(Request::StartRenderQueue, Duration::from_millis(150));
        assert!(matches!(r, Err(AskError::NoAnswer(_))));
        ed.last_look = None;
        assert!(ed.take().is_empty(), "a later look does not act on it");
    }

    #[test]
    fn a_request_with_a_path_in_its_id_is_dropped_unanswered() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let ch = Channel::at(t.path().join("rt"));
        let mut ed = EditorBox::open(ch.clone());
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&t.path().join("rt")), 0o700);
        assert_eq!(mode(&t.path().join("rt/editor.json")), 0o600);
        for id in ["../../escape", "a/b", "", "1-2/../3"] {
            let filed = Filed {
                id: id.into(),
                to: std::process::id(),
                from: std::process::id(),
                request: Request::StartRenderQueue,
            };
            let req = ch.requests().join(format!("{}.req.json", id.len()));
            write_atomic(&req, &serde_json::to_vec(&filed).unwrap()).unwrap();
            ed.last_look = None;
            assert!(ed.take().is_empty(), "{id:?} is refused");
            assert!(!req.exists(), "{id:?} is cleared away");
            ed.answer(id, &Answer::done("no"));
        }
        assert!(!t.path().join("escape.ans.json").exists());
        assert_eq!(std::fs::read_dir(ch.requests()).unwrap().count(), 0);
        assert!(valid_id("123-1700000000-4"));
    }

    #[test]
    fn requests_parse_as_filed() {
        let f: Filed = serde_json::from_str(
            r#"{"id":"1","to":2,"from":3,"action":"open","dir":"/a/b","replace":true}"#,
        )
        .unwrap();
        assert_eq!(
            f.request,
            Request::Open {
                dir: "/a/b".into(),
                replace: true
            }
        );
        let s: Filed =
            serde_json::from_str(r#"{"id":"1","to":2,"from":3,"action":"start_render_queue"}"#)
                .unwrap();
        assert_eq!(s.request, Request::StartRenderQueue);
    }
}
