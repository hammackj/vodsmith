//! Media panel state: ingest (file picker, drag and drop, track
//! role dialog), first-frame thumbnails and the analysis job list.
//!
//! Probing and file dialogs run on worker threads and report back through a
//! channel. Placing a recording is an edit and always happens on the UI
//! thread through `OpenProject::ingest` (which syncs the engine).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use egui::{RichText, Sense, Stroke, TextureHandle, Ui, Vec2};
use vodsmith_core::model::{Asset, AssetId, AudioRole, Author, Project};
use vodsmith_core::time::{FrameRate, Ns};
use vodsmith_media::ingest::{self, IngestOptions, Prepared};
use vodsmith_media::jobs::{JobId, JobKind, JobState};
use vodsmith_media::proxy;
use vodsmith_media::roles::RoleDefaults;
use vodsmith_media::thumbnail::{self, Thumbnail};

use super::session::OpenProject;
use super::transcript;
use super::{theme, widgets};

const THUMB_W: u32 = 96;
const THUMB_H: u32 = 54;
const THUMB_SCAN: Duration = Duration::from_secs(1);
const VIDEO_EXTENSIONS: &[&str] = &["mkv", "mp4", "mov", "webm", "avi", "m4v", "ts", "flv"];

pub(super) const ROLE_CHOICES: [(AudioRole, &str); 6] = [
    (AudioRole::Mix, "Mix"),
    (AudioRole::Mic, "Mic (voice)"),
    (AudioRole::Game, "Game"),
    (AudioRole::Music, "Music"),
    (AudioRole::Other, "Other"),
    (AudioRole::Unused, "Unused"),
];

pub(super) fn role_label(r: AudioRole) -> &'static str {
    ROLE_CHOICES
        .iter()
        .find(|(x, _)| *x == r)
        .map_or("?", |(_, l)| l)
}

enum Msg {
    /// The file picker closed with this many files (0 = cancelled).
    Picked(usize),
    Prepared(Result<Prepared, String>),
    Thumb(String, Result<Thumbnail, String>),
    /// Background jobs of one recording finished; `failures` may be empty.
    Derived {
        name: String,
        failures: Vec<String>,
    },
}

enum Thumb {
    Loading,
    Ready(TextureHandle),
    Failed,
}

/// The track role dialog for one probed recording.
struct RoleDialog {
    prepared: Prepared,
    roles: Vec<AudioRole>,
    remember: bool,
}

/// What `update` wants the app to do.
#[derive(Default)]
pub struct Outcome {
    /// `(text, is_error)`
    pub toasts: Vec<(String, bool)>,
    /// The project changed (keep polling the engine).
    pub edited: bool,
}

pub struct MediaState {
    /// The Assets tab takes dropped files instead.
    pub drops_to_assets: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    rt: tokio::runtime::Handle,
    /// Files being probed.
    busy: usize,
    picker_open: bool,
    /// Probed recordings waiting for the role dialog.
    queue: VecDeque<Prepared>,
    dialog: Option<RoleDialog>,
    defaults: Option<RoleDefaults>,
    thumbs: HashMap<String, Thumb>,
    last_scan: Option<Instant>,
    /// Jobs whose finish was already acted on.
    handled_jobs: HashSet<JobId>,
    /// Recordings whose missing audio streams the user asked to add.
    pending_streams: Vec<AssetId>,
    dev_ingest: Option<Vec<PathBuf>>,
    dev_accept: bool,
    /// Recordings whose original is offline (set by the app each frame);
    /// they are marked in the list and cannot be appended.
    pub(super) offline: HashSet<AssetId>,
    /// `VODSMITH_DEV_CANCEL_AFTER=<secs>`: cancel every unfinished job this
    /// long after the first ingest (checks the cancel path without a mouse).
    dev_cancel: Option<(f64, Option<Instant>)>,
    /// The old-proxy notice.
    upgrade: super::proxy_upgrade::ProxyUpgrade,
}

