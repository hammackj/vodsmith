//! Analysis you can find: transcription, silence and activity
//! detection are started from the Analyze menu, the Analysis tab and the
//! transcript panel. All of them send a [`Request`] here;
//! this module runs it on the episode's job queue (so it shows in the Jobs
//! window), says what state each analysis is in, and asks before it replaces
//! a transcript.
//!
//! State comes from the job queue (queued / running / failed) and the
//! analysis cache (done), refreshed twice a second.
//!
//! Silence reads the proxy audio and activity the video proxy. Both are built
//! in the background after a recording is added, so Run can come before
//! them: the analysis then waits ("waiting for proxy") and starts by itself
//! once the proxy exists.
//!
//! Which audio is transcribed is the recording's `Mic` track. Roles are set
//! when a recording is added and edited afterwards in the "Track roles"
//! window (`SetAssetRoles`). An analysis made from another mic stream
//! than the current one is "out of date" and offers Re-run.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use egui::{Align2, RichText, Ui, Vec2};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Asset, AssetId, AudioRole, Project};
use vodsmith_media::cache::{ArtifactKind, ArtifactStatus, CacheDb};
use vodsmith_media::jobs::{JobId, JobKind, JobQueue, JobState};
use vodsmith_media::proxy;
use vodsmith_media::roles;
use vodsmith_media::settings::AnalysisSettings;
use vodsmith_media::silence::{SilenceParams, SilenceResult};
use vodsmith_media::transcribing;
use vodsmith_media::waveform::Waveform;

use super::media::{ROLE_CHOICES, role_label};
use super::session::OpenProject;
use super::{theme, widgets};
use crate::rough::{self, Parts};

/// What an unavailable transcription says.
pub const NO_TRANSCRIPTION: &str = "This build has no transcription";

const REFRESH: Duration = Duration::from_millis(500);
/// How often the recordings are checked for sounds not listened for yet.
const SOUNDS_CHECK: Duration = Duration::from_secs(30);
const MAX_WARNING_TOASTS: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Analysis {
    Transcript,
    Silence,
    Activity,
}

impl Analysis {
    pub const ALL: [Analysis; 3] = [Analysis::Transcript, Analysis::Silence, Analysis::Activity];

    /// The Analyze menu item.
    pub fn menu_label(self) -> &'static str {
        match self {
            Analysis::Transcript => "Transcribe",
            Analysis::Silence => "Detect silence",
            Analysis::Activity => "Analyze activity",
        }
    }

    /// The Analysis tab row.
    pub fn row_label(self) -> &'static str {
        match self {
            Analysis::Transcript => "Transcript",
            Analysis::Silence => "Silence",
            Analysis::Activity => "Activity",
        }
    }

    fn job_kind(self) -> JobKind {
        match self {
            Analysis::Transcript => JobKind::Transcript,
            Analysis::Silence => JobKind::Silence,
            Analysis::Activity => JobKind::Activity,
        }
    }

    fn artifact_kind(self) -> ArtifactKind {
        match self {
            Analysis::Transcript => ArtifactKind::Transcript,
            Analysis::Silence => ArtifactKind::Silence,
            Analysis::Activity => ArtifactKind::Activity,
        }
    }

    /// Recordings this analysis applies to.
    fn applies_to(self, a: &Asset) -> bool {
        match self {
            Analysis::Transcript => transcribing::mic_stream(a).is_some(),
            Analysis::Silence => a.audio.iter().any(|s| s.role != AudioRole::Unused),
            Analysis::Activity => a.video.is_some(),
        }
    }
}

/// Where one analysis stands.
#[derive(Clone, Debug, PartialEq)]
pub enum RunState {
    /// Cannot run; the reason.
    Unavailable(String),
    NotRun,
    /// Asked for, but the proxy it reads is still being built.
    WaitingForProxy,
    Queued,
    Running(f32),
    Done,
    /// Done, but from another mic stream than the one now marked as the mic.
    OutOfDate,
    Failed(String),
}

impl RunState {
    /// One word or two: "done", "running 42%", "failed", ...
    pub fn text(&self) -> String {
        match self {
            RunState::Unavailable(why) => why.clone(),
            RunState::NotRun => "not run".into(),
            RunState::WaitingForProxy => "waiting for proxy".into(),
            RunState::Queued => "queued".into(),
            RunState::Running(p) => format!("running {:.0}%", p * 100.0),
            RunState::Done => "done".into(),
            RunState::OutOfDate => "out of date".into(),
            RunState::Failed(_) => "failed".into(),
        }
    }

    fn color(&self) -> egui::Color32 {
        match self {
            RunState::Done => theme::EV_LOOT,
            RunState::OutOfDate => theme::EV_LEVEL,
            RunState::Failed(_) => theme::EV_DEATH,
            RunState::Running(_) | RunState::Queued | RunState::WaitingForProxy => theme::ACCENT,
            RunState::NotRun | RunState::Unavailable(_) => theme::TEXT_MUTED,
        }
    }

    pub fn can_run(&self) -> bool {
        !matches!(
            self,
            RunState::Unavailable(_)
                | RunState::WaitingForProxy
                | RunState::Queued
                | RunState::Running(_)
        )
    }
}

