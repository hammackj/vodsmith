//! Export dialog and background render.
//!
//! The dialog builds an [`ExportRequest`] from the user's choices; the render
//! runs from a snapshot of the project on its own thread (the engine's
//! `RenderJob`) so the editor stays live. Progress and Cancel sit in the top
//! bar; a toast and a desktop notification report the end.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use egui::{Context, DragValue, RichText, TextEdit, Ui};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::Project;
use vodsmith_core::time::{FrameRate, Ns, Range, parse_time};
use vodsmith_engine::{EncoderPolicy, EngineError, Loudness, RenderStage};

use super::{theme, widgets};
use crate::export::{self, ExportRequest, Preset};

/// What the top bar shows while a render runs.
pub struct BarState {
    pub fraction: f32,
    pub label: String,
}

/// Messages for the app's toast stack: `(text, is_error)`.
#[derive(Default)]
pub struct ExportOut {
    pub toasts: Vec<(String, bool)>,
    /// The folder the 12 PNG candidates were written to, and the
    /// project they are of (the user may be on another one by now).
    pub candidates: Option<(PathBuf, PathBuf)>,
    /// The request and whether to write
    /// thumbnail candidates.
    pub queued: Option<(ExportRequest, bool)>,
}

struct Running(crate::export_steps::Begun);

/// An export starting (media checks, the pipeline, captions) or finishing
/// (chapters, description, records) on a worker, so the editor stays
/// responsive while the disk works.
enum Pending {
    Starting {
        rx: Receiver<anyhow::Result<crate::export_steps::Begun>>,
        /// The output's name, for the bar.
        name: String,
        /// Thumbnail candidates to start beside it: the project and where.
        thumbs: Option<(Arc<Project>, ProjectPaths, PathBuf)>,
        /// Cancel came while it started.
        cancelled: bool,
    },
    Finishing {
        rx: Receiver<crate::export_steps::Finished>,
        warned: usize,
    },
}

#[derive(Default)]
pub struct ExportUi {
    dialog: Option<Dialog>,
    running: Option<Running>,
    pending: Option<Pending>,
    /// Thumbnail extraction on its own thread.
    thumbs: Option<std::thread::JoinHandle<Result<usize, String>>>,
    /// Where those candidates go, and their project's folder.
    thumbs_dir: Option<(PathBuf, PathBuf)>,
}

/// Which part of the timeline to render.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RangeMode {
    Whole,
    /// The In / Out marks set on the timeline.
    Marks,
    /// Timecode typed into the two fields.
    Typed,
}

/// The dialog's editable state.
struct Dialog {
    presets: Vec<Preset>,
    preset: usize,
    bitrate_kbps: u32,
    name: String,
    range_mode: RangeMode,
    /// The timeline's In / Out marks when both are set.
    marks: Option<Range>,
    in_text: String,
    out_text: String,
    normalize: bool,
    captions: bool,
    thumbnails: bool,
    lufs: f64,
    save_as: String,
    error: Option<String>,
    /// The folder this export goes to (a subfolder per video inside it).
    folder: String,
    /// The export folder setting when the dialog opened.
    default_folder: Option<PathBuf>,
    /// "Choose…" for the folder is open.
    folder_picker: Option<Receiver<Option<PathBuf>>>,
    /// A line under the folder ("Saved as the default", an error).
    folder_note: Option<String>,
}

impl Dialog {
    fn new(project: &Project, paths: &ProjectPaths, marks: Option<Range>) -> Dialog {
        let presets = export::all_from_config();
        let fps = project.settings.fps;
        // The default preset from Settings.
        let start = export::default_preset();
        let preset = presets
            .iter()
            .position(|p| p.name == start.name)
            .unwrap_or(0);
        Dialog {
            bitrate_kbps: presets[preset].bitrate_kbps,
            presets,
            preset,
            name: export::default_name(paths, &project.metadata),
            range_mode: if marks.is_some() {
                RangeMode::Marks
            } else {
                RangeMode::Whole
            },
            marks,
            in_text: marks.map_or(Ns::ZERO, |m| m.start).to_timecode(fps),
            out_text: marks
                .map_or(project.timeline_duration(), |m| m.end)
                .to_timecode(fps),
            normalize: true,
            captions: false,
            thumbnails: false,
            lufs: crate::render_queue::DEFAULT_LUFS,
            save_as: String::new(),
            error: None,
            folder: export::exports_root(paths).display().to_string(),
            default_folder: vodsmith_media::library::exports_root(),
            folder_picker: None,
            folder_note: None,
        }
    }

