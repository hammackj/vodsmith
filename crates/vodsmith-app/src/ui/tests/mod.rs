//! Headless end-to-end tests of the editor (`egui_kittest`).
//!
//! The real [`VodsmithApp`] runs on the harness's `egui::Context`: real
//! session, real GStreamer engine (with a fake audio sink), real job queue and
//! local API server. Nothing is rendered and no window opens (the harness has
//! no renderer), so the tests run anywhere GES works. Differences from the
//! real app:
//! - audio goes to a `fakesink` instead of PulseAudio;
//! - eframe persistence is off (the layout is not loaded or saved) and the
//!   saved track-role defaults are kept in memory;
//! - the native file dialogs are not driven: media goes in through
//!   `MediaState::add_paths`, the code the Media panel's button and drops
//!   end in, and the role dialog is clicked like a user would.
//!
//! Fixtures (`target/fixtures/a.mov`, `b.mov`) come from `scripts/`; a test
//! that needs one skips cleanly when it is missing.

mod agent_connect;
mod analysis;
mod assets;
mod bookends;
mod censor;
mod credit_roll;
mod episode;
mod flows;
mod framegrab;
mod gain_presets;
mod gallery;
mod jlcut;
mod jobs;
mod keywords;
mod learn_sound;
mod outro;
mod overlay;
mod proxy_upgrade;
mod render_queue;
mod shorts;
mod slip;
mod speed;
mod text_form;
mod thumb_episode;
mod thumb_layout;
mod thumbpick;
mod timeline_cut;
mod timeline_layout;
mod timeline_transitions;
mod timeline_zoom;
mod videos;
mod youtube;
mod zoom;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Key, Modifiers, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use vodsmith_core::model::{Author, Clip, Project, Track};

use super::app::VodsmithApp;

/// How long a state may take to settle before the test fails.
pub const TIMEOUT: Duration = Duration::from_secs(20);

/// How long a step that runs headless Krita may take. Each run starts Krita
/// with fresh folders, so it first builds its resource database (about 10 s
/// of one core alone, far more with the rest of the suite running beside
/// it); [`TIMEOUT`] is too short for that. Passing tests wait no longer.
pub const KRITA_TIMEOUT: Duration = Duration::from_secs(240);

/// How long a step that draws or renders media may take (an outro's credit
/// roll frames, say): seconds alone, far more on a shared CI runner with the
/// rest of the suite beside it. Passing tests wait no longer.
pub const MEDIA_TIMEOUT: Duration = Duration::from_secs(120);

/// Initialises GStreamer the way the app does (GES first, once). Tests that
/// reach `gst::init` through the media crate call this first, or a probe on
/// one test thread can deadlock against the engine's `ges::init` on another.
pub fn init_gst() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| vodsmith_engine::init().expect("GStreamer and GES initialise"));
}

const MEM_KEY: &str = "egui_memory";

/// eframe's storage, in memory: how egui's memory round-trips on a restart.
#[derive(Default)]
struct MemStorage(std::collections::HashMap<String, String>);

impl eframe::Storage for MemStorage {
    fn get_string(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
    fn set_string(&mut self, key: &str, value: String) {
        self.0.insert(key.to_owned(), value);
    }
    fn remove_string(&mut self, key: &str) {
        self.0.remove(key);
    }
    fn flush(&mut self) {}
}

/// The app is built on the harness's own context, on the first frame.
pub struct Slot {
    app: Option<VodsmithApp>,
    startup: Option<PathBuf>,
}

impl Slot {
    fn app(&self) -> &VodsmithApp {
        self.app.as_ref().expect("the first frame has run")
    }
}

/// The editor under test plus the temp directory holding its project.
pub struct Editor {
    h: Harness<'static, Slot>,
    _dir: tempfile::TempDir,
}

/// `target/fixtures/<name>`, or `None` (with a note) when it is missing.
pub fn fixture(name: &str) -> Option<PathBuf> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/fixtures")
        .join(name);
    if p.exists() {
        Some(p.canonicalize().expect("fixture path"))
    } else {
        vodsmith_media::testsupport::missing_fixture(&p);
        eprintln!("skipping: fixture {} is missing", p.display());
        None
    }
}

impl Editor {
    /// An editor with a fresh, empty project (1440p60) already open.
    pub fn new() -> Editor {
        Self::with_memory(None)
    }

    /// Like [`Editor::new`], with egui's memory (panel sizes, ...) restored
    /// from what [`Editor::memory_json`] saved, as eframe does on start.
    pub fn with_memory(memory: Option<String>) -> Editor {
        let mut ed = Self::build(memory, true);
        ed.settle("project opens", |a| a.project().is_some());
        ed
    }

