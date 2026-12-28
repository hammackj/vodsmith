//! Top-level `eframe::App`: layout, the open project, engine events and the
//! File menu, preview and transport.
//!
//! [`VodsmithApp`] and its construction live here; the rest is split by
//! concern: `show` (one frame), `actions` (edits and transport),
//! `lifecycle` (open, leave, quit), `sync` (the agent and background
//! work), `render`, `library` (gallery actions, outros),
//! `short_videos`, `overlays`, `dev` (debug hooks) and, with the
//! `nox` feature, `nox`.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vodsmith_core::time::{FrameRate, Ns};
use vodsmith_engine::{AudioOutput, Cmd, Event, PlayState};

use super::agent::AgentUi;
use super::assets_tab::AssetsTab;
use super::clip_audio::ClipAudioInspector;
use super::cuts::CutsState;
use super::duck_sync::DuckSync;
use super::episode::{EpisodeBar, EpisodeUi};
use super::export::ExportUi;
use super::framegrab::FrameGrabUi;
use super::gain_presets::GainPresetsWindow;
use super::jobs_panel::{self, JobsWindow};
use super::keymap::{self, Action, EditOp, MarkOp, Transport};
use super::logs::LogsState;
use super::media::MediaState;
use super::quit::{CloseReason, CloseUi, Decision};
use super::relink::RelinkUi;
use super::session::{self, OpenProject};
use super::shorts::{self, ShortsUi};
use super::thumb_layout::ThumbLayoutEditor;
use super::thumbpick::ThumbPick;
use super::timeline::{TimelineState, marks};
use super::title_edit::TitleEditor;
use super::topbar::{ExportClick, FileAction, SaveState};
use super::transcript::TranscriptState;
use super::transition_inspector::TransitionInspector;
use super::trim_ends::TrimEndsUi;
use super::{edit_ops, gallery, panels, start, theme, topbar};

mod actions;
mod dev;
mod library;
mod lifecycle;
#[cfg(feature = "nox")]
mod nox;
mod overlays;
mod render;
mod short_videos;
mod show;
mod sync;
#[cfg(test)]
mod test_hooks;

use dev::DevHooks;
#[cfg(feature = "nox")]
use nox::NoxSeen;
use short_videos::ShortVideos;

const LAYOUT_KEY: &str = "vodsmith.layout.v1";
const RECENT_KEY: &str = "vodsmith.recent.v1";
/// The keys saved before the rename (the app was called Cutline): read when
/// the new ones are not there yet.
const LEGACY_LAYOUT_KEY: &str = "cutline.layout.v1";
const LEGACY_RECENT_KEY: &str = "cutline.recent.v1";
const MAX_RECENT: usize = 8;
const TOAST_SECS: u64 = 6;
/// Keep polling engine events for this long after a command (the engine only
/// repaints on new frames).
const POLL_AFTER_CMD: Duration = Duration::from_secs(2);

/// Which panels are open. Panel sizes are persisted by egui's own memory
/// (`persist_egui_memory`); this adds the collapsed state.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    pub left_open: bool,
    pub right_open: bool,
    pub timeline_open: bool,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            left_open: true,
            right_open: true,
            timeline_open: true,
        }
    }
}

struct Toast {
    text: String,
    error: bool,
    until: Instant,
}

/// When the cover frame (`.vodsmith/cover.jpg`) was last saved.
#[derive(Default)]
struct CoverTracker {
    /// Playhead of the last cover.
    at: Option<Ns>,
    when: Option<Instant>,
}

impl CoverTracker {
    const EVERY: Duration = Duration::from_secs(15);

    /// The playhead moved since the last cover and (unless `force`) the
    /// last one is not fresh.
    fn due(&self, playhead: Ns, force: bool) -> bool {
        self.at != Some(playhead) && (force || self.when.is_none_or(|w| w.elapsed() >= Self::EVERY))
    }

    fn mark(&mut self, playhead: Ns) {
        self.at = Some(playhead);
        self.when = Some(Instant::now());
    }
}

/// Where leaving the open episode goes.
pub(super) enum Leave {
    /// The series' page in the gallery (the library for a loose project).
    SeriesPage,
    /// Another episode, opened directly.
    Open(PathBuf),
    /// A new project in this folder (File > New project...).
    Create(PathBuf),
}

