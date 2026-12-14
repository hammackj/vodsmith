//! The AppImage updater in the editor: when VODsmith runs from its AppImage
//! and `updates.auto` is on (Settings), it looks for a newer release 10 s
//! after the start and then once a day, downloads and installs it on a
//! thread of its own, and says so in the top bar: "VODsmith 0.2.0 is
//! ready: Restart". Restart goes through the quit path (the dialog that asks
//! about running jobs included); once the window has closed,
//! [`restart_if_requested`] starts the new AppImage with the same arguments.
//!
//! Failures are logged and shown quietly in the same place; no dialog.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vodsmith_api::update::{self, Update};

/// The first check, after the start.
const FIRST_CHECK: Duration = Duration::from_secs(10);
/// Then once a day while the editor is open.
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// With `updates.auto` off: how often the setting is read again, so
/// turning it on takes effect without a restart.
const SETTING_POLL: Duration = Duration::from_secs(60);

/// Which AppImage this build updates to: the `-cuda` one for a
/// `transcribe-cuda` build, else the plain one. Set at compile time, so an
/// update never switches flavor.
pub const FLAVOR: update::Flavor = if cfg!(feature = "transcribe-cuda") {
    update::Flavor::Cuda
} else {
    update::Flavor::Cpu
};

/// The AppImage to start once the window has closed (Restart).
static RESTART: Mutex<Option<PathBuf>> = Mutex::new(None);

/// What the top bar shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    /// "Downloading VODsmith 0.2.0… 42 %".
    Downloading(String),
    /// Installed; the next start runs it.
    Ready { version: String, notes_url: String },
    /// The check or the download failed (the full error is the tooltip).
    Failed(String),
}

/// What a check thread found.
type Outcome = Result<Option<Update>, String>;

/// The download in progress: its version (once known) and bytes.
#[derive(Default)]
struct Progress {
    version: Mutex<Option<String>>,
    done: AtomicU64,
    total: AtomicU64,
}

pub struct Updater {
    /// The running AppImage; `None` for every other build (no checks).
    appimage: Option<PathBuf>,
    /// When the next check is due.
    next: Instant,
    /// A check (and download) running.
    rx: Option<Receiver<Outcome>>,
    progress: Arc<Progress>,
    /// Installed: no more checks this run.
    ready: Option<Update>,
    failed: Option<String>,
}

impl Updater {
    /// `appimage`: [`update::appimage_path`] (`None` turns the updater off).
    pub fn new(appimage: Option<PathBuf>) -> Self {
        Self {
            appimage,
            next: Instant::now() + FIRST_CHECK,
            rx: None,
            progress: Arc::default(),
            ready: None,
            failed: None,
        }
    }

    /// The running AppImage, if this is one.
    pub fn appimage(&self) -> Option<&Path> {
        self.appimage.as_deref()
    }

