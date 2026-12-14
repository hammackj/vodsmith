//! Preview player thread, ported from the engine spike (decision 0003).
//!
//! All GES objects live on one thread (GES asserts a timeline is only touched
//! from the thread that created it). The UI talks to it through [`Cmd`]s and
//! reads [`Event`]s and the latest frame from the [`EngineHandle`].
//!
//! The thread owns and iterates the global default `MainContext` (decision
//! 0003, bug 1); nothing else in the app may use GLib's default context.
//!
//! Seeks are coalesced: one is in flight at a time and the newest request
//! wins; the in-flight flag is cleared on AsyncDone or after 2 s.
//!
//! Edits: [`Cmd::Sync`] hands the player a new project snapshot; it is diffed
//! against the last synced one and applied to the live GES timeline.
//! A sync that arrives while a seek is in flight waits for the seek
//! to land: committing mid-seek is what makes GES reject the next seek. After
//! a commit the current position is seeked again so the frame refreshes. If a
//! sync cannot be applied incrementally, or fails, the pipeline is rebuilt at
//! the current position (correctness over speed). Commits never block without
//! a bound (see `GesTimeline::commit`), and a sync whose seek never lands is
//! applied by a rebuild, not committed onto the wedged pipeline.
//!
//! Reverse playback: GES does not support negative rates. A reverse seek
//! stalls the pipeline with `videorate: next_output_ts is invalid` (verified
//! on GStreamer/GES 1.28, see `tests/fixtures.rs::player_rates`). Negative
//! rates are therefore implemented as stepping: the pipeline stays paused and
//! the engine thread seeks to the frame a reverse clock says is due, using
//! the normal coalesced seek path. Reverse is silent, and its speed is
//! limited by seek cost (about 4 ms within a clip, about 55 ms across cuts).
//!
//! Teardown: `nlecomposition` (GES 1.28.8) has a race in
//! `_stop_task`, which clears `comp->task` while the composition's task
//! thread may be reading `comp->task->thread` in `_assert_proper_thread`, a
//! check every stack update runs. Setting the pipeline to NULL while a
//! composition is initialising, committing or seeking can therefore segfault
//! on the task thread. [`State::unload`] first lets the pipeline settle
//! (bounded): it waits out a pending state change (preroll, flushing seek)
//! and any composition stack update it can see on the bus, then goes to NULL.
//! This narrows the race to updates that start in the moment between that
//! check and the state change; only a GStreamer fix removes it.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ges::prelude::*;
use vodsmith_core::model::Project;
use vodsmith_core::time::{Ns, Range};

use crate::error::{EngineError, Result};
use crate::meter::Meter;
use crate::sinks::{self, FrameSlot, RepaintFn};
use crate::timeline::{self, GesTimeline, MediaResolver, Mode, SyncOutcome, SyncStats, clock, ns};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeekMode {
    /// `ACCURATE`: land exactly on the requested frame.
    Accurate,
    /// `KEY_UNIT | SNAP_NEAREST`, for scrubbing. Proxies are all-intra, so
    /// this is still frame-accurate there.
    Fast,
}

#[derive(Clone, Debug)]
pub enum AudioOutput {
    /// `audioconvert ! pulsesink`, optionally on a named device.
    Pulse { device: Option<String> },
    /// Clock-synced `fakesink`, for tests.
    Fake,
}

pub enum Cmd {
    Load {
        project: Arc<Project>,
        position: Ns,
    },
    /// The project changed: bring the timeline up to date incrementally.
    /// Newest wins if several arrive while a seek is in flight.
    Sync {
        project: Arc<Project>,
    },
    Play,
    Pause,
    Seek {
        to: Ns,
        mode: SeekMode,
    },
    /// Pause and move by `n` frames (negative = back).
    Step(i32),
    /// Playback rate; negative plays in reverse. 1.0 is normal speed.
    SetRate(f64),
    /// While playing, jump back to `start` on reaching `end`.
    SetLoop(Option<Range>),
    Shutdown,
    /// Test hook: wedges the engine thread for `Duration`, standing in for a
    /// deadlocked GES call. Not part of the supported API.
    #[doc(hidden)]
    DebugBlock(Duration),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayState {
    Playing,
    Paused,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The timeline is built and the frame at the requested position shown.
    Loaded,
    /// Timeline position; sent about every 33 ms while playing and when a
    /// seek completes.
    Position(Ns),
    StateChanged(PlayState),
    /// A [`Cmd::Sync`] was applied (the frame refreshes right after).
    Synced(SyncReport),
    Eos,
    Error(String),
}

/// How a [`Cmd::Sync`] was applied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SyncReport {
    /// Project revision now on the timeline.
    pub revision: u64,
    /// True if the pipeline was rebuilt instead of patched.
    pub rebuilt: bool,
    pub stats: SyncStats,
    /// Time spent diffing and committing (not including the re-seek).
    pub commit_ms: f64,
}

