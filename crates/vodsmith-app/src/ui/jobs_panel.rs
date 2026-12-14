//! The jobs list: queued, running, failed and recently finished
//! background jobs with progress, ETA and the controls (Cancel, Retry, Run
//! next, Dismiss, Pause queue). One drawing for the Media tab, the window the
//! top bar chip opens and the quit dialog (which shows it read-only).
//!
//! The top bar's window is the app's Tasks list: the open
//! project's jobs, the agent's background work (its agent file) and the
//! render queue, also from the library page.

use std::time::Duration;

use egui::{Align, Color32, Layout, RichText, Sense, Ui, Vec2};
use vodsmith_core::model::Project;
use vodsmith_media::ingest;
use vodsmith_media::jobs::{JobId, JobQueue, JobState, JobStatus};

use super::export::BarState;
use super::theme;

/// How much of the list to draw, and whether it has controls.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Everything, with controls.
    Panel,
    /// Only unfinished jobs, no controls (the quit dialog).
    Unfinished,
}

/// A button the user pressed in a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowAction {
    Cancel(JobId),
    Retry(JobId),
    RunNext(JobId),
    Dismiss(JobId),
}

/// Queued or running jobs, and the mean progress of those (queued count as 0).
pub fn active(statuses: &[JobStatus]) -> Option<(usize, f32)> {
    let live: Vec<&JobStatus> = statuses.iter().filter(|s| !s.state.is_finished()).collect();
    if live.is_empty() {
        return None;
    }
    let sum: f32 = live.iter().map(|s| s.progress.clamp(0.0, 1.0)).sum();
    Some((live.len(), sum / live.len() as f32))
}

/// The top bar chip: `"3 jobs · 42 %"`, `"1 job · queued"`; `None` when
/// there is nothing unfinished (failed jobs show as `"1 failed"`).
pub fn chip_text(statuses: &[JobStatus], paused: bool) -> Option<String> {
    if let Some((n, mean)) = active(statuses) {
        let noun = if n == 1 { "job" } else { "jobs" };
        let running = statuses.iter().any(|s| s.state == JobState::Running);
        let tail = if paused && !running {
            "paused".to_string()
        } else if running {
            format!("{:.0} %", mean * 100.0)
        } else {
            "queued".to_string()
        };
        return Some(format!("{n} {noun} · {tail}"));
    }
    let failed = statuses
        .iter()
        .filter(|s| matches!(s.state, JobState::Failed(_)))
        .count();
    (failed > 0).then(|| format!("{failed} failed"))
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn job_color(state: &JobState) -> Color32 {
    match state {
        JobState::Done | JobState::Skipped => theme::EV_LOOT,
        JobState::Failed(_) => theme::EV_DEATH,
        JobState::Running | JobState::Queued => theme::ACCENT,
        JobState::Cancelled => theme::TEXT_MUTED,
    }
}

fn state_text(state: &JobState) -> &'static str {
    match state {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Done => "done",
        JobState::Skipped => "cached",
        JobState::Failed(_) => "failed",
        JobState::Cancelled => "cancelled",
    }
}

/// `"1 min 05 s"`, `"42 s"`.
pub fn duration_text(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{} h {:02} min", s / 3600, (s % 3600) / 60)
    } else if s >= 60 {
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        format!("{s} s")
    }
}

/// Running first, then queued in start order, failed, then the rest.
fn sorted(mut v: Vec<JobStatus>) -> Vec<JobStatus> {
    let rank = |s: &JobStatus| match s.state {
        JobState::Running => 0,
        JobState::Queued => 1,
        JobState::Failed(_) => 2,
        _ => 3,
    };
    v.sort_by_key(|s| {
        let order = if s.state == JobState::Queued {
            (!s.boosted, s.kind, s.id)
        } else {
            (true, s.kind, s.id)
        };
        (rank(s), order)
    });
    v
}

