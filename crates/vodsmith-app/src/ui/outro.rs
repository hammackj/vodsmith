//! Outros in the editor: each outro is a
//! folder of the library (`<library>/outros/<id>/`) with its own project.
//!
//! "New outro…" on the library page asks for YouTube's members export first,
//! so a new outro always has its credit roll, then makes the record and the
//! project. "Render" (on the outro's page, or Edit > Text and outro >
//! "Render and use as the outro…" in its project) renders it with the 4K
//! CRF 15 preset to `renders/outro-<date>.mp4` and makes that its current
//! `outro.mp4`, which the series linked to it use; an optional copy goes to
//! a masters folder of the user's choice.
//!
//! Creating, rendering and copying all run off the UI thread; each shows a
//! small window with its progress.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use egui::{Context, Id, vec2};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::Project;
use vodsmith_core::session::ProjectSession;
use vodsmith_engine::{EncoderPolicy, RenderJob};
use vodsmith_media::outro;
use vodsmith_media::outros::{Outro, OutroList};

use super::{theme, widgets};
use crate::export::{self, ExportRequest};

/// The preset an outro renders with (4K CRF 15, the YouTube master preset).
const PRESET: &str = "2160p60-h264-crf15";

/// What the app should do.
pub enum OutroOut {
    /// An outro was made: show its page.
    Created(String),
    /// An outro's render is current: rescan the library.
    Rendered,
    /// `(text, is_error)`
    Toast(String, bool),
}

struct Creating {
    rx: Receiver<Result<(String, Vec<String>), String>>,
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
}

struct Rendering {
    job: RenderJob,
    out: PathBuf,
    project_dir: PathBuf,
    copy_to: Option<PathBuf>,
    started: Instant,
}

#[derive(Default)]
pub struct OutroUi {
    /// Asking for the members export of a new outro: the answer, and the
    /// library folder and record to make.
    picker: Option<(Receiver<Option<PathBuf>>, PathBuf, Outro)>,
    creating: Option<Creating>,
    /// The render window is open: its "Also copy to" folder and the outro
    /// project it renders.
    form: Option<(String, PathBuf)>,
    rendering: Option<Rendering>,
    finishing: Option<Receiver<Result<PathBuf, String>>>,
    /// Tests make the project small (a 4K roll is slow in a debug build).
    small: bool,
}

/// The persisted "Also copy to" folder.
fn copy_to_id() -> Id {
    // Saved in egui memory under its pre-rename (Cutline) id: keep it.
    Id::NULL.with("cutline_outro_copy_to")
}

impl OutroUi {
    #[cfg(test)]
    pub fn use_small_size(&mut self) {
        self.small = true;
    }

    #[cfg(test)]
    pub fn set_copy_to_for_test(&mut self, folder: &str) {
        if let Some((f, _)) = self.form.as_mut() {
            *f = folder.to_string();
        }
    }

    /// Test hook: make an outro from `csv` as if it was picked.
    #[cfg(test)]
    pub fn create_for_test(
        &mut self,
        ctx: &Context,
        library: &Path,
        name: &str,
        games: Vec<String>,
        csv: PathBuf,
    ) {
        let record = Outro {
            id: unique_id(library, name),
            name: name.to_string(),
            games,
            ..Default::default()
        };
        self.create(ctx, library.to_path_buf(), record, csv);
    }

    pub fn busy(&self) -> bool {
        self.picker.is_some()
            || self.creating.is_some()
            || self.rendering.is_some()
            || self.finishing.is_some()
    }