enum Dialog {
    New,
    Open,
}

/// The File > New / Open project folder pickers: each runs on its own
/// thread and answers through this channel.
struct FolderDialogs {
    tx: Sender<(Dialog, Option<PathBuf>)>,
    rx: Receiver<(Dialog, Option<PathBuf>)>,
    /// One is showing.
    open: bool,
}

impl FolderDialogs {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            open: false,
        }
    }
}

/// Background suggestion runs started from the Shorts and Punch-ins panels.
#[derive(Default)]
struct SuggestRuns {
    /// A Suggest highlights run in progress.
    shorts: Option<Receiver<Result<vodsmith_api::Suggested, String>>>,
    /// A Suggest punch-ins run in progress.
    punch_ins: Option<Receiver<Result<vodsmith_api::PunchInSuggested, String>>>,
}

/// The series outro project's windows and the credit roll, with what was
/// asked of them for the next frame.
#[derive(Default)]
struct OutroTools {
    /// The series outro project.
    ui: super::outro::OutroUi,
    /// Render and use as series outro was chosen (opened next frame).
    render_ask: bool,
    /// Credit roll from a members export.
    credit_roll: super::credit_roll::CreditRoll,
    /// Asked for this frame: `Some(None)` opens the file dialog,
    /// `Some(Some(csv))` builds from that file (tests).
    credit_roll_ask: Option<Option<std::path::PathBuf>>,
}

pub struct VodsmithApp {
    layout: Layout,
    pub(super) left_tab: panels::left::Tab,
    media: MediaState,
    export: ExportUi,
    /// Frame grab and Make thumbnail.
    framegrab: FrameGrabUi,
    /// Edit > Audio gain presets.
    gain_presets: GainPresetsWindow,
    /// The Add / Edit text window.
    text_form: Option<super::text_form::TextForm>,
    /// The outro project's windows and the credit roll.
    outro: OutroTools,
    /// File > Settings….
    settings: super::settings::SettingsUi,
    /// The render queue.
    render_queue: super::render_queue::QueueUi,
    /// File > YouTube uploads….
    youtube: super::youtube::YoutubeUi,
    /// The AppImage updater and its top bar notice.
    updater: super::updater::Updater,
    thumbpick: ThumbPick,
    thumb_layout: ThumbLayoutEditor,
    /// Trim dead ends: the run, the hover preview and the result card.
    trim_ends: TrimEndsUi,
    /// Keeps the mic's speech in the project for ducking.
    duck_sync: DuckSync,
    logs: LogsState,
    /// The Assets tab: the series' logos, fonts, images, audio, video.
    assets: AssetsTab,
    /// Offline originals: banner, dialog, search.
    relink: RelinkUi,
    /// The episode panel and breadcrumb.
    episode: EpisodeUi,
    /// The Tasks window the top bar chip opens.
    jobs_window: JobsWindow,
    /// The connected agents and their background work, from their agent
    /// files, and when they were last read.
    agents: (Vec<vodsmith_api::live::AgentInfo>, Option<Instant>),
    /// Quit / close with jobs running.
    close: CloseUi,
    transcript: TranscriptState,
    /// Transcript keywords: their hits and the Keywords window.
    keywords: super::keywords::KeywordsUi,
    /// Where learned sounds go; `None` is `Sounds::default_path` (tests
    /// point it at a temp folder).
    sounds_path: Option<std::path::PathBuf>,
    /// What the Nox sync last saw of the open project.
    #[cfg(feature = "nox")]
    nox_seen: Option<NoxSeen>,
    cuts: CutsState,
    agent: AgentUi,
    /// Transcribe / silence / activity: menu, rows, state.
    analysis: super::analysis::AnalysisUi,
    clip_audio: ClipAudioInspector,
    /// The Shorts panel and the crop frame over the preview.
    shorts: ShortsUi,
    /// Suggest highlights / punch-ins runs in progress.
    suggest: SuggestRuns,
    /// The open episode's shorts that have their own video,
    /// re-read from the library every few seconds.
    short_videos: Option<ShortVideos>,
    /// Transcripts the open episode was given automatically: the
    /// folder, the recordings tried, when it last looked.
    auto_transcribe: Option<(PathBuf, Vec<String>, Instant)>,
    /// When the renders' status was last written for the agent, and
    /// whether there was one.
    render_status: (Option<Instant>, bool),
    /// Transition and video-fade popover.
    fx_inspector: TransitionInspector,
    /// The user's default transition length, refreshed each frame from
    /// egui's persisted memory (Shift+D has no `egui::Context`).
    default_transition: Ns,
    title_edit: TitleEditor,
    /// A title just added; its editor opens on the next frame.
    pending_title_edit: Option<vodsmith_core::model::ClipId>,
    open: Option<OpenProject>,
    pub(super) timeline: TimelineState,
    preview: panels::center::Preview,
    transport: Transport,
    /// A suggestion's Play: pause when the playhead reaches this time.
    play_until: Option<Ns>,
    save: SaveState,
    recents: Vec<PathBuf>,
    /// The start screen: series library and episode gallery.
    gallery: gallery::Gallery,
    /// When the episode cover frame was last saved.
    cover: CoverTracker,
    /// Series choice made on the start screen for the project being created.
    pending_episode: Option<start::EpisodeChoice>,
    /// Where the series library is read from.
    series_store: start::SeriesStore,
    toasts: Vec<Toast>,
    dialogs: FolderDialogs,
    rt: tokio::runtime::Runtime,
    /// Projects handed to the background preparer on [`rt`](Self::rt) when
    /// they closed with jobs unfinished: released before `rt` goes.
    handed_off: Vec<std::path::PathBuf>,
    poll_until: Instant,
    /// The position the engine reported last (UI tests wait for a seek).
    #[cfg(test)]
    reported_position: Option<Ns>,
    dev: DevHooks,
    /// Where the engine plays audio (`Fake` in the UI tests).
    audio: AudioOutput,
    /// Which episode is open, for `vodsmith mcp` to follow.
    live: vodsmith_api::live::LiveFile,
    /// The agent's requests to the editor.
    editor_box: vodsmith_api::editor::EditorBox,
}

