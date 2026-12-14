//! Logs tab and the game event data behind the timeline lane.
//!
//! Attaching a log is an `AttachLog` edit; an `EventsJob` per asset parses it
//! into the analysis cache (events in log time). This module reads those
//! cached events, maps them with `map_events` (log time + offset - anchor =
//! source time) and then onto the timeline through the clips of the asset.
//! Changing the offset only re-runs the mapping, never the parser.

use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use egui::{RichText, Ui};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Asset, AssetId, Clip, LogAttachment, LogId, Project};
use vodsmith_core::time::Ns;
use vodsmith_media::cache::ArtifactKind;
use vodsmith_media::jobs::{JobId, JobState};
use vodsmith_media::logevents::{
    Anchor, AnchorSource, CachedEvents, EventsJob, anchor_for_asset, events_params_hash, map_events,
};

use super::session::OpenProject;
use super::timeline::{EventKey, EventSet, TlEvent};
use super::{theme, widgets};

/// Whether this build can attach a log: the only parsers so far are the
/// EverQuest ones behind the `eq-logs` feature. Without it the tab still shows
/// attached logs and their events, but offers no import.
const CAN_ATTACH: bool = cfg!(feature = "eq-logs");

const POLL: Duration = Duration::from_millis(400);
const NS_PER_SEC: i64 = 1_000_000_000;
const NUDGES: [(&str, i64); 4] = [
    ("-1 s", -NS_PER_SEC),
    ("-100 ms", -NS_PER_SEC / 10),
    ("+100 ms", NS_PER_SEC / 10),
    ("+1 s", NS_PER_SEC),
];

enum Status {
    /// Waiting for the events job; the job id when we submitted one.
    Pending(Option<JobId>),
    Ready(CachedEvents),
    Failed(String),
}

/// One (log, asset) pair: the anchor, the cache key and what was loaded.
struct Entry {
    anchor: Option<Anchor>,
    hash: Option<String>,
    status: Status,
}

enum Request {
    Pick,
    Attach(PathBuf),
    SetOffset(LogId, Ns),
    Detach(LogId),
}

/// What `update` wants the app to do.
#[derive(Default)]
pub struct Outcome {
    /// `(text, is_error)`
    pub toasts: Vec<(String, bool)>,
    pub edited: bool,
    /// New timeline events; `None` when nothing changed.
    pub events: Option<Arc<EventSet>>,
}

pub struct LogsState {
    tx: Sender<PathBuf>,
    rx: Receiver<PathBuf>,
    ctx: egui::Context,
    picking: bool,
    entries: HashMap<(LogId, AssetId), Entry>,
    built_for: Option<u64>,
    /// Entries belong to this project directory.
    project_dir: Option<PathBuf>,
    dirty: bool,
    last_poll: Option<Instant>,
    requests: Vec<Request>,
    /// `VODSMITH_DEV_ATTACH_LOG=<path>`: attach this log once, to every asset.
    dev_attach: Option<PathBuf>,
    // Copies for the panel, refreshed by `update`.
    playhead: Ns,
    selected: Option<EventKey>,
    events: Arc<EventSet>,
}

impl LogsState {
    pub fn new(ctx: &egui::Context) -> Self {
        let (tx, rx) = mpsc::channel();
        LogsState {
            tx,
            rx,
            ctx: ctx.clone(),
            picking: false,
            entries: HashMap::new(),
            built_for: None,
            project_dir: None,
            dirty: false,
            last_poll: None,
            requests: Vec::new(),
            dev_attach: super::dev_var("VODSMITH_DEV_ATTACH_LOG").map(PathBuf::from),
            playhead: Ns::ZERO,
            selected: None,
            events: Arc::default(),
        }
    }

