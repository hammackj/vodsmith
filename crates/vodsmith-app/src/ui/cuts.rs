//! The "Agent rough cut" card: generates a rough cut and lists the
//! pending suggested cuts with accept / reject controls.
//!
//! Generating runs the same pipeline as `vodsmith roughcut` (`crate::rough`):
//! the missing analyses go through the project's job queue (so they show in
//! the jobs panel), a background task waits for them and scores the cached
//! results, and the UI thread then plans and proposes the cuts. Every change
//! to the project is an `EditCommand` through `OpenProject::edit`; the
//! keyboard accept / reject lives in `keymap` + `edit_ops`.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use egui::{Frame, Margin, RichText, ScrollArea, Stroke, Ui};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, CutId, CutStatus, NewSuggestedCut, Project, SuggestedCut};
use vodsmith_core::roughcut::plan_rough_cut;
use vodsmith_core::time::{Ns, Range};
use vodsmith_media::settings::AnalysisSettings;

use super::analysis_settings::{DialogResult, SettingsDialog};
use super::session::OpenProject;
use super::timeline::Selection;
use super::{theme, widgets};
use crate::rough;

const LIST_MAX_H: f32 = 320.0;
/// The review puts the playhead this long before a cut, to play into it.
const PREROLL: Ns = Ns(1_000_000_000);
/// Warnings shown as toasts after a run.
const MAX_WARNING_TOASTS: usize = 3;
/// The pause length "Rescan the edit" starts with.
const DEFAULT_PAUSE_SECS: f64 = 2.0;

enum Msg {
    Progress(String),
    Scored {
        cuts: Vec<NewSuggestedCut>,
        warnings: Vec<String>,
        /// With "voice-over first": what was found.
        voice: Option<vodsmith_media::voiceover::TimelineVoiceOver>,
    },
    Failed(String),
}

#[derive(Debug, PartialEq)]
enum Action {
    /// Speed the cuts' spans up instead of removing them.
    SpeedUp(Vec<CutId>),
    Generate,
    /// Look for dead air on the timeline as edited (after cuts).
    Rescan,
    OpenSettings,
    /// Turn "voice-over first" on or off (saved in the analysis settings).
    VoiceOver(bool),
    Accept(Vec<CutId>),
    Reject(Vec<CutId>),
    /// Keep them as the game's voice-over: boosted, the mic ducked.
    KeepVoiceOver(Vec<CutId>),
}

/// What `update` wants the app to do.
#[derive(Default)]
pub struct Outcome {
    /// `(text, is_error)`
    pub toasts: Vec<(String, bool)>,
    /// The project changed.
    pub edited: bool,
}

pub struct CutsState {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    ctx: egui::Context,
    rt: tokio::runtime::Handle,
    /// The project directory and progress text of the run in flight.
    running: Option<(PathBuf, String)>,
    actions: Vec<Action>,
    /// Threshold of "Accept all from confidence".
    min_conf: f32,
    /// Result of the last run, for the card.
    last_run: Option<String>,
    /// "Review cuts": where the playhead should go.
    seek: Option<Ns>,
    /// The cut being reviewed: the review bar acts on it and Next
    /// moves on; `go` asks to select it, move the playhead to it and scroll
    /// the list to it on the next frame (its place moves when one before it
    /// is accepted).
    current: Option<CutId>,
    go: bool,
    /// The analysis settings dialog.
    settings: SettingsDialog,
    /// "Rescan the edit" tightens mic pauses at least this long (seconds).
    pause_secs: f64,
    /// The open project's "voice-over first" setting, read once per project.
    voice_over: Option<(PathBuf, bool)>,
}

/// A pending cut as the card lists it.
struct Row<'a> {
    cut: &'a SuggestedCut,
    /// Timeline start of its first range; `None` when stale.
    start: Option<Ns>,
    /// Timeline time it removes.
    len: Ns,
}

fn pending_rows(project: &Project) -> Vec<Row<'_>> {
    let mut rows: Vec<Row<'_>> = project
        .suggested_cuts
        .iter()
        .filter(|c| c.status == CutStatus::Pending)
        .map(|cut| {
            let ranges = project.cut_timeline_ranges(cut);
            Row {
                cut,
                start: ranges.first().map(|r| r.start),
                len: Ns(ranges.iter().map(|r| r.len().0).sum()),
            }
        })
        .collect();
    rows.sort_by_key(|r| (r.start.is_none(), r.start, r.cut.id));
    rows
}