/// The runtime's shutdown waits for its blocking work, and the preparer's
/// work waits for jobs that run on the runtime: stop what this editor handed
/// off first (its jobs stay saved and resume next time), or dropping hangs.
impl Drop for VodsmithApp {
    fn drop(&mut self) {
        for dir in std::mem::take(&mut self.handed_off) {
            vodsmith_api::preparer::global().release(&dir);
        }
    }
}

impl VodsmithApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup: Option<PathBuf>) -> Self {
        // `vodsmith -p <dir>`, else the dev env var.
        let startup = startup.or_else(|| super::dev_var("VODSMITH_DEV_PROJECT").map(PathBuf::from));
        let mut app = Self::build(
            &cc.egui_ctx,
            cc.storage,
            startup,
            AudioOutput::Pulse { device: None },
            start::SeriesStore::UserLibrary,
            vodsmith_api::live::LiveFile::user(),
        );
        if let Some(ch) = vodsmith_api::editor::Channel::user() {
            app.editor_box = vodsmith_api::editor::EditorBox::open(ch);
        }
        app
    }

    /// The app without an `eframe::CreationContext` (the UI tests build it
    /// on a headless `egui::Context`). No environment variable picks the
    /// project; `storage` holds the persisted layout, if any.
    fn build(
        ctx: &egui::Context,
        storage: Option<&dyn eframe::Storage>,
        startup: Option<PathBuf>,
        audio: AudioOutput,
        series_store: start::SeriesStore,
        live: vodsmith_api::live::LiveFile,
    ) -> Self {
        theme::apply(ctx);
        let layout = storage
            .and_then(|s| {
                eframe::get_value(s, LAYOUT_KEY).or_else(|| eframe::get_value(s, LEGACY_LAYOUT_KEY))
            })
            .unwrap_or_default();
        let recents = storage
            .and_then(|s| {
                eframe::get_value(s, RECENT_KEY).or_else(|| eframe::get_value(s, LEGACY_RECENT_KEY))
            })
            .unwrap_or_default();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("cannot start the job runtime");
        let mut app = Self {
            layout,
            left_tab: panels::left::Tab::Media,
            media: MediaState::new(ctx, rt.handle().clone()),
            export: ExportUi::default(),
            framegrab: FrameGrabUi::default(),
            gain_presets: GainPresetsWindow::default(),
            text_form: None,
            outro: OutroTools::default(),
            settings: Default::default(),
            render_queue: Default::default(),
            youtube: Default::default(),
            updater: super::updater::Updater::new(vodsmith_api::update::appimage_path()),
            thumbpick: ThumbPick::default(),
            thumb_layout: ThumbLayoutEditor::new(ctx),
            trim_ends: TrimEndsUi::new(ctx.clone()),
            duck_sync: DuckSync::default(),
            logs: LogsState::new(ctx),
            assets: AssetsTab::new(ctx),
            relink: RelinkUi::default(),
            episode: EpisodeUi::new(ctx),
            jobs_window: JobsWindow::default(),
            agents: (Vec::new(), None),
            close: CloseUi::default(),
            transcript: TranscriptState::new(),
            keywords: Default::default(),
            sounds_path: None,
            #[cfg(feature = "nox")]
            nox_seen: None,
            cuts: CutsState::new(ctx, rt.handle().clone()),
            agent: AgentUi::default(),
            analysis: super::analysis::AnalysisUi::default(),
            clip_audio: ClipAudioInspector::new(),
            shorts: ShortsUi::default(),
            suggest: SuggestRuns::default(),
            short_videos: None,
            auto_transcribe: None,
            render_status: (None, false),
            fx_inspector: TransitionInspector::default(),
            default_transition: super::timeline::transitions::DEFAULT_DURATION,
            title_edit: TitleEditor::default(),
            pending_title_edit: None,
            open: None,
            timeline: TimelineState::new(false),
            preview: panels::center::Preview::default(),
            transport: Transport::default(),
            play_until: None,
            save: SaveState::Saved,
            recents,
            gallery: gallery::Gallery::new(ctx),
            cover: CoverTracker::default(),
            pending_episode: None,
            series_store,
            toasts: Vec::new(),
            dialogs: FolderDialogs::new(),
            rt,
            handed_off: Vec::new(),
            poll_until: Instant::now(),
            #[cfg(test)]
            reported_position: None,
            dev: DevHooks::from_env(),
            audio,
            live,
            editor_box: vodsmith_api::editor::EditorBox::disabled(),
        };
        app.gallery.refresh(&app.series_store, None);
        // Screenshots of the start screen count from the first frame.
        if app.dev.shot_dir.is_some() {
            app.dev.loaded_at = Some(Instant::now());
        }
        app.preview.debug = app.dev.autoplay;
        if super::dev_var("VODSMITH_DEV_TAB").is_some_and(|v| v == "logs") {
            app.left_tab = panels::left::Tab::Logs;
        }
        if let Some(dir) = startup {
            app.open_path(ctx, &dir);
        }
        app
    }

    fn toast(&mut self, text: impl Into<String>, error: bool) {
        let text = text.into();
        if error {
            tracing::warn!("{text}");
        }
        self.toasts.push(Toast {
            text,
            error,
            until: Instant::now() + Duration::from_secs(TOAST_SECS),
        });
    }

    fn poll(&mut self) {
        self.poll_until = Instant::now() + POLL_AFTER_CMD;
    }

    fn send(&mut self, cmds: Vec<Cmd>) {
        // A seek off screen scrolls the timeline to it.
        if let Some((_, duration)) = self.timeline_info() {
            for c in &cmds {
                if let Cmd::Seek { to, .. } = c {
                    self.timeline.view.reveal(*to, duration);
                }
            }
        }
        if let Some(open) = &self.open {
            for c in cmds {
                open.engine.send(c);
            }
        }
        self.poll();
    }

    fn show_toasts(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Area::new(egui::Id::NULL.with("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -16.0))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                for t in &self.toasts {
                    egui::Frame::new()
                        .fill(theme::SURFACE_2)
                        .stroke(egui::Stroke::new(
                            1.0,
                            if t.error {
                                theme::EV_DEATH
                            } else {
                                theme::BORDER
                            },
                        ))
                        .corner_radius(theme::R_BUTTON)
                        .inner_margin(egui::Margin::same(theme::SP_10 as i8))
                        .show(ui, |ui| {
                            ui.set_max_width(420.0);
                            ui.label(egui::RichText::new(&t.text).color(theme::TEXT));
                        });
                }
            });
    }
}

impl eframe::App for VodsmithApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.inject_dev_input(ctx, raw);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, LAYOUT_KEY, &self.layout);
        eframe::set_value(storage, RECENT_KEY, &self.recents);
    }
}