/// Draws the list and applies what was pressed to `jobs`. `render` is the
/// export in progress, if any: shown, not saved, and cancelled from the top
/// bar.
pub fn list(
    ui: &mut Ui,
    project: &Project,
    jobs: &JobQueue,
    render: Option<&BarState>,
    mode: Mode,
) {
    let all = jobs.statuses();
    let statuses: Vec<JobStatus> = sorted(
        all.into_iter()
            .filter(|s| mode == Mode::Panel || !s.state.is_finished())
            .collect(),
    );
    if statuses.is_empty() && render.is_none() {
        ui.label(RichText::new("No jobs running").color(theme::TEXT_MUTED));
        return;
    }
    let mut action: Option<RowAction> = None;
    let mut pause: Option<bool> = None;
    let mut clear = false;
    if mode == Mode::Panel {
        let paused = jobs.is_paused();
        ui.horizontal(|ui| {
            let text = if paused {
                "Resume queue"
            } else {
                "Pause queue"
            };
            if ui.small_button(text).clicked() {
                pause = Some(!paused);
            }
            if paused {
                ui.label(RichText::new("paused").color(theme::EV_LEVEL));
            }
        });
    }
    if let Some(bar) = render {
        render_row(ui, bar);
    }
    egui::ScrollArea::vertical()
        .id_salt(("jobs", mode == Mode::Panel))
        .auto_shrink([false, true])
        .max_height(if mode == Mode::Panel {
            f32::INFINITY
        } else {
            260.0
        })
        .show(ui, |ui| {
            for st in &statuses {
                if let Some(a) = job_row(ui, project, st, mode == Mode::Panel) {
                    action = Some(a);
                }
            }
            if mode == Mode::Panel
                && statuses.iter().any(|s| s.state.is_finished())
                && ui.small_button("Clear finished").clicked()
            {
                clear = true;
            }
        });
    if let Some(p) = pause {
        jobs.set_paused(p);
    }
    match action {
        Some(RowAction::Cancel(id)) => {
            jobs.cancel(id);
        }
        Some(RowAction::Retry(id)) => {
            if let Err(e) = jobs.retry(id) {
                tracing::warn!("cannot retry job {id}: {e}");
            }
        }
        Some(RowAction::RunNext(id)) => {
            jobs.run_next(id);
        }
        Some(RowAction::Dismiss(id)) => {
            jobs.dismiss(id);
        }
        None => {}
    }
    if clear {
        jobs.clear_finished();
    }
}

fn bar(ui: &mut Ui, frac: f32, color: Color32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 6.0), Sense::hover());
    ui.painter().rect_filled(rect, 3.0, theme::SURFACE_3);
    let mut fill = rect;
    fill.set_width(rect.width() * frac);
    ui.painter().rect_filled(fill, 3.0, color);
}

/// The export in progress. Not a queue job: it is not saved and does not
/// resume; Cancel is the top bar's.
fn render_row(ui: &mut Ui, bar_state: &BarState) {
    ui.vertical(|ui| {
        ui.label(RichText::new("Export (render)").color(theme::TEXT));
        ui.horizontal(|ui| {
            let w = (ui.available_width() - 150.0).max(40.0);
            bar(ui, bar_state.fraction.clamp(0.0, 1.0), theme::ACCENT, w);
            ui.label(
                RichText::new(&bar_state.label)
                    .color(theme::ACCENT)
                    .size(theme::LABEL_PX),
            );
        });
        ui.label(
            RichText::new("Renders are not resumed after quitting.")
                .color(theme::TEXT_MUTED)
                .size(theme::LABEL_PX),
        );
    });
    ui.add_space(theme::SP_6);
}