    /// Per frame: collects a finished check and starts the next one when
    /// it is due (and the setting allows it).
    pub fn update(&mut self, ctx: &egui::Context) {
        let Some(appimage) = self.appimage.clone() else {
            return;
        };
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok(r) => {
                    self.rx = None;
                    self.finish(r);
                }
                Err(TryRecvError::Empty) => {
                    ctx.request_repaint_after(Duration::from_millis(500));
                }
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.finish(Err("the update check stopped".into()));
                }
            }
        }
        if self.ready.is_some() || self.rx.is_some() {
            return;
        }
        let now = Instant::now();
        if now >= self.next {
            if vodsmith_media::library::auto_update() {
                self.next = now + EVERY;
                self.start(ctx, appimage);
            } else {
                self.next = now + SETTING_POLL;
            }
        }
        ctx.request_repaint_after(self.next.saturating_duration_since(now));
    }

    fn finish(&mut self, r: Outcome) {
        *self
            .progress
            .version
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
        match r {
            Ok(Some(u)) => {
                tracing::info!(
                    "VODsmith {} is installed; it runs after a restart",
                    u.version
                );
                self.failed = None;
                self.ready = Some(u);
            }
            Ok(None) => {
                tracing::debug!("VODsmith is up to date");
                self.failed = None;
            }
            Err(e) => {
                tracing::warn!("update: {e}");
                self.failed = Some(e);
            }
        }
    }

    fn start(&mut self, ctx: &egui::Context, appimage: PathBuf) {
        let (tx, rx) = channel();
        let progress = self.progress.clone();
        progress.done.store(0, Ordering::Relaxed);
        progress.total.store(0, Ordering::Relaxed);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = check_and_install(&appimage, &progress, &ctx).map_err(|e| e.to_string());
            let _ = tx.send(r);
            ctx.request_repaint();
        });
        self.rx = Some(rx);
    }

    /// What the top bar shows, if anything.
    pub fn notice(&self) -> Option<Notice> {
        if let Some(u) = &self.ready {
            return Some(Notice::Ready {
                version: u.version.clone(),
                notes_url: u.notes_url.clone(),
            });
        }
        if self.rx.is_some() {
            let version = self
                .progress
                .version
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()?;
            let (done, total) = (
                self.progress.done.load(Ordering::Relaxed),
                self.progress.total.load(Ordering::Relaxed),
            );
            let pct = (total > 0).then(|| format!(" {} %", done * 100 / total));
            return Some(Notice::Downloading(format!(
                "Downloading VODsmith {version}\u{2026}{}",
                pct.unwrap_or_default()
            )));
        }
        self.failed.clone().map(Notice::Failed)
    }

    /// The failure notice was clicked away.
    pub fn dismiss(&mut self) {
        self.failed = None;
    }

    /// Shows the update as installed (the UI tests).
    #[cfg(test)]
    pub fn set_ready(&mut self, appimage: PathBuf, update: Update) {
        self.appimage = Some(appimage);
        self.ready = Some(update);
    }
}

/// The thread's work: ask GitHub, and install what is newer.
fn check_and_install(
    appimage: &Path,
    progress: &Progress,
    ctx: &egui::Context,
) -> Result<Option<Update>, update::UpdateError> {
    let http = update::http()?;
    let release = update::latest_release(&http)?;
    let Some(u) = update::decide(&release, update::CURRENT_VERSION, FLAVOR)? else {
        return Ok(None);
    };
    tracing::info!("downloading VODsmith {}", u.version);
    *progress.version.lock().unwrap_or_else(|e| e.into_inner()) = Some(u.version.clone());
    ctx.request_repaint();
    update::download_and_install(&http, &u, appimage, &|done, total| {
        progress.done.store(done, Ordering::Relaxed);
        progress.total.store(total, Ordering::Relaxed);
    })?;
    Ok(Some(u))
}

/// The quit path agreed to a restart: start `appimage` once the window has
/// closed.
pub fn request_restart(appimage: &Path) {
    *RESTART.lock().unwrap_or_else(|e| e.into_inner()) = Some(appimage.to_path_buf());
}

