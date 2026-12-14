//! Frame grab and "Make thumbnail...".
//!
//! The camera button under the preview (or `G`) saves the frame at the
//! playhead as a JPG from the original recording, on a worker thread. A card
//! then offers "Open folder" and "Make thumbnail...". The dialog makes the
//! episode's Krita thumbnail through the same API call the CLI and the agent
//! use (`POST /v1/thumbnail/make`, in process), so the series record and the
//! previous-episode `.kra` follow the same rules everywhere.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use egui::{Align2, RichText, Vec2};
use vodsmith_api::{ApiClient, AuthorParam, MakeResult, MakeThumbnailParams, SharedSession};
use vodsmith_core::model::Project;
use vodsmith_core::time::Ns;
use vodsmith_media::framegrab::{self, GrabOptions, GrabbedFrame};
use vodsmith_media::thumbmake;

use super::{theme, widgets};

/// How long the "frame saved" card stays when nobody touches it.
const CARD_SECS: u64 = 12;

/// What a frame of this UI asks the app to do.
#[derive(Default)]
pub struct Output {
    pub toasts: Vec<(String, bool)>,
    /// The project was edited through the shared session (the episode number
    /// was saved): the app refreshes its snapshot.
    pub edited: bool,
}

type GrabDone = Result<GrabbedFrame, String>;
type MakeDone = Result<MakeResult, (String, String)>;

/// A program the UI started (`xdg-open`, `krita`); recorded so tests can
/// check without launching anything.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub program: &'static str,
    pub path: PathBuf,
}

/// The "Make thumbnail..." dialog.
struct Dialog {
    /// The picture for the background layer.
    image: PathBuf,
    /// The episode's `.kra` already exists: replacing needs a tick.
    kra_exists: bool,
    replace: bool,
    save_episode: bool,
    /// Project has an episode number (so nothing to save).
    episode: Option<u32>,
    /// Series and episode summary line.
    summary: String,
    busy: bool,
    error: Option<String>,
    result: Option<MakeResult>,
}

pub struct FrameGrabUi {
    grab_rx: Option<Receiver<GrabDone>>,
    make_rx: Option<Receiver<MakeDone>>,
    /// The last saved frame and when the card disappears.
    saved: Option<(GrabbedFrame, Instant)>,
    dialog: Option<Dialog>,
    /// Start `xdg-open` and `krita` for real (off in the UI tests).
    pub spawn_programs: bool,
    pub launched: Vec<Launch>,
}

impl Default for FrameGrabUi {
    fn default() -> Self {
        FrameGrabUi {
            grab_rx: None,
            make_rx: None,
            saved: None,
            dialog: None,
            // Never in unit tests: a test's temp folder is gone by the time
            // the file manager looks, and the user gets an error popup.
            spawn_programs: !cfg!(test),
            launched: Vec::new(),
        }
    }
}

/// `1.2 MB` / `412 KB`.
fn size_text(bytes: u64) -> String {
    if bytes >= 1_000_000 {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    } else {
        format!("{} KB", bytes.div_ceil(1000))
    }
}

impl FrameGrabUi {
    /// A different project is open (or none): forget everything.
    pub fn reset(&mut self) {
        self.grab_rx = None;
        self.make_rx = None;
        self.saved = None;
        self.dialog = None;
    }

    /// The saved frame the card shows.
    #[cfg(test)]
    pub fn saved_frame(&self) -> Option<&GrabbedFrame> {
        self.saved.as_ref().map(|(f, _)| f)
    }

    #[cfg(test)]
    pub fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    #[cfg(test)]
    pub fn dialog_error(&self) -> Option<&str> {
        self.dialog.as_ref().and_then(|d| d.error.as_deref())
    }

    /// Saves the frame at `at` on a worker. Ignored while one is running.
    pub fn grab(
        &mut self,
        ctx: &egui::Context,
        project: std::sync::Arc<Project>,
        paths: vodsmith_core::io::ProjectPaths,
        at: Ns,
    ) {
        if self.grab_rx.is_some() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.grab_rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let r = framegrab::grab_frames(&project, &paths, &[at], &GrabOptions::default())
                .map(|mut v| v.remove(0))
                .map_err(|e| e.to_string());
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }

    pub fn launch(&mut self, program: &'static str, path: &Path) {
        self.launched.push(Launch {
            program,
            path: path.to_path_buf(),
        });
        if !self.spawn_programs || !vodsmith_media::dirs::desktop_allowed() {
            return;
        }
        if let Err(e) =
            crate::desktop::spawn_detached(std::process::Command::new(program).arg(path))
        {
            tracing::warn!("cannot start {program}: {e}");
        }
    }

