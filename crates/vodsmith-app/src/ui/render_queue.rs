//! The render queue in the editor.
//!
//! Entries come from the Export dialog's **Add to queue** (and the
//! library). Nothing renders until **Render all** (or **Render** on one
//! entry). Then the editor renders them one at a time, in order, in the
//! background, from each entry's snapshot: whatever project is open, or none.
//! An export started from the dialog goes first; the queue waits for it.
//!
//! While it renders the editor holds the queue's runner lock, so `vodsmith
//! queue run` cannot render it at the same time. Before each entry the media
//! is checked again; an entry that cannot render is marked failed and the
//! queue goes on. Each finished entry gets an export's toast and
//! notification; the end of the queue gets one notification with the tally.
//!
//! The UI thread never touches the queue's files. Reading the queue (and
//! which projects changed since they were queued) and every change to it
//! run in order on one worker ([`Io`]), whose answers the next frames pick
//! up; a change waits there, not here, while `vodsmith queue` holds the
//! queue's lock. Starting an entry (claiming it, its snapshot, checking its
//! media, building the pipeline, writing its captions) and finishing one
//! (chapters, description, the series' records, its end in the queue) touch
//! the disk and can take seconds on a sleeping drive, so both run on
//! workers too ([`Pending`]), with the steps `vodsmith queue run` takes
//! ([`render_queue::Step`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use egui::{Context, Id, RichText, vec2};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::lock::LockGuard;
use vodsmith_core::model::Project;
use vodsmith_engine::RenderStage;

use super::export::BarState;
use super::{theme, widgets};
use crate::export;
use crate::export_steps::{Begun, Finished};
use crate::render_queue::{self, Ended, Entry, Queue, QueuedRequest, State, Step};
use vodsmith_media::render_status::{self, ActiveRender};

/// How often the queue file is reread (the CLI can add entries).
const RELOAD: Duration = Duration::from_secs(2);

struct Running {
    id: String,
    label: String,
    project_dir: PathBuf,
    begun: Begun,
    thumbs: Option<JoinHandle<Result<usize, String>>>,
}

/// Why an entry did not start.
enum NotStarted {
    /// It is gone or no longer waiting (changed elsewhere): nothing to say.
    Gone,
    /// It cannot render; it is marked failed.
    Failed(String),
    /// The queue could not be read or changed: the run stops.
    Queue(String),
}

/// An entry starting or finishing on a worker.
enum Pending {
    Starting {
        id: String,
        label: String,
        rx: Receiver<Result<(Step, Begun), NotStarted>>,
        /// Cancel or Stop came while it started: cancel it once it runs.
        cancelled: bool,
    },
    Finishing {
        id: String,
        label: String,
        /// The start's warnings (already shown).
        warned: usize,
        /// The render's end, why the thumbnails failed if they did, and
        /// what the queue made of it.
        rx: Receiver<Done>,
    },
}

struct Done {
    finished: Finished,
    thumbs: Option<String>,
    ended: Result<Ended, String>,
    project_dir: PathBuf,
}

impl Pending {
    fn label(&self) -> &str {
        match self {
            Pending::Starting { label, .. } | Pending::Finishing { label, .. } => label,
        }
    }

    fn word(&self) -> &'static str {
        match self {
            Pending::Starting { .. } => "starting",
            Pending::Finishing { .. } => "finishing",
        }
    }
}

type Change = Box<dyn FnOnce(&mut Queue) -> anyhow::Result<()> + Send>;

/// A job for the queue's worker: an optional change, then a reread.
struct Job {
    seq: u64,
    change: Option<Change>,
    /// Also which projects changed since queued (the window is open).
    changes: bool,
}

/// The queue as the worker read it after job `seq`.
struct Reply {
    seq: u64,
    /// Why the change failed.
    error: Option<String>,
    loaded: Option<Loaded>,
}

struct Loaded {
    queue: Queue,
    /// Revisions on disk newer than an entry's snapshot (`id`, revision).
    changed: Option<Vec<(String, u64)>>,
    elsewhere: Vec<ActiveRender>,
    /// The YouTube channel each entry that uploads when done goes to
    /// (`id`, channel name), when there are several channels.
    channels: Vec<(String, String)>,
}

/// The YouTube channel of each entry of `queue` that uploads when done
/// (`id`, its name): only when there are several channels to tell apart.
fn upload_channels(queue: &Queue) -> Vec<(String, String)> {
    let Some(config) = vodsmith_media::library::config_dir() else {
        return Vec::new();
    };
    let reg = vodsmith_api::youtube::channels::Registry::load(&config);
    if reg.channels.len() < 2 {
        return Vec::new();
    }
    queue
        .entries
        .iter()
        .filter(|e| e.upload && matches!(e.state, State::Waiting | State::Rendering))
        .map(|e| {
            let id = vodsmith_api::youtube::project_channel(&e.project_dir);
            let name = match id.as_deref().map_or(reg.default_channel(), |i| reg.get(i)) {
                Some(c) => c.title.clone().unwrap_or_else(|| c.id.clone()),
                None => format!("{} (not connected)", id.unwrap_or_default()),
            };
            (e.id.clone(), name)
        })
        .collect()
}

/// The queue's worker: one thread that reads and changes the queue's files
/// in the order asked; it ends with this.
struct Io {
    dir: PathBuf,
    tx: Sender<Job>,
    rx: Receiver<Reply>,
    /// The last job sent and the last one answered.
    sent: u64,
    answered: u64,
    /// The newest reread asked for.
    reload: Option<u64>,
}

