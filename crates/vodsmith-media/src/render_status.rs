//! What is rendering right now, for the agent: every process that
//! renders (the editor's Export and render queue, `vodsmith queue run`)
//! writes `<config>/render-queue/active/<pid>.json` about once a second with
//! its renders' progress, and removes it when it has none. The MCP's
//! `render_status` reads them with the queue itself.
//!
//! A file whose process is gone, or that was not written for
//! [`STALE_SECS`], is ignored (a crash leaves it behind).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::library::write_atomic;

/// A status file older than this is from a process that stopped writing.
pub const STALE_SECS: u64 = 30;

/// One render in progress.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActiveRender {
    /// `export` (the Export dialog) or `queue` (a render queue entry).
    pub kind: String,
    /// The queue entry's id, for a queue render.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    /// What renders: the entry's label, or the output's name.
    pub label: String,
    pub out: PathBuf,
    /// `loading media`, `waiting for the GPU encoder`, `encoding`,
    /// `writing AAC`, `finishing`.
    pub stage: String,
    /// 0 to 1.
    pub fraction: f64,
    /// Unix seconds.
    pub started: u64,
}

/// One process's status file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusFile {
    pub pid: u32,
    /// Unix seconds of the last write.
    pub updated: u64,
    pub renders: Vec<ActiveRender>,
}

/// A render as `render_status` reports it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RenderReport {
    #[serde(flatten)]
    pub render: ActiveRender,
    pub percent: f64,
    pub elapsed_secs: u64,
    /// From the progress so far; none before 2 %.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_secs: Option<u64>,
    /// Bytes written so far (the temp file next to the output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub written_bytes: Option<u64>,
}

/// Unix seconds now.
pub use vodsmith_core::time::unix_secs as now;

/// `<config>/render-queue/active`.
pub fn default_dir() -> Option<PathBuf> {
    crate::library::config_dir().map(|d| d.join("render-queue").join("active"))
}

/// Writes this process's renders to `dir` (none: removes its file).
/// Failing is only logged: the status is a convenience.
pub fn publish_in(dir: &Path, renders: Vec<ActiveRender>) {
    let path = dir.join(format!("{}.json", std::process::id()));
    if renders.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let file = StatusFile {
        pid: std::process::id(),
        updated: now(),
        renders,
    };
    let write = || -> crate::error::Result<()> {
        std::fs::create_dir_all(dir).map_err(|e| crate::error::MediaError::io(dir, e))?;
        write_atomic(&path, &serde_json::to_vec_pretty(&file)?)
    };
    if let Err(e) = write() {
        tracing::debug!("render status: {e}");
    }
}

/// [`publish_in`] the user's config folder.
pub fn publish(renders: Vec<ActiveRender>) {
    if let Some(dir) = default_dir() {
        publish_in(&dir, renders);
    }
}

fn pid_alive(pid: u32) -> bool {
    Path::new("/proc").join(pid.to_string()).exists()
}

/// The renders in progress, from every live process's file in `dir`.
pub fn read_in(dir: &Path) -> Vec<RenderReport> {
    let now = now();
    let mut out: Vec<_> = read_with_pid_in(dir)
        .into_iter()
        .map(|(pid, r)| report(pid, r, now))
        .collect();
    out.sort_by_key(|r| r.render.started);
    out
}

/// The renders in progress in `dir` with the process rendering each (the
/// editor leaves out its own).
pub fn read_with_pid_in(dir: &Path) -> Vec<(u32, ActiveRender)> {
    let now = now();
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(bytes) = std::fs::read(e.path()) else {
            continue;
        };
        let Ok(f) = serde_json::from_slice::<StatusFile>(&bytes) else {
            continue;
        };
        if !pid_alive(f.pid) || now.saturating_sub(f.updated) > STALE_SECS {
            continue;
        }
        out.extend(f.renders.into_iter().map(|r| (f.pid, r)));
    }
    out
}