    /// Opens the "Make thumbnail..." dialog for `image`.
    pub fn open_dialog(
        &mut self,
        image: PathBuf,
        project: &Project,
        paths: &vodsmith_core::io::ProjectPaths,
    ) {
        let meta = &project.metadata;
        let name = meta.series.clone().unwrap_or_else(|| {
            paths
                .root()
                .file_name()
                .map_or_else(|| "project".into(), |n| n.to_string_lossy().into_owned())
        });
        let (kra, _) = thumbmake::episode_files(paths, &name, meta.episode.unwrap_or(0));
        let summary = match (&meta.series, meta.episode) {
            (Some(s), Some(e)) => format!("{s}, episode {e}"),
            (Some(s), None) => format!("{s}, no episode number yet"),
            (None, Some(e)) => format!("no series, episode {e}"),
            (None, None) => "no series and no episode number".to_string(),
        };
        self.dialog = Some(Dialog {
            image,
            kra_exists: meta.episode.is_some() && kra.exists(),
            replace: false,
            save_episode: false,
            episode: meta.episode,
            summary,
            busy: false,
            error: None,
            result: None,
        });
    }

    /// Starts the make on a worker (what the dialog's button does).
    pub fn start_make(&mut self, ctx: &egui::Context, shared: SharedSession) {
        let Some(d) = self.dialog.as_mut().filter(|d| !d.busy) else {
            return;
        };
        d.busy = true;
        d.error = None;
        d.result = None;
        let params = MakeThumbnailParams {
            image: Some(d.image.display().to_string()),
            replace: d.replace,
            save_episode: d.save_episode && d.episode.is_none(),
            author: Some(AuthorParam::User),
            ..Default::default()
        };
        let (tx, rx) = mpsc::channel();
        self.make_rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            let client = ApiClient::local(shared);
            let answer = rt.block_on(client.post_waiting("/v1/thumbnail/make", &params));
            let r = answer
                .into_typed::<MakeResult>()
                .map(|(_, r)| r)
                .map_err(|f| (f.code, f.message));
            let _ = tx.send(r);
            ctx.request_repaint();
        });
    }

    /// Takes finished workers' results and draws the card and the dialog.
    pub fn update(
        &mut self,
        ctx: &egui::Context,
        project: Option<&Project>,
        paths: Option<&vodsmith_core::io::ProjectPaths>,
        shared: Option<&SharedSession>,
    ) -> Output {
        let mut out = Output::default();
        if let Some(rx) = &self.grab_rx
            && let Ok(done) = rx.try_recv()
        {
            self.grab_rx = None;
            match done {
                Ok(f) => {
                    out.toasts
                        .push((format!("Saved {}", file_name(&f.path)), false));
                    self.saved = Some((f, Instant::now() + Duration::from_secs(CARD_SECS)));
                }
                Err(e) => out.toasts.push((format!("Frame grab failed: {e}"), true)),
            }
        }
        if let Some(rx) = &self.make_rx
            && let Ok(done) = rx.try_recv()
        {
            self.make_rx = None;
            if let Some(d) = self.dialog.as_mut() {
                d.busy = false;
                match done {
                    Ok(r) => {
                        out.edited = r.episode_saved;
                        out.toasts.push((
                            match &r.made.jpg.png {
                                Some(png) => format!(
                                    "Thumbnail saved: {} (and {}, under 2 MB)",
                                    file_name(&r.made.jpg.path),
                                    file_name(png)
                                ),
                                None => {
                                    format!("Thumbnail saved: {}", file_name(&r.made.jpg.path))
                                }
                            },
                            false,
                        ));
                        d.kra_exists = true;
                        d.result = Some(r);
                    }
                    Err((code, message)) => {
                        // An existing .kra is not an error to shout about:
                        // the dialog asks for the tick.
                        if code == "already_exists" {
                            d.kra_exists = true;
                        }
                        d.error = Some(message);
                    }
                }
            }
        }
        if self
            .saved
            .as_ref()
            .is_some_and(|(_, until)| *until <= Instant::now())
            && self.dialog.is_none()
        {
            self.saved = None;
        }
        self.show_card(ctx, project, paths);
        self.show_dialog(ctx, shared);
        out
    }

    fn show_card(
        &mut self,
        ctx: &egui::Context,
        project: Option<&Project>,
        paths: Option<&vodsmith_core::io::ProjectPaths>,
    ) {
        let Some((frame, until)) = self.saved.clone() else {
            return;
        };
        let mut open_folder = false;
        let mut make = false;
        let mut close = false;
        let resp = egui::Area::new(egui::Id::NULL.with("frame_card"))
            .anchor(Align2::LEFT_BOTTOM, Vec2::new(16.0, -16.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::popup(ui.style()).show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(RichText::new("Frame saved").color(theme::TEXT).strong());
                    ui.label(
                        RichText::new(format!(
                            "{}  ({}x{}, {})",
                            file_name(&frame.path),
                            frame.info.width,
                            frame.info.height,
                            size_text(frame.bytes)
                        ))
                        .color(theme::TEXT_MUTED),
                    );
                    ui.add_space(theme::SP_8);
                    ui.horizontal(|ui| {
                        open_folder = widgets::button(ui, "Open folder").clicked();
                        make = widgets::button(ui, "Make thumbnail…").clicked();
                        close = widgets::button(ui, "Dismiss").clicked();
                    });
                });
            });
        if resp.response.hovered() {
            // Keep it while the pointer is on it.
            self.saved = Some((
                frame.clone(),
                Instant::now() + Duration::from_secs(CARD_SECS),
            ));
        } else if until > Instant::now() {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
        if open_folder && let Some(dir) = frame.path.parent() {
            self.launch("xdg-open", dir);
        }
        if make && let (Some(p), Some(paths)) = (project, paths) {
            self.open_dialog(frame.path.clone(), p, paths);
        }
        if close {
            self.saved = None;
        }
    }

    fn show_dialog(&mut self, ctx: &egui::Context, shared: Option<&SharedSession>) {
        let Some(d) = self.dialog.as_mut() else {
            return;
        };
        let mut open = true;
        let mut start = false;
        let mut open_krita: Option<PathBuf> = None;
        let mut open_folder: Option<PathBuf> = None;
        egui::Window::new("Make thumbnail")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.set_min_width(460.0);
                ui.label(RichText::new(&d.summary).color(theme::TEXT));
                ui.label(
                    RichText::new(format!("Background: {}", file_name(&d.image)))
                        .color(theme::TEXT_MUTED),
                );
                ui.label(
                    RichText::new(
                        "The frame becomes a new layer under the logos in a copy of the \
                         previous episode's Krita file (or the series template). The \
                         episode number is set and a JPG of at most 2 MB is exported.",
                    )
                    .color(theme::TEXT_MUTED),
                );
                ui.add_space(theme::SP_8);
                if d.episode.is_none() {
                    ui.checkbox(
                        &mut d.save_episode,
                        "Save the episode number to the project (the template's number plus one)",
                    );
                }
                if d.kra_exists {
                    ui.checkbox(
                        &mut d.replace,
                        "Replace this episode's Krita file (it already exists)",
                    );
                }
                if let Some(e) = &d.error {
                    ui.add_space(theme::SP_8);
                    ui.label(RichText::new(e).color(theme::EV_DEATH));
                }
                if let Some(r) = &d.result {
                    ui.add_space(theme::SP_8);
                    ui.label(
                        RichText::new(format!(
                            "Saved {} ({}x{}, {}, quality {})",
                            file_name(&r.made.jpg.path),
                            r.made.jpg.width,
                            r.made.jpg.height,
                            size_text(r.made.jpg.bytes),
                            r.made.jpg.quality
                        ))
                        .color(theme::TEXT),
                    );
                    ui.label(
                        RichText::new(format!(
                            "Episode {} from {}",
                            r.made.episode,
                            r.made.template.source.label()
                        ))
                        .color(theme::TEXT_MUTED),
                    );
                    for n in &r.made.notes {
                        ui.label(RichText::new(n).color(theme::TEXT_MUTED));
                    }
                }
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    let label = if d.result.is_some() {
                        "Make again"
                    } else {
                        "Make thumbnail"
                    };
                    let can = !d.busy && (!d.kra_exists || d.replace);
                    if ui
                        .add_enabled_ui(can, |ui| widgets::button(ui, label).clicked())
                        .inner
                    {
                        start = true;
                    }
                    if d.busy {
                        ui.spinner();
                        ui.label(RichText::new("Krita is working…").color(theme::TEXT_MUTED));
                    }
                    if let Some(r) = &d.result {
                        if widgets::button(ui, "Open in Krita").clicked() {
                            open_krita = Some(r.made.kra.clone());
                        }
                        if widgets::button(ui, "Open folder").clicked() {
                            open_folder = r.made.jpg.path.parent().map(Path::to_path_buf);
                        }
                    }
                });
            });
        if let (true, Some(shared)) = (start, shared) {
            self.start_make(ctx, shared.clone());
        }
        if let Some(p) = open_krita {
            self.launch("krita", &p);
        }
        if let Some(p) = open_folder {
            self.launch("xdg-open", &p);
        }
        if !open {
            self.dialog = None;
        }
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(
        || p.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}