impl Io {
    fn start(dir: PathBuf) -> Io {
        let (tx, jobs) = channel::<Job>();
        let (replies, rx) = channel();
        let worker_dir = dir.clone();
        std::thread::Builder::new()
            .name("render-queue-io".into())
            .spawn(move || {
                let mut revisions = render_queue::RevisionCache::default();
                for job in jobs {
                    let error = job.change.and_then(|change| {
                        Queue::load(&worker_dir)
                            .and_then(|mut q| change(&mut q))
                            .err()
                            .map(|e| format!("{e:#}"))
                    });
                    let loaded = match Queue::load(&worker_dir) {
                        Ok(queue) => {
                            let changed = job.changes.then(|| {
                                queue
                                    .entries
                                    .iter()
                                    .filter(|e| !matches!(e.state, State::Rendering))
                                    .filter_map(|e| {
                                        revisions.changed_since(e).map(|r| (e.id.clone(), r))
                                    })
                                    .collect()
                            });
                            let me = std::process::id();
                            let elsewhere =
                                render_status::read_with_pid_in(&worker_dir.join("active"))
                                    .into_iter()
                                    .filter(|(pid, r)| {
                                        *pid != me && r.kind == "queue" && r.entry.is_some()
                                    })
                                    .map(|(_, r)| r)
                                    .collect();
                            Some(Loaded {
                                channels: upload_channels(&queue),
                                queue,
                                changed,
                                elsewhere,
                            })
                        }
                        Err(e) => {
                            tracing::warn!("render queue: {e:#}");
                            None
                        }
                    };
                    let reply = Reply {
                        seq: job.seq,
                        error,
                        loaded,
                    };
                    if replies.send(reply).is_err() {
                        break;
                    }
                }
            })
            .expect("spawn the render queue worker");
        Io {
            dir,
            tx,
            rx,
            sent: 0,
            answered: 0,
            reload: None,
        }
    }

    fn send(&mut self, change: Option<Change>, changes: bool) -> u64 {
        self.sent += 1;
        let job = Job {
            seq: self.sent,
            change,
            changes,
        };
        if self.tx.send(job).is_err() {
            tracing::warn!("the render queue worker is gone");
        }
        if self.reload.is_none_or(|r| r < self.sent) {
            self.reload = Some(self.sent);
        }
        self.sent
    }

    fn busy(&self) -> bool {
        self.answered < self.sent
    }
}

#[derive(Default)]
pub struct QueueUi {
    /// Where the queue lives; the config directory unless a test sets it.
    dir: Option<PathBuf>,
    io: Option<Io>,
    /// The queue as last read (by the worker).
    queue: Option<Queue>,
    /// When the last reread was asked for.
    loaded: Option<Instant>,
    /// Revisions on disk newer than an entry's snapshot (`id`, revision).
    changed: Vec<(String, u64)>,
    window: bool,
    running: Option<Running>,
    pending: Option<Pending>,
    /// Render all is on.
    active: bool,
    /// Render all stops after the current entry.
    paused: bool,
    /// Render just this one.
    only: Option<String>,
    /// A run picks its next entry from a reread no older than this job
    /// (one asked for after the last entry started or ended).
    fresh_after: Option<u64>,
    /// "Clear finished automatically" as last read from the settings;
    /// read when the window first shows.
    auto_clear: Option<bool>,
    lock: Option<LockGuard>,
    /// This run's tally: done, failed.
    tally: (usize, usize),
    /// The entry whose render settings are being edited.
    editing: Option<EditForm>,
    /// Queue entries another process (`vodsmith queue run`) is rendering,
    /// from its status file; reread with the queue.
    elsewhere: Vec<ActiveRender>,
    /// The YouTube channel of the entries that upload when done (`id`,
    /// name), when there are several channels; reread with the queue.
    upload_channels: Vec<(String, String)>,
    /// What the worker said went wrong, for the next frame's toasts.
    errors: Vec<String>,
    /// The test's own queue folder ([`QueueUi::use_temp_dir_for_test`]).
    #[cfg(test)]
    temp: Option<tempfile::TempDir>,
}

/// What the app should show.
#[derive(Default)]
pub struct QueueOut {
    pub toasts: Vec<(String, bool)>,
    /// Rendered entries that upload when done: their project folder and
    /// label, for the YouTube worker.
    pub uploads: Vec<(PathBuf, String)>,
}

impl QueueUi {
    #[cfg(test)]
    pub fn use_dir_for_test(&mut self, dir: PathBuf) {
        self.dir = Some(dir);
        self.queue = None;
        self.io = None;
        self.loaded = None;
    }

    /// A fresh queue folder that lives as long as this; returns it.
    #[cfg(test)]
    pub fn use_temp_dir_for_test(&mut self) -> PathBuf {
        let t = tempfile::tempdir().expect("temp dir");
        let dir = t.path().join("render-queue");
        self.temp = Some(t);
        self.use_dir_for_test(dir.clone());
        dir
    }

    fn dir(&self) -> Option<PathBuf> {
        self.dir.clone().or_else(render_queue::default_dir)
    }

    /// The worker for the queue's folder.
    fn io(&mut self) -> Option<&mut Io> {
        let dir = self.dir()?;
        if self.io.as_ref().is_none_or(|io| io.dir != dir) {
            self.io = Some(Io::start(dir));
        }
        self.io.as_mut()
    }