    /// An editor showing the start screen (no project open).
    pub fn on_start_screen() -> Editor {
        Self::build(None, false)
    }

    fn build(memory: Option<String>, open_project: bool) -> Editor {
        // Never the user's config, cache, runtime folder or desktop.
        vodsmith_media::dirs::isolate_for_tests();
        init_gst();
        let dir = tempfile::tempdir().expect("temp dir");
        let project = dir.path().join("project");
        // Create the project on disk, then let the app open it like
        // `vodsmith -p <dir>`. The session (and its lock) is dropped first.
        drop(super::session::create_session(project.clone()).expect("create project"));
        let mut h = Harness::builder()
            .with_size(vec2(1440.0, 900.0))
            // Fonts and text styles must exist before the first frame's Ui.
            .with_context_setup(move |ctx| {
                if let Some(json) = &memory {
                    let store =
                        MemStorage(std::iter::once((MEM_KEY.to_owned(), json.clone())).collect());
                    let m: egui::Memory = eframe::get_value(&store, MEM_KEY).expect("saved memory");
                    ctx.memory_mut(|mem| *mem = m);
                }
                // After the restore, as in the app (it replaces the style).
                super::theme::apply(ctx);
            })
            .build_ui_state(
                |ui, slot: &mut Slot| {
                    let startup = slot.startup.take();
                    let app = slot
                        .app
                        .get_or_insert_with(|| VodsmithApp::for_test(ui.ctx(), startup));
                    app.show(ui);
                },
                Slot {
                    app: None,
                    startup: open_project.then_some(project),
                },
            );
        h.step();
        Editor { h, _dir: dir }
    }

    /// An editor whose project already holds `a.mov` (video + every audio
    /// stream on its own track). `None` when the fixture is missing.
    pub fn with_recording() -> Option<Editor> {
        let a = fixture("a.mov")?;
        let mut ed = Editor::new();
        ed.add_media(a);
        Some(ed)
    }

    /// Adds a recording the way the Media panel does and accepts the role
    /// dialog with its suggested roles.
    pub fn add_media(&mut self, path: PathBuf) {
        let before = self.project().clips.len();
        self.app_mut().add_media(vec![path]);
        self.click("Add to timeline");
        self.settle("the recording is placed", |a| {
            a.project().is_some_and(|p| p.clips.len() > before) && a.media_idle()
        });
    }

    /// What eframe would persist of egui's memory.
    pub fn memory_json(&self) -> String {
        let mut store = MemStorage::default();
        self.h
            .ctx
            .memory(|m| eframe::set_value(&mut store, MEM_KEY, m));
        store.0.remove(MEM_KEY).expect("memory was saved")
    }

    /// Entries on the undo stack up to the cursor: `(author, label)`.
    pub fn undo_log(&self) -> Vec<(Author, String)> {
        self.app().shared().expect("a project is open").read(|s| {
            let st = s.stack();
            st.entries()[..st.cursor()]
                .iter()
                .map(|e| (e.author, e.summary.clone()))
                .collect()
        })
    }