/// [`read_in`] the user's config folder.
pub fn read() -> Vec<RenderReport> {
    default_dir().map(|d| read_in(&d)).unwrap_or_default()
}

/// The file the engine is encoding into for `out`, rendered by `pid`: its
/// staging folder beside the output is `.<out name>.<pid>-<n>.render/`
/// with `render.mov` inside (see `vodsmith_engine`'s `Staging`).
fn staged_encode(out: &Path, pid: u32) -> Option<PathBuf> {
    let parent = match out.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let prefix = format!(".{}.{pid}-", out.file_name()?.to_string_lossy());
    std::fs::read_dir(parent)
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with(&prefix) && n.ends_with(".render")
        })
        .map(|e| e.path().join("render.mov"))
        .find(|p| p.is_file())
}

fn report(pid: u32, render: ActiveRender, now: u64) -> RenderReport {
    let elapsed = now.saturating_sub(render.started);
    let f = render.fraction.clamp(0.0, 1.0);
    let eta_secs = (f >= 0.02).then(|| ((elapsed as f64) * (1.0 - f) / f).round() as u64);
    // The engine encodes into its staging folder, then writes the output.
    let written_bytes = staged_encode(&render.out, pid)
        .into_iter()
        .chain([render.out.clone()])
        .find_map(|p| std::fs::metadata(p).ok().map(|m| m.len()));
    RenderReport {
        percent: (f * 1000.0).round() / 10.0,
        elapsed_secs: elapsed,
        eta_secs,
        written_bytes,
        render,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(fraction: f64, started: u64) -> ActiveRender {
        ActiveRender {
            kind: "queue".into(),
            entry: Some("q2".into()),
            label: "Spirit of Brightvale #2".into(),
            out: PathBuf::from("/nonexistent/soh-02.mp4"),
            stage: "encoding".into(),
            fraction,
            started,
        }
    }

    #[test]
    fn a_published_render_is_read_with_its_eta_and_cleared() {
        let t = tempfile::tempdir().unwrap();
        publish_in(t.path(), vec![render(0.25, now() - 100)]);
        let r = read_in(t.path());
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].percent, 25.0);
        let eta = r[0].eta_secs.unwrap();
        assert!((299..=301).contains(&eta), "{eta}");
        publish_in(t.path(), Vec::new());
        assert!(read_in(t.path()).is_empty());
    }

    #[test]
    fn a_dead_or_silent_process_is_ignored() {
        let t = tempfile::tempdir().unwrap();
        let write = |pid: u32, updated: u64| {
            let f = StatusFile {
                pid,
                updated,
                renders: vec![render(0.5, now())],
            };
            std::fs::write(
                t.path().join(format!("{pid}.json")),
                serde_json::to_vec(&f).unwrap(),
            )
            .unwrap();
        };
        write(u32::MAX - 1, now());
        write(std::process::id(), now() - STALE_SECS - 5);
        assert!(read_in(t.path()).is_empty());
    }

    #[test]
    fn written_bytes_come_from_the_renders_own_staging_folder() {
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("ep.mp4");
        // A look-alike of the old fixed name and another process's render
        // are not this render's.
        std::fs::write(t.path().join("ep.mp4.render.mov"), [0u8; 3]).unwrap();
        let other = t.path().join(".ep.mp4.999999-0.render");
        std::fs::create_dir(&other).unwrap();
        std::fs::write(other.join("render.mov"), [0u8; 5]).unwrap();
        assert_eq!(staged_encode(&out, 4242), None);
        let ours = t.path().join(".ep.mp4.4242-7.render");
        std::fs::create_dir(&ours).unwrap();
        std::fs::write(ours.join("render.mov"), [0u8; 11]).unwrap();
        assert_eq!(staged_encode(&out, 4242), Some(ours.join("render.mov")));
        let r = ActiveRender {
            out: out.clone(),
            ..render(0.5, now())
        };
        assert_eq!(report(4242, r, now()).written_bytes, Some(11));
    }
}
