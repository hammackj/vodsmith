//! What every test that runs the `vodsmith` binary shares: [`vodsmith`], a
//! `Command` that can never reach the user's config, cache, runtime folder,
//! home or desktop. A test sets its own `VODSMITH_CONFIG_DIR`,
//! `VODSMITH_LIBRARY_DIR`, `HOME`, ... on top where it checks them.
//!
//! - config, library, data, state and `HOME`: one folder per test process
//!   under `target/tmp/vodsmith-tests/` (removed by a later run once the
//!   process is gone);
//! - `XDG_RUNTIME_DIR`: a fresh one per command (0700), so no test sees
//!   another's live files;
//! - `XDG_CACHE_HOME`: `target/tmp/vodsmith-test-cache`, kept between runs so
//!   GStreamer does not rebuild its plugin registry for every command;
//! - `CUDA_CACHE_PATH`: beside it, instead of `~/.nv`;
//! - `VODSMITH_NO_DESKTOP`: no notifications, browser or programs started;
//! - `VODSMITH_MODELS_DIR`: the Whisper models as this process sees them
//!   (read only), so transcription tests still find them.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// `target/tmp`.
fn target_tmp() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
}

/// This test process's folder.
fn process_root() -> &'static Path {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let base = target_tmp().join("vodsmith-tests");
        remove_stale(&base);
        let root = base.join(std::process::id().to_string());
        for sub in ["config", "library", "home", "data", "state"] {
            std::fs::create_dir_all(root.join(sub)).expect("test folder");
        }
        root
    })
}

/// Folders of earlier test processes that are gone.
fn remove_stale(base: &Path) {
    let Ok(rd) = std::fs::read_dir(base) else {
        return;
    };
    for e in rd.flatten() {
        let gone = e
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|pid| !Path::new("/proc").join(pid.to_string()).exists());
        if gone {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// A runtime folder of its own.
fn fresh_runtime() -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = process_root().join(format!("run-{}", SEQ.fetch_add(1, Ordering::Relaxed)));
    std::fs::create_dir_all(&dir).expect("runtime folder");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .expect("runtime folder mode");
    }
    dir
}

/// Points `c` at the test folders (see the module docs).
pub fn isolate(c: &mut Command) -> &mut Command {
    let root = process_root();
    c.env("HOME", root.join("home"))
        .env("VODSMITH_CONFIG_DIR", root.join("config"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("VODSMITH_LIBRARY_DIR", root.join("library"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_RUNTIME_DIR", fresh_runtime())
        .env("XDG_CACHE_HOME", target_tmp().join("vodsmith-test-cache"))
        // The NVIDIA driver's kernel cache, else `~/.nv`.
        .env(
            "CUDA_CACHE_PATH",
            target_tmp().join("vodsmith-test-cache").join("nv"),
        )
        .env("VODSMITH_NO_DESKTOP", "1");
    // The user's models, found without moving any folder of theirs.
    if std::env::var_os("VODSMITH_MODELS_DIR").is_none()
        && let Some(models) = vodsmith_media::dirs::peek_data_dir().map(|d| d.join("models"))
    {
        c.env("VODSMITH_MODELS_DIR", models);
    }
    c
}

/// The `vodsmith` binary, isolated.
pub fn vodsmith() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_vodsmith"));
    isolate(&mut c);
    c
}