/// What a click asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// Run one analysis (asks first before replacing a finished transcript).
    Run(Analysis),
    /// Silence, activity, game events and the transcript.
    RunAll,
    /// Open the analysis settings dialog (it has the Whisper model).
    Settings,
    /// Open the "Track roles" dialog.
    OpenRoles,
    /// The "replace the transcript?" dialog was confirmed.
    ConfirmedRetranscribe,
}

/// What the Analyze menu and the Media rows draw.
#[derive(Clone, Debug, Default)]
pub struct View {
    /// An episode is open.
    pub enabled: bool,
    pub rows: Vec<(Analysis, RunState)>,
}

impl View {
    pub fn state(&self, a: Analysis) -> Option<&RunState> {
        self.rows.iter().find(|(k, _)| *k == a).map(|(_, s)| s)
    }
}

/// What `update` wants the app to do.
#[derive(Default)]
pub struct Outcome {
    /// `(text, is_error)`
    pub toasts: Vec<(String, bool)>,
    /// Open the analysis settings dialog.
    pub open_settings: bool,
    /// Recordings whose new roles were asked to be remembered as the default
    /// for their layout (the app saves them with the other role defaults).
    pub remember: Vec<Asset>,
}

type SubmitFn =
    fn(&JobQueue, &CacheDb, &ProjectPaths, &Asset, bool) -> Result<Option<JobId>, String>;

/// How transcription is started; replaced by a fake in the UI tests.
#[derive(Clone, Copy)]
struct Backend {
    built_in: bool,
    submit: SubmitFn,
}

/// The real thing: the Whisper job with the model from the settings.
fn submit_whisper(
    jobs: &JobQueue,
    db: &CacheDb,
    paths: &ProjectPaths,
    asset: &Asset,
    force: bool,
) -> Result<Option<JobId>, String> {
    let model = transcribing::pick_model(paths, None).map_err(|e| e.to_string())?;
    transcribing::submit(jobs, db, paths, asset, &model, force).map_err(|e| e.to_string())
}

impl Default for Backend {
    fn default() -> Self {
        Backend {
            built_in: super::transcript::BUILT_IN,
            submit: submit_whisper,
        }
    }
}

#[derive(Default)]
pub struct AnalysisUi {
    requests: Vec<Request>,
    view: View,
    last: Option<Instant>,
    root: Option<PathBuf>,
    /// "Replace the transcript?" is showing.
    confirm: bool,
    /// Analyses asked for before their recording's proxy was built.
    waiting: Vec<Waiting>,
    roles_open: bool,
    roles: RolesWindow,
    backend: Backend,
    /// When the recordings were last checked for unscanned sounds.
    sounds_checked: Option<Instant>,
    /// Sound scans asked for: (recording, scan hash).
    sounds_asked: std::collections::HashSet<(String, String)>,
}

/// Silence or activity of one recording, waiting for its proxy.
#[derive(Clone, Debug, PartialEq)]
struct Waiting {
    key: String,
    analysis: Analysis,
    /// Re-run: replace the cached result.
    force: bool,
}

/// The editable "Track roles" window: the roles being picked, per recording.
#[derive(Default)]
struct RolesWindow {
    /// `(asset, role per audio stream)`; filled when the window opens.
    draft: Vec<(AssetId, Vec<AudioRole>)>,
    remember: bool,
    /// Peak level of each stream, read once per opening.
    meters: Vec<((AssetId, u32), Meter)>,
}

/// What the waveform peaks say about one stream.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Meter {
    /// No peaks computed yet.
    Unknown,
    /// Peak level in dBFS.
    Level(f32),
}

/// Below this peak a stream counts as silent.
const SILENT_DB: f32 = -60.0;

impl Meter {
    fn of(db: &CacheDb, asset: &Asset, stream: u32) -> Meter {
        let Ok(Some(w)) = Waveform::load(db, &asset.cache_key, stream) else {
            return Meter::Unknown;
        };
        // The coarsest level has the fewest bins: the loudest of them is the
        // stream's peak.
        let peak = w.levels.last().map_or(0, |l| {
            l.bins
                .iter()
                .map(|(lo, hi)| (*lo as i32).abs().max((*hi as i32).abs()))
                .max()
                .unwrap_or(0)
        });
        Meter::Level(if peak == 0 {
            f32::NEG_INFINITY
        } else {
            20.0 * (peak as f32 / 32768.0).log10()
        })
    }

    /// "silent", "peak -12 dB" or "no level yet".
    pub fn text(self) -> String {
        match self {
            Meter::Unknown => "no level yet".into(),
            Meter::Level(db) if db < SILENT_DB => "silent".into(),
            Meter::Level(db) => format!("peak {db:.0} dB"),
        }
    }

    fn fill(self) -> f32 {
        match self {
            Meter::Unknown => 0.0,
            Meter::Level(db) => ((db - SILENT_DB) / -SILENT_DB).clamp(0.0, 1.0),
        }
    }
}

/// What the transcript panel says about the audio that gets transcribed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MicNote {
    /// No recordings yet.
    None,
    /// A mic track exists.
    Mic(String),
    /// Recordings, but none has a track marked as the mic.
    Missing,
}