/// One job row. Returns the button pressed, if any.
fn job_row(ui: &mut Ui, project: &Project, st: &JobStatus, controls: bool) -> Option<RowAction> {
    let asset = project
        .assets
        .iter()
        .find(|a| a.cache_key == st.asset)
        .map_or_else(
            || st.asset.chars().take(8).collect::<String>(),
            |a| file_name(&a.path),
        );
    let mut action = None;
    let color = job_color(&st.state);
    ui.vertical(|ui| {
        let mut title = format!("{} · {asset}", ingest::kind_label(st.kind));
        if st.boosted && st.state == JobState::Queued {
            title.push_str(" (next)");
        }
        ui.label(RichText::new(title).color(theme::TEXT));
        ui.horizontal(|ui| {
            let reserve = if controls { 230.0 } else { 150.0 };
            let w = (ui.available_width() - reserve).max(40.0);
            let frac = match st.state {
                JobState::Done | JobState::Skipped => 1.0,
                _ => st.progress.clamp(0.0, 1.0),
            };
            bar(ui, frac, color, w);
            let mut text = if st.state == JobState::Running {
                format!("{}%", (frac * 100.0) as u32)
            } else {
                state_text(&st.state).to_string()
            };
            if let Some(eta) = st.eta() {
                text.push_str(&format!(" · {} left", duration_text(eta)));
            }
            ui.label(RichText::new(text).color(color).size(theme::LABEL_PX));
            if controls {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    match &st.state {
                        JobState::Queued => {
                            if ui.small_button("Cancel").clicked() {
                                action = Some(RowAction::Cancel(st.id));
                            }
                            if !st.boosted && ui.small_button("Run next").clicked() {
                                action = Some(RowAction::RunNext(st.id));
                            }
                        }
                        JobState::Running => {
                            if ui.small_button("Cancel").clicked() {
                                action = Some(RowAction::Cancel(st.id));
                            }
                        }
                        JobState::Failed(_) => {
                            if ui.small_button("Dismiss").clicked() {
                                action = Some(RowAction::Dismiss(st.id));
                            }
                            if st.resumable && ui.small_button("Retry").clicked() {
                                action = Some(RowAction::Retry(st.id));
                            }
                        }
                        _ => {}
                    };
                });
            }
        });
        if let JobState::Failed(msg) = &st.state {
            ui.label(
                RichText::new(msg)
                    .color(theme::EV_DEATH)
                    .size(theme::LABEL_PX),
            );
        }
    });
    ui.add_space(theme::SP_6);
    action
}

/// The window the top bar chip opens.
#[derive(Default)]
pub struct JobsWindow {
    open: bool,
}

impl JobsWindow {
    pub fn toggle(&mut self) {
        self.open = !self.open;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The Tasks window: `project` (and its queue) when one is open, the
    /// agents' work and the render queue's `(label, state)` rows.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        project: Option<(&Project, &JobQueue)>,
        render: Option<&BarState>,
        agents: &[vodsmith_api::live::AgentInfo],
        queue: &[(String, String)],
    ) {
        if !self.open {
            return;
        }
        let mut open = true;
        egui::Window::new("Tasks")
            .collapsible(false)
            .open(&mut open)
            .default_width(460.0)
            .anchor(egui::Align2::RIGHT_TOP, Vec2::new(-theme::SP_16, 56.0))
            .show(ctx, |ui| {
                ui.set_min_width(420.0);
                egui::ScrollArea::vertical()
                    .max_height(520.0)
                    .show(ui, |ui| {
                        if let Some((project, jobs)) = project {
                            super::widgets::section_header(ui, "This project");
                            ui.label(
                                RichText::new(
                                    "Unfinished jobs are saved with the project and start \
                                 again when you reopen it.",
                                )
                                .color(theme::TEXT_MUTED)
                                .size(theme::LABEL_PX),
                            );
                            ui.add_space(theme::SP_6);
                            list(ui, project, jobs, render, Mode::Panel);
                            ui.add_space(theme::SP_12);
                        }
                        // Episodes left with jobs unfinished.
                        let bg = vodsmith_api::preparer::global().agent_work();
                        if !bg.is_empty() {
                            super::widgets::section_header(ui, "Background");
                            for w in &bg {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(work_label(&w.path)).color(theme::TEXT));
                                    match w.percent.filter(|_| w.state == "running") {
                                        Some(p) => {
                                            ui.add(
                                                egui::ProgressBar::new(p as f32 / 100.0)
                                                    .desired_width(140.0)
                                                    .text(format!("{p} %")),
                                            );
                                        }
                                        None => {
                                            ui.label(
                                                RichText::new(&w.state).color(theme::TEXT_MUTED),
                                            );
                                        }
                                    }
                                });
                            }
                            ui.add_space(theme::SP_12);
                        }
                        super::widgets::section_header(ui, "Agent");
                        agent_rows(ui, agents);
                        ui.add_space(theme::SP_12);
                        #[cfg(feature = "nox")]
                        nox_section(ui);
                        super::widgets::section_header(ui, "Render queue");
                        if queue.is_empty() {
                            muted(ui, "Nothing waiting.");
                        }
                        for (label, state) in queue {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(label).color(theme::TEXT));
                                ui.label(RichText::new(state).color(theme::TEXT_MUTED));
                            });
                        }
                    });
            });
        self.open = open;
    }
}

