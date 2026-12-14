//! Transcript panel and text-based editing.
//!
//! Transcripts live in the analysis cache in **source time**. This module
//! maps every word onto the timeline through the clips that show its asset:
//! lines with no visible word are hidden, partly cut lines show the cut words
//! struck through. Selecting words selects their (gap-snapped) time range on
//! the timeline, and Delete ripple-deletes it as one undo step.
//!
//! The list is virtualised with `ScrollArea::show_viewport`: lines wrap, so
//! their heights differ and `show_rows` (uniform rows) cannot be used. Word
//! widths are measured once, line heights are recomputed only when the width,
//! the filter or the transcript changes.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use egui::{Align2, Color32, FontId, Key, Modifiers, Rect, RichText, Sense, Stroke, Ui, vec2};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Asset, AssetId, Project, TrackKind};
use vodsmith_core::time::{Ns, Range};
use vodsmith_media::cache::CacheDb;
use vodsmith_media::jobs::{JobKind, JobState, JobStatus};
use vodsmith_media::models;
use vodsmith_media::transcript::{Transcript, Word, word_gap_range};

use super::analysis::View;
use super::session::OpenProject;
use super::{theme, widgets};

const ROW_H: f32 = 19.0;
const PAD_Y: f32 = 5.0;
const PAD_X: f32 = 4.0;
const TIME_W: f32 = 56.0;

/// Whether this build can run transcription (cargo feature `transcribe`).
pub const BUILT_IN: bool = cfg!(feature = "transcribe");

// ----- running whisper (feature `transcribe`) -----

mod run {
    use super::*;
    use vodsmith_core::io::ProjectPaths;
    use vodsmith_media::jobs::{JobId, JobQueue};
    use vodsmith_media::transcribing;

    /// Queues a transcript job for the asset's mic stream, with the model of
    /// `VODSMITH_TRANSCRIBE_MODEL` or the analysis settings. `Ok(None)`: there
    /// is no mic stream, nothing to do.
    pub fn submit(
        jobs: &JobQueue,
        db: &CacheDb,
        paths: &ProjectPaths,
        asset: &Asset,
    ) -> Result<Option<JobId>, String> {
        let model = transcribing::pick_model(paths, None).map_err(|e| e.to_string())?;
        transcribing::submit(jobs, db, paths, asset, &model, false).map_err(|e| e.to_string())
    }
}

/// Queues a transcript job for a just-ingested asset once its proxy exists.
/// `Ok(None)`: nothing to do (feature off, no model installed, or no mic
/// stream). Without a model this stays quiet, like the periodic automatic
/// transcription; the Transcribe button says what is missing.
pub fn auto_submit(
    jobs: &vodsmith_media::jobs::JobQueue,
    db: &CacheDb,
    paths: &vodsmith_core::io::ProjectPaths,
    asset: &Asset,
) -> Result<Option<vodsmith_media::jobs::JobId>, String> {
    if !BUILT_IN {
        return Ok(None);
    }
    if let Err(e) = vodsmith_media::transcribing::pick_model(paths, None) {
        tracing::info!("not transcribing {}: {e}", asset.path.display());
        return Ok(None);
    }
    run::submit(jobs, db, paths, asset)
}

// ----- data -----

/// One asset's transcript, flattened.
struct AssetWords {
    asset: AssetId,
    /// The Whisper model that made it.
    model: String,
    words: Vec<Word>,
    /// `(first word, end word, text)` per segment.
    segs: Vec<(usize, usize, String)>,
}

impl AssetWords {
    fn new(asset: AssetId, t: &Transcript) -> Self {
        let mut words = Vec::new();
        let mut segs = Vec::new();
        for s in &t.segments {
            let first = words.len();
            words.extend(s.words.iter().cloned());
            if words.len() > first {
                segs.push((first, words.len(), s.text.clone()));
            }
        }
        AssetWords {
            asset,
            model: t.model.clone(),
            words,
            segs,
        }
    }
}

/// A transcript line placed on the timeline.
struct Line {
    asset: usize,
    first: usize,
    end: usize,
    lower: String,
    tl_start: Ns,
    /// Timeline start of each word; `None` if the word is cut.
    tl: Vec<Option<Ns>>,
    /// Measured width of each word (filled by `measure`).
    widths: Vec<f32>,
}

/// Maps every transcript line onto the timeline, sorted by timeline start.
/// A word is shown when its midpoint is inside a clip of its asset (video
/// clips; any clips if the asset has none on a video track).
fn build_lines(project: &Project, assets: &[Arc<AssetWords>]) -> Vec<Line> {
    let video: HashSet<_> = project
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video)
        .map(|t| t.id)
        .collect();
    let mut lines = Vec::new();
    for (ai, a) in assets.iter().enumerate() {
        let mine: Vec<_> = project
            .clips
            .iter()
            .filter(|c| c.asset == a.asset)
            .collect();
        let on_video: Vec<_> = mine
            .iter()
            .copied()
            .filter(|c| video.contains(&c.track))
            .collect();
        let clips = if on_video.is_empty() { mine } else { on_video };
        if clips.is_empty() {
            continue;
        }
        for (first, end, text) in &a.segs {
            let tl: Vec<Option<Ns>> = a.words[*first..*end]
                .iter()
                .map(|w| {
                    let mid = Ns((w.start + w.end) / 2);
                    clips
                        .iter()
                        .find(|c| c.source_range().range.contains(mid))
                        .map(|c| c.source_to_timeline(Ns(w.start).max(c.source_in)))
                })
                .collect();
            let Some(tl_start) = tl.iter().flatten().min().copied() else {
                continue;
            };
            lines.push(Line {
                asset: ai,
                first: *first,
                end: *end,
                lower: text.to_lowercase(),
                tl_start,
                tl,
                widths: Vec::new(),
            });
        }
    }
    lines.sort_by_key(|l| l.tl_start);
    lines
}