pub struct EngineConfig {
    /// Maps assets to proxy media (see [`timeline::proxy_resolver`]).
    pub resolver: MediaResolver,
    pub audio: AudioOutput,
    /// Called from a streaming thread whenever a new frame is stored.
    pub repaint: Option<Box<dyn Fn() + Send + Sync>>,
}

/// Cheap, `Send` handle to the engine thread. Dropping it shuts the thread
/// down: it sends `Shutdown` (the thread sets its pipeline to NULL on the way
/// out) and waits up to [`SHUTDOWN_TIMEOUT`]. A thread that does not exit in
/// time is wedged inside GStreamer; it is logged and detached (leaked) so
/// closing a project or quitting never hangs.
pub struct EngineHandle {
    tx: Sender<Cmd>,
    events: Receiver<Event>,
    frame: Arc<FrameSlot>,
    meter: Arc<Meter>,
    recoveries: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
    /// Signalled (by a drop guard) when the engine thread exits, however it
    /// exits. Lets `drop` wait with a time limit, which `JoinHandle` cannot.
    exited: Receiver<()>,
}

/// The start of the last frame of `project`'s timeline: where a seek "to the
/// end" goes. A seek to the end itself asks the composition for an empty
/// segment (start = stop), which never prerolls: the seek never completes
/// and the pipeline stays stuck.
fn last_frame(project: &Project) -> Ns {
    let fps = project.settings.fps;
    let end = fps.snap(project.timeline_duration());
    Ns((end - fps.frame_to_ns(1)).0.max(0))
}

/// How long dropping an [`EngineHandle`] waits for the engine thread.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(3);

impl EngineHandle {
    /// How many times the pipeline was rebuilt because GES rejected a seek,
    /// or a seek with an edit waiting never completed (diagnostic; the
    /// player carries on after each).
    pub fn recoveries(&self) -> u64 {
        self.recoveries.load(Ordering::Relaxed)
    }

    /// Sends a command; commands to a dead engine are dropped.
    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn events(&self) -> &Receiver<Event> {
        &self.events
    }

    pub fn try_event(&self) -> Option<Event> {
        self.events.try_recv().ok()
    }

    pub fn frame(&self) -> &Arc<FrameSlot> {
        &self.frame
    }

    /// The levels of the audio being played.
    pub fn meter(&self) -> &Arc<Meter> {
        &self.meter
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Shutdown);
        let Some(t) = self.thread.take() else { return };
        // `Disconnected` means the guard dropped its sender: the thread exited.
        match self.exited.recv_timeout(SHUTDOWN_TIMEOUT) {
            Err(RecvTimeoutError::Timeout) => {
                tracing::warn!(
                    "engine thread did not stop in {SHUTDOWN_TIMEOUT:?}; detaching it (leaked)"
                );
                // Dropping a JoinHandle detaches the thread.
                drop(t);
            }
            _ => {
                let _ = t.join();
            }
        }
    }
}

enum Bus {
    AsyncDone,
    Eos,
    Error(String),
}

const SEEK_RETRIES: u32 = 3;
const SEEK_STALE: Duration = Duration::from_secs(2);
const POSITION_EVERY: Duration = Duration::from_millis(33);
const LOOP_POLL: Duration = Duration::from_millis(4);
/// How long [`State::unload`] waits for the pipeline to settle before going
/// to NULL anyway. Below [`SHUTDOWN_TIMEOUT`], so a drop still joins the
/// engine thread when the pipeline never settles.
pub(crate) const UNLOAD_SETTLE: Duration = Duration::from_millis(1500);
/// The same wait when rebuilding a pipeline known to be wedged (a seek was
/// rejected or never landed): its pending state change will not finish, so
/// only a short grace for a stack update in progress.
const UNLOAD_SETTLE_WEDGED: Duration = Duration::from_millis(250);

/// Names of the compositions in the middle of a stack update, tracked from
/// the `NleCompositionStartUpdate` / `NleCompositionUpdateDone` element
/// messages (posted from the composition's task thread around initialise,
/// commit and EOS updates; GES turns the seek ones into ASYNC_START/DONE).
pub(crate) type Updating = Arc<Mutex<HashSet<String>>>;

/// Records a composition stack update starting or ending in `updating`, if
/// the element message `e` (of `msg`) is one.
fn note_update(msg: &gst::Message, e: &gst::message::Element, updating: &Updating) {
    let start = match e.structure().map(|s| s.name().as_str()) {
        Some("NleCompositionStartUpdate") => true,
        Some("NleCompositionUpdateDone") => false,
        _ => return,
    };
    let comp = msg.src().map(|s| s.name().to_string()).unwrap_or_default();
    let mut u = updating.lock().unwrap_or_else(|e| e.into_inner());
    if start {
        u.insert(comp);
    } else {
        u.remove(&comp);
    }
}