    /// A pointer drag on a node: press at its centre, move by `dx` in
    /// several steps, release.
    pub fn drag_label(&mut self, label: &str, dx: f32) {
        self.wait_for_label(label);
        let from = self.h.get_by_label(label).rect().center();
        let ev = |e| self.h.event(e);
        ev(egui::Event::PointerMoved(from));
        self.h.step();
        self.h.event(egui::Event::PointerButton {
            pos: from,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        self.h.step();
        for i in 1..=6 {
            self.h.event(egui::Event::PointerMoved(
                from + vec2(dx * i as f32 / 6.0, 0.0),
            ));
            self.h.step();
        }
        self.h.event(egui::Event::PointerButton {
            pos: from + vec2(dx, 0.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        self.h.step();
        self.h.step();
    }

    /// Like [`Editor::drag_label`], for the first node with this label, by
    /// an arbitrary offset.
    pub fn drag_label_by(&mut self, label: &str, by: egui::Vec2) {
        self.wait_for_label(label);
        let from = self
            .h
            .get_all_by_label(label)
            .next()
            .unwrap()
            .rect()
            .center();
        self.h.event(egui::Event::PointerMoved(from));
        self.h.step();
        self.h.event(egui::Event::PointerButton {
            pos: from,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        });
        self.h.step();
        for i in 1..=6 {
            self.h
                .event(egui::Event::PointerMoved(from + by * (i as f32 / 6.0)));
            self.h.step();
        }
        self.h.event(egui::Event::PointerButton {
            pos: from + by,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        });
        self.h.step();
        self.h.step();
    }

    /// Sets a node's value the way a screen reader does (AccessKit
    /// `SetValue`), without any pointer events.
    pub fn set_value_accesskit(&mut self, label: &str, value: f64) {
        self.wait_for_label(label);
        self.h.get_by_label(label).set_value_accesskit(value);
        self.h.step();
        self.h.step();
    }

    /// Screen rect of the first node with this label.
    pub fn first_rect(&mut self, label: &str) -> egui::Rect {
        self.wait_for_label(label);
        self.h.get_all_by_label(label).next().unwrap().rect()
    }

    pub fn app(&self) -> &VodsmithApp {
        self.h.state().app()
    }

    pub fn app_mut(&mut self) -> &mut VodsmithApp {
        self.h.state_mut().app.as_mut().expect("first frame ran")
    }

    pub fn project(&self) -> std::sync::Arc<Project> {
        self.app().project().expect("a project is open")
    }

    pub fn project_dir(&self) -> PathBuf {
        self.app().project_dir().expect("a project is open")
    }

    pub fn track(&self, name: &str) -> Track {
        self.project()
            .tracks
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no track {name}: {:?}", self.track_names()))
            .clone()
    }

    pub fn track_names(&self) -> Vec<String> {
        self.project()
            .tracks
            .iter()
            .map(|t| t.name.clone())
            .collect()
    }

    pub fn clips_on(&self, track: &str) -> Vec<Clip> {
        let id = self.track(track).id;
        let mut v: Vec<Clip> = self
            .project()
            .clips
            .iter()
            .filter(|c| c.track == id)
            .cloned()
            .collect();
        v.sort_by_key(|c| c.timeline_start);
        v
    }

    /// Frames until `done` holds, at most [`TIMEOUT`]. Err with the toasts
    /// on a timeout (for callers that tolerate it); `settle` panics.
    pub fn try_settle(&mut self, done: impl FnMut(&VodsmithApp) -> bool) -> Result<(), String> {
        self.try_settle_for(TIMEOUT, done)
    }

    fn try_settle_for(
        &mut self,
        timeout: Duration,
        mut done: impl FnMut(&VodsmithApp) -> bool,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            self.h.step();
            if done(self.app()) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(format!("toasts: {:?}", self.app().toast_texts()));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn settle(&mut self, what: &str, done: impl FnMut(&VodsmithApp) -> bool) {
        if let Err(e) = self.try_settle(done) {
            panic!("timed out waiting for: {what} ({e})");
        }
    }

    /// [`Editor::settle`] for a step that runs headless Krita
    /// ([`KRITA_TIMEOUT`]).
    pub fn settle_krita(&mut self, what: &str, done: impl FnMut(&VodsmithApp) -> bool) {
        if let Err(e) = self.try_settle_for(KRITA_TIMEOUT, done) {
            panic!("timed out waiting for: {what} ({e})");
        }
    }

    /// [`Editor::settle`] for a step that draws or renders media
    /// ([`MEDIA_TIMEOUT`]).
    pub fn settle_media(&mut self, what: &str, done: impl FnMut(&VodsmithApp) -> bool) {
        if let Err(e) = self.try_settle_for(MEDIA_TIMEOUT, done) {
            panic!("timed out waiting for: {what} ({e})");
        }
    }

    /// Runs frames until a node with this label exists.
    pub fn wait_for_label(&mut self, label: &str) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.h.step();
            if self.h.query_all_by_label(label).next().is_some() {
                return;
            }
            assert!(Instant::now() < deadline, "no widget labelled {label:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn has_label(&mut self, label: &str) -> bool {
        self.h.step();
        self.h.query_all_by_label(label).next().is_some()
    }

    /// Whether some widget's label contains `part`.
    pub fn has_label_containing(&mut self, part: &str) -> bool {
        self.h.step();
        self.h.query_all_by_label_contains(part).next().is_some()
    }

    /// Clicks the widget with this label (waits for it to appear first).
    pub fn click(&mut self, label: &str) {
        self.wait_for_label(label);
        self.h.get_by_label(label).click();
        self.h.step();
        self.h.step();
    }

    pub fn press(&mut self, key: Key) {
        self.press_mod(Modifiers::NONE, key);
    }

    pub fn press_mod(&mut self, mods: Modifiers, key: Key) {
        self.h.key_press_modifiers(mods, key);
        self.h.step();
        self.h.step();
    }

    pub fn ctrl(&mut self, key: Key) {
        self.press_mod(Modifiers::COMMAND, key);
    }

    pub fn ctrl_shift(&mut self, key: Key) {
        self.press_mod(Modifiers::COMMAND | Modifiers::SHIFT, key);
    }

    /// Frames, for the UI to take in what changed.
    pub fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.h.step();
        }
    }

    pub fn harness(&mut self) -> &mut Harness<'static, Slot> {
        &mut self.h
    }
}