/// Timeline ranges (frame-snapped, sorted, merged) that words `lo..=hi` of
/// `a` occupy once snapped to the middle of the gaps around them.
fn selection_ranges(project: &Project, a: &AssetWords, lo: usize, hi: usize) -> Vec<Range> {
    let Some(src) = word_gap_range(&a.words, lo, hi) else {
        return Vec::new();
    };
    let fps = project.settings.fps;
    let mut out: Vec<Range> = Vec::new();
    for r in project.map_source_range(vodsmith_core::model::SourceRange {
        asset: a.asset,
        range: src,
    }) {
        let (s, e) = (fps.ns_to_frame_round(r.start), fps.ns_to_frame_round(r.end));
        if e > s {
            let r = Range::new(fps.frame_to_ns(s), fps.frame_to_ns(e));
            match out.last_mut() {
                Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
                _ => out.push(r),
            }
        }
    }
    out
}

/// One `RippleDelete` per contiguous piece of the selection; several pieces
/// (a word split by a cut, or a source used twice) become one `Batch`, later
/// pieces first so the earlier ones do not move.
fn delete_command(
    project: &Project,
    a: &AssetWords,
    lo: usize,
    hi: usize,
) -> Result<EditCommand, &'static str> {
    let mut ranges = selection_ranges(project, a, lo, hi);
    match ranges.len() {
        0 => Err("That text is not on the timeline"),
        1 => Ok(EditCommand::RippleDelete { range: ranges[0] }),
        _ => {
            ranges.reverse();
            Ok(EditCommand::Batch {
                commands: ranges
                    .into_iter()
                    .map(|range| EditCommand::RippleDelete { range })
                    .collect(),
            })
        }
    }
}

/// Positions of words flowing left to right and wrapping at `avail`:
/// calls `f(word, x, row)` and returns the row count (at least 1).
fn flow(widths: &[f32], space: f32, avail: f32, mut f: impl FnMut(usize, f32, usize)) -> usize {
    let (mut x, mut row) = (0.0f32, 0usize);
    for (i, w) in widths.iter().enumerate() {
        if x > 0.0 && x + w > avail {
            x = 0.0;
            row += 1;
        }
        f(i, x, row);
        x += w + space;
    }
    row + 1
}

fn line_height(rows: usize) -> f32 {
    rows as f32 * ROW_H + 2.0 * PAD_Y
}

fn clock(t: Ns) -> String {
    let s = (t.0.max(0) / 1_000_000_000) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

// ----- state -----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sel {
    asset: AssetId,
    anchor: usize,
    focus: usize,
}

impl Sel {
    fn span(self) -> (usize, usize) {
        (self.anchor.min(self.focus), self.anchor.max(self.focus))
    }
}

/// What the panel wants the app to do; drained with `take_output`.
#[derive(Default)]
pub struct Output {
    /// `(text, is_error)`
    pub toasts: Vec<(String, bool)>,
    pub edit: Option<EditCommand>,
    pub seek: Option<Ns>,
    /// Select this range on the timeline.
    pub range: Option<Range>,
    /// Transcribe / Re-transcribe was clicked.
    pub requests: Vec<super::analysis::Request>,
    /// Keywords… was clicked.
    pub keywords: bool,
}

pub struct TranscriptState {
    project: Option<Arc<Project>>,
    project_dir: Option<PathBuf>,
    jobs: Vec<JobStatus>,
    handled_done: HashSet<u64>,
    /// Per asset cache key: loaded transcript, or `None` if there is none.
    loaded: HashMap<String, Option<Arc<AssetWords>>>,
    assets: Vec<Arc<AssetWords>>,
    lines: Vec<Line>,
    built_for: Option<(u64, u64)>,
    loaded_gen: u64,
    /// Bumped whenever lines or the filter change (invalidates the layout).
    gen_: u64,
    measured: bool,
    space_w: f32,
    // Filter and view.
    search: String,
    follow: bool,
    /// Indices into `lines` that pass the filter.
    view: Vec<usize>,
    /// Prefix sums of the heights of `view`; `tops.len() == view.len() + 1`.
    tops: Vec<f32>,
    layout_key: Option<(u32, u64)>,
    last_followed: Option<usize>,
    scroll_to: Option<f32>,
    // Selection.
    sel: Option<Sel>,
    cursor: Option<(AssetId, usize)>,
    focused: bool,
    playhead: Ns,
    out: Output,
    /// Shows the game's voice-over transcript (the Game stream) instead of
    /// the mic's.
    voice: bool,
    /// "Find voice-over" was clicked: queue it on the next update (`true`:
    /// again, even where it is cached).
    want_voice: Option<bool>,
}