pub fn mic_note(project: &Project) -> MicNote {
    let mics: Vec<(&Asset, usize)> = project
        .assets
        .iter()
        .filter_map(|a| transcribing::mic_stream(a).map(|s| (a, s as usize)))
        .collect();
    match mics.as_slice() {
        _ if project.assets.is_empty() => MicNote::None,
        [] => MicNote::Missing,
        [(a, s)] => MicNote::Mic(format!(
            "Transcribes audio track {}{} (mic)",
            s + 1,
            a.audio
                .get(*s)
                .and_then(|t| t.title.as_deref())
                .map(|t| format!(" \u{201c}{t}\u{201d}"))
                .unwrap_or_default()
        )),
        _ => MicNote::Mic("Transcribes each recording's mic track".into()),
    }
}

/// The state of `analysis` for the open episode.
fn state_of(open: &OpenProject, backend: Backend, analysis: Analysis) -> RunState {
    if analysis == Analysis::Transcript && !backend.built_in {
        return RunState::Unavailable(NO_TRANSCRIPTION.into());
    }
    let project = open.doc.snapshot();
    if project.assets.is_empty() {
        return RunState::Unavailable("add a recording first".into());
    }
    let applicable: Vec<&Asset> = project
        .assets
        .iter()
        .filter(|a| analysis.applies_to(a))
        .collect();
    if applicable.is_empty() {
        return RunState::Unavailable(
            match analysis {
                Analysis::Transcript => "no mic track",
                Analysis::Silence => "no audio",
                Analysis::Activity => "no video",
            }
            .into(),
        );
    }
    let statuses: Vec<_> = open
        .jobs
        .statuses()
        .into_iter()
        .filter(|s| s.kind == analysis.job_kind())
        .filter(|s| applicable.iter().any(|a| a.cache_key == s.asset))
        .collect();
    let live: Vec<_> = statuses.iter().filter(|s| !s.state.is_finished()).collect();
    if !live.is_empty() {
        if live.iter().any(|s| s.state == JobState::Running) {
            let sum: f32 = live.iter().map(|s| s.progress.clamp(0.0, 1.0)).sum();
            return RunState::Running(sum / live.len() as f32);
        }
        return RunState::Queued;
    }
    let (mut ready, mut failed) = (0, None);
    for a in &applicable {
        match open
            .db
            .latest_status(&a.cache_key, analysis.artifact_kind())
            .ok()
            .flatten()
        {
            Some(ArtifactStatus::Ready) => ready += 1,
            Some(ArtifactStatus::Failed) => {
                failed.get_or_insert_with(|| "see the Jobs window".to_string());
            }
            None => {
                if let Some(JobState::Failed(m)) = statuses
                    .iter()
                    .rev()
                    .find(|s| s.asset == a.cache_key && matches!(s.state, JobState::Failed(_)))
                    .map(|s| s.state.clone())
                {
                    failed.get_or_insert(m);
                }
            }
        }
    }
    match failed {
        Some(m) => RunState::Failed(m),
        None if ready == applicable.len() => {
            if out_of_date(open, analysis, &applicable) {
                RunState::OutOfDate
            } else {
                RunState::Done
            }
        }
        None => RunState::NotRun,
    }
}

/// The one analysis `parts` asks for, if it is silence or activity alone.
fn single(parts: Parts) -> Option<Analysis> {
    match (parts.silence, parts.activity) {
        (true, false) => Some(Analysis::Silence),
        (false, true) => Some(Analysis::Activity),
        _ => None,
    }
}

fn parts_of(a: Analysis) -> Parts {
    if a == Analysis::Silence {
        Parts::SILENCE
    } else {
        Parts::ACTIVITY
    }
}

/// The proxy file `a` reads exists for the recording `key` (the same checks
/// as [`rough::submit_parts`]).
fn proxy_ready(paths: &ProjectPaths, key: &str, a: Analysis) -> bool {
    let dir = proxy::proxy_dir(paths, key);
    match a {
        Analysis::Silence => proxy::audio_path(&dir, 0).is_file(),
        Analysis::Activity => proxy::video_path(&dir).is_file(),
        Analysis::Transcript => true,
    }
}

/// A job that builds the proxy `a` reads is queued or running for `key`.
fn proxy_building(jobs: &JobQueue, key: &str, a: Analysis) -> bool {
    let kind = match a {
        Analysis::Silence => JobKind::Audio,
        Analysis::Activity => JobKind::Proxy,
        Analysis::Transcript => return false,
    };
    jobs.statuses()
        .iter()
        .any(|s| s.kind == kind && s.asset == key && !s.state.is_finished())
}

/// The analysis settings, or a toast saying why they cannot be read.
fn load_settings(paths: &ProjectPaths, out: &mut Outcome) -> Option<AnalysisSettings> {
    AnalysisSettings::load(paths)
        .map_err(|e| {
            out.toasts
                .push((format!("Cannot read analysis settings: {e}"), true));
        })
        .ok()
}

/// The recording's file name, for toasts.
fn asset_name(project: &Project, key: &str) -> String {
    project
        .assets
        .iter()
        .find(|a| a.cache_key == key)
        .and_then(|a| a.path.file_name())
        .map_or_else(|| key.to_string(), |n| n.to_string_lossy().into_owned())
}

