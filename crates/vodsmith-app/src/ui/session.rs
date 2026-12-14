//! The open project: session, snapshot, engine and background jobs.
//! All UI edits go through [`Document::edit`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::broadcast::{self, error::TryRecvError};
use vodsmith_api::{ApiConfig, ApiServer, Change, SharedSession};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Author, Clip, Project};
use vodsmith_core::session::{Outcome, ProjectSession, SessionError};
use vodsmith_engine::{AudioOutput, Cmd, EngineConfig, EngineHandle};
use vodsmith_media::cache::CacheDb;
use vodsmith_media::ingest::{self, IngestError, IngestOptions, Ingested, Prepared};
use vodsmith_media::jobs::JobQueue;
use vodsmith_media::proxy;

/// The shared session (the UI, the API and the CLI-over-API all write
/// to it) plus the immutable snapshot the UI renders from (Q14).
pub struct Document {
    shared: SharedSession,
    paths: ProjectPaths,
    snapshot: Arc<Project>,
    changes: broadcast::Receiver<Change>,
}

/// What [`Document::pull_external`] found.
#[derive(Default)]
pub struct External {
    /// The snapshot was replaced (the engine needs a sync).
    pub refreshed: bool,
    /// Changes made by someone else since the last call.
    pub changes: Vec<Change>,
}

impl Document {
    pub fn new(session: ProjectSession) -> Self {
        Self::from_shared(SharedSession::new(session))
    }

    pub fn from_shared(shared: SharedSession) -> Self {
        let changes = shared.subscribe();
        let paths = shared.read(|s| s.paths().clone());
        let snapshot = shared.snapshot();
        Document {
            shared,
            paths,
            snapshot,
            changes,
        }
    }

    pub fn shared(&self) -> &SharedSession {
        &self.shared
    }

    pub fn paths(&self) -> &ProjectPaths {
        &self.paths
    }