impl MediaState {
    pub fn new(ctx: &egui::Context, rt: tokio::runtime::Handle) -> Self {
        let (tx, rx) = mpsc::channel();
        let dev_ingest = super::dev_var("VODSMITH_DEV_INGEST")
            .map(|v| v.split(',').map(PathBuf::from).collect());
        MediaState {
            drops_to_assets: false,
            tx,
            rx,
            ctx: ctx.clone(),
            rt,
            busy: 0,
            picker_open: false,
            queue: VecDeque::new(),
            dialog: None,
            defaults: None,
            thumbs: HashMap::new(),
            last_scan: None,
            handled_jobs: HashSet::new(),
            pending_streams: Vec::new(),
            offline: HashSet::new(),
            upgrade: Default::default(),
            dev_ingest,
            dev_accept: super::dev_flag("VODSMITH_DEV_INGEST_ACCEPT"),
            dev_cancel: super::dev_var("VODSMITH_DEV_CANCEL_AFTER")
                .and_then(|v| v.parse().ok())
                .map(|s| (s, None)),
        }
    }

    /// UI tests: keep the role defaults in memory (no config file access).
    #[cfg(test)]
    pub fn use_in_memory_defaults(&mut self) {
        self.defaults = Some(RoleDefaults::in_memory());
    }

    /// UI tests: the roles remembered for this recording's layout.
    #[cfg(test)]
    pub fn remembered_roles(&self, asset: &Asset) -> Option<Vec<AudioRole>> {
        self.defaults.as_ref()?.remembered_for_asset(asset)
    }

    /// UI tests: nothing is being probed, queued or asked about.
    #[cfg(test)]
    pub fn is_idle(&self) -> bool {
        self.busy == 0 && self.queue.is_empty() && self.dialog.is_none()
    }

    /// Forget everything tied to the previous project.
    pub fn reset(&mut self) {
        self.queue.clear();
        self.dialog = None;
        self.handled_jobs.clear();
        self.last_scan = None;
    }