/// What [`request_restart`] asked for, taking it.
pub fn take_restart() -> Option<PathBuf> {
    RESTART.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// After the editor window closed: starts the AppImage again, with this
/// run's arguments, when Restart was chosen.
pub fn restart_if_requested() {
    let Some(appimage) = take_restart() else {
        return;
    };
    let mut cmd = restart_command(
        &appimage,
        std::env::args_os().skip(1),
        std::env::var_os("VODSMITH_APPDIR").as_deref(),
        std::env::var_os("PATH"),
    );
    match cmd.spawn() {
        Ok(_) => tracing::info!("restarting {}", appimage.display()),
        Err(e) => tracing::warn!("cannot restart {}: {e}", appimage.display()),
    }
}

/// The variables the AppImage runtime and its `AppRun` set for this run.
/// They point into this run's mount, which goes away when it exits; the new
/// AppImage sets its own.
const APPIMAGE_VARS: &[&str] = &[
    "APPIMAGE",
    "APPDIR",
    "ARGV0",
    "OWD",
    "VODSMITH_APPDIR",
    "GST_PLUGIN_SYSTEM_PATH_1_0",
    "GST_PLUGIN_SCANNER_1_0",
    "GST_REGISTRY_1_0",
    "FREI0R_PATH",
];

/// `appimage args…` in its own process group (it outlives this one),
/// without this run's AppImage variables and `PATH` entries.
fn restart_command(
    appimage: &Path,
    args: impl IntoIterator<Item = OsString>,
    appdir: Option<&OsStr>,
    path: Option<OsString>,
) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(appimage);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .process_group(0);
    for v in APPIMAGE_VARS {
        cmd.env_remove(v);
    }
    if let (Some(dir), Some(path)) = (appdir.filter(|d| !d.is_empty()), path) {
        let dir = Path::new(dir);
        let kept: Vec<PathBuf> = std::env::split_paths(&path)
            .filter(|p| !p.starts_with(dir))
            .collect();
        if let Ok(joined) = std::env::join_paths(kept) {
            cmd.env("PATH", joined);
        }
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env_of(cmd: &std::process::Command, key: &str) -> Option<Option<OsString>> {
        cmd.get_envs()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.map(OsStr::to_os_string))
    }

    #[test]
    fn the_restart_runs_the_appimage_with_the_same_arguments() {
        let cmd = restart_command(
            Path::new("/home/u/Applications/VODsmith.AppImage"),
            ["-p".into(), "/v/ep 1".into()],
            Some(OsStr::new("/tmp/.mount_VODsmiAbc")),
            Some("/tmp/.mount_VODsmiAbc/usr/bin:/usr/local/bin:/usr/bin".into()),
        );
        assert_eq!(
            cmd.get_program(),
            OsStr::new("/home/u/Applications/VODsmith.AppImage")
        );
        let args: Vec<&OsStr> = cmd.get_args().collect();
        assert_eq!(args, [OsStr::new("-p"), OsStr::new("/v/ep 1")]);
        // This run's mount is gone once it exits.
        assert_eq!(
            env_of(&cmd, "PATH"),
            Some(Some("/usr/local/bin:/usr/bin".into()))
        );
        for v in [
            "APPIMAGE",
            "APPDIR",
            "VODSMITH_APPDIR",
            "GST_PLUGIN_SYSTEM_PATH_1_0",
        ] {
            assert_eq!(env_of(&cmd, v), Some(None), "{v} removed");
        }
    }

    #[test]
    fn the_flavor_follows_the_cuda_feature() {
        assert_eq!(
            FLAVOR == update::Flavor::Cuda,
            cfg!(feature = "transcribe-cuda")
        );
        let name = format!("VODsmith-0.2.0{}", FLAVOR.suffix());
        assert!(FLAVOR.matches(&name), "{name}");
    }

    #[test]
    fn no_appimage_means_no_checks_and_no_notice() {
        let ctx = egui::Context::default();
        let mut u = Updater::new(None);
        u.next = Instant::now();
        u.update(&ctx);
        assert!(u.rx.is_none(), "nothing started");
        assert_eq!(u.notice(), None);
    }

    #[test]
    fn a_finished_check_becomes_the_notice() {
        let mut u = Updater::new(None);
        u.finish(Err("cannot reach GitHub: offline".into()));
        assert_eq!(
            u.notice(),
            Some(Notice::Failed("cannot reach GitHub: offline".into()))
        );
        u.dismiss();
        assert_eq!(u.notice(), None);
        u.finish(Ok(Some(Update {
            version: "0.2.0".into(),
            notes_url: "https://example.invalid/notes".into(),
            appimage: Default::default(),
            sha256: Default::default(),
        })));
        assert_eq!(
            u.notice(),
            Some(Notice::Ready {
                version: "0.2.0".into(),
                notes_url: "https://example.invalid/notes".into()
            })
        );
    }
}
