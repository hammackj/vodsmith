//! The jobs chip and window and quit / close with jobs running,
//! driven like a user. The jobs here are fakes that wait for a gate
//! (they stand in for a proxy that takes minutes).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use egui::{Key, Modifiers};
use egui_kittest::kittest::Queryable;
use vodsmith_media::jobs::{
    AssetKey, Job, JobCtx, JobError, JobId, JobKind, JobQueue, JobState, Resource,
};

use super::Editor;

/// Runs until `gate` opens or it is cancelled, reporting 40 %.
struct Slow {
    gate: Arc<AtomicBool>,
}

impl Job for Slow {
    fn kind(&self) -> JobKind {
        JobKind::Proxy
    }
    fn asset(&self) -> AssetKey {
        "abcdefgh".into()
    }
    fn resource(&self) -> Resource {
        Resource::Cpu
    }
    fn run(&mut self, ctx: &JobCtx) -> Result<(), JobError> {
        ctx.progress(0.4, "video proxy");
        while !self.gate.load(Ordering::SeqCst) {
            if ctx.is_cancelled() {
                return Err(JobError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

fn start_slow(ed: &Editor) -> (JobQueue, JobId, Arc<AtomicBool>) {
    let q = ed.app().jobs_for_test().expect("a project is open");
    let gate = Arc::new(AtomicBool::new(false));
    let id = q.submit(Slow { gate: gate.clone() });
    (q, id, gate)
}

fn state(q: &JobQueue, id: JobId) -> JobState {
    q.statuses()
        .into_iter()
        .find(|s| s.id == id)
        .expect("job")
        .state
}

impl Editor {
    /// The window manager's close button.
    fn close_window(&mut self) {
        self.h
            .input_mut()
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .events
            .push(egui::ViewportEvent::Close);
        self.frames(2);
    }

    /// Clicks the right-most node with this label (the dialog's button; the
    /// Media tab on the left has Cancel buttons too).
    fn click_rightmost(&mut self, label: &str) {
        self.wait_for_label(label);
        let node = self
            .h
            .get_all_by_label(label)
            .max_by(|a, b| a.rect().center().x.total_cmp(&b.rect().center().x))
            .expect("a node");
        node.click();
        self.frames(2);
    }

    fn wait_state(&mut self, q: &JobQueue, id: JobId, want: JobState) {
        let q = q.clone();
        self.settle("job state", move |_| state(&q, id) == want);
    }
}

#[test]
fn close_with_nothing_running_quits_without_a_dialog() {
    let mut ed = Editor::new();
    ed.close_window();
    assert!(!ed.app().close_dialog_open());
    assert!(ed.app().quit_allowed());
}

#[test]
fn ctrl_q_with_nothing_running_quits_without_a_dialog() {
    let mut ed = Editor::new();
    ed.press_mod(Modifiers::COMMAND, Key::Q);
    assert!(!ed.app().close_dialog_open());
    assert!(ed.app().quit_allowed());
}

#[test]
fn close_lists_the_running_job_and_cancel_stays() {
    let mut ed = Editor::new();
    let (q, id, gate) = start_slow(&ed);
    ed.wait_state(&q, id, JobState::Running);
    ed.close_window();
    assert!(ed.app().close_dialog_open());
    assert!(!ed.app().quit_allowed(), "the window close was cancelled");
    ed.wait_for_label("Jobs are still running");
    ed.wait_for_label("video proxy · abcdefgh");
    assert!(ed.has_label("Quit, resume later"));
    assert!(ed.has_label("Wait"));

    ed.click_rightmost("Cancel");
    assert!(!ed.app().close_dialog_open());
    assert!(!ed.app().quit_allowed());
    assert_eq!(state(&q, id), JobState::Running, "the job went on");
    gate.store(true, Ordering::SeqCst);
    ed.wait_state(&q, id, JobState::Done);
}

#[test]
fn quit_resume_later_stops_the_jobs_and_closes() {
    let mut ed = Editor::new();
    let (q, id, _gate) = start_slow(&ed);
    let queued = q.submit(Slow {
        gate: Arc::new(AtomicBool::new(true)),
    });
    ed.wait_state(&q, id, JobState::Running);
    ed.press_mod(Modifiers::COMMAND, Key::Q);
    assert!(ed.app().close_dialog_open());
    ed.click("Quit, resume later");
    assert!(ed.app().quit_allowed());
    assert!(!ed.app().close_dialog_open());
    ed.wait_state(&q, id, JobState::Cancelled);
    // The second job never started.
    assert_ne!(state(&q, queued), JobState::Running);
}

#[test]
fn wait_quits_by_itself_when_the_last_job_finishes() {
    let mut ed = Editor::new();
    let (q, id, gate) = start_slow(&ed);
    ed.wait_state(&q, id, JobState::Running);
    ed.close_window();
    ed.click("Wait");
    ed.frames(3);
    assert!(ed.app().close_dialog_open(), "still waiting");
    assert!(!ed.app().quit_allowed());
    gate.store(true, Ordering::SeqCst);
    ed.settle("quits when the queue is empty", |a| a.quit_allowed());
    assert_eq!(state(&q, id), JobState::Done, "the job was not cut short");
}

/// Leaving an episode with jobs running does not ask; its jobs
/// stop here and go on in the background.
fn handed_off(dir: &std::path::Path) -> bool {
    let path = dir.display().to_string();
    vodsmith_api::preparer::global()
        .entries()
        .iter()
        .any(|e| e.path == path)
}

#[test]
fn closing_the_episode_hands_its_jobs_to_the_background() {
    let mut ed = Editor::new();
    let dir = ed.project_dir();
    let (q, id, _gate) = start_slow(&ed);
    ed.wait_state(&q, id, JobState::Running);
    ed.app_mut().close_episode_for_test();
    ed.frames(2);
    assert!(!ed.app().close_dialog_open(), "leaving does not ask");
    ed.settle("the episode closes", |a| a.project().is_none());
    ed.wait_state(&q, id, JobState::Cancelled);
    assert!(handed_off(&dir), "its jobs go on in the background");
}

#[test]
fn closing_the_episode_with_nothing_running_does_not_ask() {
    let mut ed = Editor::new();
    ed.app_mut().close_episode_for_test();
    ed.frames(2);
    assert!(!ed.app().close_dialog_open());
    ed.settle("the episode closes", |a| a.project().is_none());
}

#[test]
fn the_chip_shows_progress_and_opens_the_jobs_window() {
    let mut ed = Editor::new();
    assert!(ed.has_label("Tasks"), "idle chip");
    let (q, id, gate) = start_slow(&ed);
    ed.wait_state(&q, id, JobState::Running);
    ed.wait_for_label("1 job · 40 %");
    ed.click("1 job · 40 %");
    assert!(ed.app().jobs_window_open());
    ed.wait_for_label("Pause queue");
    ed.wait_for_label("Cancel");
    gate.store(true, Ordering::SeqCst);
    ed.wait_state(&q, id, JobState::Done);
}

/// The Tasks window opens from the library page too, with the
/// agent and render queue sections.
#[test]
fn the_tasks_window_opens_from_the_library_page() {
    let mut ed = Editor::on_start_screen();
    ed.click("Tasks");
    assert!(ed.app().jobs_window_open());
    ed.wait_for_label("No agent is connected.");
    ed.wait_for_label("RENDER QUEUE");
    assert!(!ed.has_label("THIS PROJECT"));
}

#[test]
fn file_quit_asks_when_jobs_run_and_quits_when_idle() {
    let mut ed = Editor::new();
    ed.click("File");
    ed.frames(2);
    ed.harness().get_by_label_contains("Quit").click();
    ed.frames(2);
    assert!(!ed.app().close_dialog_open());
    assert!(ed.app().quit_allowed());

    let mut ed = Editor::new();
    let (q, id, gate) = start_slow(&ed);
    ed.wait_state(&q, id, JobState::Running);
    ed.click("File");
    ed.frames(2);
    ed.harness().get_by_label_contains("Quit").click();
    ed.frames(2);
    assert!(ed.app().close_dialog_open());
    assert!(!ed.app().quit_allowed());
    ed.wait_for_label("Jobs are still running");
    ed.click_rightmost("Cancel");
    assert!(!ed.app().quit_allowed());
    gate.store(true, Ordering::SeqCst);
    ed.wait_state(&q, id, JobState::Done);
}

#[test]
fn opening_a_recent_project_while_jobs_run_does_not_ask() {
    let mut ed = Editor::new();
    let other_root = tempfile::tempdir().unwrap();
    let other = other_root.path().join("other");
    drop(crate::ui::session::create_session(other.clone()).unwrap());
    ed.app_mut().add_recent_for_test(other.clone());
    let (q, id, gate) = start_slow(&ed);
    ed.wait_state(&q, id, JobState::Running);
    let first = ed.project_dir();
    ed.click("File");
    ed.frames(2);
    ed.click("Recent projects");
    ed.frames(2);
    ed.click(&other.display().to_string());
    ed.frames(2);
    assert!(!ed.app().close_dialog_open());
    ed.settle("the other project opens", |a| a.project().is_some());
    assert_eq!(ed.project_dir(), other);
    ed.wait_state(&q, id, JobState::Cancelled);
    assert!(handed_off(&first));
    gate.store(true, Ordering::SeqCst);
}

#[test]
fn new_project_while_jobs_run_does_not_ask() {
    let mut ed = Editor::new();
    let root = tempfile::tempdir().unwrap();
    let fresh = root.path().join("fresh");
    let (q, id, gate) = start_slow(&ed);
    ed.wait_state(&q, id, JobState::Running);
    let first = ed.project_dir();
    ed.app_mut().new_project_at_for_test(fresh.clone());
    ed.frames(2);
    assert!(!ed.app().close_dialog_open());
    ed.settle("the new project opens", |a| a.project().is_some());
    ed.wait_state(&q, id, JobState::Cancelled);
    assert!(handed_off(&first));
    gate.store(true, Ordering::SeqCst);
}

#[test]
fn new_project_while_one_is_open_and_idle_just_creates_it() {
    let mut ed = Editor::new();
    let root = tempfile::tempdir().unwrap();
    let fresh = root.path().join("fresh");
    ed.app_mut().new_project_at_for_test(fresh.clone());
    assert!(!ed.app().close_dialog_open());
    assert_eq!(ed.project_dir(), fresh);
}

/// An installed update shows in the top bar; its Restart goes through
/// the quit path: the jobs dialog first ("Restart, resume later"), Cancel
/// stays, and once agreed the window closes with the AppImage to start
/// again recorded.
#[test]
fn restart_after_an_update_goes_through_the_quit_path() {
    use crate::ui::updater;
    let mut ed = Editor::new();
    let img = std::path::PathBuf::from("/nonexistent/VODsmith.AppImage");
    ed.app_mut().updater_mut().set_ready(
        img.clone(),
        vodsmith_api::update::Update {
            version: "9.9.9".into(),
            notes_url: "https://example.invalid/notes".into(),
            appimage: Default::default(),
            sha256: Default::default(),
        },
    );
    ed.frames(2);
    ed.wait_for_label("VODsmith 9.9.9 is ready:");
    assert!(ed.has_label("Release notes"));

    let (q, id, _gate) = start_slow(&ed);
    ed.wait_state(&q, id, JobState::Running);
    ed.click("Restart");
    assert!(ed.app().close_dialog_open(), "jobs running: it asks first");
    assert!(!ed.app().quit_allowed());
    ed.click_rightmost("Cancel");
    assert!(!ed.app().quit_allowed());
    assert_eq!(updater::take_restart(), None, "cancelled: no restart");

    ed.click("Restart");
    ed.click("Restart, resume later");
    assert!(ed.app().quit_allowed());
    assert_eq!(updater::take_restart(), Some(img));
    ed.wait_state(&q, id, JobState::Cancelled);
}