    /// Opens the file picker (off the UI thread), then probes the picks.
    pub fn pick_files(&mut self) {
        if self.picker_open {
            return;
        }
        self.picker_open = true;
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Add recordings")
                .add_filter("Video", VIDEO_EXTENSIONS)
                .pick_files()
                .unwrap_or_default();
            let _ = tx.send(Msg::Picked(picked.len()));
            ctx.request_repaint();
            probe_all(picked, &tx, &ctx);
        });
    }

    /// Probes `paths` on a worker thread; results arrive through `update`.
    pub fn add_paths(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        self.busy += paths.len();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || probe_all(paths, &tx, &ctx));
    }

    /// Per-frame work: dropped files, worker results, the role dialog,
    /// thumbnails and finished jobs.
    pub fn update(
        &mut self,
        ctx: &egui::Context,
        open: Option<&mut OpenProject>,
        playhead: Ns,
    ) -> Outcome {
        let mut out = Outcome::default();
        let dropped: Vec<PathBuf> = if self.drops_to_assets {
            Vec::new()
        } else {
            ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .map(|f| f.path().to_path_buf())
                    .collect()
            })
        };
        let hovering = !self.drops_to_assets && ctx.input(|i| !i.raw.hovered_files.is_empty());
        let Some(open) = open else {
            if !dropped.is_empty() {
                out.toasts
                    .push(("Open or create a project before adding media".into(), true));
            }
            while self.rx.try_recv().is_ok() {}
            self.busy = 0;
            self.picker_open = false;
            self.upgrade.reset();
            return out;
        };
        self.add_paths(dropped);
        if let Some(paths) = self.dev_ingest.take() {
            self.add_paths(paths);
        }
        if hovering {
            drop_overlay(ctx);
        }

        self.drain(open, &mut out);
        for asset in std::mem::take(&mut self.pending_streams) {
            self.add_streams(open, asset, &mut out);
        }
        self.start_next_dialog(open, &mut out);
        self.show_dialog(ctx, open, &mut out);
        self.scan_thumbnails(ctx, open);
        self.handle_finished_jobs(open, playhead);
        self.upgrade.update(open);
        self.dev_cancel_jobs(open);
        if open.jobs.statuses().iter().any(|s| !s.state.is_finished()) || self.busy > 0 {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        out
    }

    fn drain(&mut self, open: &mut OpenProject, out: &mut Outcome) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Picked(n) => {
                    self.picker_open = false;
                    self.busy += n;
                }
                Msg::Prepared(Err(e)) => {
                    self.busy = self.busy.saturating_sub(1);
                    out.toasts.push((format!("Cannot add {e}"), true));
                }
                Msg::Prepared(Ok(p)) => {
                    self.busy = self.busy.saturating_sub(1);
                    if known_asset(open, &p.key) || p.probe.audio.is_empty() {
                        self.place(open, p, None, out);
                    } else {
                        self.queue.push_back(p);
                    }
                }
                Msg::Thumb(key, Ok(t)) => {
                    let img =
                        egui::ColorImage::from_rgba_unmultiplied([t.width, t.height], &t.rgba);
                    let tex = self.ctx.load_texture(
                        format!("thumb-{key}"),
                        img,
                        egui::TextureOptions::LINEAR,
                    );
                    self.thumbs.insert(key, Thumb::Ready(tex));
                }
                Msg::Thumb(key, Err(e)) => {
                    tracing::debug!("thumbnail for {key}: {e}");
                    self.thumbs.insert(key, Thumb::Failed);
                }
                Msg::Derived { name, failures } => {
                    for f in failures {
                        // A cancel is the user's own doing, not an error.
                        let error = !f.ends_with("cancelled");
                        out.toasts.push((format!("{name}: {f}"), error));
                    }
                }
            }
        }
    }

    /// "Remember for recordings like this" from the Track roles window:
    /// the asset's current roles become the default for its layout.
    pub fn remember_roles(&mut self, asset: &Asset, out: &mut Outcome) {
        if let Err(e) = self.defaults(out).remember_asset(asset) {
            out.toasts
                .push((format!("Cannot save the track roles: {e}"), true));
        }
    }

    fn defaults(&mut self, out: &mut Outcome) -> &mut RoleDefaults {
        let d = self.defaults.get_or_insert_with(|| {
            RoleDefaults::load_default().unwrap_or_else(|e| {
                out.toasts
                    .push((format!("Cannot read the saved track roles: {e}"), true));
                RoleDefaults::in_memory()
            })
        });
        // Roles remembered by `vodsmith roles --remember` since last time.
        d.reload();
        d
    }

    fn start_next_dialog(&mut self, open: &mut OpenProject, out: &mut Outcome) {
        while self.dialog.is_none() {
            let Some(prepared) = self.queue.pop_front() else {
                return;
            };
            // Added meanwhile (the same file twice): no dialog, it is reused.
            if known_asset(open, &prepared.key) {
                self.place(open, prepared, None, out);
                continue;
            }
            let roles = self.defaults(out).suggest(&prepared.probe);
            self.dialog = Some(RoleDialog {
                prepared,
                roles,
                remember: true,
            });
        }
    }

    fn show_dialog(&mut self, ctx: &egui::Context, open: &mut OpenProject, out: &mut Outcome) {
        let Some(dialog) = self.dialog.as_mut() else {
            return;
        };
        if self.dev_accept {
            // Debug hook: take the suggestion without touching saved defaults.
            let d = self.dialog.take().expect("checked above");
            self.place(open, d.prepared, Some((d.roles, false)), out);
            return;
        }
        let mut accept = false;
        let mut skip = false;
        let name = file_name(&dialog.prepared.path);
        let modal = egui::Modal::new(egui::Id::NULL.with("role_dialog")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.label(
                RichText::new("Audio tracks")
                    .text_style(theme::heading_style())
                    .color(theme::TEXT),
            );
            ui.label(RichText::new(&name).color(theme::TEXT_MUTED));
            ui.add_space(theme::SP_8);
            let probe = dialog.prepared.probe.clone();
            egui::Grid::new("role_grid")
                .num_columns(2)
                .spacing([theme::SP_12, theme::SP_8])
                .show(ui, |ui| {
                    for (a, role) in probe.audio.iter().zip(dialog.roles.iter_mut()) {
                        let title = a.title.as_deref().unwrap_or("untitled");
                        ui.vertical(|ui| {
                            ui.set_min_width(240.0);
                            ui.label(format!("Track {}: {title}", a.index + 1));
                            ui.label(
                                RichText::new(format!(
                                    "{} · {} ch · {} Hz",
                                    a.codec, a.channels, a.sample_rate
                                ))
                                .color(theme::TEXT_MUTED)
                                .size(theme::LABEL_PX),
                            );
                        });
                        egui::ComboBox::from_id_salt(("role", a.index))
                            .selected_text(role_label(*role))
                            .width(150.0)
                            .show_ui(ui, |ui| {
                                for (r, label) in ROLE_CHOICES {
                                    ui.selectable_value(role, r, label);
                                }
                            });
                        ui.end_row();
                    }
                });
            ui.add_space(theme::SP_8);
            ui.label(
                RichText::new(
                    "Every stream that is not Unused gets its own track. The Mix track is added muted.",
                )
                .color(theme::TEXT_MUTED)
                .size(theme::LABEL_PX),
            );
            ui.checkbox(&mut dialog.remember, "Remember for this layout");
            ui.add_space(theme::SP_8);
            ui.horizontal(|ui| {
                if widgets::primary_button(ui, "Add to timeline", theme::BUTTON_H).clicked() {
                    accept = true;
                }
                if widgets::button(ui, "Skip").clicked() {
                    skip = true;
                }
            });
        });
        if modal.should_close() {
            skip = true;
        }
        if accept {
            let d = self.dialog.take().expect("dialog is open");
            self.place(open, d.prepared, Some((d.roles, d.remember)), out);
        } else if skip {
            self.dialog = None;
        }
    }

    /// "Add all audio streams": clips for the streams of `asset` that have
    /// none yet (one undo step) and the waveforms they need.
    fn add_streams(&mut self, open: &mut OpenProject, asset: AssetId, out: &mut Outcome) {
        let name = open
            .doc
            .snapshot()
            .asset(asset)
            .map_or_else(|| asset.to_string(), |a| file_name(&a.path));
        match open.doc.add_streams(asset) {
            Ok(added) => {
                out.edited = true;
                let tracks = if added.new_tracks.is_empty() {
                    String::new()
                } else {
                    format!(", new tracks: {}", added.new_tracks.join(", "))
                };
                out.toasts.push((
                    format!("{name}: added {} audio clips{tracks}", added.clips.len()),
                    false,
                ));
                for n in &added.notes {
                    out.toasts.push((format!("{name}: {n}"), false));
                }
                let handle = open.doc.shared().read(|session| {
                    ingest::spawn_stream_jobs(&open.jobs, &self.rt, &open.db, session, &added)
                });
                let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
                self.rt.spawn(async move {
                    let failures = match handle.await {
                        Ok(report) => report.failures,
                        Err(e) => vec![format!("background task crashed: {e}")],
                    };
                    let _ = tx.send(Msg::Derived { name, failures });
                    ctx.request_repaint();
                });
            }
            Err(ingest::IngestError::NothingMissing(msg)) => out.toasts.push((msg, false)),
            Err(e) => out
                .toasts
                .push((format!("Cannot add audio streams of {name}: {e}"), true)),
        }
    }

    /// Places one recording (an edit) and queues its derived jobs.
    /// `roles`: the user's choice and whether to remember it; `None` uses the
    /// saved default or heuristic (and an existing asset keeps its roles).
    fn place(
        &mut self,
        open: &mut OpenProject,
        prepared: Prepared,
        roles: Option<(Vec<AudioRole>, bool)>,
        out: &mut Outcome,
    ) {
        let resolved = match roles {
            Some((roles, true)) => {
                ingest::resolve_roles(&prepared, Some(&roles), self.defaults(out))
            }
            Some((mut roles, false)) => {
                roles.resize(prepared.probe.audio.len(), AudioRole::Unused);
                Ok(roles)
            }
            None => ingest::resolve_roles(&prepared, None, self.defaults(out)),
        };
        let opts = IngestOptions {
            only_roles: None,
            author: Author::User,
        };
        let name = file_name(&prepared.path);
        let result = resolved.and_then(|r| open.ingest(&prepared, &r, &opts));
        out.edited = true;
        match result {
            Ok(it) => {
                let fps = open.doc.snapshot().settings.fps;
                out.toasts.push((
                    format!(
                        "Added {name} at {} ({} clips)",
                        it.start.to_timecode(fps),
                        it.clips.len()
                    ),
                    false,
                ));
                for s in it.skipped.iter().chain(&it.notes) {
                    out.toasts.push((format!("{name}: {s}"), false));
                }
                if it.asset_added {
                    let handle = open.doc.shared().read(|session| {
                        ingest::spawn_derived(&open.jobs, &self.rt, &open.db, session, &it)
                    });
                    let (audio_ready, handle) = (handle.audio, handle.all);
                    let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
                    // Transcribe the mic track once the proxy audio exists,
                    // without waiting for the video proxy (only when built
                    // with `--features transcribe`).
                    let tr = open.doc.snapshot().asset(it.asset).cloned().map(|a| {
                        (
                            open.jobs.clone(),
                            open.db.clone(),
                            open.doc.paths().clone(),
                            a,
                        )
                    });
                    self.rt.spawn(async move {
                        let mut early = Vec::new();
                        if let Some((jobs, db, paths, asset)) = tr
                            && matches!(audio_ready.await, Ok(Ok(())))
                            && let Err(e) = transcript::auto_submit(&jobs, &db, &paths, &asset)
                        {
                            early.push(format!("transcript: {e}"));
                        }
                        let mut failures = match handle.await {
                            Ok(report) => report.failures,
                            Err(e) => vec![format!("background task crashed: {e}")],
                        };
                        failures.extend(early);
                        let _ = tx.send(Msg::Derived { name, failures });
                        ctx.request_repaint();
                    });
                }
            }
            Err(e) => out.toasts.push((format!("Cannot add {name}: {e}"), true)),
        }
    }

    /// Starts thumbnail decoding for assets whose proxy exists.
    fn scan_thumbnails(&mut self, ctx: &egui::Context, open: &OpenProject) {
        if self.last_scan.is_some_and(|t| t.elapsed() < THUMB_SCAN) {
            return;
        }
        self.last_scan = Some(Instant::now());
        let paths = open.doc.paths().clone();
        for asset in &open.doc.snapshot().assets {
            if asset.video.is_none() || self.thumbs.contains_key(&asset.cache_key) {
                continue;
            }
            let video = proxy::video_path(&proxy::proxy_dir(&paths, &asset.cache_key));
            if !video.is_file() {
                continue;
            }
            self.thumbs.insert(asset.cache_key.clone(), Thumb::Loading);
            let (tx, ctx, key) = (self.tx.clone(), ctx.clone(), asset.cache_key.clone());
            std::thread::spawn(move || {
                let r = thumbnail::first_frame(&video, THUMB_W, THUMB_H).map_err(|e| e.to_string());
                let _ = tx.send(Msg::Thumb(key, r));
                ctx.request_repaint();
            });
        }
    }

    fn dev_cancel_jobs(&mut self, open: &OpenProject) {
        let Some((secs, started)) = self.dev_cancel.as_mut() else {
            return;
        };
        let statuses = open.jobs.statuses();
        let started = started.get_or_insert_with(Instant::now);
        if statuses.is_empty() {
            *started = Instant::now();
        } else if started.elapsed().as_secs_f64() >= *secs {
            for st in statuses.iter().filter(|s| !s.state.is_finished()) {
                open.jobs.cancel(st.id);
            }
            self.dev_cancel = None;
        }
    }

    /// A finished audio or video proxy means preview media exists now: reload
    /// the engine (clips whose media is still missing stay out of it).
    fn handle_finished_jobs(&mut self, open: &OpenProject, playhead: Ns) {
        let mut reload = false;
        for st in open.jobs.statuses() {
            if !st.state.is_finished() || !self.handled_jobs.insert(st.id) {
                continue;
            }
            if matches!(st.kind, JobKind::Proxy | JobKind::Audio) && st.state == JobState::Done {
                reload = true;
            }
        }
        if reload {
            open.reload_engine(playhead);
        }
    }

    // ----- drawing -----

    /// Contents of the Media tab.
    pub fn panel(&mut self, ui: &mut Ui, project: Option<&Project>) {
        ui.horizontal(|ui| {
            let add = ui.add_enabled_ui(project.is_some(), |ui| {
                widgets::button(ui, "Add recordings…")
            });
            if add.inner.clicked() {
                self.pick_files();
            }
            if self.busy > 0 || self.picker_open {
                ui.spinner();
            }
        });
        ui.add_space(theme::SP_8);

        widgets::section_header(ui, "Recordings");
        ui.add_space(theme::SP_4);
        let Some(project) = project else {
            ui.label(RichText::new("Open a project to add media").color(theme::TEXT_MUTED));
            return;
        };
        if project.assets.is_empty() {
            ui.label(
                RichText::new("No recordings yet. Add files or drop them here.")
                    .color(theme::TEXT_MUTED),
            );
        }
        let fps = project.settings.fps;
        let mut append: Option<PathBuf> = None;
        let mut all_streams: Option<AssetId> = None;
        let list_h = (ui.available_height() - 60.0).max(120.0);
        egui::ScrollArea::vertical()
            .id_salt("recordings")
            .max_height(list_h)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for asset in &project.assets {
                    let thumb = self.thumbs.get(&asset.cache_key);
                    let offline = self.offline.contains(&asset.id);
                    let row = recording_row(ui, asset, thumb, fps, offline);
                    if row.double_clicked() && !offline {
                        append = Some(asset.path.clone());
                    }
                    row.context_menu(|ui| {
                        if ui.button("Add all audio streams").clicked() {
                            all_streams = Some(asset.id);
                            ui.close();
                        }
                        if ui.button("Append to timeline").clicked() {
                            append = Some(asset.path.clone());
                            ui.close();
                        }
                    });
                    ui.add_space(theme::SP_4);
                }
            });
        if let Some(path) = append {
            self.add_paths(vec![path]);
        }
        if let Some(id) = all_streams {
            self.pending_streams.push(id);
        }
        ui.add_space(theme::SP_8);
        self.upgrade.show(ui);
    }
}