    /// Takes the worker's answers: the newest queue, and why changes
    /// failed.
    fn poll_io(&mut self) {
        let Some(io) = self.io.as_mut() else { return };
        let mut newest = None;
        loop {
            match io.rx.try_recv() {
                Ok(reply) => {
                    io.answered = reply.seq;
                    if let Some(e) = reply.error {
                        self.errors.push(e);
                    }
                    if reply.loaded.is_some() {
                        newest = Some((reply.seq, reply.loaded));
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.io = None;
                    break;
                }
            }
        }
        if let Some((seq, Some(l))) = newest {
            self.apply(seq, l);
        }
    }

    fn apply(&mut self, seq: u64, l: Loaded) {
        self.queue = Some(l.queue);
        if let Some(changed) = l.changed {
            self.changed = changed;
        }
        self.elsewhere = l.elsewhere;
        self.upload_channels = l.channels;
        if self.fresh_after.is_some_and(|f| seq >= f) {
            self.fresh_after = None;
        }
    }

    /// The queue as last read; a reread is asked for every [`RELOAD`].
    fn queue(&mut self) -> Option<&Queue> {
        self.poll_io();
        let stale = self.loaded.is_none_or(|t| t.elapsed() >= RELOAD);
        if stale {
            let changes = self.window;
            if let Some(io) = self.io()
                && !io.busy()
            {
                io.send(None, changes);
                self.loaded = Some(Instant::now());
            }
        }
        self.queue.as_ref()
    }

    /// Changes the queue on the worker, then rereads it.
    fn change(&mut self, change: impl FnOnce(&mut Queue) -> anyhow::Result<()> + Send + 'static) {
        let changes = self.window;
        match self.io() {
            Some(io) => {
                io.send(Some(Box::new(change)), changes);
            }
            None => self
                .errors
                .push("cannot find the config directory for the render queue".into()),
        }
    }

    /// Asks for a reread that the next run step waits for.
    fn want_fresh(&mut self) {
        let changes = self.window;
        if let Some(io) = self.io() {
            let seq = io.send(None, changes);
            self.fresh_after = Some(seq);
        }
    }

    /// Waits for the worker to answer everything asked so far (tests,
    /// quitting).
    fn flush(&mut self) {
        while self.io.as_ref().is_some_and(Io::busy) {
            let Some(io) = self.io.as_mut() else { break };
            match io.rx.recv_timeout(Duration::from_secs(30)) {
                Ok(reply) => {
                    io.answered = reply.seq;
                    if let Some(e) = reply.error {
                        self.errors.push(e);
                    }
                    if let Some(l) = reply.loaded {
                        self.apply(reply.seq, l);
                    }
                }
                Err(_) => {
                    tracing::warn!("the render queue worker did not answer");
                    self.io = None;
                }
            }
        }
    }

    pub fn open_window(&mut self) {
        self.window = true;
        self.loaded = None;
    }

    #[cfg(test)]
    pub fn close_window_for_test(&mut self) {
        self.window = false;
    }

    #[cfg(test)]
    pub fn window_open(&self) -> bool {
        self.window
    }

    /// The queue as saved, once the worker has done everything asked.
    #[cfg(test)]
    pub fn entries_for_test(&mut self) -> Vec<Entry> {
        self.flush_for_test();
        self.dir()
            .and_then(|d| Queue::load(&d).ok())
            .map(|q| q.entries)
            .unwrap_or_default()
    }

    /// Rereads the queue now and waits for it (and for every change
    /// asked before).
    #[cfg(test)]
    pub fn flush_for_test(&mut self) {
        self.loaded = None;
        self.queue();
        self.flush();
    }

    /// Queues `project` (open in `paths`) with `request`, on the worker;
    /// a failure shows as a toast.
    pub fn add(
        &mut self,
        project: &Project,
        project_dir: &Path,
        label: String,
        request: QueuedRequest,
    ) -> Result<(), String> {
        if self.dir().is_none() {
            return Err("cannot find the config directory for the render queue".into());
        }
        let (project, project_dir) = (project.clone(), project_dir.to_path_buf());
        self.change(move |q| {
            q.add(&project, &project_dir, label, request)?;
            Ok(())
        });
        Ok(())
    }

    pub fn is_rendering(&self) -> bool {
        self.running.is_some() || self.pending.is_some()
    }

    /// Render all, asked for by the agent: the window opens and
    /// shows the run. Refused while a render runs (here or in `vodsmith
    /// queue run`) or with nothing waiting; the answer says how many wait.
    /// Reads the queue file itself (the agent may just have added to it).
    pub fn render_all(&mut self) -> Result<usize, String> {
        if self.is_rendering() || (self.active && !self.paused) {
            return Err("the render queue is already rendering".into());
        }
        let Some(dir) = self.dir() else {
            return Err("cannot read the render queue".into());
        };
        let q = Queue::load(&dir).map_err(|e| format!("cannot read the render queue: {e:#}"))?;
        let waiting = q
            .entries
            .iter()
            .filter(|e| matches!(e.state, State::Waiting))
            .count();
        self.elsewhere = render_status::read_with_pid_in(&dir.join("active"))
            .into_iter()
            .filter(|(pid, r)| *pid != std::process::id() && r.kind == "queue" && r.entry.is_some())
            .map(|(_, r)| r)
            .collect();
        self.queue = Some(q);
        if !self.elsewhere.is_empty() {
            return Err("`vodsmith queue run` is rendering the queue".into());
        }
        if waiting == 0 {
            return Err("nothing is waiting in the render queue".into());
        }
        self.active = true;
        self.paused = false;
        self.open_window();
        Ok(waiting)
    }

    /// The top bar's chip: the current render's progress (here or in
    /// `vodsmith queue run`), else how many wait.
    pub fn chip(&mut self) -> Option<String> {
        if let Some(r) = &self.running {
            let p = r.begun.job.progress();
            return Some(format!("Queue: {} {:.0} %", r.label, p.fraction() * 100.0));
        }
        if let Some(p) = &self.pending {
            return Some(format!("Queue: {} {}", p.label(), p.word()));
        }
        // Asks for a reread of the queue and what other processes render.
        self.queue()?;
        if let Some(r) = self.elsewhere.first() {
            return Some(format!("Queue: {} {:.0} %", r.label, r.fraction * 100.0));
        }
        let waiting = self
            .queue
            .as_ref()?
            .entries
            .iter()
            .filter(|e| e.state == State::Waiting)
            .count();
        (waiting > 0).then(|| format!("Render queue: {waiting} waiting"))
    }

    /// The renders waiting or running, `(label, state)`, for the Tasks
    /// window.
    pub fn active(&mut self) -> Vec<(String, String)> {
        self.queue();
        let running = self
            .running
            .as_ref()
            .map(|r| {
                let p = r.begun.job.progress();
                (
                    r.label.clone(),
                    format!("rendering {:.0} %", p.fraction() * 100.0),
                )
            })
            .into_iter()
            .chain(
                self.pending
                    .as_ref()
                    .map(|p| (p.label().to_string(), p.word().to_string())),
            )
            .chain(self.elsewhere.iter().map(|r| {
                (
                    r.label.clone(),
                    format!("rendering {:.0} % (vodsmith queue run)", r.fraction * 100.0),
                )
            }))
            .collect::<Vec<_>>();
        let waiting = self
            .queue
            .as_ref()
            .map(|q| {
                q.entries
                    .iter()
                    .filter(|e| e.state == State::Waiting)
                    .map(|e| (e.label.clone(), "waiting".to_string()))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        running.into_iter().chain(waiting).collect()
    }

    /// The entry rendering, for the agent's `render_status`.
    pub fn status(&self) -> Option<vodsmith_media::render_status::ActiveRender> {
        let r = self.running.as_ref()?;
        Some(r.begun.status("queue", Some(r.id.clone()), r.label.clone()))
    }

    pub fn bar(&self) -> Option<BarState> {
        let r = self.running.as_ref()?;
        let p = r.begun.job.progress();
        Some(BarState {
            fraction: p.fraction() as f32,
            label: format!("Render queue: {} {:.0}%", r.label, p.fraction() * 100.0),
        })
    }

    /// Quitting: the running render stops and goes back to waiting; the rest
    /// stays queued for next time. Waits for the worker's changes.
    pub fn stop(&mut self) {
        match self.pending.take() {
            Some(Pending::Starting { id, rx, .. }) => {
                // It cancels itself once it has started.
                std::thread::spawn(move || {
                    if let Ok(Ok((_, b))) = rx.recv() {
                        b.job.cancel();
                        let _ = b.finish();
                    }
                });
                self.change(move |q| q.set_state(&id, State::Waiting));
            }
            Some(p @ Pending::Finishing { .. }) => {
                // Nearly done: let its records be written.
                self.pending = Some(p);
                let mut out = QueueOut::default();
                while self.pending.is_some() {
                    self.poll_pending(&mut out);
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
            None => {}
        }
        if let Some(r) = self.running.take() {
            r.begun.job.cancel();
            let id = r.id.clone();
            drop(r);
            self.change(move |q| q.set_state(&id, State::Waiting));
        }
        self.flush();
        self.active = false;
        self.only = None;
        self.lock = None;
    }

    /// Becomes the runner (once per run).
    fn ensure_lock(&mut self, out: &mut QueueOut) -> bool {
        if self.lock.is_some() {
            return true;
        }
        let Some(dir) = self.dir() else { return false };
        // Taking it never waits: it is held or not.
        match Queue::at(&dir).take_runner_lock() {
            Ok(l) => {
                // A render a crashed runner left half done starts over.
                self.change(|q| q.reset_interrupted().map(|_| ()));
                self.want_fresh();
                self.lock = Some(l);
                self.tally = (0, 0);
                true
            }
            Err(e) => {
                out.toasts.push((format!("{e:#}"), true));
                false
            }
        }
    }

    /// Per frame: the window, a finished render, the next one.
    pub fn update(
        &mut self,
        ctx: &Context,
        open: Option<(&Arc<Project>, &ProjectPaths)>,
        export_busy: bool,
    ) -> QueueOut {
        let mut out = QueueOut::default();
        self.poll_io();
        self.collect(&mut out);
        if self.window {
            self.show_window(ctx, open, &mut out);
            self.edit_window(ctx);
        }
        self.start_next(export_busy, &mut out);
        for e in std::mem::take(&mut self.errors) {
            out.toasts.push((format!("Render queue: {e}"), true));
        }
        if self.io.as_ref().is_some_and(Io::busy) {
            ctx.request_repaint_after(Duration::from_millis(30));
        } else if self.running.is_some() || self.pending.is_some() || self.window {
            ctx.request_repaint_after(Duration::from_millis(250));
        } else if !self.elsewhere.is_empty() {
            ctx.request_repaint_after(RELOAD);
        }
        out
    }

    fn collect(&mut self, out: &mut QueueOut) {
        self.poll_pending(out);
        let finished = self
            .running
            .as_ref()
            .is_some_and(|r| r.begun.job.is_finished());
        let Some(dir) = self.dir().filter(|_| finished) else {
            return;
        };
        // Its chapters, description, records and its end in the queue are
        // written on a worker.
        let r = self.running.take().expect("checked above");
        let warned = r.begun.warnings.len();
        let (tx, rx) = channel();
        let (begun, thumbs, id, project_dir) = (r.begun, r.thumbs, r.id.clone(), r.project_dir);
        std::thread::spawn(move || {
            let finished = begun.finish();
            let thumbs = thumbs.and_then(|h| match h.join() {
                Ok(r) => r.err(),
                Err(_) => Some("the thumbnails stopped".into()),
            });
            let ended = Queue::load(&dir)
                .and_then(|mut q| render_queue::end_step(&mut q, &id, State::of(&finished.result)))
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Done {
                finished,
                thumbs,
                ended,
                project_dir,
            });
        });
        self.pending = Some(Pending::Finishing {
            id: r.id,
            label: r.label,
            warned,
            rx,
        });
    }

    /// A start or finish that ended on its worker.
    fn poll_pending(&mut self, out: &mut QueueOut) {
        match self.pending.take() {
            Some(Pending::Starting {
                id,
                label,
                rx,
                cancelled,
            }) => match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    self.pending = Some(Pending::Starting {
                        id,
                        label,
                        rx,
                        cancelled,
                    });
                }
                Ok(Ok((step, begun))) => {
                    // Its thumbnails start beside the render.
                    let thumbs = if cancelled { None } else { step.thumbnails() };
                    self.started(id, label, step.entry.project_dir, begun, cancelled, thumbs);
                }
                Ok(Err(NotStarted::Gone)) => self.want_fresh(),
                Ok(Err(NotStarted::Failed(reason))) => {
                    self.tally.1 += 1;
                    out.toasts.push((format!("{label}: {reason}"), true));
                    self.want_fresh();
                }
                Ok(Err(NotStarted::Queue(e))) => {
                    out.toasts.push((format!("Render queue: {e}"), true));
                    self.active = false;
                    self.want_fresh();
                }
                Err(TryRecvError::Disconnected) => {
                    self.tally.1 += 1;
                    let reason = "the render did not start".to_string();
                    out.toasts.push((format!("{label}: {reason}"), true));
                    self.change(move |q| q.set_state(&id, State::Failed { reason }));
                    self.want_fresh();
                }
            },
            Some(Pending::Finishing {
                id,
                label,
                warned,
                rx,
            }) => match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    self.pending = Some(Pending::Finishing {
                        id,
                        label,
                        warned,
                        rx,
                    });
                }
                Ok(done) => {
                    self.finished(&label, warned, done, out);
                    self.want_fresh();
                }
                Err(TryRecvError::Disconnected) => {
                    out.toasts
                        .push((format!("{label}: finishing the render failed"), true));
                    self.want_fresh();
                }
            },
            None => {}
        }
    }