    fn preset_with_bitrate(&self) -> Preset {
        Preset {
            bitrate_kbps: self.bitrate_kbps,
            ..self.presets[self.preset].clone()
        }
    }

    fn request(&self, fps: FrameRate) -> Result<ExportRequest, String> {
        build_request(
            &self.preset_with_bitrate(),
            &self.name,
            self.range_texts(),
            self.normalize.then_some(self.lufs),
            fps,
            Path::new(self.folder.trim()),
        )
        .map(|r| ExportRequest {
            captions: self.captions,
            ..r
        })
    }

    fn range_texts(&self) -> Option<(&str, &str)> {
        (self.range_mode != RangeMode::Whole)
            .then_some((self.in_text.as_str(), self.out_text.as_str()))
    }
}

/// Turns the dialog's values into a request, or says what is wrong.
fn build_request(
    preset: &Preset,
    name: &str,
    range: Option<(&str, &str)>,
    lufs: Option<f64>,
    fps: FrameRate,
    folder: &Path,
) -> Result<ExportRequest, String> {
    if !folder.is_absolute() {
        return Err("Choose the folder to export to.".into());
    }
    let name = name.trim();
    if name.is_empty() || name.starts_with('.') || name.contains(['/', '\\']) {
        return Err("Enter a file name without slashes.".into());
    }
    let name = name.strip_suffix(".mp4").unwrap_or(name);
    let range = match range {
        None => None,
        Some((a, b)) => {
            let t = |s: &str, what: &str| {
                parse_time(s, fps).map_err(|e| format!("{what} point: {}", e.reason))
            };
            let (a, b) = (t(a, "In")?, t(b, "Out")?);
            if b <= a {
                return Err("The Out point must be after the In point.".into());
            }
            Some(Range::new(a, b))
        }
    };
    if preset.crf.is_none() && preset.bitrate_kbps == 0 {
        return Err("The bitrate must be above zero.".into());
    }
    Ok(ExportRequest {
        preset: preset.clone(),
        out: folder.join(name).join(format!("{name}.mp4")),
        range,
        loudness: lufs.map(|target_lufs| Loudness { target_lufs }),
        policy: EncoderPolicy::Auto,
        captions: false,
    })
}

impl ExportUi {
    pub fn open_dialog(&mut self, project: &Project, paths: &ProjectPaths, marks: Option<Range>) {
        if self.running.is_none() && self.pending.is_none() && self.dialog.is_none() {
            self.dialog = Some(Dialog::new(project, paths, marks));
        }
    }

    #[cfg(test)]
    pub fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    /// Test hook: the folder as if it was typed or chosen.
    #[cfg(test)]
    pub fn set_folder_for_test(&mut self, folder: &Path) {
        if let Some(d) = self.dialog.as_mut() {
            d.folder = folder.display().to_string();
        }
    }

    pub fn cancel(&mut self) {
        if let Some(r) = &self.running {
            r.0.job.cancel();
        }
        if let Some(Pending::Starting { cancelled, .. }) = self.pending.as_mut() {
            *cancelled = true;
        }
    }

    /// The running export for the agent's `render_status`.
    pub fn status(&self) -> Option<vodsmith_media::render_status::ActiveRender> {
        let r = self.running.as_ref()?;
        let name =
            r.0.out
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
        Some(r.0.status("export", None, name))
    }

    /// Progress for the top bar, `None` when no render runs.
    pub fn bar(&self) -> Option<BarState> {
        let Some(r) = self.running.as_ref() else {
            return match self.pending.as_ref()? {
                Pending::Starting { name, .. } => Some(BarState {
                    fraction: 0.0,
                    label: format!("Starting export {name}"),
                }),
                Pending::Finishing { .. } => Some(BarState {
                    fraction: 1.0,
                    label: "Finishing export".to_string(),
                }),
            };
        };
        let p = r.0.job.progress();
        let what = match p.stage {
            RenderStage::Preparing => "Loading media".to_string(),
            RenderStage::WaitingForGpu => "Waiting for the GPU encoder".to_string(),
            RenderStage::Encoding => "Exporting".to_string(),
            RenderStage::Remuxing if r.0.normalize => "Normalizing, writing AAC".to_string(),
            RenderStage::Remuxing => "Writing AAC".to_string(),
            RenderStage::Done => "Finishing".to_string(),
        };
        // The user may have moved on to another episode: say which.
        let name =
            r.0.out
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
        Some(BarState {
            fraction: p.fraction() as f32,
            label: format!("{what} {name} {:.0}%", p.fraction() * 100.0),
        })
    }