impl Default for TranscriptState {
    fn default() -> Self {
        Self::new()
    }
}

impl TranscriptState {
    pub fn new() -> Self {
        TranscriptState {
            project: None,
            project_dir: None,
            jobs: Vec::new(),
            handled_done: HashSet::new(),
            loaded: HashMap::new(),
            assets: Vec::new(),
            lines: Vec::new(),
            built_for: None,
            loaded_gen: 0,
            gen_: 0,
            measured: false,
            space_w: 4.0,
            search: String::new(),
            follow: true,
            view: Vec::new(),
            tops: vec![0.0],
            layout_key: None,
            last_followed: None,
            scroll_to: None,
            sel: None,
            cursor: None,
            focused: false,
            playhead: Ns::ZERO,
            out: Output::default(),
            voice: false,
            want_voice: None,
        }
    }

    pub fn take_output(&mut self) -> Output {
        std::mem::take(&mut self.out)
    }

    fn reset(&mut self) {
        *self = TranscriptState {
            search: std::mem::take(&mut self.search),
            follow: self.follow,
            voice: self.voice,
            ..TranscriptState::new()
        };
    }

    /// Cached transcript for `key`: the model chosen in the analysis
    /// settings first, else any cached one.
    fn load(
        db: &CacheDb,
        paths: &vodsmith_core::io::ProjectPaths,
        key: &str,
        voice: bool,
    ) -> Option<Transcript> {
        let preferred = std::env::var("VODSMITH_TRANSCRIBE_MODEL").unwrap_or_else(|_| {
            vodsmith_media::settings::AnalysisSettings::load(paths)
                .map(|s| s.whisper_model)
                .unwrap_or_else(|_| models::DEFAULT_MODEL.to_string())
        });
        if voice {
            vodsmith_media::voiceover::load_any(db, key, &preferred)
        } else {
            vodsmith_media::transcript::load_any(db, key, &preferred)
        }
    }

    /// Switches between the mic's transcript and the voice-over's.
    fn set_voice(&mut self, voice: bool) {
        if self.voice != voice {
            self.voice = voice;
            self.loaded.clear();
            self.sel = None;
            self.cursor = None;
            self.built_for = None;
        }
    }

    /// Queues the voice-over transcript of every recording with a Game
    /// stream (and its proxy audio built).
    fn find_voice(&mut self, open: &OpenProject, project: &Project, force: bool) {
        use vodsmith_media::voiceover;
        let model = match vodsmith_media::transcribing::pick_model(open.doc.paths(), None) {
            Ok(m) => m,
            Err(e) => {
                self.out.toasts.push((format!("Voice-over: {e}"), true));
                return;
            }
        };
        let mut queued = 0;
        for a in project.assets.iter().filter(|a| {
            project
                .clips
                .iter()
                .any(|c| !c.is_title() && c.asset == a.id)
        }) {
            match voiceover::submit(&open.jobs, &open.db, open.doc.paths(), a, &model, force) {
                Ok(Some(_)) => queued += 1,
                Ok(None) => {}
                Err(e) => self.out.toasts.push((
                    format!(
                        "Voice-over of {}: {e}",
                        a.path.file_name().unwrap_or_default().to_string_lossy()
                    ),
                    true,
                )),
            }
        }
        if queued == 0 {
            self.out.toasts.push((
                "No recording has a Game-role audio track to transcribe".to_string(),
                true,
            ));
        }
    }

    /// Per-frame work: loads transcripts, tracks jobs, rebuilds the lines when
    /// the project changed, and claims Delete while words are selected.
    pub fn update(&mut self, ctx: &egui::Context, open: Option<&mut OpenProject>, playhead: Ns) {
        self.playhead = playhead;
        let Some(open) = open else {
            if self.project.is_some() {
                self.reset();
            }
            return;
        };
        if self.project_dir.as_deref() != Some(open.doc.dir()) {
            self.reset();
            self.project_dir = Some(open.doc.dir().to_path_buf());
        }
        let project = open.doc.snapshot().clone();

        // Jobs: remember them for the panel; reload when one finishes.
        self.jobs = open
            .jobs
            .statuses()
            .into_iter()
            .filter(|s| {
                s.kind
                    == if self.voice {
                        JobKind::VoiceOver
                    } else {
                        JobKind::Transcript
                    }
            })
            .collect();
        if let Some(force) = self.want_voice.take() {
            self.find_voice(open, &project, force);
        }
        for s in &self.jobs {
            match &s.state {
                JobState::Done | JobState::Skipped if self.handled_done.insert(s.id) => {
                    self.loaded.remove(&s.asset);
                }
                JobState::Failed(m) if self.handled_done.insert(s.id) => {
                    self.out
                        .toasts
                        .push((format!("Transcription failed: {m}"), true));
                }
                _ => {}
            }
        }
        if self.jobs.iter().any(|s| !s.state.is_finished()) {
            ctx.request_repaint_after(std::time::Duration::from_millis(300));
        }

        // Load cached transcripts for assets we have not looked at.
        let mut changed = false;
        for a in &project.assets {
            if !self.loaded.contains_key(&a.cache_key) {
                let t = Self::load(&open.db, open.doc.paths(), &a.cache_key, self.voice)
                    .map(|t| Arc::new(AssetWords::new(a.id, &t)));
                self.loaded.insert(a.cache_key.clone(), t);
                changed = true;
            }
        }
        if changed {
            self.assets = project
                .assets
                .iter()
                .filter_map(|a| self.loaded.get(&a.cache_key).cloned().flatten())
                .collect();
            self.loaded_gen += 1;
        }
        if self.built_for != Some((project.revision, self.loaded_gen)) {
            self.built_for = Some((project.revision, self.loaded_gen));
            self.lines = build_lines(&project, &self.assets);
            self.measured = false;
            self.gen_ += 1;
            // A selection of words that moved or were deleted is stale.
            if self.sel.is_some()
                && self.project.as_ref().map(|p| p.revision) != Some(project.revision)
            {
                self.sel = None;
            }
        }
        self.project = Some(project.clone());

        // Delete / Backspace with words selected: one ripple delete.
        if self.focused
            && let Some(sel) = self.sel
            && !ctx.egui_wants_keyboard_input()
            && ctx.input_mut(|i| {
                let d = i.consume_key(Modifiers::NONE, Key::Delete);
                let b = i.consume_key(Modifiers::NONE, Key::Backspace);
                d || b
            })
        {
            self.delete_selection(&project, sel);
        }
    }