    /// Per-frame work: picked files, queued requests (edits), cache loading
    /// and rebuilding the timeline events.
    pub fn update(
        &mut self,
        open: Option<&mut OpenProject>,
        playhead: Ns,
        selected: Option<EventKey>,
    ) -> Outcome {
        let mut out = Outcome::default();
        self.playhead = playhead;
        self.selected = selected;
        let Some(open) = open else {
            while self.rx.try_recv().is_ok() {}
            self.requests.clear();
            self.picking = false;
            self.project_dir = None;
            if !self.entries.is_empty() || !self.events.is_empty() {
                self.entries.clear();
                self.built_for = None;
                self.events = Arc::default();
                out.events = Some(self.events.clone());
            }
            return out;
        };
        if self.project_dir.as_deref() != Some(open.doc.dir()) {
            self.project_dir = Some(open.doc.dir().to_path_buf());
            self.entries.clear();
            self.built_for = None;
        }
        while let Ok(p) = self.rx.try_recv() {
            self.picking = false;
            // An empty path is a cancelled dialog.
            if !p.as_os_str().is_empty() {
                self.requests.push(Request::Attach(p));
            }
        }
        if CAN_ATTACH
            && !open.doc.snapshot().assets.is_empty()
            && let Some(p) = self.dev_attach.take()
        {
            self.requests.push(Request::Attach(p));
        }
        for r in std::mem::take(&mut self.requests) {
            self.run(open, r, &mut out);
        }

        let project = open.doc.snapshot().clone();
        self.sync_entries(open, &project);
        self.poll_pending(open);
        if self.built_for != Some(project.revision) || self.dirty {
            self.built_for = Some(project.revision);
            self.dirty = false;
            let set = Arc::new(self.build(&project));
            if *set != *self.events {
                self.events = set.clone();
                out.events = Some(set);
            }
        }
        if self
            .entries
            .values()
            .any(|e| matches!(e.status, Status::Pending(_)))
        {
            self.ctx.request_repaint_after(POLL);
        }
        out
    }

    fn run(&mut self, open: &mut OpenProject, r: Request, out: &mut Outcome) {
        match r {
            Request::Pick => self.pick(),
            Request::Attach(path) => {
                let Some(parser_id) = parser_for(&path) else {
                    out.toasts.push((
                        "This build cannot read game logs (built without eq-logs)".into(),
                        true,
                    ));
                    return;
                };
                let project = open.doc.snapshot();
                // Recordings with video first; audio only projects take all.
                let mut ids: Vec<AssetId> = project
                    .assets
                    .iter()
                    .filter(|a| a.video.is_some())
                    .map(|a| a.id)
                    .collect();
                if ids.is_empty() {
                    ids = project.assets.iter().map(|a| a.id).collect();
                }
                let cmd = EditCommand::AttachLog {
                    character: character_from_filename(&path),
                    path: path.clone(),
                    parser_id: parser_id.into(),
                    offset: Ns::ZERO,
                    applies_to: ids,
                };
                self.edit(
                    open,
                    cmd,
                    &format!("Cannot attach {}", file_name(&path)),
                    out,
                );
            }
            Request::SetOffset(id, offset) => {
                self.edit(
                    open,
                    EditCommand::SetLogOffset { id, offset },
                    "Cannot change the offset",
                    out,
                );
            }
            Request::Detach(id) => {
                self.edit(open, EditCommand::DetachLog { id }, "Cannot detach", out);
            }
        }
    }

    fn edit(&mut self, open: &mut OpenProject, cmd: EditCommand, err: &str, out: &mut Outcome) {
        match open.edit(cmd) {
            Ok(_) => out.edited = true,
            Err(e) => out.toasts.push((format!("{err}: {e}"), true)),
        }
    }