/// The Nox board sync's last result per video (the `nox` feature), when
/// the sync is on.
#[cfg(feature = "nox")]
fn nox_section(ui: &mut Ui) {
    let Some(w) = vodsmith_api::nox::worker::global() else {
        return;
    };
    super::widgets::section_header(ui, "Nox board");
    let st = w.statuses();
    if st.is_empty() {
        muted(ui, "Nothing synced yet.");
    }
    for (dir, s) in st {
        ui.horizontal(|ui| {
            ui.label(RichText::new(work_label(&dir)).color(theme::TEXT));
            if let Some(r) = &s.reference {
                ui.label(RichText::new(r).color(theme::ACCENT));
            }
            let c = if s.failed {
                theme::EV_DEATH
            } else {
                theme::TEXT_MUTED
            };
            ui.label(RichText::new(&s.text).color(c));
        });
    }
    ui.add_space(theme::SP_12);
}

fn muted(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .color(theme::TEXT_MUTED)
            .size(theme::LABEL_PX),
    );
}

/// `<series>/<episode folder>` of a project path, or its last part.
pub fn work_label(path: &std::path::Path) -> String {
    let mut parts: Vec<String> = path
        .components()
        .rev()
        .take(3)
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts.reverse();
    match parts.as_slice() {
        [series, eps, ep] if eps == "episodes" => format!("{series} {ep}"),
        [.., outro, project] if project == "project" => format!("outro {outro}"),
        _ => parts.last().cloned().unwrap_or_default(),
    }
}

/// Each connected agent's background work.
fn agent_rows(ui: &mut Ui, agents: &[vodsmith_api::live::AgentInfo]) {
    if agents.is_empty() {
        muted(ui, "No agent is connected.");
        return;
    }
    for a in agents {
        muted(ui, &format!("Agent connected (process {})", a.pid));
        if a.work.is_empty() {
            muted(ui, "No background work.");
        }
        for w in &a.work {
            ui.horizontal(|ui| {
                ui.label(RichText::new(work_label(&w.path)).color(theme::TEXT));
                match w.percent.filter(|_| w.state == "running") {
                    Some(p) => {
                        ui.add(
                            egui::ProgressBar::new(p as f32 / 100.0)
                                .desired_width(140.0)
                                .text(format!("{p} %")),
                        );
                    }
                    None => {
                        let colour = match w.state.as_str() {
                            "failed" => theme::EV_DEATH,
                            "ready" => theme::EV_LOOT,
                            _ => theme::TEXT_MUTED,
                        };
                        ui.label(RichText::new(&w.state).color(colour));
                    }
                }
            });
            if let Some(d) = &w.detail {
                muted(ui, d);
            }
        }
    }
}