    fn asset_words(&self, id: AssetId) -> Option<&Arc<AssetWords>> {
        self.assets.iter().find(|a| a.asset == id)
    }

    fn delete_selection(&mut self, project: &Project, sel: Sel) {
        let Some(a) = self.asset_words(sel.asset).cloned() else {
            return;
        };
        let (lo, hi) = sel.span();
        match delete_command(project, &a, lo, hi) {
            Ok(cmd) => {
                self.out.edit = Some(cmd);
                self.sel = None;
                self.cursor = None;
            }
            Err(why) => self.out.toasts.push((why.into(), false)),
        }
    }

    /// Pushes the timeline range of the selection to the app.
    fn select_on_timeline(&mut self) {
        let (Some(sel), Some(project)) = (self.sel, self.project.clone()) else {
            return;
        };
        let Some(a) = self.asset_words(sel.asset) else {
            return;
        };
        let (lo, hi) = sel.span();
        let rs = selection_ranges(&project, a, lo, hi);
        if let (Some(f), Some(l)) = (rs.first(), rs.last()) {
            self.out.range = Some(Range::new(f.start, l.end));
        }
    }

    // ----- layout -----

    fn measure(&mut self, ui: &Ui) {
        if self.measured {
            return;
        }
        let font = FontId::proportional(theme::BASE_PX);
        self.space_w = ui.fonts_mut(|f| {
            f.layout_no_wrap(" ".into(), font.clone(), Color32::WHITE)
                .size()
                .x
        });
        let assets = self.assets.clone();
        let mut cache: HashMap<&str, f32> = HashMap::new();
        ui.fonts_mut(|f| {
            for l in &mut self.lines {
                let words = &assets[l.asset].words[l.first..l.end];
                l.widths = words
                    .iter()
                    .map(|w| {
                        *cache.entry(w.text.as_str()).or_insert_with(|| {
                            f.layout_no_wrap(w.text.clone(), font.clone(), Color32::WHITE)
                                .size()
                                .x
                        })
                    })
                    .collect();
            }
        });
        self.measured = true;
        self.layout_key = None;
    }

    fn matches(&self, l: &Line, q: &[String]) -> bool {
        q.iter().all(|t| l.lower.contains(t.as_str()))
    }

    fn query_tokens(&self) -> Vec<String> {
        self.search
            .to_lowercase()
            .split_whitespace()
            .map(str::to_string)
            .collect()
    }

    fn ensure_layout(&mut self, ui: &Ui, width: f32) {
        self.measure(ui);
        let key = (width as u32, self.gen_);
        if self.layout_key == Some(key) {
            return;
        }
        self.layout_key = Some(key);
        let q = self.query_tokens();
        self.view = (0..self.lines.len())
            .filter(|&i| q.is_empty() || self.matches(&self.lines[i], &q))
            .collect();
        let avail = (width - TIME_W - PAD_X * 2.0).max(40.0);
        let mut tops = Vec::with_capacity(self.view.len() + 1);
        let mut y = 0.0;
        tops.push(y);
        for &li in &self.view {
            let rows = flow(&self.lines[li].widths, self.space_w, avail, |_, _, _| {});
            y += line_height(rows);
            tops.push(y);
        }
        self.tops = tops;
    }

    /// The line the playhead is in: the last one starting at or before it.
    fn current_line(&self) -> Option<usize> {
        let n = self.lines.partition_point(|l| l.tl_start <= self.playhead);
        n.checked_sub(1)
    }

    // ----- drawing -----

    /// Changes when a transcript is loaded or reloaded (for work that
    /// depends on the words, like the keyword hits).
    pub fn generation(&self) -> u64 {
        self.loaded_gen
    }