/// Ids of the non-stale pending cuts among `ids`, in `ids` order.
fn live_pending(project: &Project, ids: &[CutId]) -> Vec<CutId> {
    ids.iter()
        .copied()
        .filter(|id| {
            project
                .suggested_cuts
                .iter()
                .any(|c| c.id == *id && c.status == CutStatus::Pending && !project.is_stale(c))
        })
        .collect()
}

fn all_pending(project: &Project) -> Vec<CutId> {
    project
        .suggested_cuts
        .iter()
        .filter(|c| c.status == CutStatus::Pending)
        .map(|c| c.id)
        .collect()
}

/// The ids behind "Accept in range": live pending cuts touching `range`.
fn in_range(project: &Project, range: Range) -> Vec<CutId> {
    live_pending(project, &project.cuts_in_range(range))
}

/// The ids behind "Accept all from confidence".
fn at_least(project: &Project, min: f32) -> Vec<CutId> {
    live_pending(project, &project.cuts_with_confidence_at_least(min))
}

/// Timeline length once every live cut is removed (cuts do not overlap each
/// other after planning; the result never goes below zero).
fn runtime_after(before: Ns, live: &[&Row<'_>]) -> Ns {
    Ns((before.0 - live.iter().map(|r| r.len.0).sum::<i64>()).max(0))
}

/// `m:ss` (or `h:mm:ss`) for the card.
fn short_time(t: Ns) -> String {
    let s = t.as_secs_f64().round() as i64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl CutsState {
    pub fn new(ctx: &egui::Context, rt: tokio::runtime::Handle) -> Self {
        let (tx, rx) = mpsc::channel();
        CutsState {
            tx,
            rx,
            ctx: ctx.clone(),
            rt,
            running: None,
            actions: Vec::new(),
            min_conf: 0.8,
            last_run: None,
            seek: None,
            current: None,
            go: false,
            settings: SettingsDialog::default(),
            pause_secs: DEFAULT_PAUSE_SECS,
            voice_over: None,
        }
    }

    /// The "Voice-over first" check box; `Some(on)` when it was clicked.
    fn voice_over_toggle(&self, ui: &mut Ui, project: &Project) -> Option<bool> {
        let (_, on) = self.voice_over.as_ref()?;
        let has_game = project.assets.iter().any(|a| {
            a.audio
                .iter()
                .any(|s| s.role == vodsmith_core::model::AudioRole::Game)
        });
        let mut v = *on;
        let resp = ui
            .add_enabled(has_game, egui::Checkbox::new(&mut v, "Voice-over first"))
            .on_hover_text(
                "Also find the game's voice-over (transcribes the Game audio) and put it \
                 in front: boost the Game track over every line and duck the Mic track \
                 under it, in the same undo step as the cuts",
            );
        resp.changed().then_some(v)
    }

    /// A timeline position "Review cuts" wants the playhead at, once.
    pub fn take_seek(&mut self) -> Option<Ns> {
        self.seek.take()
    }

    /// Per-frame work: results of the background run and queued card clicks.
    pub fn update(&mut self, open: Option<&mut OpenProject>) -> Outcome {
        let mut out = Outcome::default();
        let Some(open) = open else {
            while self.rx.try_recv().is_ok() {}
            self.running = None;
            self.actions.clear();
            return out;
        };
        // A run for another project is of no use.
        if self
            .running
            .as_ref()
            .is_some_and(|(dir, _)| dir != open.doc.dir())
        {
            self.running = None;
            while self.rx.try_recv().is_ok() {}
        }
        if self
            .voice_over
            .as_ref()
            .is_none_or(|(dir, _)| dir != open.doc.dir())
        {
            let on = AnalysisSettings::load(open.doc.paths())
                .map(|s| s.rough_voice_over)
                .unwrap_or(false);
            self.voice_over = Some((open.doc.dir().to_path_buf(), on));
        }
        while let Ok(msg) = self.rx.try_recv() {
            if self.running.is_none() {
                continue;
            }
            match msg {
                Msg::Progress(text) => {
                    if let Some((_, p)) = self.running.as_mut() {
                        *p = text;
                    }
                }
                Msg::Failed(e) => {
                    self.running = None;
                    out.toasts.push((format!("Rough cut failed: {e}"), true));
                }
                Msg::Scored {
                    cuts,
                    warnings,
                    voice,
                } => {
                    self.running = None;
                    self.propose(open, cuts, voice, &mut out);
                    for w in warnings.into_iter().take(MAX_WARNING_TOASTS) {
                        out.toasts.push((w, false));
                    }
                }
            }
        }
        for a in std::mem::take(&mut self.actions) {
            match a {
                Action::Generate => self.generate(open, &mut out, None),
                Action::Rescan => {
                    let pause = Ns::from_secs_f64(self.pause_secs);
                    self.generate(open, &mut out, Some(pause))
                }
                Action::VoiceOver(on) => {
                    let saved = AnalysisSettings::load(open.doc.paths()).and_then(|mut s| {
                        s.rough_voice_over = on;
                        s.save(open.doc.paths())
                    });
                    match saved {
                        Ok(()) => self.voice_over = Some((open.doc.dir().to_path_buf(), on)),
                        Err(e) => out
                            .toasts
                            .push((format!("Cannot save analysis settings: {e}"), true)),
                    }
                }
                Action::OpenSettings => match AnalysisSettings::load(open.doc.paths()) {
                    Ok(s) => self.settings.open(s),
                    Err(e) => out
                        .toasts
                        .push((format!("Cannot read analysis settings: {e}"), true)),
                },
                Action::SpeedUp(ids) => {
                    let plan = vodsmith_core::edit::plan_speed_up_cuts(
                        open.doc.snapshot(),
                        &ids,
                        vodsmith_core::time::Speed::new(4, 1)
                            .unwrap_or(vodsmith_core::time::Speed::NORMAL),
                        vodsmith_core::model::SpeedAudio::Auto,
                    );
                    match plan {
                        Ok(cmd) => Self::run(open, cmd, &mut out),
                        Err(e) => out.toasts.push((e.to_string(), true)),
                    }
                }
                Action::Accept(ids) => Self::run(open, EditCommand::AcceptCuts { ids }, &mut out),
                Action::Reject(ids) => Self::run(open, EditCommand::RejectCuts { ids }, &mut out),
                Action::KeepVoiceOver(ids) => {
                    let cmd = crate::rough::keep_as_voice_over(open.doc.snapshot(), ids);
                    Self::run(open, cmd, &mut out);
                }
            }
        }
        self.settings_dialog(open, &mut out);
        if self.running.is_some() {
            self.ctx
                .request_repaint_after(std::time::Duration::from_millis(100));
        }
        out
    }

    /// Opens the analysis settings dialog (the Analyze menu).
    pub fn open_settings(&mut self) {
        self.actions.push(Action::OpenSettings);
    }

    /// Draws the settings dialog; "Save and re-run" queues the analyses again
    /// (new parameters, new cache entries; they show in the jobs panel).
    fn settings_dialog(&mut self, open: &mut OpenProject, out: &mut Outcome) {
        if !self.settings.is_open() {
            return;
        }
        let mut saved = None;
        let paths = open.doc.paths().clone();
        let result = self.settings.show(&self.ctx, |s| {
            s.save(&paths).map_err(|e| e.to_string())?;
            saved = Some(s.clone());
            Ok(())
        });
        let Some(settings) = saved else { return };
        self.voice_over = Some((open.doc.dir().to_path_buf(), settings.rough_voice_over));
        out.toasts.push(("Analysis settings saved".into(), false));
        if result == DialogResult::SaveAndRerun {
            let project = open.doc.snapshot().clone();
            let mut warnings = Vec::new();
            let jobs = rough::submit_analysis(
                &open.jobs,
                open.doc.paths(),
                &open.db,
                &project,
                &settings,
                &mut warnings,
            );
            // Transcription too, when built in (the model comes from the settings).
            let mut queued = jobs.len();
            if super::transcript::BUILT_IN {
                for a in &project.assets {
                    match super::transcript::auto_submit(&open.jobs, &open.db, open.doc.paths(), a)
                    {
                        Ok(Some(_)) => queued += 1,
                        Ok(None) => {}
                        Err(e) => warnings.push(format!("transcript: {e}")),
                    }
                }
            }
            out.toasts
                .push((format!("Queued {queued} analysis jobs"), false));
            for w in warnings.into_iter().take(MAX_WARNING_TOASTS) {
                out.toasts.push((w, false));
            }
        }
    }

    fn run(open: &mut OpenProject, cmd: EditCommand, out: &mut Outcome) {
        match open.edit(cmd) {
            Ok(o) => {
                out.edited = true;
                out.toasts.extend(o.notes.into_iter().map(|n| (n, false)));
            }
            Err(e) => out.toasts.push((e.to_string(), true)),
        }
    }

    /// Queues the analyses and starts the background task. `edited`: score
    /// the timeline as it is cut now ([`rough::score_timeline`]), tightening
    /// mic pauses at least that long, instead of each recording on its own.
    fn generate(&mut self, open: &mut OpenProject, out: &mut Outcome, edited: Option<Ns>) {
        if self.running.is_some() {
            return;
        }
        let project = open.doc.snapshot().clone();
        if project.assets.is_empty() {
            out.toasts.push((
                "Add a recording before generating a rough cut".into(),
                false,
            ));
            return;
        }
        let settings = match AnalysisSettings::load(open.doc.paths()) {
            Ok(s) => s,
            Err(e) => {
                out.toasts
                    .push((format!("Cannot read analysis settings: {e}"), true));
                return;
            }
        };
        let mut warnings = Vec::new();
        let jobs = rough::submit_analysis(
            &open.jobs,
            open.doc.paths(),
            &open.db,
            &project,
            &settings,
            &mut warnings,
        );
        let (queue, db) = (open.jobs.clone(), open.db.clone());
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.running = Some((open.doc.dir().to_path_buf(), "Starting\u{2026}".into()));
        self.rt.spawn(async move {
            let progress = tx.clone();
            let progress_ctx = ctx.clone();
            rough::wait_all(
                &queue,
                jobs,
                &mut warnings,
                move |n, total, what| {
                    let name = what.rsplit('/').next().unwrap_or(what);
                    let _ = progress.send(Msg::Progress(format!(
                        "Analyzing {}/{total}: {name}",
                        n + 1
                    )));
                    progress_ctx.request_repaint();
                },
                |_, _| {},
            )
            .await;
            let _ = tx.send(Msg::Progress("Scoring\u{2026}".into()));
            let params = rough::params(&settings, None, None);
            let scored = tokio::task::spawn_blocking(move || {
                let mut w = warnings;
                let voice = settings.rough_voice_over.then(|| {
                    vodsmith_media::voiceover::cached_for_timeline(
                        &db,
                        &project,
                        &settings,
                        &vodsmith_media::voiceover::VoiceOverParams::default(),
                    )
                });
                if let Some(v) = &voice {
                    w.extend(v.problems.iter().cloned());
                }
                if let Some(pause) = edited {
                    rough::score_timeline(&project, &db, &settings, &params, Some(pause), &mut w)
                } else {
                    rough::score(&project, &db, &settings, &params, &mut w)
                }
                .map(|c| (c, w, voice))
            })
            .await;
            let msg = match scored {
                Ok(Ok((cuts, warnings, voice))) => Msg::Scored {
                    cuts,
                    warnings,
                    voice,
                },
                Ok(Err(e)) => Msg::Failed(e.to_string()),
                Err(e) => Msg::Failed(format!("background task crashed: {e}")),
            };
            let _ = tx.send(msg);
            ctx.request_repaint();
        });
    }

    /// Plans (against the project as it is now) and proposes the cuts, with
    /// "voice-over first" also the voice-over's boost and duck (one undo
    /// step).
    fn propose(
        &mut self,
        open: &mut OpenProject,
        cuts: Vec<NewSuggestedCut>,
        voice: Option<vodsmith_media::voiceover::TimelineVoiceOver>,
        out: &mut Outcome,
    ) {
        let plan = plan_rough_cut(open.doc.snapshot(), cuts, Author::User);
        let removed: i64 = plan.proposed.iter().map(|c| c.source.range.len().0).sum();
        let voice_edits = voice
            .as_ref()
            .map(|v| rough::voice_over_first(open.doc.snapshot(), v))
            .unwrap_or_default();
        let voice_note = voice.as_ref().map(|v| {
            let secs: i64 = v
                .assets
                .iter()
                .flat_map(|a| &a.full)
                .map(|r| r.len().0)
                .sum();
            if secs == 0 {
                "no voice-over found".to_string()
            } else {
                format!("voice-over first ({:.0} s of it)", Ns(secs).as_secs_f64())
            }
        });
        let voice_count = voice_edits.len();
        let Some(cmd) = rough::and_then(plan.command.clone(), voice_edits) else {
            let mut msg = "No dead air found with the current settings".to_string();
            if let Some(n) = &voice_note {
                msg = format!("{msg}; {n}");
            }
            self.last_run = Some(msg.clone());
            out.toasts.push((msg, false));
            return;
        };
        let mut local = Outcome::default();
        Self::run(open, cmd, &mut local);
        let ok = local.edited;
        out.edited |= local.edited;
        out.toasts.extend(local.toasts);
        if !ok {
            return;
        }
        let mut msg = if plan.command.is_none() {
            "No dead air found with the current settings".to_string()
        } else if plan.proposed.is_empty() {
            format!(
                "No dead air found with the current settings; {} cleared",
                plural(plan.cleared, "old suggestion", "old suggestions")
            )
        } else {
            format!(
                "{} suggested, {:.0} s of dead air",
                plural(plan.proposed.len(), "cut", "cuts"),
                Ns(removed).as_secs_f64()
            )
        };
        if let Some(n) = voice_note
            && (voice_count > 0 || n.starts_with("no "))
        {
            msg = format!("{msg}; {n}");
        }
        self.last_run = Some(msg.clone());
        out.toasts.push((msg, false));
    }

    // ----- the card -----

    /// The whole card, frame included.
    pub fn show(&mut self, ui: &mut Ui, project: Option<&Project>, sel: &mut Selection) {
        Frame::new()
            .fill(theme::SURFACE_2)
            .stroke(Stroke::new(1.0, theme::BORDER))
            .corner_radius(theme::R_BUTTON)
            .inner_margin(Margin::same(theme::SP_12 as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                widgets::section_header(ui, "Agent rough cut");
                ui.add_space(theme::SP_6);
                let Some(project) = project else {
                    ui.label(RichText::new("No project open").color(theme::TEXT_MUTED));
                    return;
                };
                self.generate_row(ui, project);
                let rows = pending_rows(project);
                if rows.is_empty() {
                    ui.add_space(theme::SP_6);
                    let text = self.last_run.as_deref().unwrap_or("No suggestions yet");
                    ui.label(RichText::new(text).color(theme::TEXT_MUTED));
                    return;
                }
                // The review bar first: it is what a review uses.
                ui.add_space(theme::SP_6);
                let jumped = self.review_bar(ui, project, sel, &rows);
                self.summary_and_bulk(ui, project, sel, &rows);
                ui.add_space(theme::SP_6);
                self.list(ui, project, sel, &rows, jumped);
            });
    }

    fn generate_row(&mut self, ui: &mut Ui, project: &Project) {
        let enabled = !project.assets.is_empty();
        let busy = ui
            .horizontal(|ui| {
                if let Some((_, progress)) = &self.running {
                    ui.spinner();
                    ui.label(RichText::new(progress).color(theme::TEXT_MUTED));
                    return true;
                }
                let btn = ui.add_enabled_ui(enabled, |ui| {
                    widgets::primary_button(ui, "Generate rough cut", theme::BUTTON_H)
                });
                if btn.inner.clicked() {
                    self.actions.push(Action::Generate);
                }
                btn.inner.on_hover_text(
                    "Find dead air (silence, no activity, no game events) and suggest cuts",
                );
                if let Some(on) = self.voice_over_toggle(ui, project) {
                    self.actions.push(Action::VoiceOver(on));
                }
                if widgets::button(ui, "Settings\u{2026}")
                    .on_hover_text("Thresholds, minimum cut length and whisper model")
                    .clicked()
                {
                    self.actions.push(Action::OpenSettings);
                }
                false
            })
            .inner;
        if busy {
            return;
        }
        // Its own row: the card is narrow.
        ui.horizontal(|ui| {
            let has_clips = !project.clips.is_empty();
            let rescan = ui.add_enabled_ui(enabled && has_clips, |ui| {
                widgets::button(ui, "Rescan the edit")
            });
            if rescan.inner.clicked() {
                self.actions.push(Action::Rescan);
            }
            rescan.inner.on_hover_text(
                "Look for dead air in the timeline as it is cut now: quiet that cuts \
                 brought together (the end of one piece and the start of the next) \
                 is found as one stretch, and mic pauses longer than the length \
                 beside it are tightened (0.3 s left each side). Replaces the \
                 pending suggestions",
            );
            ui.add(
                egui::DragValue::new(&mut self.pause_secs)
                    .range(0.8..=10.0)
                    .speed(0.05)
                    .fixed_decimals(1)
                    .prefix("pauses \u{2265} ")
                    .suffix(" s"),
            )
            .on_hover_text("Rescan the edit tightens mic pauses at least this long");
        });
    }

    fn summary_and_bulk(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        sel: &mut Selection,
        rows: &[Row<'_>],
    ) {
        let live: Vec<&Row<'_>> = rows.iter().filter(|r| r.start.is_some()).collect();
        let secs = Ns(live.iter().map(|r| r.len.0).sum()).as_secs_f64();
        ui.add_space(theme::SP_8);
        ui.label(
            RichText::new(format!(
                "{} \u{b7} {secs:.0} s of dead air",
                plural(live.len(), "suggested cut", "suggested cuts")
            ))
            .color(theme::TEXT),
        );
        let before = project.timeline_duration();
        let after = runtime_after(before, &live);
        ui.label(
            RichText::new(format!(
                "Runtime {} \u{2192} {} if all accepted",
                short_time(before),
                short_time(after)
            ))
            .color(theme::TEXT_MUTED),
        );
        let stale = rows.len() - live.len();
        if stale > 0 {
            ui.label(
                RichText::new(format!("{stale} stale (not on the timeline), hidden"))
                    .small()
                    .color(theme::TEXT_MUTED),
            );
        }
        ui.add_space(theme::SP_6);
        let live_ids: Vec<CutId> = live.iter().map(|r| r.cut.id).collect();
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(!live_ids.is_empty(), egui::Button::new("Accept all"))
                .clicked()
            {
                self.actions.push(Action::Accept(live_ids.clone()));
            }
            let first = live.first().map(|r| r.cut.id);
            if ui
                .add_enabled(first.is_some(), egui::Button::new("Review cuts"))
                .on_hover_text("Start at the first cut: the playhead goes just before it")
                .clicked()
                && let Some(id) = first
            {
                self.current = Some(id);
                self.go = true;
                sel.select_cut(id, false);
            }
            if ui
                .button("Speed up all")
                .on_hover_text("Play every pending cut at 4\u{d7} instead of removing it")
                .clicked()
            {
                self.actions.push(Action::SpeedUp(all_pending(project)));
            }
            if ui.button("Reject all").clicked() {
                self.actions.push(Action::Reject(all_pending(project)));
            }
            let range_ids = sel.range.map(|r| in_range(project, r)).unwrap_or_default();
            let hint = if sel.range.is_some() {
                "Accept the cuts that touch the selected range"
            } else {
                "Drag on the timeline to select a range first"
            };
            if ui
                .add_enabled(!range_ids.is_empty(), egui::Button::new("Accept in range"))
                .on_hover_text(hint)
                .clicked()
            {
                self.actions.push(Action::Accept(range_ids));
            }
        });
        ui.horizontal(|ui| {
            let ids = at_least(project, self.min_conf);
            let label = format!("Accept {} at or above", ids.len());
            if ui
                .add_enabled(!ids.is_empty(), egui::Button::new(label))
                .clicked()
            {
                self.actions.push(Action::Accept(ids));
            }
            ui.spacing_mut().slider_width = 80.0;
            ui.add(
                egui::Slider::new(&mut self.min_conf, 0.0..=1.0)
                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0))
                    .custom_parser(|s| {
                        s.trim()
                            .trim_end_matches('%')
                            .parse::<f64>()
                            .ok()
                            .map(|v| v / 100.0)
                    }),
            );
        });
    }

    /// The review bar: which cut, Prev / Next, and Accept, Speed
    /// up and Reject for it, each moving on to the next.
    fn review_bar(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        sel: &mut Selection,
        rows: &[Row<'_>],
    ) -> bool {
        let live: Vec<&Row<'_>> = rows.iter().filter(|r| r.start.is_some()).collect();
        if live.is_empty() {
            self.current = None;
            return false;
        }
        // The current cut, else (decided or gone) the first live one.
        let i = self
            .current
            .and_then(|c| live.iter().position(|r| r.cut.id == c))
            .unwrap_or(0);
        if self.current != Some(live[i].cut.id) {
            self.current = Some(live[i].cut.id);
        }
        let jumped = std::mem::take(&mut self.go);
        if jumped {
            let start = live[i].start.unwrap_or_default();
            sel.select_cut(live[i].cut.id, false);
            self.seek = Some(Ns((start.0 - PREROLL.0).max(0)));
        }
        let row = live[i];
        let fps = project.settings.fps;
        let mut to: Option<usize> = None;
        let mut act: Option<Action> = None;
        Frame::new()
            .fill(theme::SURFACE_3)
            .corner_radius(theme::R_BUTTON)
            .inner_margin(Margin::same(theme::SP_8 as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(
                    RichText::new(format!(
                        "Cut {} of {} \u{b7} {} \u{b7} {:.1} s",
                        i + 1,
                        live.len(),
                        row.start.unwrap_or_default().to_timecode(fps),
                        row.len.as_secs_f64()
                    ))
                    .color(theme::TEXT)
                    .strong(),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(&row.cut.reason)
                            .small()
                            .color(theme::TEXT_MUTED),
                    )
                    .truncate(),
                );
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(i > 0, egui::Button::new("\u{2039} Prev"))
                        .on_hover_text("The cut before")
                        .clicked()
                    {
                        to = Some(i - 1);
                    }
                    if ui
                        .add_enabled(i + 1 < live.len(), egui::Button::new("Next \u{203a}"))
                        .on_hover_text("Skip this one for now: the next cut")
                        .clicked()
                    {
                        to = Some(i + 1);
                    }
                    let id = row.cut.id;
                    if widgets::primary_button(ui, "Accept", theme::BUTTON_H)
                        .on_hover_text("Cut it, then the next one")
                        .clicked()
                    {
                        act = Some(Action::Accept(vec![id]));
                    }
                    if ui
                        .button("Speed up")
                        .on_hover_text("Play it at 4\u{d7}, then the next one")
                        .clicked()
                    {
                        act = Some(Action::SpeedUp(vec![id]));
                    }
                    if ui
                        .button("Voice-over")
                        .on_hover_text(
                            "The game is talking: keep it, boost the game and duck the mic \
                             under it, then the next one (V)",
                        )
                        .clicked()
                    {
                        act = Some(Action::KeepVoiceOver(vec![id]));
                    }
                    if ui
                        .button("Reject")
                        .on_hover_text("Keep it, then the next one")
                        .clicked()
                    {
                        act = Some(Action::Reject(vec![id]));
                    }
                });
            });
        if let Some(a) = act {
            // On to the next one; its place is found again next frame, after
            // the edit.
            self.current = live
                .get(i + 1)
                .or(i.checked_sub(1).and_then(|j| live.get(j)))
                .map(|r| r.cut.id);
            self.go = true;
            self.actions.push(a);
        } else if let Some(j) = to {
            self.current = Some(live[j].cut.id);
            self.go = true;
        }
        jumped
    }

    fn list(
        &mut self,
        ui: &mut Ui,
        project: &Project,
        sel: &mut Selection,
        rows: &[Row<'_>],
        scroll: bool,
    ) {
        let fps = project.settings.fps;
        let shift = ui.input(|i| i.modifiers.shift);
        ScrollArea::vertical()
            .max_height(LIST_MAX_H)
            .auto_shrink([false, true])
            .id_salt("cuts_list")
            .show(ui, |ui| {
                for row in rows.iter().filter(|r| r.start.is_some()) {
                    let Some(start) = row.start else { continue };
                    let id = row.cut.id;
                    let selected = sel.cuts.contains(&id);
                    let label = widgets::mono_text(format!(
                        "{}  {:.1} s  {:.0}%",
                        start.to_timecode(fps),
                        row.len.as_secs_f64(),
                        row.cut.confidence * 100.0
                    ))
                    .size(theme::LABEL_PX);
                    let current = self.current == Some(id);
                    let r = ui
                        .selectable_label(selected || current, label)
                        .on_hover_text(&row.cut.reason);
                    if current && scroll {
                        r.scroll_to_me(Some(egui::Align::Center));
                    }
                    if r.clicked() {
                        sel.select_cut(id, shift);
                        if !shift {
                            self.current = Some(id);
                            self.go = true;
                        }
                    }
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("Reject").clicked() {
                                self.actions.push(Action::Reject(vec![id]));
                            }
                            if ui
                                .small_button("Voice-over")
                                .on_hover_text(
                                    "Keep it as the game's voice-over: boost the game, \
                                     duck the mic",
                                )
                                .clicked()
                            {
                                self.actions.push(Action::KeepVoiceOver(vec![id]));
                            }
                            if ui
                                .small_button("Speed up")
                                .on_hover_text("Play this span at 4\u{d7} instead of cutting it")
                                .clicked()
                            {
                                self.actions.push(Action::SpeedUp(vec![id]));
                            }
                            if ui.small_button("Accept").clicked() {
                                self.actions.push(Action::Accept(vec![id]));
                            }
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&row.cut.reason)
                                        .small()
                                        .color(theme::TEXT_MUTED),
                                )
                                .truncate(),
                            );
                        });
                    });
                    ui.add_space(theme::SP_4);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::SourceRange;
    use vodsmith_core::testutil::{GAME, V1, clip, project_with_assets, secs};

    fn cut(id: u64, a: i64, b: i64, conf: f32, status: CutStatus) -> SuggestedCut {
        SuggestedCut {
            id: CutId(id),
            source: SourceRange {
                asset: GAME,
                range: Range::new(secs(a), secs(b)),
            },
            reason: "dead air".into(),
            confidence: conf,
            author: Author::Agent,
            status,
        }
    }

    fn project() -> Project {
        let mut p = project_with_assets();
        p.clips.push(clip(100, V1, secs(0), secs(20)));
        p.suggested_cuts = vec![
            cut(500, 2, 4, 0.9, CutStatus::Pending),
            cut(501, 5, 6, 0.5, CutStatus::Pending),
            cut(502, 8, 9, 0.95, CutStatus::Rejected),
            // Beyond the clip: stale.
            cut(503, 30, 32, 0.99, CutStatus::Pending),
        ];
        p
    }

    #[test]
    fn selectors_skip_stale_and_decided_cuts() {
        let p = project();
        assert_eq!(all_pending(&p), vec![CutId(500), CutId(501), CutId(503)]);
        assert_eq!(at_least(&p, 0.0), vec![CutId(500), CutId(501)]);
        assert_eq!(at_least(&p, 0.8), vec![CutId(500)]);
        assert_eq!(in_range(&p, Range::new(secs(0), secs(3))), vec![CutId(500)]);
        assert_eq!(
            in_range(&p, Range::new(secs(0), secs(20))),
            vec![CutId(500), CutId(501)]
        );
        assert!(in_range(&p, Range::new(secs(10), secs(20))).is_empty());
    }

    #[test]
    fn runtime_after_removes_live_cuts_only() {
        let p = project();
        let rows = pending_rows(&p);
        let live: Vec<&Row<'_>> = rows.iter().filter(|r| r.start.is_some()).collect();
        // 20 s clip, 2 s + 1 s cut.
        assert_eq!(runtime_after(p.timeline_duration(), &live), secs(17));
        assert_eq!(runtime_after(secs(1), &live), Ns(0));
        assert_eq!(short_time(secs(75)), "1:15");
        assert_eq!(short_time(secs(3725)), "1:02:05");
    }

    #[test]
    fn rows_are_sorted_by_timeline_start_with_stale_last() {
        let p = project();
        let rows = pending_rows(&p);
        let ids: Vec<u64> = rows.iter().map(|r| r.cut.id.0).collect();
        assert_eq!(ids, vec![500, 501, 503]);
        assert_eq!(rows[0].len, secs(2));
        assert!(rows[2].start.is_none());
    }
}