    fn pick(&mut self) {
        if self.picking {
            return;
        }
        self.picking = true;
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            if let Some(p) = rfd::FileDialog::new()
                .set_title("Attach a game log")
                .add_filter("Game log", &["txt", "log"])
                .pick_file()
            {
                let _ = tx.send(p);
            } else {
                // Cancelled: an empty path clears the busy flag.
                let _ = tx.send(PathBuf::new());
            }
            ctx.request_repaint();
        });
    }

    /// Creates entries for new (log, asset) pairs, drops stale ones, and
    /// submits an events job when the cache has nothing yet.
    fn sync_entries(&mut self, open: &OpenProject, project: &Project) {
        let live: Vec<(LogId, AssetId)> = project
            .logs
            .iter()
            .flat_map(|l| l.applies_to.iter().map(|a| (l.id, *a)))
            .collect();
        let before = self.entries.len();
        self.entries.retain(|k, _| live.contains(k));
        if self.entries.len() != before {
            self.dirty = true;
        }
        for log in &project.logs {
            for aid in &log.applies_to {
                let Some(asset) = project.asset(*aid) else {
                    continue;
                };
                if self.entries.contains_key(&(log.id, *aid)) {
                    continue;
                }
                let entry = new_entry(open, log, asset);
                self.entries.insert((log.id, *aid), entry);
                self.dirty = true;
            }
        }
    }

    /// Loads finished jobs' artifacts; marks failed jobs.
    fn poll_pending(&mut self, open: &OpenProject) {
        if self.last_poll.is_some_and(|t| t.elapsed() < POLL) {
            return;
        }
        self.last_poll = Some(Instant::now());
        let project = open.doc.snapshot();
        let statuses = open.jobs.statuses();
        for ((lid, aid), e) in &mut self.entries {
            let Status::Pending(job) = &e.status else {
                continue;
            };
            let (Some(hash), Some(asset)) = (e.hash.as_deref(), project.asset(*aid)) else {
                continue;
            };
            if let Some(c) = load_cached(open, asset, hash) {
                e.status = Status::Ready(c);
                self.dirty = true;
                continue;
            }
            let state = job.and_then(|j| statuses.iter().find(|s| s.id == j));
            match state.map(|s| &s.state) {
                Some(JobState::Failed(m)) => {
                    e.status = Status::Failed(m.clone());
                    self.dirty = true;
                }
                Some(JobState::Cancelled) => {
                    e.status = Status::Failed("cancelled".into());
                    self.dirty = true;
                }
                _ => {}
            }
            let _ = lid;
        }
    }

    /// Maps every ready (log, asset) pair onto the timeline.
    fn build(&self, project: &Project) -> EventSet {
        let mut list = Vec::new();
        for log in &project.logs {
            for aid in &log.applies_to {
                let (
                    Some(asset),
                    Some(Entry {
                        status: Status::Ready(c),
                        ..
                    }),
                ) = (project.asset(*aid), self.entries.get(&(log.id, *aid)))
                else {
                    continue;
                };
                let clips = anchor_clips(project, *aid);
                for m in map_events(c, log.offset_ns, asset.duration) {
                    let key = EventKey(log.id, hash_of(&(&m.raw, &m.label)));
                    for clip in &clips {
                        if let Some((start, end)) = to_timeline(clip, m.start, m.end) {
                            list.push(TlEvent {
                                key,
                                kind: m.kind.clone(),
                                start,
                                end,
                                label: m.label.clone(),
                                raw: m.raw.clone(),
                                row: 0,
                            });
                        }
                    }
                }
            }
        }
        EventSet::new(list)
    }

    // ----- drawing -----

    /// Contents of the Logs tab.
    pub fn panel(&mut self, ui: &mut Ui, project: Option<&Project>) {
        let Some(project) = project else {
            ui.label(RichText::new("Open a project to attach a game log").color(theme::TEXT_MUTED));
            return;
        };
        if CAN_ATTACH {
            ui.horizontal(|ui| {
                let add = ui.add_enabled_ui(!project.assets.is_empty() && !self.picking, |ui| {
                    widgets::button(ui, "Attach log…")
                });
                if add.inner.clicked() {
                    self.requests.push(Request::Pick);
                }
                if self.picking {
                    ui.spinner();
                }
            });
            ui.add_space(theme::SP_8);
        }
        if project.logs.is_empty() {
            let msg = if !CAN_ATTACH {
                "No game log attached. This build has no game log import (EverQuest logs need the eq-logs build feature)."
            } else if project.assets.is_empty() {
                "Add a recording first, then attach its game log."
            } else {
                "No game log attached. Attach an EverQuest log (eqlog_Name_server.txt) to see fights, loot, deaths and level-ups on the timeline."
            };
            ui.label(RichText::new(msg).color(theme::TEXT_MUTED));
            return;
        }
        egui::ScrollArea::vertical()
            .id_salt("logs")
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for log in &project.logs {
                    self.log_card(ui, project, log);
                    ui.add_space(theme::SP_12);
                }
            });
    }

    fn log_card(&mut self, ui: &mut Ui, project: &Project, log: &LogAttachment) {
        widgets::section_header(ui, "Log");
        ui.label(RichText::new(file_name(&log.path)).color(theme::TEXT))
            .on_hover_text(log.path.display().to_string());
        ui.label(
            RichText::new(format!(
                "Parser: {}   Character: {}",
                log.parser_id,
                log.character.as_deref().unwrap_or("unknown")
            ))
            .color(theme::TEXT_MUTED)
            .size(theme::LABEL_PX),
        );
        ui.add_space(theme::SP_4);
        for aid in &log.applies_to {
            let Some(asset) = project.asset(*aid) else {
                continue;
            };
            ui.label(RichText::new(file_name(&asset.path)).color(theme::TEXT));
            let line = match self.entries.get(&(log.id, *aid)) {
                None => "waiting".to_string(),
                Some(e) => {
                    let anchor = match e.anchor {
                        Some(a) => format!(
                            "starts {} ({})",
                            format_local(a.local_secs),
                            source_word(a.source)
                        ),
                        None => "no recording start time".into(),
                    };
                    let state = match &e.status {
                        Status::Pending(_) => "parsing…".to_string(),
                        Status::Ready(c) => {
                            let n = map_events(c, log.offset_ns, asset.duration).len();
                            format!("{n} events in the recording")
                        }
                        Status::Failed(m) => format!("failed: {m}"),
                    };
                    format!("{anchor}\n{state}")
                }
            };
            ui.label(
                RichText::new(line)
                    .color(theme::TEXT_MUTED)
                    .size(theme::LABEL_PX),
            );
            ui.add_space(theme::SP_4);
        }

        ui.add_space(theme::SP_4);
        widgets::section_header(ui, "Offset");
        ui.label(widgets::mono_text(format_offset(log.offset_ns)).color(theme::TEXT));
        ui.label(
            RichText::new("Added to log time to correct clock skew; moves every event.")
                .color(theme::TEXT_MUTED)
                .size(theme::LABEL_PX),
        );
        ui.horizontal_wrapped(|ui| {
            for (label, d) in NUDGES {
                if widgets::button(ui, label).clicked() {
                    self.requests
                        .push(Request::SetOffset(log.id, Ns(log.offset_ns.0 + d)));
                }
            }
            let reset =
                ui.add_enabled_ui(log.offset_ns != Ns::ZERO, |ui| widgets::button(ui, "Reset"));
            if reset.inner.clicked() {
                self.requests.push(Request::SetOffset(log.id, Ns::ZERO));
            }
        });

        ui.add_space(theme::SP_8);
        widgets::section_header(ui, "Align");
        let selected = self
            .selected
            .filter(|k| k.0 == log.id)
            .and_then(|k| self.events.get(k));
        match selected {
            Some(e) => {
                let delta = Ns(self.playhead.0 - e.start.0);
                ui.label(
                    RichText::new(format!(
                        "Selected: {} {}",
                        super::timeline::events::kind_word(&e.kind),
                        e.label
                    ))
                    .color(theme::TEXT),
                );
                ui.label(
                    RichText::new(
                        "Scrub the preview to the moment it really happened, then align.",
                    )
                    .color(theme::TEXT_MUTED)
                    .size(theme::LABEL_PX),
                );
                let go = ui.add_enabled_ui(delta != Ns::ZERO, |ui| {
                    widgets::primary_button(
                        ui,
                        &format!("Align here ({})", format_offset(delta)),
                        theme::BUTTON_H,
                    )
                });
                if go.inner.clicked() {
                    self.requests
                        .push(Request::SetOffset(log.id, Ns(log.offset_ns.0 + delta.0)));
                }
            }
            None => {
                ui.label(
                    RichText::new(
                        "Click an event in the Game log lane (or use Prev / Next event), then scrub to when it really happened.",
                    )
                    .color(theme::TEXT_MUTED)
                    .size(theme::LABEL_PX),
                );
            }
        }
        ui.add_space(theme::SP_8);
        if widgets::button(ui, "Detach log").clicked() {
            self.requests.push(Request::Detach(log.id));
        }
    }
}