/// Tracks `pipeline`'s composition stack updates for
/// [`settle_for_teardown`], from a bus sync handler that passes every
/// message on (for a caller that reads the bus itself, like the render).
pub(crate) fn track_updates(pipeline: &ges::Pipeline) -> Updating {
    let updating = Updating::default();
    let u = updating.clone();
    pipeline
        .bus()
        .expect("pipeline has a bus")
        .set_sync_handler(move |_, msg| {
            if let gst::MessageView::Element(e) = msg.view() {
                note_update(msg, e, &u);
            }
            gst::BusSyncReply::Pass
        });
    updating
}

/// Waits, at most `bound`, until tearing `pipeline` down cannot race a
/// composition's task thread (see the module docs): no state change pending
/// and no stack update in progress. Returns false if it gave up.
pub(crate) fn settle_for_teardown(
    pipeline: &gst::Element,
    updating: &Updating,
    bound: Duration,
) -> bool {
    let deadline = Instant::now() + bound;
    let (res, _, pending) = pipeline.state(clock(Ns(bound.as_nanos() as i64)));
    // A failed state change (an error) is settled: nothing is in progress.
    if res.is_ok() && pending != gst::State::VoidPending {
        return false;
    }
    loop {
        // A poisoned set still holds the right names (insert/remove cannot
        // half-happen), so read it rather than treating it as idle.
        let busy = !updating
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty();
        if !busy {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

struct State {
    resolver: MediaResolver,
    audio: AudioOutput,
    slot: Arc<FrameSlot>,
    meter: Arc<Meter>,
    recoveries: Arc<AtomicU64>,
    events: Sender<Event>,
    bus_tx: Sender<Bus>,
    bus_rx: Receiver<Bus>,

    pipeline: Option<ges::Pipeline>,
    /// Stack updates in progress in `pipeline`'s compositions.
    updating: Updating,
    /// Kept so edits can be synced into it incrementally.
    timeline: Option<GesTimeline>,
    project: Option<Arc<Project>>,

    seek_in_flight: Option<Instant>,
    pending_seek: Option<(Ns, SeekMode)>,
    /// A sync waiting for the in-flight seek to land.
    pending_sync: Option<Arc<Project>>,
    /// Consecutive rejected seeks, for the retry limit.
    seek_failures: u32,
    /// Last requested (or last settled) position.
    position: Ns,
    rate: f64,
    /// Rate the pipeline's current segment was seeked with.
    applied_rate: f64,
    playing: bool,
    loop_range: Option<Range>,
    /// Reverse "playback" clock: (started at, position then). Active while
    /// `playing` with a negative rate; the pipeline itself stays paused.
    reverse: Option<(Instant, Ns)>,
    /// Set by `load` until the initial seek completes.
    loading: bool,
    last_position_event: Instant,
    last_loop_poll: Instant,
}

impl State {
    fn send(&self, e: Event) {
        let _ = self.events.send(e);
    }

    fn error(&self, e: impl std::fmt::Display) {
        tracing::error!("engine: {e}");
        self.send(Event::Error(e.to_string()));
    }

    fn duration(&self) -> Ns {
        self.project
            .as_ref()
            .map_or(Ns::ZERO, |p| p.timeline_duration())
    }

    /// The latest position a seek may go to (see [`last_frame`]).
    fn last_frame(&self) -> Ns {
        self.project.as_deref().map_or(Ns::ZERO, last_frame)
    }

    fn fps(&self) -> Option<vodsmith_core::time::FrameRate> {
        self.project.as_ref().map(|p| p.settings.fps)
    }

    fn load(&mut self, project: Arc<Project>, position: Ns) -> Result<()> {
        self.unload();
        let gt = timeline::build(&project, self.resolver.clone(), Mode::Preview)?;
        let pipeline = ges::Pipeline::new();
        pipeline.set_timeline(&gt.timeline)?;
        pipeline.preview_set_video_sink(Some(&sinks::video_sink(self.slot.clone())?));
        pipeline.preview_set_audio_sink(Some(&sinks::audio_sink(&self.audio)?));
        pipeline.set_mode(ges::PipelineFlags::FULL_PREVIEW)?;
        let tx = self.bus_tx.clone();
        let updating = Updating::default();
        self.updating = updating.clone();
        let meter = self.meter.clone();
        meter.clear();
        pipeline
            .bus()
            .expect("pipeline has a bus")
            .set_sync_handler(move |_, msg| {
                use gst::MessageView as M;
                match msg.view() {
                    M::AsyncDone(_) => {
                        let _ = tx.send(Bus::AsyncDone);
                    }
                    M::Eos(_) => {
                        let _ = tx.send(Bus::Eos);
                    }
                    M::Error(e) => {
                        let src = msg.src().map(|s| s.path_string()).unwrap_or_default();
                        let _ = tx.send(Bus::Error(format!(
                            "{src}: {} ({:?})",
                            e.error(),
                            e.debug()
                        )));
                    }
                    M::Warning(w) => tracing::warn!("gst warning: {} ({:?})", w.error(), w.debug()),
                    M::Element(e) => {
                        if let Some(level) = e.structure().and_then(crate::meter::from_message) {
                            meter.push(level);
                            return gst::BusSyncReply::Drop;
                        }
                        note_update(msg, e, &updating);
                    }
                    _ => {}
                }
                gst::BusSyncReply::Drop
            });
        // Drain stale bus messages from an earlier load.
        while self.bus_rx.try_recv().is_ok() {}
        pipeline.set_state(gst::State::Paused)?;
        // Preroll counts as an in-flight seek; the real seek follows it.
        let position = Ns(position.0.clamp(0, last_frame(&project).0));
        self.seek_in_flight = Some(Instant::now());
        self.pending_seek = Some((position, SeekMode::Accurate));
        self.position = position;
        self.playing = false;
        self.loading = true;
        self.applied_rate = 1.0;
        self.project = Some(project);
        self.pipeline = Some(pipeline);
        self.timeline = Some(gt);
        Ok(())
    }

    fn unload(&mut self) {
        self.teardown_pipeline(UNLOAD_SETTLE);
        self.seek_in_flight = None;
        self.pending_seek = None;
        self.pending_sync = None;
        self.loading = false;
        self.playing = false;
        self.reverse = None;
    }

    /// Sets the pipeline to NULL and drops it, after letting it settle for at
    /// most `bound` (see the module docs). Leaves the play state
    /// alone, so a rebuild can restore it.
    fn teardown_pipeline(&mut self, bound: Duration) {
        if let Some(p) = self.pipeline.take() {
            let t0 = Instant::now();
            if !settle_for_teardown(p.upcast_ref(), &self.updating, bound) {
                tracing::warn!(
                    "pipeline did not settle in {:?}; tearing it down anyway",
                    t0.elapsed()
                );
            }
            let _ = p.set_state(gst::State::Null);
        }
        self.timeline = None;
    }

    /// Rate for GES seeks: reverse is not supported, see the module docs.
    fn ges_rate(&self) -> f64 {
        if self.rate < 0.0 { 1.0 } else { self.rate }
    }

    /// Frame start plus half a frame: unambiguous under rounding.
    fn frame_mid(&self, frame: i64) -> Ns {
        match self.fps() {
            Some(fps) => {
                let a = fps.frame_to_ns(frame);
                let b = fps.frame_to_ns(frame + 1);
                Ns(a.0 + (b.0 - a.0) / 2)
            }
            None => Ns::ZERO,
        }
    }

    fn seek(&mut self, to: Ns, mode: SeekMode) {
        let to = Ns(to.0.clamp(0, self.last_frame().0));
        self.position = to;
        if self.pipeline.is_none() {
            return;
        }
        if self.seek_in_flight.is_some() {
            self.pending_seek = Some((to, mode));
            return;
        }
        self.issue_seek(to, mode);
    }

    /// A seek asked for from outside. During reverse playback the stepping
    /// clock restarts from the target, or it would pull the position straight
    /// back to where the clock says it should be.
    fn user_seek(&mut self, to: Ns, mode: SeekMode) {
        let to = Ns(to.0.clamp(0, self.last_frame().0));
        if self.reverse.is_some() {
            self.reverse = Some((Instant::now(), to));
        }
        self.seek(to, mode);
    }

    fn issue_seek(&mut self, to: Ns, mode: SeekMode) {
        let Some(p) = &self.pipeline else { return };
        let flags = gst::SeekFlags::FLUSH
            | match mode {
                SeekMode::Accurate => gst::SeekFlags::ACCURATE,
                SeekMode::Fast => gst::SeekFlags::KEY_UNIT | gst::SeekFlags::SNAP_NEAREST,
            };
        let at = clock(to).unwrap_or(gst::ClockTime::ZERO);
        let rate = self.ges_rate();
        // Always give the stop explicitly (the timeline end). With
        // `SeekType::None` the composition keeps the stop of its previous
        // segment, which can lie before the new start and trips
        // `gst_segment_do_seek: assertion 'start <= stop'` inside nlecomposition.
        let stop = clock(self.duration()).filter(|s| *s >= at);
        let res = p.seek(
            rate,
            flags,
            gst::SeekType::Set,
            at,
            if stop.is_some() {
                gst::SeekType::Set
            } else {
                gst::SeekType::None
            },
            stop,
        );
        match res {
            Ok(()) => {
                self.seek_failures = 0;
                self.applied_rate = rate;
                self.seek_in_flight = Some(Instant::now());
            }
            Err(e) => self.recover(to, e),
        }
    }

    /// A rejected seek means nlecomposition raced a stack change (it
    /// prefetches the next clip's stack on EOS while paused) and the pipeline
    /// is wedged: later seeks are accepted but never complete. Rebuild the
    /// pipeline at the requested position and carry on; give up after
    /// `SEEK_RETRIES` consecutive failures.
    fn recover(&mut self, to: Ns, err: impl std::fmt::Display) {
        self.seek_failures += 1;
        // A sync still waiting is part of the state to rebuild from.
        let Some(project) = self.pending_sync.take().or_else(|| self.project.clone()) else {
            return;
        };
        if self.seek_failures > SEEK_RETRIES {
            self.seek_failures = 0;
            self.error(format!("seek to {to} failed: {err}"));
            return;
        }
        tracing::warn!("seek to {to} rejected ({err}); rebuilding the pipeline");
        self.recoveries.fetch_add(1, Ordering::Relaxed);
        self.teardown_pipeline(UNLOAD_SETTLE_WEDGED);
        self.reload(project, to);
    }

    /// Rebuilds the pipeline from `project` at `position`, keeping the play
    /// state. Invisible to the UI: no second `Loaded`.
    fn reload(&mut self, project: Arc<Project>, position: Ns) {
        let (was_playing, reverse) = (self.playing, self.reverse);
        if let Err(e) = self.load(project, position) {
            self.unload();
            self.error(format!("rebuild failed: {e}"));
            return;
        }
        self.loading = false;
        if reverse.is_some() {
            self.playing = true;
            self.reverse = reverse;
        } else if was_playing {
            self.play();
        }
    }

    fn sync(&mut self, project: Arc<Project>) {
        if self.pipeline.is_none() {
            // Nothing loaded yet: a sync is a load.
            let at = self.position;
            if let Err(e) = self.load(project, at) {
                self.unload();
                self.error(format!("load failed: {e}"));
            }
            return;
        }
        if self.seek_in_flight.is_some() {
            self.pending_sync = Some(project);
            return;
        }
        self.apply_sync(project);
    }

    fn apply_sync(&mut self, project: Arc<Project>) {
        let (Some(old), Some(gt)) = (self.project.clone(), self.timeline.as_mut()) else {
            return;
        };
        let t0 = Instant::now();
        let outcome = gt.sync(&old, &project);
        let commit_ms = t0.elapsed().as_secs_f64() * 1e3;
        self.settle_after_commit();
        let revision = project.revision;
        let at = self.settled_position();
        match outcome {
            Ok(SyncOutcome::Unchanged) => {
                self.project = Some(project);
                // A seek that was waiting for the sync still has to go out.
                if let Some((to, mode)) = self.pending_seek.take() {
                    self.issue_seek(to, mode);
                }
            }
            Ok(SyncOutcome::Applied(stats)) => {
                self.project = Some(project);
                self.send(Event::Synced(SyncReport {
                    revision,
                    rebuilt: false,
                    stats,
                    commit_ms,
                }));
                // Re-seek (or take the newest requested seek) so the frame
                // shows the edit. The committed pipeline is idle here.
                let (to, mode) = self.pending_seek.take().unwrap_or((at, SeekMode::Accurate));
                let to = Ns(to.0.clamp(0, self.last_frame().0));
                self.position = to;
                self.issue_seek(to, mode);
            }
            Ok(SyncOutcome::RebuildNeeded(why)) => {
                tracing::debug!("sync needs a rebuild: {why}");
                self.rebuild_for_sync(project, at, commit_ms);
            }
            Err(e) => {
                tracing::warn!("incremental sync failed ({e}); rebuilding");
                self.rebuild_for_sync(project, at, commit_ms);
            }
        }
    }

    /// A commit makes the paused pipeline post its own `AsyncDone`. If that
    /// message were still queued when the re-seek is issued, it would be
    /// taken for the seek landing, and the next seek would go out while the
    /// first is still in progress, which GES rejects. So wait for the commit's
    /// state change to finish and discard its `AsyncDone` first.
    fn settle_after_commit(&mut self) {
        if let Some(p) = &self.pipeline {
            let _ = p.state(gst::ClockTime::from_mseconds(500));
        }
        while let Ok(msg) = self.bus_rx.try_recv() {
            match msg {
                Bus::AsyncDone => {}
                Bus::Eos => self.on_eos(),
                Bus::Error(s) => self.error(s),
            }
        }
    }

    fn rebuild_for_sync(&mut self, project: Arc<Project>, at: Ns, commit_ms: f64) {
        let revision = project.revision;
        let at = self.pending_seek.take().map_or(at, |(to, _)| to);
        let at = Ns(at.0.clamp(0, last_frame(&project).0));
        self.reload(project, at);
        self.send(Event::Synced(SyncReport {
            revision,
            rebuilt: true,
            stats: SyncStats::default(),
            commit_ms,
        }));
    }

    fn poll_bus(&mut self) {
        while let Ok(msg) = self.bus_rx.try_recv() {
            match msg {
                Bus::AsyncDone => self.on_async_done(),
                Bus::Eos => self.on_eos(),
                Bus::Error(s) => self.error(s),
            }
        }
        let stale = self
            .seek_in_flight
            .is_some_and(|t| t.elapsed() > SEEK_STALE);
        if stale {
            // The seek never landed: the pipeline is wedged (or the machine
            // is very busy). A sync waiting for it must not be committed
            // onto this pipeline: the compositions are mid-flush, the
            // commit is never executed, and waiting for it is what hung the
            // engine thread (see `GesTimeline::commit`). Rebuild from the
            // edited project instead.
            if let Some(project) = self.pending_sync.take() {
                tracing::warn!("seek did not complete in 2 s with an edit waiting; rebuilding");
                self.seek_in_flight = None;
                self.recoveries.fetch_add(1, Ordering::Relaxed);
                let at = self.position;
                self.teardown_pipeline(UNLOAD_SETTLE_WEDGED);
                self.rebuild_for_sync(project, at, 0.0);
                return;
            }
            // No edit waiting, but the pipeline is just as stuck: carrying on
            // with it left Play doing nothing until the project was reopened.
            tracing::warn!("seek did not complete in 2 s; rebuilding");
            self.seek_in_flight = None;
            if let Some(project) = self.project.clone() {
                self.recoveries.fetch_add(1, Ordering::Relaxed);
                let at = Ns(self.position.0.clamp(0, last_frame(&project).0));
                self.teardown_pipeline(UNLOAD_SETTLE_WEDGED);
                self.reload(project, at);
            }
        }
    }

    /// Logs the decoder and demuxer elements the loaded pipeline uses (is the
    /// proxy decoded by `nvh264dec` or a CPU decoder?).
    fn log_decoders(&self) {
        let Some(p) = &self.pipeline else { return };
        let mut v: Vec<String> = p
            .iterate_recurse()
            .into_iter()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.factory().map(|f| f.name().to_string()))
            .filter(|n| {
                (n.contains("dec") && !n.starts_with("decodebin") && !n.contains("parse"))
                    || n.contains("demux")
            })
            .collect();
        v.sort();
        v.dedup();
        tracing::info!(decoders = ?v, "preview pipeline loaded");
    }

    fn on_async_done(&mut self) {
        if self.seek_in_flight.take().is_none() {
            return;
        }
        if let Some(project) = self.pending_sync.take() {
            self.apply_sync(project);
            return;
        }
        if let Some((to, mode)) = self.pending_seek.take() {
            self.issue_seek(to, mode);
            return;
        }
        if self.loading {
            self.loading = false;
            self.log_decoders();
            self.send(Event::Loaded);
        }
        self.send(Event::Position(self.position));
    }

    fn on_eos(&mut self) {
        if !self.playing {
            return;
        }
        if let Some(r) = self.loop_range {
            self.seek(r.start, SeekMode::Accurate);
            return;
        }
        if let Some(p) = &self.pipeline {
            let _ = p.set_state(gst::State::Paused);
        }
        self.position = self.duration();
        self.playing = false;
        self.send(Event::Eos);
        self.send(Event::StateChanged(PlayState::Paused));
    }

    fn query_position(&self) -> Option<Ns> {
        self.pipeline
            .as_ref()?
            .query_position::<gst::ClockTime>()
            .map(ns)
    }

    /// Position of the frame on screen when idle, else the requested target.
    fn settled_position(&self) -> Ns {
        if self.seek_in_flight.is_some() || self.pending_seek.is_some() || self.reverse.is_some() {
            return self.position;
        }
        if self.playing {
            return self.query_position().unwrap_or(self.position);
        }
        self.position
    }

    fn play(&mut self) {
        if self.pipeline.is_none() || self.playing {
            return;
        }
        let dur = self.duration();
        // On the last frame (where a seek to the end lands) counts as the end.
        let at_end = self.rate >= 0.0 && self.position >= self.last_frame() && dur > Ns::ZERO;
        let at_start = self.rate < 0.0 && self.position <= Ns::ZERO;
        if at_end {
            self.seek(Ns::ZERO, SeekMode::Accurate);
        } else if at_start {
            self.seek(dur, SeekMode::Accurate);
        } else if self.applied_rate != self.ges_rate() {
            self.seek(self.position, SeekMode::Accurate);
        }
        if self.rate < 0.0 {
            // Reverse is stepped by `tick`; the pipeline stays paused.
            self.reverse = Some((Instant::now(), self.position));
            self.playing = true;
            self.send(Event::StateChanged(PlayState::Playing));
            return;
        }
        if let Some(p) = &self.pipeline
            && let Err(e) = p.set_state(gst::State::Playing)
        {
            self.error(format!("play: {e}"));
            return;
        }
        self.playing = true;
        self.send(Event::StateChanged(PlayState::Playing));
    }

    fn pause(&mut self) {
        let Some(p) = &self.pipeline else { return };
        let was_playing = self.playing;
        if let Err(e) = p.set_state(gst::State::Paused) {
            self.error(format!("pause: {e}"));
            return;
        }
        if was_playing {
            // Let the pause settle so a frame already in flight lands before
            // the shown position is read.
            let _ = p.state(gst::ClockTime::from_mseconds(200));
            if self.reverse.take().is_none() {
                // The frame on screen is the position now.
                let shown = self.slot.with_latest(|f| (f.seq > 0).then_some(f.position));
                if let Some(pos) = shown.or_else(|| self.query_position()) {
                    self.position = pos;
                }
            }
            self.playing = false;
            self.send(Event::StateChanged(PlayState::Paused));
            self.send(Event::Position(self.position));
        }
    }

    fn step(&mut self, n: i32) {
        let Some(fps) = self.fps() else { return };
        self.pause();
        let cur = fps.ns_to_frame_floor(self.settled_position());
        let dur = self.duration();
        let last = (fps.ns_to_frame_round(dur) - 1).max(0);
        let target = (cur + i64::from(n)).clamp(0, last);
        self.seek(self.frame_mid(target), SeekMode::Accurate);
    }

    fn set_rate(&mut self, rate: f64) {
        if !rate.is_finite() || rate == 0.0 {
            self.error(format!("invalid rate {rate}"));
            return;
        }
        if self.playing {
            // Restart playback from the current position at the new rate.
            self.pause();
            self.rate = rate;
            self.play();
        } else {
            self.rate = rate;
        }
    }

    /// Reverse stepping: show the frame the reverse clock says is due.
    fn tick_reverse(&mut self, t0: Instant, pos0: Ns) {
        let Some(fps) = self.fps() else { return };
        let elapsed = t0.elapsed().as_secs_f64() * -self.rate;
        let mut pos = Ns(pos0.0 - (elapsed * 1e9) as i64);
        if let Some(r) = self.loop_range
            && pos <= r.start
        {
            self.reverse = Some((Instant::now(), r.end));
            pos = r.end;
        }
        let now = Instant::now();
        if pos <= Ns::ZERO {
            self.seek(Ns::ZERO, SeekMode::Accurate);
            self.reverse = None;
            self.playing = false;
            self.send(Event::Eos);
            self.send(Event::StateChanged(PlayState::Paused));
            return;
        }
        let frame = fps.ns_to_frame_floor(pos);
        let target = self.frame_mid(frame);
        if fps.ns_to_frame_floor(self.position) != frame {
            self.seek(target, SeekMode::Accurate);
        }
        if now.duration_since(self.last_position_event) >= POSITION_EVERY {
            self.last_position_event = now;
            self.send(Event::Position(self.position));
        }
    }

    fn tick(&mut self) {
        if let Some((t0, pos0)) = self.reverse {
            self.tick_reverse(t0, pos0);
            return;
        }
        if !self.playing || self.seek_in_flight.is_some() {
            return;
        }
        let now = Instant::now();
        let want_pos = now.duration_since(self.last_position_event) >= POSITION_EVERY;
        let want_loop =
            self.loop_range.is_some() && now.duration_since(self.last_loop_poll) >= LOOP_POLL;
        if !want_pos && !want_loop {
            return;
        }
        let Some(pos) = self.query_position() else {
            return;
        };
        if want_pos {
            self.last_position_event = now;
            self.send(Event::Position(pos));
        }
        if want_loop {
            self.last_loop_poll = now;
            if let Some(r) = self.loop_range
                && pos >= r.end
            {
                self.seek(r.start, SeekMode::Accurate);
            }
        }
    }

    /// Returns false on shutdown.
    fn handle(&mut self, cmd: Cmd) -> bool {
        match cmd {
            Cmd::Load { project, position } => {
                if let Err(e) = self.load(project, position) {
                    self.unload();
                    self.error(format!("load failed: {e}"));
                }
            }
            Cmd::Sync { project } => self.sync(project),
            Cmd::Play => self.play(),
            Cmd::Pause => self.pause(),
            Cmd::Seek { to, mode } => self.user_seek(to, mode),
            Cmd::Step(n) => self.step(n),
            Cmd::SetRate(r) => self.set_rate(r),
            Cmd::SetLoop(r) => self.loop_range = r.filter(|r| !r.is_empty()),
            Cmd::Shutdown => return false,
            Cmd::DebugBlock(d) => std::thread::sleep(d),
        }
        true
    }
}

/// Starts the engine thread. GStreamer and GES are initialised before the
/// thread starts so failures are reported here.
pub fn spawn(config: EngineConfig) -> Result<EngineHandle> {
    crate::init()?;
    let repaint: Option<RepaintFn> = config.repaint.map(|b| Arc::from(b) as RepaintFn);
    let slot = FrameSlot::new(repaint);
    let (tx, rx) = mpsc::channel::<Cmd>();
    let (etx, erx) = mpsc::channel::<Event>();
    let thread_slot = slot.clone();
    let meter = Arc::new(Meter::new());
    let thread_meter = meter.clone();
    let recoveries = Arc::new(AtomicU64::new(0));
    let thread_recoveries = recoveries.clone();
    let (exit_tx, exited) = mpsc::channel::<()>();
    let thread = std::thread::Builder::new()
        .name("engine".into())
        .spawn(move || {
            // Dropped when the thread ends (also by panic), which wakes
            // `EngineHandle::drop`.
            let _exit = exit_tx;
            // GES blocks inside request_sync() while its discoverer
            // dispatches to the thread-default context, so pushing our own
            // context here would deadlock (decision 0003, bug 1). This
            // thread owns and iterates the global default context instead.
            let ctx = ges::glib::MainContext::default();
            let (bus_tx, bus_rx) = mpsc::channel();
            let mut st = State {
                resolver: config.resolver,
                audio: config.audio,
                slot: thread_slot,
                meter: thread_meter,
                recoveries: thread_recoveries,
                events: etx,
                bus_tx,
                bus_rx,
                pipeline: None,
                updating: Updating::default(),
                timeline: None,
                project: None,
                seek_in_flight: None,
                pending_seek: None,
                pending_sync: None,
                seek_failures: 0,
                position: Ns::ZERO,
                rate: 1.0,
                applied_rate: 1.0,
                playing: false,
                loop_range: None,
                reverse: None,
                loading: false,
                last_position_event: Instant::now(),
                last_loop_poll: Instant::now(),
            };
            loop {
                // Skipped while another thread loads an asset: that thread
                // is dispatching the default context (see the crate docs).
                if let Some(_g) = crate::try_ges_lock() {
                    while ctx.pending() {
                        ctx.iteration(false);
                    }
                }
                match rx.recv_timeout(Duration::from_millis(2)) {
                    Ok(cmd) => {
                        if !st.handle(cmd) {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                st.poll_bus();
                st.tick();
            }
            st.unload();
        })
        .map_err(|e| EngineError::Gst(format!("spawning engine thread: {e}")))?;
    Ok(EngineHandle {
        tx,
        events: erx,
        frame: slot,
        meter,
        recoveries,
        thread: Some(thread),
        exited,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `appsrc ! fakesink` with nothing pushed never prerolls: PAUSED stays
    /// pending, like a pipeline that never settles.
    fn never_settles() -> gst::Element {
        crate::init().expect("init");
        let p = gst::parse::launch("appsrc ! fakesink").expect("pipeline");
        let _ = p.set_state(gst::State::Paused);
        p
    }

    #[test]
    fn settle_gives_up_on_a_pipeline_that_never_settles() {
        let p = never_settles();
        let t0 = Instant::now();
        let bound = Duration::from_millis(300);
        assert!(!settle_for_teardown(&p, &Updating::default(), bound));
        let took = t0.elapsed();
        assert!(took >= bound, "returned early: {took:?}");
        assert!(took < bound + Duration::from_millis(500), "{took:?}");
        let _ = p.set_state(gst::State::Null);
    }

    #[test]
    fn settle_waits_for_a_composition_update_within_the_bound() {
        crate::init().expect("init");
        let p = gst::parse::launch("fakesrc ! fakesink").expect("pipeline");
        let updating = Updating::default();
        // Idle: settled at once.
        let t0 = Instant::now();
        assert!(settle_for_teardown(&p, &updating, UNLOAD_SETTLE));
        assert!(t0.elapsed() < Duration::from_millis(100));
        // An update that never finishes: bounded.
        updating.lock().unwrap().insert("comp".into());
        let bound = Duration::from_millis(200);
        let t0 = Instant::now();
        assert!(!settle_for_teardown(&p, &updating, bound));
        let took = t0.elapsed();
        assert!(
            took >= bound && took < bound + Duration::from_millis(300),
            "{took:?}"
        );
        // One that finishes: waited for.
        let u = updating.clone();
        let done = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            u.lock().unwrap().remove("comp");
        });
        let t0 = Instant::now();
        assert!(settle_for_teardown(&p, &updating, UNLOAD_SETTLE));
        assert!(
            t0.elapsed() >= Duration::from_millis(40),
            "{:?}",
            t0.elapsed()
        );
        done.join().unwrap();
    }
}