    fn finished(&mut self, label: &str, warned: usize, done: Done, out: &mut QueueOut) {
        let f = &done.finished;
        for w in &f.warnings[warned.min(f.warnings.len())..] {
            out.toasts.push((format!("{label}: {w}"), true));
        }
        f.notify();
        let state = State::of(&f.result);
        match state {
            State::Done { .. } => self.tally.0 += 1,
            State::Failed { .. } => self.tally.1 += 1,
            _ => {}
        }
        let error = matches!(state, State::Failed { .. });
        out.toasts
            .push((format!("{label}: {}", f.summary()), error));
        if let Some(e) = done.thumbs {
            out.toasts
                .push((format!("{label}: thumbnails failed: {e}"), true));
        }
        match done.ended {
            Ok(ended) => {
                if ended.upload {
                    out.uploads.push((done.project_dir, label.to_string()));
                }
            }
            Err(e) => out.toasts.push((format!("Render queue: {e}"), true)),
        }
    }

    fn start_next(&mut self, export_busy: bool, out: &mut QueueOut) {
        if self.running.is_some() || self.pending.is_some() || export_busy {
            return;
        }
        let next = match self.only.take() {
            Some(id) => Some(id),
            None if self.active && !self.paused => {
                // Only from a reread that saw the last entry's end.
                if self.fresh_after.is_some() || self.queue.is_none() {
                    if self.fresh_after.is_none() {
                        self.want_fresh();
                    }
                    return;
                }
                self.queue
                    .as_ref()
                    .and_then(|q| q.next_waiting().map(|e| e.id.clone()))
            }
            None => None,
        };
        let Some(id) = next else {
            if self.active || self.lock.is_some() {
                self.finish_run(out);
            }
            return;
        };
        if !self.ensure_lock(out) {
            self.active = false;
            return;
        }
        self.start(&id);
    }