/// A finished analysis that was made from another mic stream than the one now
/// marked as the mic. A transcript says which stream it came from;
/// silence is cached per stream, so it is out of date when the mic stream has
/// none. Activity does not depend on the mic.
fn out_of_date(open: &OpenProject, analysis: Analysis, assets: &[&Asset]) -> bool {
    match analysis {
        Analysis::Transcript => assets.iter().any(|a| {
            let Some(mic) = transcribing::mic_stream(a) else {
                return false;
            };
            open.db
                .latest_artifact(&a.cache_key, ArtifactKind::Transcript)
                .ok()
                .flatten()
                .and_then(|t| t.data)
                .and_then(|d| roles::stamped_mic(&d))
                .is_some_and(|made_from| made_from != mic)
        }),
        Analysis::Silence => {
            let params = AnalysisSettings::load(open.doc.paths())
                .map(|s| s.mic_params())
                .unwrap_or_else(|_| SilenceParams::mic());
            assets.iter().any(|a| {
                transcribing::mic_stream(a).is_some_and(|mic| {
                    SilenceResult::load(&open.db, &a.cache_key, mic, &params)
                        .ok()
                        .flatten()
                        .is_none()
                })
            })
        }
        Analysis::Activity => false,
    }
}

impl AnalysisUi {
    /// Queues a request for the next `update`.
    pub fn request(&mut self, r: Request) {
        self.requests.push(r);
    }

    /// What the menu and the Media rows draw.
    pub fn view(&self) -> &View {
        &self.view
    }

    #[cfg(test)]
    pub fn roles_open(&self) -> bool {
        self.roles_open
    }

    #[cfg(test)]
    pub fn pick_role(&mut self, stream: usize, role: AudioRole) {
        self.roles.draft[0].1[stream] = role;
    }

    #[cfg(test)]
    pub fn confirm_open(&self) -> bool {
        self.confirm
    }

    /// Per frame: runs requests, refreshes the states, draws the dialogs.
    pub fn update(&mut self, ctx: &egui::Context, open: Option<&mut OpenProject>) -> Outcome {
        let mut out = Outcome::default();
        let Some(open) = open else {
            *self = AnalysisUi {
                backend: self.backend,
                ..AnalysisUi::default()
            };
            return out;
        };
        if self.root.as_deref() != Some(open.doc.dir()) {
            *self = AnalysisUi {
                backend: self.backend,
                root: Some(open.doc.dir().to_path_buf()),
                ..AnalysisUi::default()
            };
        }
        let requests = std::mem::take(&mut self.requests);
        if !requests.is_empty() || self.last.is_none_or(|t| t.elapsed() >= REFRESH) {
            self.start_waiting(open, &mut out);
            self.refresh(open);
        }
        for r in requests {
            self.run(open, r, &mut out);
        }
        self.listen_for_sounds(open);
        let snapshot = open.doc.snapshot().clone();
        if let Some(change) = self.dialogs(ctx, &snapshot, &open.db) {
            self.apply_roles(open, change, &mut out);
        }
        if self.view.rows.iter().any(|(_, s)| {
            matches!(
                s,
                RunState::Running(_) | RunState::Queued | RunState::WaitingForProxy
            )
        }) {
            ctx.request_repaint_after(REFRESH);
        }
        out
    }

    /// Checks for sounds to listen for on the next frame (a sound was just
    /// learned).
    pub fn listen_again(&mut self) {
        self.sounds_checked = None;
    }

    /// Queues a scan for the learned sounds (dings) in every recording
    /// with an audio proxy that has not had one for the current sounds:
    /// on opening, then every [`SOUNDS_CHECK`]. Cheap: seconds an hour.
    fn listen_for_sounds(&mut self, open: &OpenProject) {
        if self
            .sounds_checked
            .is_some_and(|t| t.elapsed() < SOUNDS_CHECK)
        {
            return;
        }
        self.sounds_checked = Some(Instant::now());
        let sounds = vodsmith_media::sounds::Sounds::load_default();
        if sounds.cues.is_empty() {
            return;
        }
        let paths = open.doc.paths();
        let project = open.doc.snapshot().clone();
        for a in &project.assets {
            let dir = proxy::proxy_dir(paths, &a.cache_key);
            for (role, stream, clips) in rough::sound_clips(&sounds, a) {
                let hash = vodsmith_media::sounds::scan_hash(stream, &clips);
                if !proxy::audio_path(&dir, stream).is_file()
                    || !self.sounds_asked.insert((a.cache_key.clone(), hash))
                {
                    continue;
                }
                open.jobs.submit(vodsmith_media::sounds::SoundsJob::new(
                    paths,
                    open.db.clone(),
                    &a.cache_key,
                    stream,
                    role,
                    clips,
                ));
            }
        }
    }

    fn refresh(&mut self, open: &OpenProject) {
        self.last = Some(Instant::now());
        self.view = View {
            enabled: true,
            rows: Analysis::ALL
                .into_iter()
                .map(|a| {
                    let state = if self.waiting.iter().any(|w| w.analysis == a) {
                        RunState::WaitingForProxy
                    } else {
                        state_of(open, self.backend, a)
                    };
                    (a, state)
                })
                .collect(),
        };
    }