// ------------------------------------------------------------------ helpers

fn new_entry(open: &OpenProject, log: &LogAttachment, asset: &Asset) -> Entry {
    let Some(anchor) = anchor_for_asset(asset) else {
        return Entry {
            anchor: None,
            hash: None,
            status: Status::Failed("cannot tell when the recording started".into()),
        };
    };
    let hash = match events_params_hash(&log.parser_id, &log.path, anchor) {
        Ok(h) => h,
        Err(e) => {
            return Entry {
                anchor: Some(anchor),
                hash: None,
                status: Status::Failed(e.to_string()),
            };
        }
    };
    if let Some(c) = load_cached(open, asset, &hash) {
        return Entry {
            anchor: Some(anchor),
            hash: Some(hash),
            status: Status::Ready(c),
        };
    }
    let job = open.jobs.submit(EventsJob::new(
        open.db.clone(),
        &asset.cache_key,
        &log.path,
        &log.parser_id,
        anchor,
        asset.duration,
    ));
    Entry {
        anchor: Some(anchor),
        hash: Some(hash),
        status: Status::Pending(Some(job)),
    }
}

fn load_cached(open: &OpenProject, asset: &Asset, hash: &str) -> Option<CachedEvents> {
    let a = open
        .db
        .get_artifact(&asset.cache_key, ArtifactKind::Events, hash)
        .ok()??;
    serde_json::from_slice(&a.data?).ok()
}