    /// "New outro…": asks for the members export, then makes the outro
    /// `name` (linked to `games`) in the library at `library`. Cancelling the
    /// picker makes nothing.
    pub fn new_outro(&mut self, ctx: &Context, library: &Path, name: String, games: Vec<String>) {
        if self.busy() {
            return;
        }
        let record = Outro {
            id: unique_id(library, &name),
            name,
            games,
            ..Default::default()
        };
        let (tx, rx) = channel();
        self.picker = Some((rx, library.to_path_buf(), record));
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Choose YouTube's \"Your members\" export for the credit roll")
                .add_filter("CSV", &["csv"])
                .pick_file();
            let _ = tx.send(picked);
            ctx.request_repaint();
        });
    }

    fn create(&mut self, ctx: &Context, library: PathBuf, record: Outro, csv: PathBuf) {
        let (tx, rx) = channel();
        let progress = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (p, c, ctx2, small) = (progress.clone(), cancel.clone(), ctx.clone(), self.small);
        std::thread::spawn(move || {
            let progress = |f: f32| p.store((f * 1000.0) as u32, Ordering::Relaxed);
            let r = (|| {
                let mut list = OutroList::load_from(&library)?;
                let id = record.id.clone();
                list.add(record)?;
                let dir = outro::project_of(&list.dir_of(&id));
                let made = if small {
                    outro::create_sized(
                        &dir,
                        Some(&csv),
                        (640, 360),
                        vodsmith_core::time::FrameRate::new(60, 1),
                        &progress,
                        &c,
                    )
                } else {
                    outro::create(&dir, Some(&csv), &progress, &c)
                };
                match made {
                    Ok((_, w)) => Ok((id, w)),
                    Err(e) => {
                        // Half made (cancelled or a bad export): no outro.
                        if let Err(r) = list.remove(&id) {
                            tracing::warn!("cannot put the half-made outro away: {r}");
                        }
                        Err(e)
                    }
                }
            })()
            .map_err(|e: vodsmith_media::MediaError| e.to_string());
            let _ = tx.send(r);
            ctx2.request_repaint();
        });
        self.creating = Some(Creating {
            rx,
            progress,
            cancel,
        });
    }

    /// Opens the render window for the outro project in `project_dir`.
    pub fn open_render_form(&mut self, ctx: &Context, project_dir: PathBuf) {
        let saved = ctx
            .data_mut(|d| d.get_persisted::<String>(copy_to_id()))
            .unwrap_or_default();
        self.form = Some((saved, project_dir));
    }

    /// Starts the render: the CRF preset at the project's size, into the
    /// outro's `renders/`.
    fn start_render(
        &mut self,
        project: &Arc<Project>,
        paths: &ProjectPaths,
        copy_to: Option<PathBuf>,
    ) -> Result<(), String> {
        let silent: Vec<String> = vodsmith_media::ingest::missing_media(project, paths)
            .into_iter()
            .filter(|m| m.audio)
            .filter_map(|m| m.path.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        if !silent.is_empty() {
            return Err(format!(
                "the audio of {} is not prepared yet: Open in editor and let its jobs \
                 finish, then render",
                silent.join(", ")
            ));
        }
        let mut preset = export::all_from_config()
            .into_iter()
            .find(|p| p.name == PRESET)
            .ok_or("the 4K CRF preset is missing")?;
        preset.width = project.settings.width;
        preset.height = project.settings.height;
        let out = outro::render_path(paths.root());
        let req = ExportRequest {
            preset,
            out: out.clone(),
            range: None,
            loudness: None,
            policy: EncoderPolicy::Auto,
            captions: false,
        };
        let job = export::start(project.clone(), paths, &req).map_err(|e| format!("{e:#}"))?;
        self.rendering = Some(Rendering {
            job,
            out,
            project_dir: paths.root().to_path_buf(),
            copy_to,
            started: Instant::now(),
        });
        Ok(())
    }

    /// Per frame: the windows, and what finished.
    pub fn update(
        &mut self,
        ctx: &Context,
        open: Option<(&Arc<Project>, &ProjectPaths)>,
    ) -> Vec<OutroOut> {
        let mut out = Vec::new();
        self.update_picker(ctx, &mut out);
        self.update_creating(ctx, &mut out);
        self.update_form(ctx, open, &mut out);
        self.update_rendering(ctx, &mut out);
        if let Some(rx) = &self.finishing
            && let Ok(r) = rx.try_recv()
        {
            self.finishing = None;
            out.push(match r {
                Ok(_) => OutroOut::Toast(
                    "The outro is updated: the series linked to it use it from now on".into(),
                    false,
                ),
                Err(e) => OutroOut::Toast(format!("Outro: {e}"), true),
            });
            out.push(OutroOut::Rendered);
        }
        if self.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        out
    }

    fn update_picker(&mut self, ctx: &Context, out: &mut Vec<OutroOut>) {
        let Some((rx, _, _)) = &self.picker else {
            return;
        };
        let Ok(picked) = rx.try_recv() else { return };
        let (_, library, record) = self.picker.take().expect("checked above");
        match picked {
            Some(csv) => self.create(ctx, library, record, csv),
            None => out.push(OutroOut::Toast(
                "No outro made: it needs YouTube's members export for its credit roll \
                 (Studio > Earn > Memberships > Your members > Export)"
                    .into(),
                false,
            )),
        }
    }

    fn update_creating(&mut self, ctx: &Context, out: &mut Vec<OutroOut>) {
        let Some(c) = &self.creating else { return };
        match c.rx.try_recv() {
            Ok(Ok((id, warnings))) => {
                self.creating = None;
                for w in warnings {
                    out.push(OutroOut::Toast(format!("Outro: {w}"), true));
                }
                out.push(OutroOut::Created(id));
            }
            Ok(Err(e)) => {
                self.creating = None;
                out.push(OutroOut::Toast(format!("New outro: {e}"), true));
            }
            Err(_) => {
                let frac = c.progress.load(Ordering::Relaxed) as f32 / 1000.0;
                let mut cancel = false;
                egui::Window::new("New outro")
                    .id(Id::NULL.with("outro_creating"))
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.label("Making the outro and drawing the credit roll\u{2026}");
                        ui.add(egui::ProgressBar::new(frac).show_percentage());
                        cancel = widgets::button(ui, "Cancel").clicked();
                    });
                if cancel {
                    c.cancel.store(true, Ordering::Relaxed);
                }
            }
        }
    }

    fn update_form(
        &mut self,
        ctx: &Context,
        open: Option<(&Arc<Project>, &ProjectPaths)>,
        out: &mut Vec<OutroOut>,
    ) {
        let Some((copy_to, dir)) = self.form.as_mut() else {
            return;
        };
        if !outro::is_outro_project(dir) {
            self.form = None;
            out.push(OutroOut::Toast(
                "This is not an outro project (the library page's Outros have them)".into(),
                true,
            ));
            return;
        }
        let mut start = false;
        let mut close = false;
        let mut window_open = true;
        egui::Window::new("Render and use as the outro")
            .id(Id::NULL.with("outro_render_form"))
            .open(&mut window_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.set_width(420.0);
                ui.label(
                    "Renders the outro (x264 CRF 15 at its size) and makes it current: \
                     the series linked to it use it from now on.",
                );
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    ui.label("Also copy to");
                    ui.add(
                        egui::TextEdit::singleline(copy_to)
                            .hint_text("a folder (optional)")
                            .desired_width(260.0),
                    );
                });
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    start = widgets::primary_button(ui, "Render", theme::BUTTON_H).clicked();
                    close = widgets::button(ui, "Cancel").clicked();
                });
            });
        if !window_open || close {
            self.form = None;
            return;
        }
        if start {
            let (folder, dir) = self.form.take().expect("checked above");
            let folder = folder.trim().to_string();
            ctx.data_mut(|d| d.insert_persisted(copy_to_id(), folder.clone()));
            let copy = (!folder.is_empty()).then(|| PathBuf::from(folder));
            // The open project when it is this outro (unsaved edits too),
            // else the project as saved.
            let result = match open.filter(|(_, p)| same_dir(p.root(), &dir)) {
                Some((project, paths)) => self.start_render(project, paths, copy),
                None => ProjectSession::open_read_only(&dir)
                    .map_err(|e| e.to_string())
                    .and_then(|s| {
                        let project = Arc::new(s.project().clone());
                        self.start_render(&project, &s.paths().clone(), copy)
                    }),
            };
            if let Err(e) = result {
                out.push(OutroOut::Toast(format!("Outro render: {e}"), true));
            }
        }
    }

    fn update_rendering(&mut self, ctx: &Context, out: &mut Vec<OutroOut>) {
        let Some(r) = &self.rendering else { return };
        if !r.job.is_finished() {
            let p = r.job.progress();
            let mut cancel = false;
            egui::Window::new("Rendering the outro")
                .id(Id::NULL.with("outro_rendering"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
                .show(ctx, |ui| {
                    ui.add(egui::ProgressBar::new(p.fraction() as f32).show_percentage());
                    cancel = widgets::button(ui, "Cancel").clicked();
                });
            if cancel {
                r.job.cancel();
            }
            return;
        }
        let r = self.rendering.take().expect("checked above");
        match r.job.wait() {
            Ok(_) => {
                out.push(OutroOut::Toast(
                    format!(
                        "Outro rendered in {:.0} s; making it the outro\u{2026}",
                        r.started.elapsed().as_secs_f64()
                    ),
                    false,
                ));
                let (tx, rx) = channel();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let result =
                        outro::use_as_current(&r.project_dir, &r.out, r.copy_to.as_deref())
                            .map_err(|e| e.to_string());
                    let _ = tx.send(result);
                    ctx.request_repaint();
                });
                self.finishing = Some(rx);
            }
            Err(vodsmith_engine::EngineError::Cancelled) => {
                out.push(OutroOut::Toast("Outro render cancelled".into(), false));
            }
            Err(e) => out.push(OutroOut::Toast(format!("Outro render failed: {e}"), true)),
        }
    }
}

use vodsmith_core::io::same_dir;

/// An unused outro id from `name`: its slug (or `outro`), with `-2`, `-3`, …
/// when taken.
pub fn unique_id(library: &Path, name: &str) -> String {
    let base = match vodsmith_media::gallery::slugify(name) {
        s if s.is_empty() => "outro".to_string(),
        s => s,
    };
    let taken = |id: &str| {
        library
            .join(vodsmith_media::outros::OUTROS_DIR)
            .join(id)
            .exists()
    };
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| !taken(id))
        .expect("some suffix is free")
}