    fn run(&mut self, open: &mut OpenProject, r: Request, out: &mut Outcome) {
        match r {
            Request::Settings => out.open_settings = true,
            Request::OpenRoles => self.open_roles(),
            Request::Run(Analysis::Transcript) => match self.view.state(Analysis::Transcript) {
                Some(RunState::Done) => self.confirm = true,
                // The old one is from the wrong stream: no need to ask.
                Some(RunState::OutOfDate) => self.transcribe(open, true, out),
                _ => self.transcribe(open, false, out),
            },
            Request::ConfirmedRetranscribe => self.transcribe(open, true, out),
            Request::Run(a) => {
                let rerun = self.view.state(a) == Some(&RunState::Done);
                self.analyze(open, &[parts_of(a)], rerun, out);
            }
            Request::RunAll => {
                let stale = self.view.state(Analysis::Transcript) == Some(&RunState::OutOfDate);
                // One analysis at a time, so a recording can wait for its
                // video proxy while its silence already runs.
                self.analyze(
                    open,
                    &[Parts::SILENCE, Parts::ACTIVITY, Parts::EVENTS],
                    false,
                    out,
                );
                if self.backend.built_in {
                    self.transcribe(open, stale, out);
                }
            }
        }
        self.refresh(open);
    }

    fn analyze(&mut self, open: &OpenProject, parts: &[Parts], force: bool, out: &mut Outcome) {
        let Some(settings) = load_settings(open.doc.paths(), out) else {
            return;
        };
        let mut warnings = Vec::new();
        let before = self.waiting.len();
        let queued: usize = parts
            .iter()
            .map(|p| self.submit(open, &settings, *p, force, &mut warnings))
            .sum();
        let waiting = self.waiting.len() - before;
        let mut text = format!("Queued {queued} analysis jobs");
        if waiting > 0 {
            text.push_str(&format!(
                "; {waiting} start{} when the proxies are built",
                if waiting == 1 { "s" } else { "" }
            ));
        }
        out.toasts.push((text, false));
        for w in warnings.into_iter().take(MAX_WARNING_TOASTS) {
            out.toasts.push((w, false));
        }
    }

    /// Queues `parts` for every recording and returns how many jobs. A
    /// recording whose proxy for a single silence or activity part is still
    /// being built is left out and waits in `self.waiting` instead.
    fn submit(
        &mut self,
        open: &OpenProject,
        settings: &AnalysisSettings,
        parts: Parts,
        force: bool,
        warnings: &mut Vec<String>,
    ) -> usize {
        let mut project = Project::clone(open.doc.snapshot());
        if let Some(a) = single(parts) {
            let paths = open.doc.paths();
            project.assets.retain(|asset| {
                let key = &asset.cache_key;
                if proxy_ready(paths, key, a) || !proxy_building(&open.jobs, key, a) {
                    return true;
                }
                if !self
                    .waiting
                    .iter()
                    .any(|w| &w.key == key && w.analysis == a)
                {
                    self.waiting.push(Waiting {
                        key: key.clone(),
                        analysis: a,
                        force,
                    });
                }
                false
            });
        }
        rough::submit_parts(
            &open.jobs,
            open.doc.paths(),
            &open.db,
            &project,
            settings,
            parts,
            force,
            warnings,
        )
        .len()
    }

    /// Starts the waiting analyses whose proxy is now there, and drops (with
    /// a toast) those whose proxy build ended without one.
    fn start_waiting(&mut self, open: &OpenProject, out: &mut Outcome) {
        if self.waiting.is_empty() {
            return;
        }
        let paths = open.doc.paths();
        let project = open.doc.snapshot().clone();
        let mut ready = Vec::new();
        for w in std::mem::take(&mut self.waiting) {
            if proxy_ready(paths, &w.key, w.analysis) {
                ready.push(w);
            } else if proxy_building(&open.jobs, &w.key, w.analysis) {
                self.waiting.push(w);
            } else {
                out.toasts.push((
                    format!(
                        "{}: the proxy was not built, so {} did not run",
                        asset_name(&project, &w.key),
                        w.analysis.row_label().to_lowercase()
                    ),
                    true,
                ));
            }
        }
        if ready.is_empty() {
            return;
        }
        let Some(settings) = load_settings(paths, out) else {
            return;
        };
        let mut warnings = Vec::new();
        for w in ready {
            let mut one = Project::clone(&project);
            one.assets.retain(|a| a.cache_key == w.key);
            let jobs = rough::submit_parts(
                &open.jobs,
                paths,
                &open.db,
                &one,
                &settings,
                parts_of(w.analysis),
                w.force,
                &mut warnings,
            );
            if !jobs.is_empty() {
                out.toasts.push((
                    format!(
                        "{}: proxy ready, {} started",
                        asset_name(&project, &w.key),
                        w.analysis.row_label().to_lowercase()
                    ),
                    false,
                ));
            }
        }
        for w in warnings.into_iter().take(MAX_WARNING_TOASTS) {
            out.toasts.push((w, false));
        }
    }