/// The clips that carry an asset's events onto the timeline: its video clips,
/// else the clips of its first audio stream (so an event shows once).
fn anchor_clips(project: &Project, asset: AssetId) -> Vec<Clip> {
    let of: Vec<&Clip> = project.clips.iter().filter(|c| c.asset == asset).collect();
    let video: Vec<Clip> = of
        .iter()
        .filter(|c| c.stream_index.is_none())
        .map(|c| (*c).clone())
        .collect();
    if !video.is_empty() {
        return video;
    }
    let first = of.iter().filter_map(|c| c.stream_index).min();
    of.into_iter()
        .filter(|c| c.stream_index == first)
        .cloned()
        .collect()
}

/// Source range of an event to timeline times on `clip`; `None` when the clip
/// does not show it.
fn to_timeline(clip: &Clip, start: Ns, end: Option<Ns>) -> Option<(Ns, Option<Ns>)> {
    let (lo, hi) = (clip.source_in, clip.source_end());
    let at = |s: Ns| clip.source_to_timeline(s.max(lo).min(hi));
    match end {
        Some(e) if e > start => {
            if e < lo || start > hi {
                return None;
            }
            Some((at(start), Some(at(e))))
        }
        _ => (start >= lo && start < hi).then(|| (at(start), None)),
    }
}

fn hash_of<T: Hash>(v: &T) -> u64 {
    let mut h = DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// The parser id for a log this build can attach, `None` when it has no
/// parser for it.
fn parser_for(path: &Path) -> Option<&'static str> {
    #[cfg(feature = "eq-logs")]
    return Some(vodsmith_media::eqlogs::detect_parser_id(path));
    #[cfg(not(feature = "eq-logs"))]
    {
        let _ = path;
        None
    }
}

/// `eqlog_Name_server.txt` -> `Name`.
pub fn character_from_filename(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let rest = stem.strip_prefix("eqlog_")?;
    let name = rest.split('_').next()?;
    (!name.is_empty()).then(|| name.to_string())
}

fn source_word(s: AnchorSource) -> &'static str {
    match s {
        AnchorSource::ObsFilename => "from the file name",
        AnchorSource::CreationTime => "from the creation time",
        AnchorSource::MtimeMinusDuration => "from the file's modified time",
    }
}

/// `+1.250 s` / `-0.100 s`.
fn format_offset(ns: Ns) -> String {
    let sign = if ns.0 < 0 { '-' } else { '+' };
    format!("{sign}{:.3} s", ns.0.abs() as f64 / NS_PER_SEC as f64)
}

/// Local wall-clock seconds (pseudo-epoch) as `YYYY-MM-DD HH:MM:SS`.
fn format_local(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::{GAME, V1, clip, secs};

    #[test]
    fn local_time_formats() {
        assert_eq!(format_local(0), "1970-01-01 00:00:00");
        assert_eq!(format_local(1_792_703_643), "2026-10-22 21:14:03");
    }

    #[test]
    fn offsets_format_signed() {
        assert_eq!(format_offset(Ns(1_250_000_000)), "+1.250 s");
        assert_eq!(format_offset(Ns(-100_000_000)), "-0.100 s");
        assert_eq!(format_offset(Ns::ZERO), "+0.000 s");
    }

    #[test]
    fn source_times_map_through_the_clip() {
        // The clip plays source 10 s..15 s at timeline 100 s.
        let mut c = clip(1, V1, secs(100), secs(5));
        c.asset = GAME;
        c.source_in = secs(10);
        assert_eq!(to_timeline(&c, secs(12), None), Some((secs(102), None)));
        assert_eq!(to_timeline(&c, secs(9), None), None);
        assert_eq!(to_timeline(&c, secs(15), None), None);
        // A span is clamped to the clip.
        assert_eq!(
            to_timeline(&c, secs(8), Some(secs(12))),
            Some((secs(100), Some(secs(102))))
        );
        assert_eq!(to_timeline(&c, secs(16), Some(secs(20))), None);
    }
}