    /// The queue is done (or paused): the tally, and the lock goes.
    fn finish_run(&mut self, out: &mut QueueOut) {
        let (done, failed) = std::mem::take(&mut self.tally);
        if self.active && !self.paused && done + failed > 0 {
            let text = match failed {
                0 => format!("Render queue done: {done} rendered"),
                n => format!("Render queue done: {done} rendered, {n} failed"),
            };
            export::notify("Render queue done", &text);
            out.toasts.push((text, failed > 0));
        }
        self.active = false;
        self.paused = false;
        self.lock = None;
    }

    /// Starts entry `id` on a worker: claims it (if it still waits), loads
    /// its snapshot, checks its media and builds the pipeline.
    fn start(&mut self, id: &str) {
        let Some(dir) = self.dir() else { return };
        let label = self
            .queue
            .as_ref()
            .and_then(|q| q.get(id))
            .map_or_else(|| id.to_string(), |e| e.label.clone());
        let (tx, rx) = channel();
        let claim = id.to_string();
        std::thread::spawn(move || {
            let r = Queue::load(&dir)
                .and_then(|mut q| Ok((q.claim(&claim)?, q)))
                .map_err(|e| NotStarted::Queue(format!("{e:#}")))
                .and_then(|(entry, mut q)| match entry {
                    Some(e) => Step::begin(&mut q, e).map_err(NotStarted::Failed),
                    None => Err(NotStarted::Gone),
                });
            let _ = tx.send(r);
        });
        self.pending = Some(Pending::Starting {
            id: id.to_string(),
            label,
            rx,
            cancelled: false,
        });
    }

    /// The render of entry `id` is running.
    fn started(
        &mut self,
        id: String,
        label: String,
        project_dir: PathBuf,
        begun: Begun,
        cancelled: bool,
        thumbs: Option<JoinHandle<Result<usize, String>>>,
    ) {
        if cancelled {
            begun.job.cancel();
        }
        self.running = Some(Running {
            id,
            label,
            project_dir,
            begun,
            thumbs,
        });
        self.want_fresh();
    }