    /// Draws the dialog if open and collects a finished render. Call every
    /// frame. `project`/`paths`: the open project, if any.
    pub fn update(
        &mut self,
        ctx: &Context,
        project: Option<(&Arc<Project>, &ProjectPaths)>,
    ) -> ExportOut {
        let mut out = ExportOut::default();
        self.poll_pending(&mut out);
        self.collect();
        self.collect_thumbs(&mut out);
        if self.thumbs.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        if self.running.is_some() || self.pending.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        let Some((project, paths)) = project else {
            self.dialog = None;
            return out;
        };
        let Some(d) = self.dialog.as_mut() else {
            return out;
        };
        let mut close = false;
        let mut start: Option<ExportRequest> = None;
        let mut queue: Option<ExportRequest> = None;
        let mut open = true;
        egui::Window::new("Export")
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                let starting = matches!(self.pending, Some(Pending::Starting { .. }));
                ui.add_enabled_ui(!starting, |ui| {
                    dialog_body(ui, d, project, paths, &mut close, &mut start, &mut queue);
                });
                if starting {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Starting\u{2026}");
                    });
                }
            });
        if let Some(req) = queue {
            out.queued = Some((req, d.thumbnails));
            self.dialog = None;
            return out;
        }
        if let Some(req) = start
            && self.pending.is_none()
        {
            let thumbs = (d.thumbnails && self.thumbs.is_none()).then(|| {
                (
                    project.clone(),
                    paths.clone(),
                    export::thumbnails_dir(&req.out),
                )
            });
            let name = req
                .out
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (tx, rx) = channel();
            let (p, pa) = (project.clone(), paths.clone());
            let repaint = ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(crate::export_steps::begin(p, &pa, &req));
                repaint.request_repaint();
            });
            self.pending = Some(Pending::Starting {
                rx,
                name,
                thumbs,
                cancelled: false,
            });
            d.error = None;
        }
        if close || !open {
            self.dialog = None;
        }
        out
    }

    fn collect_thumbs(&mut self, out: &mut ExportOut) {
        if !self.thumbs.as_ref().is_some_and(|h| h.is_finished()) {
            return;
        }
        let h = self.thumbs.take().expect("checked above");
        match h.join() {
            Ok(Ok(n)) => {
                out.toasts
                    .push((format!("Wrote {n} thumbnail candidates"), false));
                if n > 0 {
                    out.candidates = self.thumbs_dir.clone();
                }
            }
            Ok(Err(e)) => out.toasts.push((format!("Thumbnails failed: {e}"), true)),
            Err(_) => out.toasts.push(("Thumbnails failed".into(), true)),
        }
    }

    fn collect(&mut self) {
        if !self.running.as_ref().is_some_and(|r| r.0.job.is_finished()) {
            return;
        }
        // Its chapters, description and records are written on a worker.
        let Running(begun) = self.running.take().expect("checked above");
        let warned = begun.warnings.len();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(begun.finish());
        });
        self.pending = Some(Pending::Finishing { rx, warned });
    }

    /// A start or finish that ended on its worker.
    fn poll_pending(&mut self, out: &mut ExportOut) {
        match self.pending.take() {
            Some(Pending::Starting {
                rx,
                name,
                thumbs,
                cancelled,
            }) => match rx.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.pending = Some(Pending::Starting {
                        rx,
                        name,
                        thumbs,
                        cancelled,
                    });
                }
                Ok(Ok(begun)) => {
                    for w in &begun.warnings {
                        out.toasts.push((capitalize(w), true));
                    }
                    if cancelled {
                        begun.job.cancel();
                    } else if let Some((p, pa, dir)) = thumbs {
                        self.thumbs_dir = Some((dir.clone(), pa.root().to_path_buf()));
                        self.thumbs = Some(std::thread::spawn(move || {
                            export::generate_thumbnails(&p, &pa, &dir, 12)
                                .map(|v| v.len())
                                .map_err(|e| format!("{e:#}"))
                        }));
                    }
                    self.running = Some(Running(begun));
                    self.dialog = None;
                }
                Ok(Err(e)) => match self.dialog.as_mut() {
                    Some(d) => d.error = Some(format!("{e:#}")),
                    None => out.toasts.push((format!("Export failed: {e:#}"), true)),
                },
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    out.toasts.push(("The export did not start".into(), true));
                }
            },
            Some(Pending::Finishing { rx, warned }) => match rx.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    self.pending = Some(Pending::Finishing { rx, warned });
                }
                Ok(f) => {
                    // The ones from before the render were shown when it
                    // started.
                    for w in &f.warnings[warned.min(f.warnings.len())..] {
                        out.toasts.push((capitalize(w), true));
                    }
                    f.notify();
                    let error = matches!(&f.result, Err(e) if !matches!(e, EngineError::Cancelled));
                    out.toasts.push((f.summary(), error));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    out.toasts
                        .push(("Finishing the export failed".into(), true));
                }
            },
            None => {}
        }
    }
}