fn known_asset(open: &OpenProject, key: &str) -> bool {
    open.doc
        .snapshot()
        .assets
        .iter()
        .any(|a| a.cache_key == key)
}

fn probe_all(paths: Vec<PathBuf>, tx: &Sender<Msg>, ctx: &egui::Context) {
    for path in paths {
        let r = ingest::prepare(&path).map_err(|e| format!("{}: {e}", path.display()));
        let _ = tx.send(Msg::Prepared(r));
        ctx.request_repaint();
    }
}

fn drop_overlay(ctx: &egui::Context) {
    let rect = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::NULL.with("drop_overlay"),
    ));
    painter.rect_filled(rect, 0.0, theme::ACCENT_TINT);
    painter.rect_stroke(
        rect.shrink(6.0),
        theme::R_BUTTON,
        Stroke::new(2.0, theme::ACCENT),
        egui::StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "Drop recordings to add them",
        egui::FontId::proportional(20.0),
        theme::TEXT,
    );
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn recording_row(
    ui: &mut Ui,
    asset: &Asset,
    thumb: Option<&Thumb>,
    fps: FrameRate,
    offline: bool,
) -> egui::Response {
    let thumb_size = Vec2::new(THUMB_W as f32, THUMB_H as f32) * 0.75;
    let height = thumb_size.y + 2.0 * theme::SP_6;
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click());
    let fill = if resp.hovered() {
        theme::SURFACE_3
    } else {
        theme::SURFACE_2
    };
    let p = ui.painter().clone();
    p.rect_filled(rect, theme::R_SMALL, fill);
    let thumb_rect = egui::Rect::from_min_size(rect.min + Vec2::splat(theme::SP_6), thumb_size);
    match thumb {
        Some(Thumb::Ready(tex)) => {
            egui::Image::new(tex)
                .corner_radius(3)
                .paint_at(ui, thumb_rect);
        }
        _ => {
            p.rect_filled(thumb_rect, 3.0, theme::BG);
            let label = match (thumb, asset.video.is_some()) {
                (Some(Thumb::Loading), _) => "…",
                (_, false) => "audio",
                _ => "no proxy",
            };
            p.text(
                thumb_rect.center(),
                egui::Align2::CENTER_CENTER,
                label,
                egui::FontId::proportional(theme::LABEL_PX),
                theme::TEXT_MUTED,
            );
        }
    }
    let x = thumb_rect.right() + theme::SP_8;
    let width = (rect.right() - x - theme::SP_6).max(10.0);
    // One line, clipped.
    let galley = p.layout_no_wrap(
        file_name(&asset.path),
        egui::FontId::proportional(theme::BASE_PX),
        theme::TEXT,
    );
    let clip = egui::Rect::from_min_size(egui::pos2(x, thumb_rect.top()), Vec2::new(width, 18.0));
    p.with_clip_rect(clip).galley(clip.min, galley, theme::TEXT);
    let codec = asset
        .video
        .as_ref()
        .map_or("audio only", |v| v.codec.as_str());
    let line = |text: String, font: egui::FontId, y: f32| {
        let galley = p.layout_no_wrap(text, font, theme::TEXT_MUTED);
        let r =
            egui::Rect::from_min_size(egui::pos2(x, thumb_rect.top() + y), Vec2::new(width, 16.0));
        p.with_clip_rect(r).galley(r.min, galley, theme::TEXT_MUTED);
    };
    line(
        asset.duration.to_timecode(fps),
        egui::FontId::monospace(11.0),
        18.0,
    );
    if offline {
        let galley = p.layout_no_wrap(
            "offline · plays from proxies".to_string(),
            egui::FontId::proportional(theme::LABEL_PX),
            theme::EV_LEVEL,
        );
        let r = egui::Rect::from_min_size(
            egui::pos2(x, thumb_rect.top() + 33.0),
            Vec2::new(width, 16.0),
        );
        p.with_clip_rect(r).galley(r.min, galley, theme::EV_LEVEL);
    } else {
        line(
            format!("{} audio · {codec}", asset.audio.len()),
            egui::FontId::proportional(theme::LABEL_PX),
            33.0,
        );
    }
    let roles: Vec<String> = asset
        .audio
        .iter()
        .map(|a| format!("{}: {}", a.index + 1, role_label(a.role)))
        .collect();
    resp.on_hover_text(format!(
        "{}\n{}\n{}\nRight-click: Add all audio streams",
        asset.path.display(),
        if offline {
            "The original is offline: Relink it from the top bar to append it again."
        } else {
            "Double-click to append to the timeline."
        },
        if roles.is_empty() {
            "no audio".to_string()
        } else {
            roles.join(", ")
        }
    ))
}
