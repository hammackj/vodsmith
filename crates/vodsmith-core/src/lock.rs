//! `.vodsmith/lock`: who has the project open (decision Q13).
//!
//! The editor app holds the lock while a project is open and records the port
//! of its local API in it. The CLI and the MCP bridge read the lock
//! ([`read_lock`]) to find a running app and talk to it; if there is none they
//! take the lock themselves ([`acquire`]) and open the project file directly.
//!
//! The file holds JSON `{ "pid", "port", "started_at" }`, where `started_at`
//! is Unix milliseconds. It only says who the owner is; ownership itself is a
//! kernel lock (`flock`) on `.vodsmith/lock.excl`, taken without
//! waiting and held on one open file for the whole session. That file is
//! never removed or replaced, so two openers after a crash cannot both win
//! (the kernel lets exactly one in) and a slow owner's lock cannot be taken
//! from it; the kernel drops it when the owner exits, crash or not. The
//! owner writes `lock` (atomically) after it holds the kernel lock.
//!
//! A `lock` naming a live process other than the kernel lock's owner is an
//! older VODsmith that only knew the file: it counts as held. A recycled pid
//! can make such a stale file look live (the user can delete it). Linux-only
//! (`/proc`), like the rest of the target.

use std::fs::{self, File, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::io::ProjectPaths;

/// The contents of the lock file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockInfo {
    pub pid: u32,
    /// The API server's port, once it is listening.
    pub port: Option<u16>,
    /// Unix milliseconds.
    pub started_at: i64,
    /// What kind of process holds the lock (absent in old lock files).
    #[serde(default)]
    pub kind: LockKind,
}

/// The kind of process holding a project lock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LockKind {
    /// Not recorded (an old lock file).
    #[default]
    Unknown,
    /// The editor app.
    App,
    /// A short-lived CLI command.
    Cli,
    /// `vodsmith mcp`, which holds the project for a whole session.
    Mcp,
}

static PROCESS_KIND: std::sync::OnceLock<LockKind> = std::sync::OnceLock::new();

/// Sets the kind this process records in locks it takes (once, at startup;
/// the default is [`LockKind::App`]).
pub fn set_process_kind(kind: LockKind) {
    let _ = PROCESS_KIND.set(kind);
}

#[derive(Debug, thiserror::Error)]
pub enum LockError {
    /// Another live process has the project open.
    #[error("the project is already open in process {pid}{}", port_suffix(*port))]
    Held {
        pid: u32,
        port: Option<u16>,
        kind: LockKind,
    },
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

fn port_suffix(port: Option<u16>) -> String {
    port.map(|p| format!(" (API on port {p})"))
        .unwrap_or_default()
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> LockError + '_ {
    move |source| LockError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Holds the lock; the file is removed when this is dropped, then the
/// kernel lock goes with the open file.
#[derive(Debug)]
pub struct LockGuard {
    path: PathBuf,
    info: LockInfo,
    /// `lock.excl`, locked exclusively while this lives.
    _excl: File,
}

impl LockGuard {
    pub fn info(&self) -> &LockInfo {
        &self.info
    }

    /// Records the API port once the server is bound. The file is replaced
    /// atomically, so a reader sees the old or the new contents, never a mix.
    pub fn update_port(&mut self, port: u16) -> Result<(), LockError> {
        let updated = LockInfo {
            port: Some(port),
            ..self.info.clone()
        };
        write_atomic(&self.path, &updated)?;
        self.info = updated;
        Ok(())
    }

    /// Releases the lock now and reports a failure to remove the file
    /// (dropping it ignores that).
    pub fn release(self) -> Result<(), LockError> {
        // `Drop` runs afterwards and finds nothing left to remove.
        self.remove()
    }

    /// Removes the file, but only if it is still ours: if another process
    /// replaced a lock it took for stale, leave theirs alone.
    fn remove(&self) -> Result<(), LockError> {
        match read_file(&self.path) {
            Some(on_disk)
                if on_disk.pid == self.info.pid && on_disk.started_at == self.info.started_at =>
            {
                match fs::remove_file(&self.path) {
                    Err(e) if e.kind() != ErrorKind::NotFound => Err(io_err(&self.path)(e)),
                    _ => Ok(()),
                }
            }
            _ => Ok(()),
        }
    }
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        let _ = self.remove();
    }
}

fn encode(info: &LockInfo) -> Vec<u8> {
    let mut json = serde_json::to_vec(info).expect("lock info serializes");
    json.push(b'\n');
    json
}

fn read_file(path: &Path) -> Option<LockInfo> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Whether a process with this pid exists.
fn pid_alive(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The lock as it is on disk, whether or not its owner is still alive.
/// `None` if there is no lock or the file is unreadable or half-written.
///
/// To find a *running* app, use [`read_live_lock`].
pub fn read_lock(paths: &ProjectPaths) -> Option<LockInfo> {
    read_file(&paths.lock_file())
}

/// Like [`read_lock`], but `None` if the owner is gone (a stale lock).
pub fn read_live_lock(paths: &ProjectPaths) -> Option<LockInfo> {
    read_lock(paths).filter(|l| pid_alive(l.pid))
}

/// The file whose kernel lock is the project lock (never removed).
pub fn exclusion_file(paths: &ProjectPaths) -> PathBuf {
    paths.state_dir().join("lock.excl")
}

/// Takes the lock for this process, with `port` if the API is already
/// listening (usually `None`; see [`LockGuard::update_port`]).
pub fn acquire(paths: &ProjectPaths, port: Option<u16>) -> Result<LockGuard, LockError> {
    let path = paths.lock_file();
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io_err(dir))?;
    }
    let excl_path = exclusion_file(paths);
    let excl = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&excl_path)
        .map_err(io_err(&excl_path))?;
    let held = |other: Option<LockInfo>| LockError::Held {
        pid: other.as_ref().map_or(0, |o| o.pid),
        port: other.as_ref().and_then(|o| o.port),
        kind: other.map_or(LockKind::Unknown, |o| o.kind),
    };
    // Busy with no `lock` to name the owner is a handover: the owner is
    // still writing `lock`, or has just let go while a child it forked
    // still shares the open file until it execs. Either way it settles in
    // moments, so wait briefly instead of naming "process 0".
    let deadline = std::time::Instant::now() + HANDOVER_GRACE;
    loop {
        match excl.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                if let Some(owner) = read_file(&path) {
                    return Err(held(Some(owner)));
                }
                if std::time::Instant::now() >= deadline {
                    return Err(held(None));
                }
                sleep(Duration::from_millis(10));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(io_err(&excl_path)(e)),
        }
    }
    // Ours now. A `lock` left by a crash is replaced; one naming a live
    // process is an older VODsmith holding the file alone.
    match read_file(&path) {
        Some(other) if pid_alive(other.pid) => return Err(held(Some(other))),
        Some(_) => tracing::warn!("replacing a stale project lock at {}", path.display()),
        None => {}
    }
    let info = LockInfo {
        pid: std::process::id(),
        port,
        started_at: now_ms(),
        kind: PROCESS_KIND.get().copied().unwrap_or(LockKind::App),
    };
    write_atomic(&path, &info)?;
    Ok(LockGuard {
        path,
        info,
        _excl: excl,
    })
}