/// `chapters: …` → `Chapters: …` for a toast.
fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The Folder row: the folder (typed or chosen), "Use as default" to keep
/// it for every export, and the way back to the project's own folder.
fn folder_row(ui: &mut Ui, d: &mut Dialog, paths: &ProjectPaths) {
    if let Some(rx) = &d.folder_picker
        && let Ok(picked) = rx.try_recv()
    {
        d.folder_picker = None;
        if let Some(p) = picked {
            d.folder = p.display().to_string();
            d.folder_note = None;
        }
    }
    ui.vertical(|ui| {
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut d.folder).desired_width(220.0));
            if widgets::button(ui, "Choose\u{2026}").clicked() && d.folder_picker.is_none() {
                let (tx, rx) = channel();
                d.folder_picker = Some(rx);
                let start = PathBuf::from(d.folder.trim());
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let mut dialog = rfd::FileDialog::new().set_title("Export folder");
                    if start.is_dir() {
                        dialog = dialog.set_directory(&start);
                    }
                    let _ = tx.send(dialog.pick_folder());
                    ctx.request_repaint();
                });
            }
        });
        let folder = PathBuf::from(d.folder.trim());
        let project_folder = paths.exports_dir();
        ui.horizontal(|ui| {
            let is_default = d
                .default_folder
                .as_deref()
                .map_or(folder == project_folder, |f| f == folder.as_path());
            if !is_default
                && folder.is_absolute()
                && folder != project_folder
                && widgets::button(ui, "Use as default").clicked()
            {
                d.folder_note = Some(
                    match vodsmith_media::library::set_exports_root(Some(&folder)) {
                        Ok(stored) => {
                            d.default_folder = stored;
                            "Every export goes here from now on.".into()
                        }
                        Err(e) => e.to_string(),
                    },
                );
            }
            if d.default_folder.is_some() && widgets::button(ui, "Project folder").clicked() {
                d.folder = project_folder.display().to_string();
                d.folder_note = Some(match vodsmith_media::library::set_exports_root(None) {
                    Ok(_) => {
                        d.default_folder = None;
                        "Exports go into each project's .vodsmith/exports again.".into()
                    }
                    Err(e) => e.to_string(),
                });
            }
        });
        if let Some(n) = &d.folder_note {
            ui.label(RichText::new(n).color(theme::TEXT_MUTED).small());
        }
    });
}