    fn show_window(
        &mut self,
        ctx: &Context,
        open: Option<(&Arc<Project>, &ProjectPaths)>,
        out: &mut QueueOut,
    ) {
        let entries = self.queue().map(|q| q.entries.clone()).unwrap_or_default();
        // This editor's render, then those of `vodsmith queue run`.
        let progress: Vec<(String, String)> = self
            .running
            .as_ref()
            .map(|r| {
                let p = r.begun.job.progress();
                let text = format!("{} {:.0} %", stage_text(p.stage), p.fraction() * 100.0);
                (r.id.clone(), text)
            })
            .into_iter()
            .chain(self.pending.as_ref().map(|p| {
                let id = match p {
                    Pending::Starting { id, .. } | Pending::Finishing { id, .. } => id.clone(),
                };
                (id, p.word().to_string())
            }))
            .chain(self.elsewhere.iter().filter_map(|r| {
                let stage = match r.stage.as_str() {
                    s @ ("waiting for the GPU encoder" | "writing AAC") => s,
                    _ => "rendering",
                };
                let text = format!("{stage} {:.0} % (vodsmith queue run)", r.fraction * 100.0);
                Some((r.entry.clone()?, text))
            }))
            .collect();
        let mut window = true;
        let mut act: Option<(String, Act)> = None;
        let mut all = false;
        let mut pause = false;
        let mut clear = false;
        let mut upload_all: Option<bool> = None;
        egui::Window::new("Render queue")
            .id(Id::NULL.with("vodsmith_render_queue"))
            .open(&mut window)
            .collapsible(false)
            .default_width(640.0)
            .anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let waiting = entries.iter().any(|e| e.state == State::Waiting);
                    if self.active && !self.paused {
                        pause = widgets::button(ui, "Pause").clicked();
                    } else {
                        all = ui
                            .add_enabled_ui(waiting, |ui| {
                                widgets::primary_button(ui, "Render all", theme::BUTTON_H)
                            })
                            .inner
                            .clicked();
                    }
                    let finished = entries
                        .iter()
                        .any(|e| matches!(e.state, State::Done { .. }));
                    clear = ui
                        .add_enabled_ui(finished, |ui| widgets::button(ui, "Clear finished"))
                        .inner
                        .clicked();
                    // Every entry still to render uploads when done (or
                    // none does, once all do).
                    let to_render: Vec<&Entry> = entries
                        .iter()
                        .filter(|e| matches!(e.state, State::Waiting | State::Rendering))
                        .collect();
                    if !to_render.is_empty() {
                        if to_render.iter().all(|e| e.upload) {
                            if widgets::button(ui, "Upload none")
                                .on_hover_text("Turn off Upload when done on every entry")
                                .clicked()
                            {
                                upload_all = Some(false);
                            }
                        } else if widgets::button(ui, "Upload all when done")
                            .on_hover_text(
                                "Tick Upload when done on every entry still to render: each \
                                 goes up private with its thumbnail and metadata as soon as it \
                                 has rendered (and waits for the quota reset if today's is used up).",
                            )
                            .clicked()
                        {
                            upload_all = Some(true);
                        }
                    }
                    if self.paused && self.is_rendering() {
                        ui.label(RichText::new("Pausing after this one").color(theme::TEXT_MUTED));
                    }
                });
                let mut auto = *self
                    .auto_clear
                    .get_or_insert_with(vodsmith_media::library::queue_auto_clear);
                if ui
                    .checkbox(&mut auto, "Clear finished automatically")
                    .on_hover_text(
                        "A render that finishes well leaves the queue; failed and skipped \
                         ones stay. The editor and `vodsmith queue run` both follow it.",
                    )
                    .changed()
                {
                    self.auto_clear = Some(auto);
                    if let Err(e) = vodsmith_media::library::set_queue_auto_clear(auto) {
                        out.toasts
                            .push((format!("Cannot save the setting: {e}"), true));
                    }
                }
                ui.add_space(theme::SP_8);
                if entries.is_empty() {
                    ui.label(
                        RichText::new("Nothing queued. Use Add to queue in the Export dialog.")
                            .color(theme::TEXT_MUTED),
                    );
                }
                egui::ScrollArea::vertical()
                    .max_height(420.0)
                    .show(ui, |ui| {
                        for (i, e) in entries.iter().enumerate() {
                            let changed = self
                                .changed
                                .iter()
                                .find(|(id, _)| *id == e.id)
                                .map(|(_, r)| *r);
                            let p = progress
                                .iter()
                                .find(|(id, ..)| *id == e.id)
                                .map(|(_, text)| text.as_str());
                            let to = self
                                .upload_channels
                                .iter()
                                .find(|(id, _)| *id == e.id)
                                .map(|(_, name)| name.as_str());
                            // Each row takes a dragged row (its handle):
                            // the dropped one moves to this place.
                            let (r, dropped) = ui
                                .dnd_drop_zone::<String, _>(egui::Frame::NONE, |ui| {
                                    row(ui, e, i, entries.len(), changed, p, to, self.is_rendering())
                                });
                            if let Some(a) = r.inner {
                                act = Some((e.id.clone(), a));
                            }
                            if let Some(from) = dropped
                                && *from != e.id
                            {
                                act = Some(((*from).clone(), Act::MoveTo(i)));
                            }
                            ui.separator();
                        }
                    });
            });
        if !window {
            self.window = false;
        }
        if all {
            self.active = true;
            self.paused = false;
        }
        if pause {
            self.paused = true;
        }
        if clear {
            self.change(|q| q.clear_finished().map(|_| ()));
        } else if let Some(on) = upload_all {
            self.change(move |q| q.set_upload_all(on).map(|_| ()));
        }
        let Some((id, a)) = act else {
            return;
        };
        match a {
            Act::Render => self.only = Some(id),
            Act::Cancel => {
                if let Some(r) = self.running.as_ref().filter(|r| r.id == id) {
                    r.begun.job.cancel();
                }
                if let Some(Pending::Starting {
                    id: starting,
                    cancelled,
                    ..
                }) = self.pending.as_mut()
                    && *starting == id
                {
                    *cancelled = true;
                }
            }
            Act::Skip => self.change(move |q| q.set_state(&id, State::Cancelled)),
            Act::Upload(on) => self.change(move |q| q.set_upload(&id, on)),
            Act::Retry => self.change(move |q| q.set_state(&id, State::Waiting)),
            Act::Remove => self.change(move |q| q.remove(&id)),
            Act::Up => self.change(move |q| q.shift(&id, -1)),
            Act::Down => self.change(move |q| q.shift(&id, 1)),
            Act::Next => self.change(move |q| q.render_next(&id)),
            Act::MoveTo(to) => self.change(move |q| q.move_to(&id, to)),
            Act::Edit => {
                if let Some(e) = entries.iter().find(|e| e.id == id) {
                    self.editing = Some(EditForm::of(e));
                }
            }
            Act::Update => {
                // The open project (unsaved edits too) when it is this
                // entry's, else as saved; read on the worker.
                let open = open.map(|(p, paths)| (p.clone(), paths.root().to_path_buf()));
                self.change(move |q| {
                    let Some(e) = q.get(&id).cloned() else {
                        return Ok(());
                    };
                    let p = current_project(&e, open)?;
                    q.update_snapshot(&id, &p)
                });
            }
        }
    }
}