/// Writes `lock` through a temp file and a rename: readers see all of it
/// or none. Only the kernel lock's owner writes it.
fn write_atomic(path: &Path, info: &LockInfo) -> Result<(), LockError> {
    crate::atomic::write_atomic(path, &path.with_extension("tmp"), &encode(info))
        .map_err(|(path, source)| LockError::Io { path, source })
}

/// How long [`acquire`] waits on a busy kernel lock that no `lock` file
/// names yet before calling the project held.
const HANDOVER_GRACE: Duration = Duration::from_secs(1);

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> (tempfile::TempDir, ProjectPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(dir.path());
        (dir, paths)
    }

    /// A pid that cannot exist: above Linux's maximum (2^22).
    const DEAD_PID: u32 = u32::MAX - 1;

    fn write_lock(paths: &ProjectPaths, info: &LockInfo) {
        fs::create_dir_all(paths.state_dir()).unwrap();
        fs::write(paths.lock_file(), encode(info)).unwrap();
    }

    #[test]
    fn acquire_and_release() {
        let (_dir, paths) = paths();
        assert_eq!(read_lock(&paths), None);
        let guard = acquire(&paths, None).unwrap();
        let on_disk = read_lock(&paths).unwrap();
        assert_eq!(on_disk.pid, std::process::id());
        assert_eq!(on_disk.port, None);
        assert!(on_disk.started_at > 0);
        assert_eq!(&on_disk, guard.info());
        assert_eq!(read_live_lock(&paths), Some(on_disk));
        drop(guard);
        assert!(!paths.lock_file().exists());
        assert_eq!(read_lock(&paths), None);
        // And it can be taken again.
        acquire(&paths, Some(8080)).unwrap().release().unwrap();
        assert!(!paths.lock_file().exists());
    }

    #[test]
    fn held_by_a_live_process() {
        let (_dir, paths) = paths();
        // Our own pid is certainly alive.
        let held = LockInfo {
            pid: std::process::id(),
            port: Some(4242),
            started_at: 1,
            kind: LockKind::Unknown,
        };
        write_lock(&paths, &held);
        match acquire(&paths, None) {
            Err(LockError::Held { pid, port, .. }) => {
                assert_eq!((pid, port), (std::process::id(), Some(4242)));
            }
            other => panic!("{other:?}"),
        }
        // The held lock was not touched.
        assert_eq!(read_lock(&paths), Some(held));
        let msg = acquire(&paths, None).unwrap_err().to_string();
        assert!(
            msg.contains("already open") && msg.contains("4242"),
            "{msg}"
        );
    }

    #[test]
    fn second_acquire_in_the_same_process_fails() {
        let (_dir, paths) = paths();
        let _guard = acquire(&paths, None).unwrap();
        assert!(matches!(acquire(&paths, None), Err(LockError::Held { .. })));
    }

    #[test]
    fn stale_lock_is_replaced() {
        let (_dir, paths) = paths();
        write_lock(
            &paths,
            &LockInfo {
                pid: DEAD_PID,
                port: Some(1),
                started_at: 1,
                kind: LockKind::Unknown,
            },
        );
        assert_eq!(read_live_lock(&paths), None);
        assert!(read_lock(&paths).is_some());
        let guard = acquire(&paths, None).unwrap();
        assert_eq!(guard.info().pid, std::process::id());
        assert_eq!(read_lock(&paths).unwrap().pid, std::process::id());
        assert_eq!(read_lock(&paths).unwrap().port, None);
    }

    #[test]
    fn garbage_lock_is_replaced() {
        let (_dir, paths) = paths();
        fs::create_dir_all(paths.state_dir()).unwrap();
        fs::write(paths.lock_file(), b"not json").unwrap();
        assert_eq!(read_lock(&paths), None);
        drop(acquire(&paths, None).unwrap());
        // An empty file (created but not yet written) that stays empty.
        fs::write(paths.lock_file(), b"").unwrap();
        drop(acquire(&paths, None).unwrap());
    }

    #[test]
    fn update_port_is_visible_to_readers() {
        let (_dir, paths) = paths();
        let mut guard = acquire(&paths, None).unwrap();
        guard.update_port(9000).unwrap();
        assert_eq!(read_lock(&paths).unwrap().port, Some(9000));
        assert_eq!(guard.info().port, Some(9000));
        assert!(!paths.lock_file().with_extension("tmp").exists());
        // Still ours: a competitor is turned away and drop cleans up.
        assert!(acquire(&paths, None).is_err());
        drop(guard);
        assert!(!paths.lock_file().exists());
    }

    #[test]
    fn drop_leaves_a_lock_someone_else_took_over() {
        let (_dir, paths) = paths();
        let guard = acquire(&paths, None).unwrap();
        // Another process decided ours was stale and replaced it.
        let theirs = LockInfo {
            pid: std::process::id(),
            port: Some(1),
            started_at: guard.info().started_at + 1,
            kind: LockKind::Unknown,
        };
        write_lock(&paths, &theirs);
        drop(guard);
        assert_eq!(read_lock(&paths), Some(theirs));
    }

    #[test]
    fn lock_file_json_shape() {
        let (_dir, paths) = paths();
        let _g = acquire(&paths, Some(7)).unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(paths.lock_file()).unwrap()).unwrap();
        assert_eq!(v["port"], 7);
        assert!(v["pid"].is_u64() && v["started_at"].is_i64());
    }

    #[test]
    fn old_lock_files_without_a_kind_still_parse() {
        let (_dir, paths) = paths();
        fs::create_dir_all(paths.state_dir()).unwrap();
        fs::write(
            paths.lock_file(),
            format!(
                "{{\"pid\":{},\"port\":null,\"started_at\":1}}\n",
                std::process::id()
            ),
        )
        .unwrap();
        assert_eq!(read_lock(&paths).unwrap().kind, LockKind::Unknown);
        assert!(matches!(
            acquire(&paths, None),
            Err(LockError::Held {
                kind: LockKind::Unknown,
                ..
            })
        ));
    }

    #[test]
    fn after_a_crash_exactly_one_of_many_openers_wins() {
        for _ in 0..20 {
            let (_dir, paths) = paths();
            write_lock(
                &paths,
                &LockInfo {
                    pid: DEAD_PID,
                    port: None,
                    started_at: 1,
                    kind: LockKind::App,
                },
            );
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    let (b, p) = (barrier.clone(), paths.clone());
                    std::thread::spawn(move || {
                        b.wait();
                        acquire(&p, None)
                    })
                })
                .collect();
            // Every guard is kept until all have tried.
            let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
            let won = results.iter().filter(|r| r.is_ok()).count();
            assert_eq!(won, 1, "{results:?}");
        }
    }

    #[test]
    fn a_live_owner_keeps_its_lock_whatever_the_file_says() {
        let (_dir, paths) = paths();
        let guard = acquire(&paths, None).unwrap();
        // The file looks stale (a dead pid) or is garbage: still held.
        for bad in [
            encode(&LockInfo {
                pid: DEAD_PID,
                port: None,
                started_at: 1,
                kind: LockKind::App,
            }),
            b"{".to_vec(),
        ] {
            fs::write(paths.lock_file(), bad).unwrap();
            assert!(matches!(acquire(&paths, None), Err(LockError::Held { .. })));
        }
        drop(guard);
        // Released with the guard: the next opener gets it.
        acquire(&paths, None).unwrap();
        assert!(exclusion_file(&paths).exists(), "never removed");
    }

    #[test]
    fn a_lock_let_go_moments_later_is_taken_not_called_process_0() {
        let (_dir, paths) = paths();
        let guard = acquire(&paths, None).unwrap();
        // Nothing names the owner (as while it writes `lock`, or after it let
        // go while a forked child still shares the kernel lock).
        fs::remove_file(paths.lock_file()).unwrap();
        let release = std::thread::spawn(move || {
            sleep(Duration::from_millis(150));
            drop(guard);
        });
        let got = acquire(&paths, None);
        release.join().unwrap();
        assert_eq!(got.unwrap().info().pid, std::process::id());
    }
}