fn dialog_body(
    ui: &mut Ui,
    d: &mut Dialog,
    project: &Arc<Project>,
    paths: &ProjectPaths,
    close: &mut bool,
    start: &mut Option<ExportRequest>,
    queue: &mut Option<ExportRequest>,
) {
    ui.set_min_width(380.0);
    let fps = project.settings.fps;
    egui::Grid::new("export-grid")
        .num_columns(2)
        .spacing([theme::SP_12, theme::SP_8])
        .show(ui, |ui| {
            ui.label("Preset");
            let before = d.preset;
            egui::ComboBox::from_id_salt("export-preset")
                .selected_text(d.presets[d.preset].name.clone())
                .width(220.0)
                .show_ui(ui, |ui| {
                    for (i, p) in d.presets.iter().enumerate() {
                        ui.selectable_value(
                            &mut d.preset,
                            i,
                            format!("{}  ({})", p.name, p.summary()),
                        );
                    }
                });
            if d.preset != before {
                d.bitrate_kbps = d.presets[d.preset].bitrate_kbps;
            }
            ui.end_row();

            let chosen = &d.presets[d.preset];
            match (chosen.crf, chosen.cq) {
                // Constant quality: there is no bitrate to set.
                (Some(crf), _) => {
                    ui.label("Video quality");
                    ui.label(format!("CRF {crf} (x264 medium, CPU)"));
                }
                (None, Some(cq)) => {
                    ui.label("Video quality");
                    ui.label(format!("CQ {cq} (NVENC P7, GPU)"));
                }
                (None, None) => {
                    ui.label("Video bitrate");
                    ui.add(
                        DragValue::new(&mut d.bitrate_kbps)
                            .range(500..=200_000)
                            .speed(50.0)
                            .suffix(" kbit/s"),
                    );
                }
            }
            ui.end_row();

            ui.label("File name");
            ui.add(TextEdit::singleline(&mut d.name).desired_width(220.0));
            ui.end_row();

            ui.label("Folder");
            folder_row(ui, d, paths);
            ui.end_row();

            ui.label("Range");
            ui.horizontal(|ui| {
                ui.radio_value(&mut d.range_mode, RangeMode::Whole, "Whole timeline");
                if d.marks.is_some() {
                    ui.radio_value(&mut d.range_mode, RangeMode::Marks, "Marked In / Out");
                }
                ui.radio_value(&mut d.range_mode, RangeMode::Typed, "Typed");
            });
            ui.end_row();

            if d.range_mode != RangeMode::Whole {
                let typed = d.range_mode == RangeMode::Typed;
                ui.label("");
                ui.horizontal(|ui| {
                    // Marked: the fields show the marks and are read-only;
                    // editing them means switching to Typed.
                    ui.add_enabled(
                        typed,
                        TextEdit::singleline(&mut d.in_text)
                            .font(theme::mono())
                            .desired_width(112.0),
                    );
                    ui.label("to");
                    ui.add_enabled(
                        typed,
                        TextEdit::singleline(&mut d.out_text)
                            .font(theme::mono())
                            .desired_width(112.0),
                    );
                });
                ui.end_row();
            }

            ui.label("Captions");
            ui.checkbox(&mut d.captions, "Write .srt from the transcript");
            ui.end_row();

            ui.label("Thumbnails");
            ui.checkbox(&mut d.thumbnails, "Write 12 PNG candidates");
            ui.end_row();

            ui.label("Loudness");
            ui.horizontal(|ui| {
                ui.checkbox(&mut d.normalize, "Normalize to");
                ui.add_enabled(
                    d.normalize,
                    DragValue::new(&mut d.lufs)
                        .range(-30.0..=-5.0)
                        .speed(0.1)
                        .fixed_decimals(1)
                        .suffix(" LUFS"),
                );
            });
            ui.end_row();
        });

    ui.add_space(theme::SP_8);
    match d.request(fps) {
        Ok(req) => {
            let enc = if encoder_available() {
                ""
            } else {
                "No video encoder found. "
            };
            ui.label(
                RichText::new(format!(
                    "{enc}Writes {}\nFrom the original recordings, {} fps.",
                    req.out.display(),
                    fps_text(fps)
                ))
                .color(theme::TEXT_MUTED),
            );
            ui.add_space(theme::SP_8);
            ui.horizontal(|ui| {
                if widgets::primary_button(ui, "Export", theme::BUTTON_H_PRIMARY).clicked() {
                    d.error = None;
                    *start = Some(req.clone());
                }
                // Render it later with others, one after another.
                if widgets::button(ui, "Add to queue")
                    .on_hover_text("Render it later from the Render queue (File > Render queue…)")
                    .clicked()
                {
                    d.error = None;
                    *queue = Some(req.clone());
                }
                if widgets::button(ui, "Close").clicked() {
                    *close = true;
                }
            });
        }
        Err(msg) => {
            ui.colored_label(theme::EV_DEATH, msg);
            if widgets::button(ui, "Close").clicked() {
                *close = true;
            }
        }
    }
    if let Some(e) = &d.error {
        ui.colored_label(theme::EV_DEATH, e);
    }

    ui.separator();
    ui.horizontal(|ui| {
        ui.add(
            TextEdit::singleline(&mut d.save_as)
                .hint_text("Save these settings as preset...")
                .desired_width(220.0),
        );
        let ok = !d.save_as.trim().is_empty();
        if ui
            .add_enabled(ok, egui::Button::new("Save preset"))
            .clicked()
        {
            let base = d.presets[d.preset].clone();
            let preset = Preset {
                name: d.save_as.trim().to_string(),
                bitrate_kbps: d.bitrate_kbps,
                ..base
            };
            match export::save_preset(preset.clone()) {
                Ok(()) => {
                    d.presets = export::all_from_config();
                    d.preset = d
                        .presets
                        .iter()
                        .position(|p| p.name == preset.name)
                        .unwrap_or(0);
                    d.error = None;
                    d.save_as.clear();
                }
                Err(e) => d.error = Some(format!("{e:#}")),
            }
        }
    });
}