/// The render settings of one entry, as edited before it renders.
struct EditForm {
    id: String,
    label: String,
    request: QueuedRequest,
    presets: Vec<export::Preset>,
    preset: usize,
    folder: String,
    name: String,
    normalize: bool,
    lufs: f64,
    error: Option<String>,
}

impl EditForm {
    fn of(e: &Entry) -> EditForm {
        let mut presets = export::all_from_config();
        // The entry's own preset, even if it is no longer in the list.
        let preset = match presets.iter().position(|p| *p == e.request.preset) {
            Some(i) => i,
            None => {
                presets.insert(0, e.request.preset.clone());
                0
            }
        };
        let out = &e.request.out;
        let req = e.request.to_request();
        EditForm {
            id: e.id.clone(),
            label: e.label.clone(),
            request: e.request.clone(),
            presets,
            preset,
            folder: out
                .parent()
                .map(|d| d.display().to_string())
                .unwrap_or_default(),
            name: out
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            normalize: req.loudness.is_some(),
            lufs: req
                .loudness
                .map_or(render_queue::DEFAULT_LUFS, |l| l.target_lufs),
            error: None,
        }
    }

    /// The edited request; why it cannot be used.
    fn request(&self) -> Result<QueuedRequest, String> {
        let name = self.name.trim().trim_end_matches(".mp4");
        if name.is_empty() || name.contains('/') {
            return Err("give a file name (without a folder)".into());
        }
        let folder = self.folder.trim();
        if folder.is_empty() {
            return Err("give the folder it goes to".into());
        }
        let mut r = self.request.clone();
        r.preset = self.presets[self.preset].clone();
        r.out = Path::new(folder).join(format!("{name}.mp4"));
        r.lufs = self.normalize.then_some(self.lufs);
        r.lufs_chosen = true;
        Ok(r)
    }
}

impl QueueUi {
    /// "Edit…" on an entry: its file name, folder, preset, loudness,
    /// captions and thumbnails, saved into the queue.
    fn edit_window(&mut self, ctx: &Context) {
        let Some(f) = self.editing.as_mut() else {
            return;
        };
        let (mut save, mut close, mut open) = (false, false, true);
        egui::Window::new("Edit queued render")
            .id(Id::unique("queue_edit"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(RichText::new(&f.label).strong());
                ui.add_space(theme::SP_8);
                egui::Grid::new("queue_edit_grid")
                    .num_columns(2)
                    .spacing([theme::SP_12, theme::SP_8])
                    .show(ui, |ui| {
                        ui.label("File name");
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut f.name).desired_width(220.0));
                            ui.label(".mp4");
                        });
                        ui.end_row();
                        ui.label("Folder");
                        ui.add(egui::TextEdit::singleline(&mut f.folder).desired_width(260.0));
                        ui.end_row();
                        ui.label("Preset");
                        egui::ComboBox::from_id_salt("queue_edit_preset")
                            .selected_text(f.presets[f.preset].name.clone())
                            .show_ui(ui, |ui| {
                                for (i, p) in f.presets.iter().enumerate() {
                                    ui.selectable_value(&mut f.preset, i, &p.name);
                                }
                            });
                        ui.end_row();
                        ui.label("Loudness");
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut f.normalize, "Normalize to");
                            ui.add_enabled(
                                f.normalize,
                                egui::DragValue::new(&mut f.lufs)
                                    .range(-40.0..=-5.0)
                                    .speed(0.5)
                                    .suffix(" LUFS"),
                            );
                        });
                        ui.end_row();
                        ui.label("Also write");
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut f.request.captions, "Captions");
                            ui.checkbox(&mut f.request.thumbnails, "Thumbnail candidates");
                        });
                        ui.end_row();
                    });
                if let Some(e) = &f.error {
                    ui.label(RichText::new(e).color(theme::EV_DEATH));
                }
                ui.add_space(theme::SP_8);
                ui.horizontal(|ui| {
                    save = widgets::primary_button(ui, "Save", theme::BUTTON_H).clicked();
                    close = widgets::button(ui, "Cancel").clicked();
                });
            });
        if close || !open {
            self.editing = None;
            return;
        }
        if !save {
            return;
        }
        let request = match f.request() {
            Ok(r) => r,
            Err(e) => {
                f.error = Some(e);
                return;
            }
        };
        let id = f.id.clone();
        self.editing = None;
        // Saved on the worker; a refusal (it started rendering meanwhile)
        // shows as a toast.
        self.change(move |q| q.set_request(&id, request));
    }
}

