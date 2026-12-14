//! The shared session: one [`ProjectSession`] behind a mutex that the
//! UI, the HTTP API and (through it) the CLI all write to, plus a broadcast of
//! every change so the UI can refresh its snapshot and sync the engine when
//! somebody else edits.
//!
//! Rules (decision Q14): the lock is never held across an `.await` or an
//! engine call (nothing here is async), and readers use [`snapshot`]
//! (an `Arc<Project>`), not the lock.
//!
//! A change is broadcast **while the lock is still held**. `broadcast::send`
//! never blocks, and doing it under the lock is what makes the order of
//! [`Change`]s on every receiver equal the revision order even with several
//! concurrent writers.
//!
//! [`snapshot`]: SharedSession::snapshot

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;
use vodsmith_core::diff::{ProjectDiff, diff};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::journal::GroupId;
use vodsmith_core::model::{Author, Project};
use vodsmith_core::session::{Outcome, ProjectSession, SessionError};

use crate::shorts::ShortSuggestion;
use crate::zoom::PunchInSuggestionItem;

/// Receivers that fall further behind than this get `Lagged` (and should just
/// re-read the snapshot).
const CHANNEL_CAPACITY: usize = 256;

/// One durable change to the project.
#[derive(Clone, Debug)]
pub struct Change {
    /// The project revision after the change.
    pub revision: u64,
    pub author: Author,
    /// One line for the history list / activity feed.
    pub summary: String,
    pub diff: ProjectDiff,
}

/// An agent request this recent counts as "working".
pub const WORKING_WINDOW: Duration = Duration::from_secs(2);
/// An agent request this recent (or an open agent group) counts as
/// "connected"; older than this the agent is shown as disconnected.
pub const CONNECTED_WINDOW: Duration = Duration::from_secs(120);
/// A heartbeat this recent counts as "connected", never as
/// "working". The following MCP sends one every [`HEARTBEAT_EVERY`].
pub const HEARTBEAT_WINDOW: Duration = Duration::from_secs(75);
/// How often a connected agent that follows the editor says it is there.
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(30);

/// What the top bar's agent pill shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentPresence {
    Disconnected,
    Connected,
    /// A request arrived less than [`WORKING_WINDOW`] ago.
    Working,
}

impl AgentPresence {
    /// `since_last_request`: time since the last authenticated API/MCP
    /// request, `None` if there has been none.
    pub fn classify(since_last_request: Option<Duration>, group_open: bool) -> AgentPresence {
        match since_last_request {
            Some(d) if d < WORKING_WINDOW => AgentPresence::Working,
            Some(d) if d < CONNECTED_WINDOW => AgentPresence::Connected,
            _ if group_open => AgentPresence::Connected,
            _ => AgentPresence::Disconnected,
        }
    }
}

/// A cloneable handle to the one open project session.
#[derive(Clone)]
pub struct SharedSession {
    inner: Arc<Mutex<ProjectSession>>,
    changes: broadcast::Sender<Change>,
    /// The agent's explicit group (`begin_group` over the API or MCP), if one
    /// is open. Lock order: the session first, then this.
    agent_group: Arc<Mutex<Option<GroupId>>>,
    /// When the last request came in over the API or MCP (the UI itself
    /// never uses those).
    last_request: Arc<Mutex<Option<Instant>>>,
    /// When the last heartbeat came in.
    last_heartbeat: Arc<Mutex<Option<Instant>>>,
    /// Highlights proposed for shorts and not yet accepted or rejected.
    /// In memory only.
    short_suggestions: Arc<Mutex<SuggestionStore>>,
    /// Punch-ins proposed and not yet accepted or rejected. In
    /// memory only.
    punch_in_suggestions: Arc<Mutex<PunchInStore>>,
}

#[derive(Default)]
struct PunchInStore {
    /// Ids are `z<next>`; never reused in a session.
    next: u32,
    items: Vec<PunchInSuggestionItem>,
}

#[derive(Default)]
struct SuggestionStore {
    /// Ids are `g<next>`; never reused in a session.
    next: u32,
    items: Vec<ShortSuggestion>,
}