fn encoder_available() -> bool {
    vodsmith_engine::init().is_ok()
        && vodsmith_engine::VideoCodec::H264 { bitrate_kbps: 1 }
            .pick_encoder(EncoderPolicy::Auto)
            .is_ok()
}

fn fps_text(fps: FrameRate) -> String {
    if fps.den == 1 {
        fps.num.to_string()
    } else {
        format!("{:.3}", f64::from(fps.num) / f64::from(fps.den))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> ProjectPaths {
        ProjectPaths::new("/tmp/proj-x")
    }

    fn root() -> PathBuf {
        paths().exports_dir()
    }

    const FPS: FrameRate = FrameRate::new(60, 1);

    #[test]
    fn request_defaults_to_the_exports_folder() {
        let p = export::builtin()[0].clone();
        let r = build_request(&p, "my video", None, None, FPS, &root()).unwrap();
        assert!(
            r.out.ends_with(".vodsmith/exports/my video/my video.mp4"),
            "{:?}",
            r.out
        );
        assert!(r.range.is_none() && r.loudness.is_none());
        // A typed extension is not doubled.
        let r = build_request(&p, "a.mp4", None, Some(-16.0), FPS, &root()).unwrap();
        assert!(r.out.ends_with("exports/a/a.mp4"));
        assert_eq!(r.loudness.unwrap().target_lufs, -16.0);
    }

    #[test]
    fn the_folder_holds_a_subfolder_per_video_and_must_be_absolute() {
        let p = export::builtin()[0].clone();
        let r = build_request(&p, "nome_ep07", None, None, FPS, Path::new("/r/Out")).unwrap();
        assert_eq!(r.out, PathBuf::from("/r/Out/nome_ep07/nome_ep07.mp4"));
        assert!(build_request(&p, "x", None, None, FPS, Path::new("")).is_err());
        assert!(build_request(&p, "x", None, None, FPS, Path::new("rel")).is_err());
    }

    #[test]
    fn marks_prefill_the_range() {
        use crate::ui::timeline::testing::project_with_clips;
        let project = project_with_clips(5);
        let fps = project.settings.fps;
        let none = Dialog::new(&project, &paths(), None);
        assert_eq!(none.range_mode, RangeMode::Whole);
        assert!(none.range_texts().is_none());
        let m = Range::new(Ns(1_000_000_000), Ns(3_000_000_000));
        let d = Dialog::new(&project, &paths(), Some(m));
        assert_eq!(d.range_mode, RangeMode::Marks);
        let r = d.request(fps).unwrap().range.unwrap();
        assert_eq!((r.start, r.end), (m.start, m.end));
        // Typed entry stays possible and starts from the marks.
        let mut d = d;
        d.range_mode = RangeMode::Typed;
        d.out_text = Ns(4_000_000_000).to_timecode(fps);
        assert_eq!(
            d.request(fps).unwrap().range.unwrap().end,
            Ns(4_000_000_000)
        );
    }

    #[test]
    fn request_validates_name_range_and_bitrate() {
        let p = export::builtin()[0].clone();
        for bad in ["", "  ", "../x", "a/b", ".hidden"] {
            assert!(
                build_request(&p, bad, None, None, FPS, &root()).is_err(),
                "{bad:?}"
            );
        }
        let r = build_request(&p, "x", Some(("0:10", "0:20")), None, FPS, &root()).unwrap();
        let r = r.range.unwrap();
        assert_eq!((r.start, r.end), (Ns(10_000_000_000), Ns(20_000_000_000)));
        assert!(build_request(&p, "x", Some(("0:20", "0:10")), None, FPS, &root()).is_err());
        assert!(build_request(&p, "x", Some(("nonsense", "0:10")), None, FPS, &root()).is_err());
        let zero = Preset {
            bitrate_kbps: 0,
            ..p
        };
        assert!(build_request(&zero, "x", None, None, FPS, &root()).is_err());
    }
}