    /// Queues a transcript job per recording with a mic track. With `force`
    /// the cached transcript is made again and replaces the old one.
    fn transcribe(&mut self, open: &OpenProject, force: bool, out: &mut Outcome) {
        if !self.backend.built_in {
            out.toasts.push((NO_TRANSCRIPTION.into(), true));
            return;
        }
        let project = open.doc.snapshot().clone();
        let with_mic: Vec<&Asset> = project
            .assets
            .iter()
            .filter(|a| transcribing::mic_stream(a).is_some())
            .collect();
        if with_mic.is_empty() {
            let text = if project.assets.is_empty() {
                "Add a recording first"
            } else {
                "No audio track is marked as the mic; see Track roles"
            };
            out.toasts.push((text.into(), false));
            return;
        }
        let busy: Vec<String> = open
            .jobs
            .statuses()
            .into_iter()
            .filter(|s| s.kind == JobKind::Transcript && !s.state.is_finished())
            .map(|s| s.asset)
            .collect();
        let mut queued = 0;
        for a in with_mic {
            if busy.contains(&a.cache_key) {
                continue;
            }
            match (self.backend.submit)(&open.jobs, &open.db, open.doc.paths(), a, force) {
                Ok(Some(_)) => queued += 1,
                Ok(None) => {}
                Err(e) => out.toasts.push((format!("Transcript: {e}"), true)),
            }
        }
        if queued > 0 {
            out.toasts.push((
                format!(
                    "Transcribing {queued} recording{}",
                    if queued == 1 { "" } else { "s" }
                ),
                false,
            ));
        }
    }

    // ----- drawing -----

    /// Opens the Track roles window with the roles as they are now.
    fn open_roles(&mut self) {
        self.roles_open = true;
        self.roles = RolesWindow {
            remember: true,
            ..RolesWindow::default()
        };
    }

    /// Runs the window's change as the user: one undo step.
    fn apply_roles(&mut self, open: &mut OpenProject, change: RolesChange, out: &mut Outcome) {
        match open.doc.edit(change.command) {
            Ok(_) => {
                out.toasts.push(("Track roles changed".into(), false));
                if change.remember {
                    let project = open.doc.snapshot().clone();
                    out.remember.extend(
                        change
                            .assets
                            .iter()
                            .filter_map(|id| project.asset(*id).cloned()),
                    );
                }
                self.roles_open = false;
                self.refresh(open);
            }
            Err(e) => out
                .toasts
                .push((format!("Cannot change the track roles: {e}"), true)),
        }
    }

    fn dialogs(
        &mut self,
        ctx: &egui::Context,
        project: &Project,
        db: &CacheDb,
    ) -> Option<RolesChange> {
        let mut change = None;
        if self.confirm {
            let mut answer = None;
            egui::Modal::new(egui::Id::NULL.with("retranscribe")).show(ctx, |ui| {
                ui.set_width(380.0);
                ui.label(
                    RichText::new("Re-transcribe?")
                        .text_style(theme::heading_style())
                        .color(theme::TEXT),
                );
                ui.add_space(theme::SP_8);
                ui.label(
                    "The transcript is made again with the model from the analysis \
                     settings and replaces the current one.",
                );
                ui.add_space(theme::SP_12);
                ui.horizontal(|ui| {
                    if widgets::button(ui, "Re-transcribe").clicked() {
                        answer = Some(true);
                    }
                    if widgets::button(ui, "Cancel").clicked() {
                        answer = Some(false);
                    }
                });
            });
            if let Some(yes) = answer {
                self.confirm = false;
                if yes {
                    self.requests.push(Request::ConfirmedRetranscribe);
                    ctx.request_repaint();
                }
            }
        }
        if self.roles_open {
            let mut open = true;
            let mut close = false;
            let window = &mut self.roles;
            egui::Window::new("Track roles")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    let (c, closed) = window.ui(ui, project, db);
                    change = c;
                    close = closed;
                });
            self.roles_open = open && !close;
        }
        change
    }

    /// The Analysis tab: the analysis rows, then the jobs list (both used
    /// to be at the bottom of the Media tab).
    pub fn panel(&mut self, ui: &mut Ui, project: Option<&Project>, jobs: Option<&JobQueue>) {
        self.rows_ui(ui, project);
        ui.add_space(theme::SP_16);
        widgets::section_header(ui, "Jobs");
        ui.add_space(theme::SP_4);
        match (project, jobs) {
            (Some(project), Some(jobs)) => {
                super::jobs_panel::list(ui, project, jobs, None, super::jobs_panel::Mode::Panel);
            }
            _ => {
                ui.label(RichText::new("No jobs running").color(theme::TEXT_MUTED));
            }
        }
    }

    /// The Analysis tab's rows: state and Run / Re-run per
    /// analysis, then "Run all analysis" and the settings.
    pub fn rows_ui(&mut self, ui: &mut Ui, project: Option<&Project>) {
        let muted = |t: &str| RichText::new(t).color(theme::TEXT_MUTED);
        let enabled = self.view.enabled;
        let mut ask = None;
        egui::Grid::new("analysis_rows")
            .num_columns(3)
            .spacing([theme::SP_8, theme::SP_4])
            .show(ui, |ui| {
                for a in Analysis::ALL {
                    let state = self
                        .view
                        .state(a)
                        .cloned()
                        .unwrap_or(RunState::Unavailable("open an episode".into()));
                    ui.label(a.row_label());
                    let label = ui.label(RichText::new(state.text()).color(state.color()));
                    if let RunState::Failed(m) = &state {
                        label.on_hover_text(m);
                    }
                    let text = if state == RunState::Done {
                        "Re-run"
                    } else {
                        "Run"
                    };
                    let on = enabled && state.can_run();
                    if ui
                        .add_enabled_ui(on, |ui| widgets::button(ui, text))
                        .inner
                        .clicked()
                    {
                        ask = Some(Request::Run(a));
                    }
                    ui.end_row();
                }
            });
        if let Some(p) = project {
            match mic_note(p) {
                MicNote::None => {}
                MicNote::Mic(t) => {
                    ui.label(muted(&t).small());
                    if ui.link("Change track roles\u{2026}").clicked() {
                        self.open_roles();
                    }
                }
                MicNote::Missing => {
                    ui.label(muted("No audio track is marked as the mic").small());
                    if ui.link("Change track roles\u{2026}").clicked() {
                        self.open_roles();
                    }
                }
            }
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled_ui(enabled, |ui| widgets::button(ui, "Run all analysis"))
                .inner
                .clicked()
            {
                ask = Some(Request::RunAll);
            }
            if ui
                .add_enabled_ui(enabled, |ui| widgets::button(ui, "Settings\u{2026}"))
                .inner
                .clicked()
            {
                ask = Some(Request::Settings);
            }
        });
        if let Some(r) = ask {
            self.requests.push(r);
        }
    }
}