impl SharedSession {
    pub fn new(session: ProjectSession) -> Self {
        let (changes, _) = broadcast::channel(CHANNEL_CAPACITY);
        SharedSession {
            inner: Arc::new(Mutex::new(session)),
            changes,
            agent_group: Arc::new(Mutex::new(None)),
            last_request: Arc::new(Mutex::new(None)),
            last_heartbeat: Arc::new(Mutex::new(None)),
            short_suggestions: Arc::new(Mutex::new(SuggestionStore::default())),
            punch_in_suggestions: Arc::new(Mutex::new(PunchInStore::default())),
        }
    }

    /// The highlights proposed for shorts and still open, best first.
    pub fn short_suggestions(&self) -> Vec<ShortSuggestion> {
        self.short_suggestions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .clone()
    }

    /// Replaces the open suggestions with `found` (made for project
    /// `revision`) and returns them with their new ids.
    pub fn replace_short_suggestions(
        &self,
        found: Vec<vodsmith_media::highlights::Highlight>,
        revision: u64,
    ) -> Vec<ShortSuggestion> {
        let mut st = self
            .short_suggestions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut items = Vec::with_capacity(found.len());
        for h in found {
            st.next += 1;
            items.push(ShortSuggestion {
                id: format!("g{}", st.next),
                range: h.range,
                score: h.score,
                reason: h.reason,
                revision,
            });
        }
        st.items = items.clone();
        items
    }

    /// Forgets suggestions (accepted, or rejected); returns how many were
    /// open.
    pub fn discard_short_suggestions(&self, ids: &[String]) -> usize {
        let mut st = self
            .short_suggestions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let before = st.items.len();
        st.items.retain(|s| !ids.contains(&s.id));
        before - st.items.len()
    }

    /// The punch-ins proposed and still open, best first.
    pub fn punch_in_suggestions(&self) -> Vec<PunchInSuggestionItem> {
        self.punch_in_suggestions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .items
            .clone()
    }

    /// Replaces the open punch-in suggestions with `found` (made for project
    /// `revision`) and returns them with their new ids.
    pub fn replace_punch_in_suggestions(
        &self,
        found: Vec<vodsmith_media::highlights::PunchInSuggestion>,
        revision: u64,
    ) -> Vec<PunchInSuggestionItem> {
        let mut st = self
            .punch_in_suggestions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut items = Vec::with_capacity(found.len());
        for h in found {
            st.next += 1;
            items.push(PunchInSuggestionItem {
                id: format!("z{}", st.next),
                at: h.at,
                len: h.len,
                score: h.score,
                reason: h.reason,
                revision,
            });
        }
        st.items = items.clone();
        items
    }

    /// Forgets punch-in suggestions (accepted, or rejected); returns how
    /// many were open.
    pub fn discard_punch_in_suggestions(&self, ids: &[String]) -> usize {
        let mut st = self
            .punch_in_suggestions
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let before = st.items.len();
        st.items.retain(|s| !ids.contains(&s.id));
        before - st.items.len()
    }