/// Unfinished work the agents report.
pub fn agent_active(agents: &[vodsmith_api::live::AgentInfo]) -> usize {
    agents
        .iter()
        .flat_map(|a| &a.work)
        .filter(|w| w.state == "running" || w.state == "waiting")
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::Project;
    use vodsmith_media::jobs::{JobKind, Resource};

    fn st(id: u64, state: JobState, progress: f32) -> JobStatus {
        JobStatus {
            id,
            kind: JobKind::Proxy,
            asset: "k".into(),
            resource: Resource::Cpu,
            state,
            progress,
            message: String::new(),
            attempts: 0,
            started: None,
            boosted: false,
            resumable: true,
        }
    }

    #[test]
    fn chip_counts_unfinished_jobs_and_their_mean_progress() {
        assert_eq!(chip_text(&[], false), None);
        let v = vec![
            st(1, JobState::Running, 0.6),
            st(2, JobState::Queued, 0.0),
            st(3, JobState::Queued, 0.0),
            st(4, JobState::Done, 1.0),
        ];
        assert_eq!(chip_text(&v, false).as_deref(), Some("3 jobs · 20 %"));
        let one = vec![st(1, JobState::Queued, 0.0)];
        assert_eq!(chip_text(&one, false).as_deref(), Some("1 job · queued"));
        assert_eq!(chip_text(&one, true).as_deref(), Some("1 job · paused"));
        let failed = vec![st(1, JobState::Failed("x".into()), 0.0)];
        assert_eq!(chip_text(&failed, false).as_deref(), Some("1 failed"));
    }

    #[test]
    fn rows_sort_running_then_queued_then_failed() {
        let mut next = st(5, JobState::Queued, 0.0);
        next.boosted = true;
        next.kind = JobKind::Events;
        let v = sorted(vec![
            st(1, JobState::Done, 1.0),
            st(2, JobState::Failed("x".into()), 0.0),
            st(3, JobState::Queued, 0.0),
            st(4, JobState::Running, 0.5),
            next,
        ]);
        let ids: Vec<_> = v.iter().map(|s| s.id).collect();
        assert_eq!(ids, [4, 5, 3, 2, 1]);
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(duration_text(Duration::from_secs(42)), "42 s");
        assert_eq!(duration_text(Duration::from_secs(65)), "1 min 05 s");
        assert_eq!(duration_text(Duration::from_secs(3720)), "1 h 02 min");
    }

    // ----- the panel, driven like a user -----

    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use vodsmith_core::model::ProjectSettings;
    use vodsmith_core::time::FrameRate;
    use vodsmith_media::jobs::{AssetKey, Job, JobCtx, JobError, JobFactory, JobSpec, Limits};

    /// Waits for `gate` (or cancel), or fails at once with "boom".
    struct Fake {
        kind: JobKind,
        gate: Arc<AtomicBool>,
        fail: bool,
    }

    impl Job for Fake {
        fn kind(&self) -> JobKind {
            self.kind
        }
        fn asset(&self) -> AssetKey {
            "abcdefgh".into()
        }
        fn resource(&self) -> Resource {
            Resource::Cpu
        }
        fn params(&self) -> Option<serde_json::Value> {
            Some(serde_json::Value::Null)
        }
        fn run(&mut self, ctx: &JobCtx) -> Result<(), JobError> {
            if self.fail {
                return Err(JobError::Failed("boom".into()));
            }
            while !self.gate.load(Ordering::SeqCst) {
                if ctx.is_cancelled() {
                    return Err(JobError::Cancelled);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }
    }

    /// Rebuilds any saved job as one that succeeds.
    struct Works;
    impl JobFactory for Works {
        fn build(&self, spec: &JobSpec) -> Result<Box<dyn Job>, String> {
            Ok(Box::new(Fake {
                kind: spec.kind,
                gate: Arc::new(AtomicBool::new(true)),
                fail: false,
            }))
        }
    }

    fn fake(kind: JobKind, gate: &Arc<AtomicBool>) -> Fake {
        Fake {
            kind,
            gate: gate.clone(),
            fail: false,
        }
    }

    fn rig() -> (tokio::runtime::Runtime, JobQueue, tempfile::TempDir) {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .build()
            .unwrap();
        let q = JobQueue::with_limits(
            rt.handle().clone(),
            None,
            Limits {
                cpu: 1,
                gpu: 1,
                io: 1,
            },
        );
        let dir = tempfile::tempdir().unwrap();
        q.attach_store(dir.path().join("jobs.json"), Arc::new(Works));
        (rt, q, dir)
    }

    fn harness(q: &JobQueue) -> Harness<'static, ()> {
        let q = q.clone();
        let project = Project::new(ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080));
        Harness::new_ui(move |ui| list(ui, &project, &q, None, Mode::Panel))
    }

    fn settle(h: &mut Harness<'static, ()>, q: &JobQueue, ok: impl Fn(&[JobStatus]) -> bool) {
        for _ in 0..400 {
            h.run();
            if ok(&q.statuses()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out: {:?}", q.statuses());
    }

    #[test]
    fn panel_run_next_and_cancel() {
        let (_rt, q, _dir) = rig();
        let gate = Arc::new(AtomicBool::new(false));
        let running = q.submit(fake(JobKind::Waveform, &gate));
        let queued = q.submit(fake(JobKind::Events, &gate));
        let mut h = harness(&q);
        settle(&mut h, &q, |s| {
            s.iter().any(|j| j.state == JobState::Running)
        });

        h.get_by_label("Run next").click();
        settle(&mut h, &q, |s| s.iter().any(|j| j.boosted));
        assert!(h.query_by_label("Run next").is_none(), "only once");
        h.run();
        assert!(h.query_by_label("events · abcdefgh (next)").is_some());

        // Two Cancel buttons: the running job's is first.
        h.get_all_by_label("Cancel").last().unwrap().click();
        settle(&mut h, &q, |s| {
            s.iter()
                .any(|j| j.id == queued && j.state == JobState::Cancelled)
        });
        assert!(q.cancel(running));
        gate.store(true, Ordering::SeqCst);
    }

    #[test]
    fn panel_pause_and_resume() {
        let (_rt, q, _dir) = rig();
        let gate = Arc::new(AtomicBool::new(false));
        let first = q.submit(fake(JobKind::Waveform, &gate));
        let mut h = harness(&q);
        settle(&mut h, &q, |s| {
            s.iter().any(|j| j.state == JobState::Running)
        });
        h.get_by_label("Pause queue").click();
        settle(&mut h, &q, |_| q.is_paused());
        let second = q.submit(fake(JobKind::Events, &gate));
        gate.store(true, Ordering::SeqCst);
        settle(&mut h, &q, |s| {
            s.iter().any(|j| j.id == first && j.state == JobState::Done)
        });
        std::thread::sleep(Duration::from_millis(100));
        let state = |q: &JobQueue| {
            q.statuses()
                .iter()
                .find(|j| j.id == second)
                .unwrap()
                .state
                .clone()
        };
        assert_eq!(state(&q), JobState::Queued, "held while paused");
        h.run();
        h.get_by_label("Resume queue").click();
        settle(&mut h, &q, |s| {
            s.iter()
                .any(|j| j.id == second && j.state == JobState::Done)
        });
    }

    #[test]
    fn panel_failed_job_shows_its_error_and_retries_or_is_dismissed() {
        let (_rt, q, _dir) = rig();
        let gate = Arc::new(AtomicBool::new(true));
        let mut bad = fake(JobKind::Silence, &gate);
        bad.fail = true;
        let id = q.submit(bad);
        let mut h = harness(&q);
        settle(&mut h, &q, |s| {
            s.iter().any(|j| matches!(j.state, JobState::Failed(_)))
        });
        h.run();
        assert!(h.query_by_label("boom").is_some(), "the error is shown");

        h.get_by_label("Retry").click();
        settle(&mut h, &q, |s| {
            s.iter().any(|j| j.id != id && j.state == JobState::Done)
        });
        assert!(q.statuses().iter().all(|j| j.id != id), "old row replaced");

        let mut bad = fake(JobKind::Silence, &gate);
        bad.fail = true;
        q.submit(bad);
        settle(&mut h, &q, |s| {
            s.iter().any(|j| matches!(j.state, JobState::Failed(_)))
        });
        h.run();
        h.get_by_label("Dismiss").click();
        settle(&mut h, &q, |s| {
            s.iter().all(|j| !matches!(j.state, JobState::Failed(_)))
        });
    }
}