    pub fn show(&mut self, ui: &mut Ui, analysis: &View) {
        ui.horizontal(|ui| {
            widgets::section_header(ui, "Transcript");
            if self.project.is_some() {
                let mut voice = self.voice;
                ui.selectable_value(&mut voice, false, "Mic")
                    .on_hover_text("What you say (the Mic track)");
                ui.selectable_value(&mut voice, true, "Voice-over")
                    .on_hover_text("What the game says (the Game track) while the mic is quiet");
                self.set_voice(voice);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.project.is_some()
                    && widgets::button(ui, "Keywords\u{2026}")
                        .on_hover_text("Words tagged on the timeline where they are said")
                        .clicked()
                {
                    self.out.keywords = true;
                }
            });
        });
        ui.add_space(theme::SP_6);
        self.header(ui, analysis);
        ui.add_space(theme::SP_6);
        if self.lines.is_empty() {
            self.empty_state(ui, analysis);
            return;
        }
        self.controls(ui);
        ui.add_space(theme::SP_6);
        self.list(ui);
    }

    /// The model of the transcript on show.
    fn model(&self) -> Option<&str> {
        self.assets.first().map(|a| a.model.as_str())
    }

    /// State, model, which audio, and the Transcribe button. Always shown
    /// while an episode is open, also when there is no transcript.
    fn header(&mut self, ui: &mut Ui, analysis: &View) {
        if self.voice {
            self.voice_header(ui);
            return;
        }
        use super::analysis::{Analysis, MicNote, Request, RunState, mic_note};
        let Some(project) = self.project.clone() else {
            return;
        };
        let state = analysis
            .state(Analysis::Transcript)
            .cloned()
            .unwrap_or(RunState::NotRun);
        let model = self.model().map(str::to_owned);
        let (text, color) = match &state {
            RunState::Unavailable(why) => (why.clone(), theme::TEXT_MUTED),
            RunState::NotRun => ("No transcript yet".to_string(), theme::TEXT_MUTED),
            RunState::Queued | RunState::WaitingForProxy => ("Queued".to_string(), theme::ACCENT),
            RunState::Running(_) => (String::new(), theme::ACCENT),
            RunState::Done => (
                match &model {
                    Some(m) => format!("Transcript done \u{b7} {m}"),
                    None => "Transcript done".to_string(),
                },
                theme::EV_LOOT,
            ),
            RunState::OutOfDate => (
                "Transcript out of date: the mic track changed".to_string(),
                theme::EV_LEVEL,
            ),
            RunState::Failed(m) => (format!("Transcription failed: {m}"), theme::EV_DEATH),
        };
        if let RunState::Running(p) = state {
            ui.add(egui::ProgressBar::new(p).text(format!("Transcribing {:.0}%", p * 100.0)));
        } else {
            ui.label(RichText::new(text).color(color));
        }
        match mic_note(&project) {
            MicNote::None => {}
            MicNote::Mic(t) => {
                ui.label(RichText::new(t).small().color(theme::TEXT_MUTED));
                if ui.link("Change track roles\u{2026}").clicked() {
                    self.out.requests.push(Request::OpenRoles);
                }
            }
            MicNote::Missing => {
                ui.label(
                    RichText::new("No audio track is marked as the mic")
                        .small()
                        .color(theme::EV_LEVEL),
                );
                if ui.link("Change track roles\u{2026}").clicked() {
                    self.out.requests.push(Request::OpenRoles);
                }
            }
        }
        let label = if matches!(state, RunState::Done | RunState::OutOfDate) {
            "Re-transcribe"
        } else {
            "Transcribe"
        };
        let resp = ui.add_enabled_ui(state.can_run(), |ui| widgets::button(ui, label));
        if resp.inner.clicked() {
            self.out.requests.push(Request::Run(Analysis::Transcript));
        }
    }

    /// The voice-over view's state line and its Find button.
    fn voice_header(&mut self, ui: &mut Ui) {
        let running: Vec<&JobStatus> = self
            .jobs
            .iter()
            .filter(|s| !s.state.is_finished())
            .collect();
        if !running.is_empty() {
            let p = running.iter().map(|s| s.progress).sum::<f32>() / running.len() as f32;
            ui.add(egui::ProgressBar::new(p).text(format!(
                "Transcribing the game audio {:.0}% ({} recording(s))",
                p * 100.0,
                running.len()
            )));
            return;
        }
        let done = !self.assets.is_empty();
        let text = match self.model() {
            Some(m) => format!("Voice-over transcript \u{b7} {m}"),
            None => "No voice-over transcript yet".to_string(),
        };
        ui.label(RichText::new(text).color(if done {
            theme::EV_LOOT
        } else {
            theme::TEXT_MUTED
        }));
        ui.label(
            RichText::new(
                "The Game track transcribed on its own; \"Boost the voice-over\" in its track \
                 menu raises it where the mic is quiet",
            )
            .small()
            .color(theme::TEXT_MUTED),
        );
        let label = if done {
            "Re-transcribe"
        } else {
            "Find voice-over"
        };
        if widgets::button(ui, label)
            .on_hover_text("Transcribe the Game-role audio with whisper")
            .clicked()
        {
            self.want_voice = Some(done);
        }
    }

    fn empty_state(&mut self, ui: &mut Ui, analysis: &View) {
        let muted = |t: &str| RichText::new(t).color(theme::TEXT_MUTED);
        let has_assets = self.project.as_ref().is_some_and(|p| !p.assets.is_empty());
        if self.voice {
            if !self.assets.is_empty() {
                ui.label(muted("No voice-over on the timeline"));
            }
            return;
        }
        if !has_assets {
            ui.label(muted("No transcript"));
        } else if analysis.state(super::analysis::Analysis::Transcript)
            == Some(&super::analysis::RunState::Done)
        {
            ui.label(muted("No transcript text on the timeline"));
        }
    }

    fn controls(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search transcript")
                    .desired_width((ui.available_width() - 96.0).max(60.0)),
            );
            if r.changed() {
                self.gen_ += 1;
                self.sel = None;
            }
            ui.checkbox(&mut self.follow, "Follow");
        });
    }

    fn list(&mut self, ui: &mut Ui) {
        let height = ui.available_height();
        let mut scroll = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height(height);
        // Follow: scroll so the current line sits a third from the top.
        if self.follow {
            let cur = self.current_line();
            if cur != self.last_followed {
                self.last_followed = cur;
                if let Some(pos) = cur.and_then(|c| self.view.binary_search(&c).ok())
                    && pos < self.tops.len()
                {
                    self.scroll_to = Some((self.tops[pos] - height / 3.0).max(0.0));
                }
            }
        }
        if let Some(y) = self.scroll_to.take() {
            scroll = scroll.vertical_scroll_offset(y);
        }
        scroll.show_viewport(ui, |ui, viewport| {
            let width = ui.available_width();
            self.ensure_layout(ui, width);
            let total = *self.tops.last().unwrap_or(&0.0);
            let (rect, resp) =
                ui.allocate_exact_size(vec2(width, total.max(1.0)), Sense::click_and_drag());
            if self.view.is_empty() {
                ui.painter().text(
                    rect.left_top() + vec2(PAD_X, PAD_Y),
                    Align2::LEFT_TOP,
                    "No matches",
                    FontId::proportional(theme::BASE_PX),
                    theme::TEXT_MUTED,
                );
                return;
            }
            self.paint_and_interact(ui, rect, &resp, viewport);
        });
    }

    fn row_geometry(&self, li: usize, rect: Rect, top: f32) -> Vec<(Rect, usize)> {
        let l = &self.lines[li];
        let x0 = rect.left() + TIME_W + PAD_X;
        let avail = (rect.width() - TIME_W - PAD_X * 2.0).max(40.0);
        let mut out = Vec::with_capacity(l.widths.len());
        flow(&l.widths, self.space_w, avail, |i, x, row| {
            let min = egui::pos2(x0 + x, rect.top() + top + PAD_Y + row as f32 * ROW_H);
            out.push((
                Rect::from_min_size(min, vec2(l.widths[i] + self.space_w, ROW_H)),
                i,
            ));
        });
        out
    }

    /// The word under `pos`, as `(line, word)`; the nearest word of the row
    /// when `pos` is in the margin beside it.
    fn word_at(&self, rect: Rect, pos: egui::Pos2) -> Option<(usize, usize)> {
        let y = pos.y - rect.top();
        let vi = self.tops.partition_point(|&t| t <= y).checked_sub(1)?;
        let li = *self.view.get(vi)?;
        let geo = self.row_geometry(li, rect, self.tops[vi]);
        let row_y = |r: &Rect| (r.top(), r.bottom());
        let in_row: Vec<&(Rect, usize)> = geo
            .iter()
            .filter(|(r, _)| {
                let (t, b) = row_y(r);
                pos.y >= t && pos.y < b + 0.001
            })
            .collect();
        let hit = in_row
            .iter()
            .copied()
            .find(|(r, _)| pos.x >= r.left() && pos.x < r.right())
            .or_else(|| {
                if pos.x < rect.left() + TIME_W + PAD_X {
                    in_row.first().copied()
                } else {
                    in_row.last().copied()
                }
            })
            .or_else(|| geo.last())?;
        Some((li, hit.1))
    }

    fn paint_and_interact(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        resp: &egui::Response,
        viewport: Rect,
    ) {
        let painter = ui.painter_at(ui.clip_rect());
        let cur = self.current_line();
        let q = self.query_tokens();
        let font = FontId::proportional(theme::BASE_PX);
        let time_font = FontId::monospace(11.0);
        let first = self
            .tops
            .partition_point(|&t| t <= viewport.min.y)
            .saturating_sub(1);
        let selected = self.sel.map(|s| (s.asset, s.span()));
        for vi in first..self.view.len() {
            let top = self.tops[vi];
            if top > viewport.max.y {
                break;
            }
            let li = self.view[vi];
            let l = &self.lines[li];
            let h = self.tops[vi + 1] - top;
            let row = Rect::from_min_size(
                egui::pos2(rect.left(), rect.top() + top),
                vec2(rect.width(), h),
            );
            let is_cur = cur == Some(li);
            if is_cur {
                painter.rect_filled(row, theme::R_SMALL, theme::SURFACE_3);
            }
            painter.text(
                row.left_top() + vec2(PAD_X, PAD_Y + 2.0),
                Align2::LEFT_TOP,
                clock(l.tl_start),
                time_font.clone(),
                if is_cur {
                    theme::PLAYHEAD
                } else {
                    theme::TEXT_MUTED
                },
            );
            let words = &self.assets[l.asset].words;
            let asset_id = self.assets[l.asset].asset;
            for (r, i) in self.row_geometry(li, rect, top) {
                let gi = l.first + i;
                let cut = l.tl[i].is_none();
                if selected.is_some_and(|(a, (lo, hi))| a == asset_id && gi >= lo && gi <= hi) {
                    painter.rect_filled(r, 2.0, theme::ACCENT.gamma_multiply(0.35));
                }
                let text = &words[gi].text;
                if !q.is_empty() {
                    let lw = text.to_lowercase();
                    if q.iter().any(|t| lw.contains(t.as_str())) {
                        painter.rect_filled(
                            r.shrink2(vec2(0.0, 2.0)),
                            2.0,
                            theme::PLAYHEAD.gamma_multiply(0.30),
                        );
                    }
                }
                let color = if cut {
                    theme::TEXT.gamma_multiply(0.4)
                } else {
                    theme::TEXT
                };
                painter.text(
                    r.left_top() + vec2(0.0, 1.0),
                    Align2::LEFT_TOP,
                    text,
                    font.clone(),
                    color,
                );
                if cut {
                    let y = r.top() + ROW_H / 2.0 + 1.0;
                    painter.line_segment(
                        [
                            egui::pos2(r.left(), y),
                            egui::pos2(r.right() - self.space_w, y),
                        ],
                        Stroke::new(1.0, color),
                    );
                }
            }
        }

        // Focus: a press outside the list drops it (Delete goes to the timeline).
        if ui.input(|i| i.pointer.any_pressed()) && !resp.contains_pointer() {
            self.focused = false;
        }
        self.interact(ui, rect, resp);
    }

    fn interact(&mut self, ui: &Ui, rect: Rect, resp: &egui::Response) {
        let editable = self.search.trim().is_empty();
        let shift = ui.input(|i| i.modifiers.shift);
        let Some(pos) = resp.interact_pointer_pos() else {
            return;
        };
        let hit = self.word_at(rect, pos);
        let word = hit.map(|(li, i)| {
            let l = &self.lines[li];
            (self.assets[l.asset].asset, l.first + i, li, i)
        });
        if resp.drag_started() || resp.clicked() {
            self.focused = true;
        }
        if resp.drag_started()
            && editable
            && let Some((a, gi, ..)) = word
        {
            self.cursor = Some((a, gi));
            self.sel = Some(Sel {
                asset: a,
                anchor: gi,
                focus: gi,
            });
            self.select_on_timeline();
        } else if resp.dragged()
            && let (Some(sel), Some((a, gi, ..))) = (self.sel, word)
            && a == sel.asset
            && gi != sel.focus
        {
            self.sel = Some(Sel { focus: gi, ..sel });
            self.select_on_timeline();
        }
        if resp.clicked()
            && let Some((a, gi, li, i)) = word
        {
            let tl = self.lines[li].tl[i].unwrap_or(self.lines[li].tl_start);
            self.out.seek = Some(tl);
            if resp.double_clicked() && editable {
                self.sel = Some(Sel {
                    asset: a,
                    anchor: gi,
                    focus: gi,
                });
                self.cursor = Some((a, gi));
                self.select_on_timeline();
            } else if shift
                && editable
                && let Some((ca, ci)) = self.cursor
                && ca == a
            {
                self.sel = Some(Sel {
                    asset: a,
                    anchor: ci,
                    focus: gi,
                });
                self.select_on_timeline();
            } else {
                self.sel = None;
                self.cursor = Some((a, gi));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::{
        GAME, V1, assert_round_trip, clip, frames, insert, project_with_assets, secs,
    };

    fn word(text: &str, start_ms: i64, end_ms: i64) -> Word {
        Word {
            start: start_ms * 1_000_000,
            end: end_ms * 1_000_000,
            text: text.into(),
            prob: 1.0,
        }
    }

    /// "one two three" (0-0.9 s) then "four five" (3.0-3.8 s) of GAME.
    fn words() -> AssetWords {
        let t = Transcript {
            model: "t".into(),
            language: "en".into(),
            segments: vec![
                vodsmith_media::transcript::Segment {
                    start: 0,
                    end: 900_000_000,
                    text: "one two three".into(),
                    words: vec![
                        word("one", 0, 300),
                        word("two", 400, 600),
                        word("three", 700, 900),
                    ],
                },
                vodsmith_media::transcript::Segment {
                    start: 3_000_000_000,
                    end: 3_800_000_000,
                    text: "four five".into(),
                    words: vec![word("four", 3000, 3400), word("five", 3500, 3800)],
                },
            ],
        };
        AssetWords::new(GAME, &t)
    }

    fn project(clips: Vec<vodsmith_core::model::Clip>) -> Project {
        let mut p = project_with_assets();
        insert(&mut p, clips);
        p
    }

    #[test]
    fn lines_follow_the_clips_and_hide_cut_text() {
        let a = Arc::new(words());
        // Timeline: source 0..1 s at 10 s, source 3..4 s at 20 s.
        let p = project(vec![
            clip(11, V1, secs(10), secs(1)),
            vodsmith_core::model::Clip {
                source_in: secs(3),
                ..clip(12, V1, secs(20), secs(1))
            },
        ]);
        let lines = build_lines(&p, std::slice::from_ref(&a));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].tl_start, secs(10));
        assert_eq!(lines[1].tl_start, secs(20));
        assert_eq!(lines[1].tl[1], Some(secs(20) + Ns(500_000_000)));

        // Only the first second on the timeline: the second line is hidden.
        let p = project(vec![clip(11, V1, secs(0), secs(1))]);
        assert_eq!(build_lines(&p, std::slice::from_ref(&a)).len(), 1);

        // Clip covers "one" and "two" only: "three" is struck through.
        let p = project(vec![clip(11, V1, secs(0), frames(20))]);
        let lines = build_lines(&p, std::slice::from_ref(&a));
        assert_eq!(lines[0].tl.iter().filter(|t| t.is_none()).count(), 1);
        assert!(lines[0].tl[2].is_none());

        // Nothing of the asset on the timeline.
        assert!(build_lines(&project_with_assets(), std::slice::from_ref(&a)).is_empty());
    }

    #[test]
    fn deleting_a_word_cuts_in_the_gaps_and_round_trips() {
        let a = words();
        let p = project(vec![clip(11, V1, secs(0), secs(5))]);
        // "two": gap middles 350 ms and 650 ms; snapped to 30 fps frames.
        let cmd = delete_command(&p, &a, 1, 1).unwrap();
        let EditCommand::RippleDelete { range } = cmd.clone() else {
            panic!("expected one RippleDelete, got {cmd:?}");
        };
        let fps = p.settings.fps;
        assert_eq!(
            range.start,
            fps.frame_to_ns(fps.ns_to_frame_round(Ns(350_000_000)))
        );
        assert_eq!(
            range.end,
            fps.frame_to_ns(fps.ns_to_frame_round(Ns(650_000_000)))
        );
        // The neighbours' speech survives the cut.
        assert!(range.start.0 >= 300_000_000 && range.end.0 <= 700_000_000);
        let after = assert_round_trip(&p, cmd);
        assert_eq!(
            after.timeline_duration(),
            p.timeline_duration() - range.len()
        );
    }

    #[test]
    fn selection_across_words_is_one_ripple_delete() {
        let a = words();
        let p = project(vec![clip(11, V1, secs(0), secs(5))]);
        let EditCommand::RippleDelete { range } = delete_command(&p, &a, 1, 3).unwrap() else {
            panic!("one command expected");
        };
        // "two three four": from the gap after "one" to the gap before "five".
        assert!(range.start.0 < 400_000_000 && range.start.0 >= 300_000_000);
        assert!(range.end.0 > 3_400_000_000 && range.end.0 <= 3_500_000_000);
    }

    #[test]
    fn word_spanning_a_cut_becomes_a_batch_later_piece_first() {
        let a = words();
        // "two" (gap range ~350-650 ms) is shown twice: source 0..1 s at 0 and
        // at 10 s.
        let p = project(vec![
            clip(11, V1, secs(0), secs(1)),
            clip(12, V1, secs(10), secs(1)),
        ]);
        let cmd = delete_command(&p, &a, 1, 1).unwrap();
        let EditCommand::Batch { commands } = &cmd else {
            panic!("expected a batch, got {cmd:?}");
        };
        assert_eq!(commands.len(), 2);
        let starts: Vec<Ns> = commands
            .iter()
            .map(|c| match c {
                EditCommand::RippleDelete { range } => range.start,
                other => panic!("{other:?}"),
            })
            .collect();
        assert!(starts[0] > starts[1], "later piece first: {starts:?}");
        assert_round_trip(&p, cmd);
    }

    #[test]
    fn text_off_the_timeline_cannot_be_deleted() {
        let a = words();
        let p = project(vec![clip(11, V1, secs(0), Ns(500_000_000))]);
        assert!(delete_command(&p, &a, 3, 4).is_err());
    }

    #[test]
    fn flow_wraps_and_counts_rows() {
        let mut pos = Vec::new();
        let rows = flow(&[30.0, 30.0, 30.0, 30.0], 4.0, 80.0, |i, x, r| {
            pos.push((i, x, r))
        });
        assert_eq!(rows, 2);
        assert_eq!(pos[0], (0, 0.0, 0));
        assert_eq!(pos[1], (1, 34.0, 0));
        assert_eq!(pos[2], (2, 0.0, 1));
        // A word wider than the row still gets placed.
        assert_eq!(flow(&[200.0], 4.0, 80.0, |_, _, _| {}), 1);
        assert_eq!(flow(&[], 4.0, 80.0, |_, _, _| {}), 1);
    }

    #[test]
    fn clock_formats() {
        assert_eq!(clock(secs(65)), "1:05");
        assert_eq!(clock(secs(3725)), "1:02:05");
    }
}