    /// Picks up edits made through the shared session by other writers (the
    /// API): refreshes the snapshot and reports them. Our own edits are
    /// already in the snapshot and are skipped.
    pub fn pull_external(&mut self) -> External {
        let mut out = External::default();
        let mut lagged = false;
        loop {
            match self.changes.try_recv() {
                Ok(c) if c.revision > self.snapshot.revision => out.changes.push(c),
                Ok(_) => {}
                Err(TryRecvError::Lagged(_)) => lagged = true,
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
        if lagged || !out.changes.is_empty() {
            self.snapshot = self.shared.snapshot();
            out.refreshed = true;
        }
        out
    }

    pub fn snapshot(&self) -> &Arc<Project> {
        &self.snapshot
    }

    pub fn dir(&self) -> &Path {
        self.paths.root()
    }

    /// Display name: the video title if set, else the directory name.
    pub fn name(&self) -> String {
        let title = self.snapshot.metadata.title.trim();
        if !title.is_empty() {
            return title.to_string();
        }
        self.dir()
            .file_name()
            .map_or_else(|| "Project".into(), |n| n.to_string_lossy().into_owned())
    }

    /// Runs `cmd` as the user and refreshes the snapshot. The command is
    /// durable (journal + project file) when this returns `Ok`.
    pub fn edit(&mut self, cmd: EditCommand) -> Result<Outcome, SessionError> {
        let out = self.shared.execute(cmd, Author::User, None, None)?;
        self.snapshot = self.shared.snapshot();
        Ok(out)
    }

    /// Undoes the top step. `Ok(None)`: nothing to undo.
    pub fn undo(&mut self) -> Result<Option<Outcome>, SessionError> {
        let out = self.shared.undo(Author::User, None)?;
        self.snapshot = self.shared.snapshot();
        Ok(out)
    }

    /// Redoes the next step. `Ok(None)`: nothing to redo.
    pub fn redo(&mut self) -> Result<Option<Outcome>, SessionError> {
        let out = self.shared.redo(Author::User, None)?;
        self.snapshot = self.shared.snapshot();
        Ok(out)
    }

    /// Places a probed recording at the end of the timeline (one undo step,
    /// every command goes through the session) and refreshes the snapshot.
    pub fn ingest(
        &mut self,
        prepared: &Prepared,
        roles: &[vodsmith_core::model::AudioRole],
        opts: &IngestOptions,
    ) -> Result<Ingested, IngestError> {
        let out = self
            .shared
            .write(Author::User, |s| ingest::place(s, prepared, roles, opts));
        // Also after a failure: part of a group may have been applied.
        self.snapshot = self.shared.snapshot();
        out
    }

    /// Places the audio streams of a recording already on the timeline that
    /// have no clip yet (one undo step) and refreshes the snapshot.
    pub fn add_streams(
        &mut self,
        asset: vodsmith_core::model::AssetId,
    ) -> Result<ingest::StreamsAdded, IngestError> {
        let out = self.shared.write(Author::User, |s| {
            ingest::add_missing_streams(s, asset, Author::User)
        });
        self.snapshot = self.shared.snapshot();
        out
    }

    /// What Edit > Undo would undo.
    pub fn undo_step(&self) -> Option<StepInfo> {
        self.shared.read(|s| {
            let stack = s.stack();
            let label = stack.undo_label()?;
            let agent = stack
                .entries()
                .get(stack.cursor().checked_sub(1)?)
                .is_some_and(|e| e.author == Author::Agent);
            Some(StepInfo { label, agent })
        })
    }

    /// What Edit > Redo would redo.
    pub fn redo_step(&self) -> Option<StepInfo> {
        self.shared.read(|s| {
            let stack = s.stack();
            let label = stack.redo_label()?;
            let agent = stack
                .entries()
                .get(stack.cursor())
                .is_some_and(|e| e.author == Author::Agent);
            Some(StepInfo { label, agent })
        })
    }
}

/// The next undo or redo step, for the Edit menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepInfo {
    pub label: String,
    /// Made by the agent (shown with an "Agent" tag).
    pub agent: bool,
}

impl StepInfo {
    /// `"Undo Split c12 at 0:04:12.300"`, or `"Undo [Agent] ..."`.
    pub fn menu_text(&self, verb: &str) -> String {
        if self.agent {
            format!("{verb} [Agent] {}", self.label)
        } else {
            format!("{verb} {}", self.label)
        }
    }
}

/// Everything that exists only while a project is open.
pub struct OpenProject {
    pub doc: Document,
    pub engine: EngineHandle,
    /// Background analysis queue; the media panel drives it.
    pub jobs: JobQueue,
    pub db: CacheDb,
    /// The local HTTP API; `None` if it could not start. Stops when
    /// the project closes.
    _api: Option<ApiServer>,
    /// Lets the job queue's saved-job factory read the project; cut when the
    /// project closes so the queue cannot keep its session (and lock) alive.
    _jobs_link: JobsLinkGuard,
    /// Wakes the UI when the API edits the project.
    _repaint_on_change: AbortOnDrop,
}

/// The project as the job queue's factory sees it.
#[derive(Clone, Default)]
struct JobsLink(Arc<std::sync::Mutex<Option<vodsmith_api::SharedSession>>>);

impl JobsLink {
    fn lookup(&self) -> vodsmith_media::jobspec::AssetLookup {
        let link = self.clone();
        Arc::new(move |key: &str| {
            let shared = link.0.lock().ok()?.clone()?;
            shared
                .snapshot()
                .assets
                .iter()
                .find(|a| a.cache_key == key)
                .cloned()
        })
    }
}

/// Cuts the link when the project closes.
struct JobsLinkGuard(JobsLink);

impl Drop for JobsLinkGuard {
    fn drop(&mut self) {
        if let Ok(mut g) = (self.0).0.lock() {
            *g = None;
        }
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Drop for OpenProject {
    /// Closing the project or quitting stops the jobs; they stay saved in
    /// `jobs.json` and resume when the project is opened again.
    fn drop(&mut self) {
        self.jobs.shutdown();
        if !self.jobs.wait_idle(JOBS_STOP_TIMEOUT) {
            tracing::warn!("background jobs did not stop in {JOBS_STOP_TIMEOUT:?}");
        }
        // The lock goes now, not when the last clone of the shared session
        // is dropped: the API server's tasks stop asynchronously and would
        // keep it, so reopening this folder at once failed.
        self.doc.shared().close();
    }
}

/// Jobs poll their cancel flag every 250 ms; this bounds a stuck one.
const JOBS_STOP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

impl OpenProject {
    /// Starts the engine on the session's project. Returns journal warnings
    /// as messages for toasts.
    pub fn start(
        session: ProjectSession,
        ctx: &egui::Context,
        rt: &tokio::runtime::Handle,
        audio: AudioOutput,
    ) -> Result<(Self, Vec<String>)> {
        let mut warnings: Vec<String> = session.warnings().iter().map(|w| w.to_string()).collect();
        let paths = session.paths().clone();
        let db = CacheDb::open(&paths).context("cannot open the analysis cache")?;
        let jobs = JobQueue::new(rt.clone(), Some(db.clone()));
        let repaint_ctx = ctx.clone();
        let engine = vodsmith_engine::spawn(EngineConfig {
            resolver: vodsmith_engine::proxy_resolver(paths.proxies_dir()),
            audio,
            repaint: Some(Box::new(move || repaint_ctx.request_repaint())),
        })
        .context("cannot start the playback engine")?;
        let doc = Document::new(session);
        // Text overlays whose PNG is not in this checkout's cache.
        warnings.extend(
            vodsmith_media::textblock::ensure_text_images(doc.snapshot())
                .into_iter()
                .map(|w| format!("Text: {w}")),
        );
        engine.send(Cmd::Load {
            project: playable(doc.snapshot(), &paths),
            position: vodsmith_core::time::Ns::ZERO,
        });
        // Ingest over the API (`vodsmith add` against this editor) runs its
        // proxy and waveform jobs on the editor's own queue, so they show up
        // in the jobs panel.
        // Unfinished jobs are saved in `.vodsmith/jobs.json`; the ones an
        // earlier run left behind start again now.
        let link = JobsLink::default();
        *link.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(doc.shared().clone());
        let start_jobs = {
            let (jobs, db, paths, rt) = (jobs.clone(), db.clone(), paths.clone(), rt.clone());
            let lookup = link.lookup();
            let shared = doc.shared().clone();
            move || {
                // Saved short renders resume through the editor's renderer.
                vodsmith_media::jobspec::attach_project_store_with_shorts(
                    &jobs,
                    &paths,
                    &db,
                    lookup,
                    crate::export::short_renderer(
                        paths.clone(),
                        vodsmith_engine::EncoderPolicy::Auto,
                    ),
                );
                let resumed = jobs.resume();
                if resumed > 0 {
                    tracing::info!("resumed {resumed} unfinished background job(s)");
                }
                // Files placed outside the editor (an outro's footage and
                // music from its page, an episode the agent set up) have no
                // editing copies yet: without the audio WAVs they play silent.
                let missing =
                    shared.read(|s| vodsmith_media::ingest::spawn_missing(&jobs, &rt, &db, s));
                if missing > 0 {
                    tracing::info!("queued the editing copies of {missing} file(s)");
                }
            }
        };
        // This editor's background preparer may have it (left with jobs
        // unfinished): it stops and the editor goes on from there.
        vodsmith_api::preparer::global().release(paths.root());
        // Another process (the agent's MCP) may be preparing this project
        // already: wait for it rather than build the same copies
        // twice; what it finished is then skipped as cached.
        match vodsmith_media::prepare::claimed_by_other(&paths) {
            None => start_jobs(),
            Some(pid) => {
                tracing::info!("process {pid} is preparing this project; its jobs resume after");
                let p = paths.clone();
                std::thread::spawn(move || {
                    while vodsmith_media::prepare::claimed_by_other(&p).is_some() {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                    }
                    start_jobs();
                });
            }
        }
        let api_config = ApiConfig {
            jobs: Some(jobs.clone()),
            // `render_short` over the API / MCP / CLI queues on this queue.
            short_render: Some(crate::export::short_render_hook(paths.clone())),
            // `list_render_queue` / `add_to_render_queue`.
            render_queue: Some(crate::render_queue::api_hook()),
            ..ApiConfig::default()
        };
        let api = match ApiServer::start(rt, doc.shared().clone(), &api_config) {
            Ok(a) => Some(a),
            Err(e) => {
                warnings.push(format!("API server not started: {e}"));
                None
            }
        };
        // Wake the UI when somebody else edits, so it syncs without input.
        let mut rx = doc.shared().subscribe();
        let wake_ctx = ctx.clone();
        let repaint = AbortOnDrop(rt.spawn(async move {
            while let Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) = rx.recv().await {
                wake_ctx.request_repaint();
            }
        }));
        Ok((
            OpenProject {
                doc,
                engine,
                jobs,
                db,
                _api: api,
                _jobs_link: JobsLinkGuard(link),
                _repaint_on_change: repaint,
            },
            warnings,
        ))
    }

    /// The API's port and token file, for the live file.
    pub fn api_endpoint(&self) -> Option<(u16, std::path::PathBuf)> {
        let api = self._api.as_ref()?;
        Some((api.port(), self.doc.paths().state_dir().join("api-token")))
    }

    /// `edit` plus the engine sync (one place, so nothing forgets the sync).
    pub fn edit(&mut self, cmd: EditCommand) -> Result<Outcome, SessionError> {
        let out = self.doc.edit(cmd)?;
        self.sync_engine();
        Ok(out)
    }

    /// Undo plus the engine sync.
    pub fn undo(&mut self) -> Result<Option<Outcome>, SessionError> {
        let out = self.doc.undo()?;
        if out.is_some() {
            self.sync_engine();
        }
        Ok(out)
    }

    /// Redo plus the engine sync.
    pub fn redo(&mut self) -> Result<Option<Outcome>, SessionError> {
        let out = self.doc.redo()?;
        if out.is_some() {
            self.sync_engine();
        }
        Ok(out)
    }

    /// `Document::ingest` plus the engine sync.
    pub fn ingest(
        &mut self,
        prepared: &Prepared,
        roles: &[vodsmith_core::model::AudioRole],
        opts: &IngestOptions,
    ) -> Result<Ingested, IngestError> {
        let out = self.doc.ingest(prepared, roles, opts);
        self.sync_engine();
        out
    }

    /// Edits made through the shared session by others (the API): refreshes
    /// the snapshot and syncs the engine. Call once per frame.
    pub fn sync_external(&mut self) -> Vec<Change> {
        let ext = self.doc.pull_external();
        if ext.refreshed {
            self.sync_engine();
        }
        ext.changes
    }

    fn sync_engine(&self) {
        self.engine.send(Cmd::Sync {
            project: playable(self.doc.snapshot(), self.doc.paths()),
        });
    }

    /// Rebuilds the engine timeline from the current project (used when
    /// proxies finish and clips become playable).
    pub fn reload_engine(&self, position: vodsmith_core::time::Ns) {
        self.engine.send(Cmd::Load {
            project: playable(self.doc.snapshot(), self.doc.paths()),
            position,
        });
    }
}

impl OpenProject {
    /// Label for the preview while a visible clip plays from the original
    /// because its video proxy is not built: "Original" with the
    /// proxy job's progress when one is running.
    pub fn original_label(&self, at: vodsmith_core::time::Ns) -> Option<String> {
        original_label(
            self.doc.snapshot(),
            self.doc.paths(),
            &self.jobs.statuses(),
            at,
        )
    }
}

fn original_label(
    project: &Project,
    paths: &ProjectPaths,
    statuses: &[vodsmith_media::jobs::JobStatus],
    at: vodsmith_core::time::Ns,
) -> Option<String> {
    use vodsmith_core::model::TrackKind;
    let asset = project
        .tracks
        .iter()
        .filter(|t| matches!(t.kind, TrackKind::Video | TrackKind::Overlay))
        .filter_map(|t| project.clip_at(t.id, at))
        .filter(|c| !c.is_title())
        .filter_map(|c| project.asset(c.asset))
        .find(|a| {
            !proxy::video_path(&proxy::proxy_dir(paths, &a.cache_key)).is_file() && a.path.is_file()
        })?;
    let job = statuses.iter().find(|s| {
        s.kind == vodsmith_media::jobs::JobKind::Proxy
            && s.asset == asset.cache_key
            && !s.state.is_finished()
    });
    Some(match job {
        Some(j) => format!("Original \u{b7} proxy {:.0} %", j.progress * 100.0),
        None => "Original".to_string(),
    })
}

/// The project as the engine should play it. Video plays from the
/// proxy when it exists, else from the online original (see
/// `vodsmith_engine::proxy_resolver`); an offline original with no proxy is
/// left out. Audio only comes from the proxy WAVs, so an audio clip whose WAV
/// is not built yet is left out (the video clip stays and plays silent). The
/// engine fails to load a timeline that references missing files; the clips
/// come back when a proxy job finishes and the engine is reloaded.
fn playable(project: &Arc<Project>, paths: &ProjectPaths) -> Arc<Project> {
    let has_media = |c: &Clip| {
        // Titles are generated; they need no media.
        if c.is_title() {
            return true;
        }
        let Some(asset) = project.asset(c.asset) else {
            return false;
        };
        let dir = proxy::proxy_dir(paths, &asset.cache_key);
        match c.stream_index {
            None => proxy::video_path(&dir).is_file() || asset.path.is_file(),
            Some(n) => proxy::audio_path(&dir, n).is_file(),
        }
    };
    if project.clips.iter().all(has_media) {
        return project.clone();
    }
    let mut p = (**project).clone();
    p.clips.retain(has_media);
    Arc::new(p)
}

/// Opens an existing project directory (or project file) through the same
/// path the CLI uses, so lock errors read the same.
pub fn open_session(path: &Path) -> Result<ProjectSession> {
    crate::cli::project::open(Some(path))
}

/// Creates a new project in `dir` with the default settings (60 fps, 1440p).
pub fn create_session(dir: PathBuf) -> Result<ProjectSession> {
    let settings = vodsmith_core::model::ProjectSettings::new(
        vodsmith_core::time::FrameRate::new(60, 1),
        2560,
        1440,
    );
    ProjectSession::create(&dir, settings)
        .with_context(|| format!("cannot create a project in {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::TrackId;

    /// An edit that is valid on an empty project (markers need footage).
    fn mix(id: TrackId, muted: Option<bool>, solo: Option<bool>) -> EditCommand {
        EditCommand::SetTrackMix {
            id,
            muted,
            solo,
            gain: None,
        }
    }

    fn first_track(d: &Document) -> TrackId {
        d.snapshot().tracks[0].id
    }

    fn muted(d: &Document) -> bool {
        d.snapshot().tracks[0].muted
    }

    fn doc(dir: &Path) -> Document {
        Document::new(create_session(dir.join("proj")).unwrap())
    }

    #[test]
    fn edit_updates_snapshot_and_persists() {
        let tmp = tempfile::tempdir().unwrap();
        let mut d = doc(tmp.path());
        let rev = d.snapshot().revision;
        d.edit(mix(first_track(&d), Some(true), None)).unwrap();
        assert!(d.snapshot().revision > rev);
        assert!(muted(&d));
        let dir = d.dir().to_path_buf();
        drop(d);
        let reopened = Document::new(open_session(&dir).unwrap());
        assert!(reopened.snapshot().tracks[0].muted);
        assert_eq!(reopened.name(), "proj");
    }

    #[test]
    fn undo_redo_and_step_labels() {
        let tmp = tempfile::tempdir().unwrap();
        let mut d = doc(tmp.path());
        assert!(d.undo_step().is_none());
        d.edit(mix(first_track(&d), Some(true), None)).unwrap();
        let step = d.undo_step().unwrap();
        assert!(!step.agent);
        assert!(step.menu_text("Undo").starts_with("Undo "));
        assert!(d.redo_step().is_none());
        assert!(d.undo().unwrap().is_some());
        assert!(!muted(&d));
        assert!(d.redo_step().is_some());
        assert!(d.redo().unwrap().is_some());
        assert!(muted(&d));
        assert!(d.redo().unwrap().is_none());
        let agent = StepInfo {
            label: "x".into(),
            agent: true,
        };
        assert_eq!(agent.menu_text("Redo"), "Redo [Agent] x");
    }

    #[test]
    fn edits_from_another_thread_reach_the_snapshot_without_ui_input() {
        let tmp = tempfile::tempdir().unwrap();
        let mut d = doc(tmp.path());
        assert!(d.pull_external().changes.is_empty());
        let shared = d.shared().clone();
        let track = first_track(&d);
        std::thread::spawn(move || {
            shared
                .execute(mix(track, None, Some(true)), Author::Agent, None, None)
                .unwrap();
        })
        .join()
        .unwrap();
        // Not seen until the UI pulls.
        assert!(!d.snapshot().tracks[0].solo);
        let ext = d.pull_external();
        assert!(ext.refreshed);
        assert_eq!(ext.changes.len(), 1);
        assert_eq!(ext.changes[0].author, Author::Agent);
        assert!(d.snapshot().tracks[0].solo);
        // Our own edits are not reported back as external.
        d.edit(mix(track, Some(true), None)).unwrap();
        let ext = d.pull_external();
        assert!(!ext.refreshed && ext.changes.is_empty());
    }

    #[test]
    fn rejected_edit_keeps_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let mut d = doc(tmp.path());
        let before = d.snapshot().clone();
        let err = d.edit(EditCommand::DeleteMarker {
            id: vodsmith_core::model::MarkerId(9999),
        });
        assert!(err.is_err());
        assert!(Arc::ptr_eq(&before, d.snapshot()));
    }

    #[test]
    fn playable_leaves_out_clips_without_proxy_media() {
        use vodsmith_core::testutil::{A1, GAME, V1, clip, insert, project_with_assets, secs};
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path());
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(5)),
                clip(11, A1, secs(0), secs(5)),
            ],
        );
        let project = Arc::new(p);
        // The originals do not exist (offline): only proxies count.
        assert!(!project.asset(GAME).unwrap().path.is_file());
        // Nothing built: nothing to play.
        assert!(playable(&project, &paths).clips.is_empty());
        // Only the video proxy exists: the audio clip stays out.
        let key = project.asset(GAME).unwrap().cache_key.clone();
        let dir = proxy::proxy_dir(&paths, &key);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(proxy::video_path(&dir), b"x").unwrap();
        let some = playable(&project, &paths);
        assert_eq!(some.clips.len(), 1);
        assert_eq!(some.clips[0].track, V1);
        // Everything built: the very same snapshot is handed over.
        std::fs::write(proxy::audio_path(&dir, 0), b"x").unwrap();
        assert!(Arc::ptr_eq(&playable(&project, &paths), &project));
    }

    #[test]
    fn playable_plays_video_from_an_online_original() {
        use vodsmith_core::testutil::{A1, GAME, V1, clip, insert, project_with_assets, secs};
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path());
        let original = tmp.path().join("orig.mkv");
        std::fs::write(&original, b"x").unwrap();
        let mut p = project_with_assets();
        p.assets.iter_mut().find(|a| a.id == GAME).unwrap().path = original;
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(5)),
                clip(11, A1, secs(0), secs(5)),
            ],
        );
        let project = Arc::new(p);
        // No proxy at all: the video clip plays, the audio clip waits for its WAV.
        let some = playable(&project, &paths);
        assert_eq!(some.clips.len(), 1);
        assert_eq!(some.clips[0].track, V1);
        // The audio proxy lands first: sound joins the original's video.
        let key = project.asset(GAME).unwrap().cache_key.clone();
        let dir = proxy::proxy_dir(&paths, &key);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(proxy::audio_path(&dir, 0), b"x").unwrap();
        assert!(Arc::ptr_eq(&playable(&project, &paths), &project));
    }

    #[test]
    fn ingest_places_clips_in_one_undo_step() {
        let fixtures = vodsmith_media::require_fixtures!();
        crate::ui::tests::init_gst();
        let tmp = tempfile::tempdir().unwrap();
        let mut d = doc(tmp.path());
        let prepared = ingest::prepare(&fixtures.join("a.mov")).unwrap();
        let roles = vodsmith_media::roles::RoleDefaults::in_memory().suggest(&prepared.probe);
        let before = d.snapshot().clone();
        let it = d
            .ingest(&prepared, &roles, &IngestOptions::default())
            .unwrap();
        assert!(it.asset_added);
        assert_eq!(d.snapshot().assets.len(), 1);
        assert!(it.clips.len() >= 2, "video plus audio clips");
        assert!(d.snapshot().revision > before.revision);
        // One undo step takes the whole recording out again.
        d.undo().unwrap();
        assert!(d.snapshot().clips.is_empty());
        // Adding the same file again reuses the asset.
        d.redo().unwrap();
        let again = d
            .ingest(&prepared, &roles, &IngestOptions::default())
            .unwrap();
        assert!(!again.asset_added);
        assert_eq!(d.snapshot().assets.len(), 1);
        assert_eq!(again.start, it.duration);
    }
}