/// The project as it is now: the open one (unsaved edits too) when it is
/// this entry's, else as saved.
fn current_project(e: &Entry, open: Option<(Arc<Project>, PathBuf)>) -> anyhow::Result<Project> {
    if let Some((p, root)) = open
        && same_dir(&root, &e.project_dir)
    {
        return Ok((*p).clone());
    }
    Ok(vodsmith_core::io::load(&ProjectPaths::new(&e.project_dir))?)
}

use vodsmith_core::io::same_dir;

#[derive(Clone, Copy)]
enum Act {
    Render,
    Cancel,
    Skip,
    Retry,
    Remove,
    Up,
    Down,
    /// Render it before the other waiting ones.
    Next,
    /// Dropped (dragged by its handle) onto the row at this place.
    MoveTo(usize),
    Update,
    /// Change its output, preset and options.
    Edit,
    /// "Upload when done" on or off.
    Upload(bool),
}

/// A render stage as the queue window says it.
fn stage_text(stage: RenderStage) -> &'static str {
    match stage {
        RenderStage::WaitingForGpu => "waiting for the GPU encoder",
        RenderStage::Remuxing => "writing AAC",
        _ => "rendering",
    }
}

/// One entry: what, where, its state (with the YouTube channel it goes to,
/// when there are several) and its buttons.
#[allow(clippy::too_many_arguments)]
fn row(
    ui: &mut egui::Ui,
    e: &Entry,
    i: usize,
    n: usize,
    changed: Option<u64>,
    progress: Option<&str>,
    channel: Option<&str>,
    busy: bool,
) -> Option<Act> {
    let mut act = None;
    ui.horizontal(|ui| {
        if e.state == State::Rendering {
            ui.add_space(18.0);
        } else {
            let handle = egui::Id::unique("queue_drag").with(&e.id);
            ui.dnd_drag_source(handle, e.id.clone(), |ui| {
                ui.label(RichText::new("\u{2191}\u{2193}").color(theme::TEXT_MUTED))
                    .on_hover_text("Drag to move it in the order");
            });
        }
        ui.vertical(|ui| {
            ui.label(RichText::new(&e.label).color(theme::TEXT).strong());
            ui.label(
                RichText::new(format!(
                    "{} \u{2192} {}",
                    e.request.preset.name,
                    e.request.out.display()
                ))
                .color(theme::TEXT_MUTED)
                .small(),
            );
            let (text, color) = match (&e.state, progress) {
                (State::Rendering, Some(text)) => (text.to_string(), theme::ACCENT),
                (State::Rendering, None) => ("rendering".into(), theme::ACCENT),
                (State::Waiting, _) => ("waiting".into(), theme::TEXT_MUTED),
                (State::Done { seconds }, _) => (
                    format!("done in {:.0} min", (seconds / 60.0).max(1.0)),
                    theme::TEXT_MUTED,
                ),
                (State::Failed { reason }, _) => (format!("failed: {reason}"), theme::EV_DEATH),
                (State::Cancelled, _) => ("cancelled".into(), theme::TEXT_MUTED),
            };
            ui.label(RichText::new(text).color(color).small());
            if matches!(e.state, State::Waiting | State::Rendering) {
                let mut on = e.upload;
                if ui
                    .checkbox(&mut on, "Upload when done")
                    .on_hover_text(
                        "Upload it to YouTube once it rendered: private, with its \
                         thumbnail, title, description and tags, and no publish time \
                         (schedule it in YouTube Studio).",
                    )
                    .changed()
                {
                    act = Some(Act::Upload(on));
                }
                if let Some(c) = channel.filter(|_| e.upload) {
                    ui.label(
                        RichText::new(format!("to the YouTube channel {c}"))
                            .color(theme::TEXT_MUTED)
                            .small(),
                    );
                }
            }
            if let Some(r) = changed {
                ui.label(
                    RichText::new(format!(
                        "changed since queued (revision {} \u{2192} {r})",
                        e.revision
                    ))
                    .color(theme::EV_LEVEL)
                    .small(),
                );
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let rendering = e.state == State::Rendering;
            if rendering {
                if widgets::button(ui, "Cancel").clicked() {
                    act = Some(Act::Cancel);
                }
                return;
            }
            if widgets::button(ui, "Remove").clicked() {
                act = Some(Act::Remove);
            }
            if widgets::button(ui, "Edit\u{2026}")
                .on_hover_text("Change its file name, folder, preset and options")
                .clicked()
            {
                act = Some(Act::Edit);
            }
            if ui
                .add_enabled(i + 1 < n, egui::Button::new("\u{2193}"))
                .on_hover_text("Move down: render later")
                .clicked()
            {
                act = Some(Act::Down);
            }
            if ui
                .add_enabled(i > 0, egui::Button::new("\u{2191}"))
                .on_hover_text("Move up: render sooner")
                .clicked()
            {
                act = Some(Act::Up);
            }
            if e.state == State::Waiting
                && ui
                    .add_enabled(i > 0, egui::Button::new("Next"))
                    .on_hover_text("Render this before the other waiting ones")
                    .clicked()
            {
                act = Some(Act::Next);
            }
            if changed.is_some() && widgets::button(ui, "Update").clicked() {
                act = Some(Act::Update);
            }
            match &e.state {
                State::Waiting => {
                    if widgets::button(ui, "Skip").clicked() {
                        act = Some(Act::Skip);
                    }
                    if ui.add_enabled(!busy, egui::Button::new("Render")).clicked() {
                        act = Some(Act::Render);
                    }
                }
                State::Failed { .. } | State::Cancelled
                    if widgets::button(ui, "Retry").clicked() =>
                {
                    act = Some(Act::Retry);
                }
                _ => {}
            }
        });
    });
    act
}