/// What the Track roles window asks for.
struct RolesChange {
    command: EditCommand,
    /// The recordings that change.
    assets: Vec<AssetId>,
    remember: bool,
}

impl RolesWindow {
    /// The window body. Returns the change when Apply was clicked, and
    /// whether the window should close.
    fn ui(&mut self, ui: &mut Ui, project: &Project, db: &CacheDb) -> (Option<RolesChange>, bool) {
        ui.set_min_width(460.0);
        ui.label(
            "Say what each audio track is. Transcription and dead-air detection use the \
             track marked Mic. Clips stay where they are.",
        );
        ui.add_space(theme::SP_8);
        for a in &project.assets {
            if !self.draft.iter().any(|(id, _)| *id == a.id) {
                let roles = a.audio.iter().map(|s| s.role).collect();
                self.draft.push((a.id, roles));
            }
            let Some((_, roles)) = self.draft.iter_mut().find(|(id, _)| *id == a.id) else {
                continue;
            };
            roles.resize(a.audio.len(), AudioRole::Unused);
            let name = a.path.file_name().map_or_else(
                || a.path.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            );
            ui.label(RichText::new(name).strong());
            egui::Grid::new(("roles_grid", a.id.0))
                .num_columns(3)
                .spacing([theme::SP_12, theme::SP_4])
                .show(ui, |ui| {
                    for (s, role) in a.audio.iter().zip(roles.iter_mut()) {
                        ui.label(format!(
                            "Track {}: {}",
                            s.index + 1,
                            s.title.as_deref().unwrap_or("untitled")
                        ));
                        egui::ComboBox::from_id_salt(("track_role", a.id.0, s.index))
                            .selected_text(role_label(*role))
                            .show_ui(ui, |ui| {
                                for (r, label) in ROLE_CHOICES {
                                    ui.selectable_value(role, r, label);
                                }
                            });
                        let key = (a.id, s.index);
                        let meter = match self.meters.iter().find(|(k, _)| *k == key) {
                            Some((_, m)) => *m,
                            None => {
                                let m = Meter::of(db, a, s.index);
                                self.meters.push((key, m));
                                m
                            }
                        };
                        meter_ui(ui, meter);
                        ui.end_row();
                    }
                });
            ui.add_space(theme::SP_6);
        }
        ui.checkbox(&mut self.remember, "Remember for recordings like this");
        ui.add_space(theme::SP_8);
        let mut commands = Vec::new();
        let mut assets = Vec::new();
        for a in &project.assets {
            let Some((_, roles)) = self.draft.iter().find(|(id, _)| *id == a.id) else {
                continue;
            };
            let changed: Vec<(u32, AudioRole)> = a
                .audio
                .iter()
                .zip(roles)
                .filter(|(s, r)| s.role != **r)
                .map(|(s, r)| (s.index, *r))
                .collect();
            if !changed.is_empty() {
                assets.push(a.id);
                commands.push(EditCommand::SetAssetRoles {
                    asset: a.id,
                    roles: changed,
                });
            }
        }
        let (mut out, mut close) = (None, false);
        ui.horizontal(|ui| {
            let apply = ui
                .add_enabled_ui(!commands.is_empty(), |ui| {
                    widgets::primary_button(ui, "Apply roles", theme::BUTTON_H_PRIMARY)
                })
                .inner;
            if apply.clicked() {
                let command = match commands.len() {
                    1 => commands.remove(0),
                    _ => EditCommand::Batch { commands },
                };
                out = Some(RolesChange {
                    command,
                    assets,
                    remember: self.remember,
                });
            }
            if widgets::button(ui, "Close").clicked() {
                close = true;
            }
        });
        (out, close)
    }
}