    /// Notes an authenticated API or MCP request (called by the server).
    pub fn note_agent_request(&self) {
        *self.last_request.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    /// Notes an agent's heartbeat: it is connected, not working.
    pub fn note_agent_heartbeat(&self) {
        *self
            .last_heartbeat
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    /// The agent's connection state as of `now`.
    pub fn agent_presence_at(&self, now: Instant) -> AgentPresence {
        let last = *self.last_request.lock().unwrap_or_else(|e| e.into_inner());
        let since = last.map(|t| now.saturating_duration_since(t));
        // Only look at the group when it can matter (it takes the session lock).
        let group = since.is_none_or(|d| d >= CONNECTED_WINDOW) && self.agent_group_open();
        let beat = *self
            .last_heartbeat
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match AgentPresence::classify(since, group) {
            AgentPresence::Disconnected
                if beat.is_some_and(|t| now.saturating_duration_since(t) < HEARTBEAT_WINDOW) =>
            {
                AgentPresence::Connected
            }
            p => p,
        }
    }

    pub fn agent_presence(&self) -> AgentPresence {
        self.agent_presence_at(Instant::now())
    }

    /// A new receiver; it sees changes made after this call.
    pub fn subscribe(&self) -> broadcast::Receiver<Change> {
        self.changes.subscribe()
    }

    fn lock(&self) -> MutexGuard<'_, ProjectSession> {
        // A panic in another writer must not take every other user down; the
        // session rolls back failed commands itself.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Closes the project for good: releases the lock file before returning
    /// and makes every later edit fail (see [`ProjectSession::close`]). Other
    /// clones of this handle may outlive the project (the API server's
    /// connections end asynchronously), so the lock cannot wait for them.
    pub fn close(&self) {
        self.lock().close();
    }

    fn announce(&self, outcome: &Outcome, author: Author) {
        // No receivers is fine (`Err`).
        let _ = self.changes.send(Change {
            revision: outcome.revision,
            author,
            summary: outcome.summary.clone(),
            diff: outcome.diff.clone(),
        });
    }

    // ----- reading -----

    /// The project as of the last successful command (brief lock only).
    pub fn snapshot(&self) -> Arc<Project> {
        self.lock().snapshot()
    }

    pub fn revision(&self) -> u64 {
        self.lock().revision()
    }

    /// Read access for things that need the session itself (paths, undo
    /// stack labels). Keep `f` short and never block or await in it.
    pub fn read<R>(&self, f: impl FnOnce(&ProjectSession) -> R) -> R {
        f(&self.lock())
    }

    // ----- writing -----

    /// Runs `cmd` as `author`, makes it durable and broadcasts the change.
    pub fn execute(
        &self,
        cmd: EditCommand,
        author: Author,
        group: Option<GroupId>,
        expected_revision: Option<u64>,
    ) -> Result<Outcome, SessionError> {
        let mut s = self.lock();
        let out = s.execute(cmd, author, group, expected_revision)?;
        self.announce(&out, author);
        Ok(out)
    }

    /// Runs `cmd` as the agent (decision Q5): inside the agent's explicit
    /// group if one is open, otherwise as a group of its own, so that every
    /// agent request is one step that "undo last agent group" can take back.
    pub fn execute_as_agent(
        &self,
        cmd: EditCommand,
        expected_revision: Option<u64>,
    ) -> Result<Outcome, SessionError> {
        let mut s = self.lock();
        let mut slot = self.agent_group.lock().unwrap_or_else(|e| e.into_inner());
        // An explicit group may have timed out (60 s idle) since `begin_group`.
        if let Some(g) = *slot
            && s.open_group_author(g) != Some(Author::Agent)
        {
            *slot = None;
        }
        let out = match *slot {
            Some(g) => s.execute(cmd, Author::Agent, Some(g), expected_revision),
            None => {
                let g = s.begin_group_lazy(Author::Agent, "Agent: ");
                let out = s.execute(cmd, Author::Agent, Some(g), expected_revision);
                s.end_group(g);
                out
            }
        }?;
        self.announce(&out, Author::Agent);
        Ok(out)
    }

    /// Opens the agent's explicit group; later [`execute_as_agent`] calls
    /// join it until [`end_agent_group`]. Refuses (`GroupAlreadyOpen`) while one is open.
    ///
    /// [`execute_as_agent`]: Self::execute_as_agent
    /// [`end_agent_group`]: Self::end_agent_group
    pub fn begin_agent_group(&self, label: &str) -> Result<GroupId, SessionError> {
        let mut s = self.lock();
        if let Some((id, label)) = s.open_group_of(Author::Agent) {
            return Err(SessionError::GroupAlreadyOpen { id, label });
        }
        let g = s.begin_group(Author::Agent, label);
        *self.agent_group.lock().unwrap_or_else(|e| e.into_inner()) = Some(g);
        Ok(g)
    }

    /// Closes the agent's explicit group (`id`, or whichever is open when
    /// `None`). Returns whether a group was still open. Harmless when none is.
    pub fn end_agent_group(&self, id: Option<GroupId>) -> bool {
        let mut s = self.lock();
        let mut slot = self.agent_group.lock().unwrap_or_else(|e| e.into_inner());
        match (*slot, id) {
            (Some(open), None) => {
                *slot = None;
                s.end_group(open)
            }
            (Some(open), Some(want)) if open == want => {
                *slot = None;
                s.end_group(open)
            }
            // Not the group we know: close it in the stack anyway (it may be
            // an old one), but keep the current explicit group.
            (_, Some(want)) => s.end_group(want),
            (None, None) => false,
        }
    }

    /// The agent's explicit open group, if any.
    pub fn agent_group_id(&self) -> Option<GroupId> {
        *self.agent_group.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the agent has an explicit group open right now.
    pub fn agent_group_open(&self) -> bool {
        let mut s = self.lock();
        let slot = self.agent_group.lock().unwrap_or_else(|e| e.into_inner());
        slot.is_some_and(|g| s.open_group_author(g) == Some(Author::Agent))
    }

    /// Undoes the top step. `Ok(None)`: nothing to undo.
    pub fn undo(
        &self,
        author: Author,
        expected_revision: Option<u64>,
    ) -> Result<Option<Outcome>, SessionError> {
        let mut s = self.lock();
        let out = s.undo_as(author, expected_revision)?;
        if let Some(o) = &out {
            self.announce(o, author);
        }
        Ok(out)
    }

    /// Redoes the next step. `Ok(None)`: nothing to redo.
    pub fn redo(
        &self,
        author: Author,
        expected_revision: Option<u64>,
    ) -> Result<Option<Outcome>, SessionError> {
        let mut s = self.lock();
        let out = s.redo_as(author, expected_revision)?;
        if let Some(o) = &out {
            self.announce(o, author);
        }
        Ok(out)
    }

    /// Undoes the top step if it is an agent group (decision Q6).
    pub fn undo_last_agent_group(&self) -> Result<Outcome, SessionError> {
        let mut s = self.lock();
        let out = s.undo_last_agent_group()?;
        self.announce(&out, Author::Agent);
        Ok(out)
    }

    pub fn begin_group(&self, author: Author, label: &str) -> GroupId {
        self.lock().begin_group(author, label)
    }

    pub fn end_group(&self, id: GroupId) -> bool {
        self.lock().end_group(id)
    }

    /// Records the API port in the lock file.
    pub fn set_api_port(&self, port: u16) -> Result<(), SessionError> {
        self.lock().set_api_port(port)
    }

    /// Runs a multi-command operation that takes the session itself (ingest
    /// places a whole recording this way) as one unit, then broadcasts a
    /// single [`Change`] covering everything it did, even if `f` failed
    /// half-way. The lock is held for the duration of `f`: keep it to quick,
    /// synchronous work.
    pub fn write<R>(&self, author: Author, f: impl FnOnce(&mut ProjectSession) -> R) -> R {
        let mut s = self.lock();
        let (before, rev) = (s.snapshot(), s.revision());
        let result = f(&mut s);
        if s.revision() != rev {
            let after = s.snapshot();
            let d = diff(&before, &after);
            let _ = self.changes.send(Change {
                revision: after.revision,
                author,
                summary: d.summary(),
                diff: d,
            });
        }
        result
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use vodsmith_core::model::{MarkerKind, ProjectSettings};
    use vodsmith_core::time::{FrameRate, Ns};

    pub(crate) fn shared(dir: &std::path::Path) -> SharedSession {
        let settings = ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080);
        let shared =
            SharedSession::new(ProjectSession::create(dir.join("proj"), settings).unwrap());
        // Markers must lie within the timeline, so give it 30 s of footage.
        let user = |cmd| shared.execute(cmd, Author::User, None, None).unwrap();
        user(EditCommand::AddAsset {
            asset: vodsmith_core::testutil::project_with_assets().assets[0].clone(),
        });
        user(EditCommand::InsertClips {
            clips: vec![vodsmith_core::testutil::clip(
                10,
                vodsmith_core::testutil::V1,
                Ns(0),
                vodsmith_core::testutil::secs(30),
            )],
        });
        shared
    }

    pub(crate) fn marker(i: i64) -> EditCommand {
        EditCommand::AddMarker {
            at: Ns(i * 1_000_000_000),
            name: format!("m{i}"),
            kind: MarkerKind::Note,
        }
    }

    #[test]
    fn presence_classifies_by_age_and_open_group() {
        use AgentPresence::*;
        let secs = Duration::from_secs;
        assert_eq!(AgentPresence::classify(None, false), Disconnected);
        assert_eq!(AgentPresence::classify(None, true), Connected);
        assert_eq!(AgentPresence::classify(Some(secs(1)), false), Working);
        assert_eq!(AgentPresence::classify(Some(secs(10)), false), Connected);
        assert_eq!(
            AgentPresence::classify(Some(secs(500)), false),
            Disconnected
        );
        assert_eq!(AgentPresence::classify(Some(secs(500)), true), Connected);
    }

    #[test]
    fn presence_follows_noted_requests() {
        let tmp = tempfile::tempdir().unwrap();
        let s = shared(tmp.path());
        let t0 = Instant::now();
        assert_eq!(s.agent_presence_at(t0), AgentPresence::Disconnected);
        s.note_agent_request();
        assert_eq!(s.agent_presence(), AgentPresence::Working);
        let later = Instant::now() + Duration::from_secs(10);
        assert_eq!(s.agent_presence_at(later), AgentPresence::Connected);
        let much_later = Instant::now() + Duration::from_secs(1000);
        assert_eq!(s.agent_presence_at(much_later), AgentPresence::Disconnected);
        s.begin_agent_group("x").unwrap();
        assert_eq!(s.agent_presence_at(much_later), AgentPresence::Connected);
    }

    #[test]
    fn concurrent_writers_serialize_and_broadcast_in_revision_order() {
        let tmp = tempfile::tempdir().unwrap();
        let s = shared(tmp.path());
        let mut rx = s.subscribe();
        let start = s.revision();
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let s = s.clone();
                std::thread::spawn(move || {
                    for i in 0..10 {
                        let author = if t % 2 == 0 {
                            Author::User
                        } else {
                            Author::Agent
                        };
                        s.execute(marker((t * 10 + i) % 29 + 1), author, None, None)
                            .unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(s.snapshot().markers.len(), 40);
        let mut last = start;
        let mut n = 0;
        while let Ok(c) = rx.try_recv() {
            assert!(c.revision > last, "{} after {last}", c.revision);
            last = c.revision;
            n += 1;
        }
        assert_eq!(n, 40);
        assert_eq!(last, s.revision());
    }

    #[test]
    fn failed_edit_and_stale_revision_broadcast_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let s = shared(tmp.path());
        let mut rx = s.subscribe();
        let rev = s.revision();
        assert!(
            s.execute(marker(1), Author::Agent, None, Some(rev + 5))
                .is_err()
        );
        assert!(rx.try_recv().is_err());
        let out = s
            .execute(marker(1), Author::Agent, None, Some(rev))
            .unwrap();
        let c = rx.try_recv().unwrap();
        assert_eq!((c.revision, c.author), (out.revision, Author::Agent));
        assert!(!c.summary.is_empty());
    }

    #[test]
    fn undo_redo_and_write_broadcast() {
        let tmp = tempfile::tempdir().unwrap();
        let s = shared(tmp.path());
        let mut rx = s.subscribe();
        // Nothing to undo in a project with no history.
        let empty = SharedSession::new(
            ProjectSession::create(
                tmp.path().join("empty"),
                ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080),
            )
            .unwrap(),
        );
        assert!(empty.undo(Author::User, None).unwrap().is_none());
        assert!(rx.try_recv().is_err());
        s.execute(marker(1), Author::User, None, None).unwrap();
        s.undo(Author::User, None).unwrap().unwrap();
        s.redo(Author::User, None).unwrap().unwrap();
        s.write(Author::User, |sess| {
            sess.execute(marker(2), Author::User, None, None).unwrap();
            sess.execute(marker(3), Author::User, None, None).unwrap();
        });
        let mut revs = Vec::new();
        while let Ok(c) = rx.try_recv() {
            revs.push(c.revision);
        }
        assert_eq!(revs.len(), 4, "do, undo, redo, one write");
        assert!(revs.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(*revs.last().unwrap(), s.revision());
    }
}