/// A small level bar and its text ("silent", "peak -12 dB").
fn meter_ui(ui: &mut Ui, meter: Meter) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(64.0, 8.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 2.0, theme::SURFACE_3);
        let mut bar = rect;
        bar.set_width(rect.width() * meter.fill());
        ui.painter().rect_filled(bar, 2.0, theme::WAVE_MIC);
        ui.label(RichText::new(meter.text()).small().color(theme::TEXT_MUTED));
    });
}

#[cfg(test)]
pub(super) mod fake {
    //! A stand-in for Whisper: a job that "transcribes" in a moment, so the
    //! UI flow can be driven without a model.

    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use vodsmith_media::cache::Artifact;
    use vodsmith_media::jobs::{AssetKey, Job, JobCtx, JobError, Resource};
    use vodsmith_media::transcript::{Segment, Transcript, Word, transcript_params_hash};

    /// How many fake transcriptions ran; the word says which one.
    pub static RUNS: AtomicUsize = AtomicUsize::new(0);

    pub struct FakeTranscribe {
        key: String,
        /// The stream it \"transcribes\" (the mic when it was queued).
        stream: u32,
        db: CacheDb,
    }

    impl Job for FakeTranscribe {
        fn kind(&self) -> JobKind {
            JobKind::Transcript
        }
        fn asset(&self) -> AssetKey {
            self.key.clone()
        }
        fn resource(&self) -> Resource {
            Resource::Cpu
        }
        fn artifact(&self) -> Option<(ArtifactKind, String)> {
            Some((
                ArtifactKind::Transcript,
                transcript_params_hash(vodsmith_media::models::DEFAULT_MODEL, "en"),
            ))
        }
        fn run(&mut self, ctx: &JobCtx) -> Result<(), JobError> {
            ctx.progress(0.5, "fake whisper");
            let n = RUNS.fetch_add(1, Ordering::SeqCst) + 1;
            let words = ["hello", &format!("run{n}")]
                .iter()
                .enumerate()
                .map(|(i, t)| Word {
                    start: i as i64 * 500_000_000,
                    end: i as i64 * 500_000_000 + 400_000_000,
                    text: (*t).to_string(),
                    prob: 0.9,
                })
                .collect::<Vec<_>>();
            let t = Transcript {
                model: vodsmith_media::models::DEFAULT_MODEL.into(),
                language: "en".into(),
                segments: vec![Segment {
                    start: 0,
                    end: 900_000_000,
                    text: format!("hello run{n}"),
                    words,
                }],
            };
            self.db
                .put_artifact(&Artifact::ready(
                    &self.key,
                    ArtifactKind::Transcript,
                    &transcript_params_hash(vodsmith_media::models::DEFAULT_MODEL, "en"),
                    None,
                    Some(roles::stamp_mic(
                        t.to_json().map_err(|e| JobError::Failed(e.to_string()))?,
                        self.stream,
                    )),
                ))
                .map_err(|e| JobError::Failed(e.to_string()))
        }
    }

    pub fn submit(
        jobs: &JobQueue,
        db: &CacheDb,
        _: &ProjectPaths,
        asset: &Asset,
        force: bool,
    ) -> Result<Option<JobId>, String> {
        if transcribing::mic_stream(asset).is_none() {
            return Ok(None);
        }
        let job = FakeTranscribe {
            key: asset.cache_key.clone(),
            stream: transcribing::mic_stream(asset).unwrap_or(0),
            db: db.clone(),
        };
        Ok(Some(if force {
            jobs.submit_forced(job)
        } else {
            jobs.submit(job)
        }))
    }

    impl AnalysisUi {
        /// Transcription works, with the fake job.
        pub fn use_fake_transcriber(&mut self) {
            self.backend = Backend {
                built_in: true,
                submit,
            };
            self.last = None;
        }

        /// Transcription is not built in, whatever the features say.
        pub fn use_no_transcriber(&mut self) {
            self.backend.built_in = false;
            self.last = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::project_with_assets;

    #[test]
    fn states_read_plainly() {
        assert_eq!(RunState::Done.text(), "done");
        assert_eq!(RunState::Running(0.42).text(), "running 42%");
        assert_eq!(RunState::Failed("boom".into()).text(), "failed");
        assert!(RunState::NotRun.can_run() && RunState::Done.can_run());
        assert!(!RunState::Queued.can_run());
        assert!(!RunState::Unavailable(NO_TRANSCRIPTION.into()).can_run());
    }

    #[test]
    fn the_mic_note_names_the_track_or_says_none() {
        let mut p = project_with_assets();
        p.assets.truncate(1);
        assert!(matches!(mic_note(&p), MicNote::Mic(t) if t.contains("track 1")));
        for a in &mut p.assets {
            for s in &mut a.audio {
                s.role = AudioRole::Game;
            }
        }
        assert_eq!(mic_note(&p), MicNote::Missing);
        p.assets.clear();
        assert_eq!(mic_note(&p), MicNote::None);
    }
}
