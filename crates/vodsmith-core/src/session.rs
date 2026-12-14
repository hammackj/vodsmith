//! The project session: the single executor (decision Q14) used by the app,
//! the CLI and the API.
//!
//! A [`ProjectSession`] owns the project, its undo stack, the journal file and
//! the lock. Every successful command is **durable before the call returns**:
//! the journal record is appended and fsynced, then the project file is saved
//! atomically, then the journal is compacted if it grew large (the order
//! documented in `journal::file`, so a crash can only leave the journal one
//! record ahead, which opening repairs).
//!
//! If making a change durable fails (disk full, ...), the change is rolled
//! back in memory and the journal is cut back to where it was, so the session
//! stays consistent and usable; the error is returned. The undo stack,
//! including the redo tail a new command would have discarded, is restored too.
//!
//! No threading here: callers wrap the session. Std only.

use std::path::PathBuf;
use std::sync::Arc;

use crate::diff::{ProjectDiff, diff};
use crate::edit::{EditCommand, EditError, Executor};
use crate::io::{self, IoError, ProjectPaths};
use crate::journal::{
    Clock, GroupId, JournalError, JournalFile, JournalWarning, StackError, SystemClock, UndoStack,
};
use crate::lock::{self, LockError, LockGuard};
use crate::model::{Author, Project, ProjectSettings};

/// Why a session operation failed. On any error the session is unchanged.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error(transparent)]
    Edit(#[from] EditError),
    #[error(transparent)]
    Stack(#[from] StackError),
    #[error(transparent)]
    Io(#[from] IoError),
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error(transparent)]
    Lock(#[from] LockError),
    /// The session was opened with [`ProjectSession::open_read_only`].
    #[error("the project was opened read-only")]
    ReadOnly,
    /// `execute` was given a group that is closed (e.g. it timed out after
    /// 60 s idle) or belongs to the other author.
    #[error("group {0} is not open for this author")]
    GroupNotOpen(GroupId),
    /// `begin_group` was refused because the author already has a group open.
    #[error("group {id} (\"{label}\") is already open; end it with end_group first")]
    GroupAlreadyOpen { id: GroupId, label: String },
}

/// What a successful `execute`, `undo` or `redo` did.
#[derive(Clone, Debug)]
pub struct Outcome {
    /// The project revision afterwards.
    pub revision: u64,
    /// What changed (`diff.summary()` is the short text form).
    pub diff: ProjectDiff,
    /// One line for the history list.
    pub summary: String,
    /// What the command adjusted on the way (clamped trims, skipped cuts).
    pub notes: Vec<String>,
}

/// An open project: the model, its undo stack, the journal that persists the
/// stack and the project lock. The single place where edits are executed
/// and made durable; see the module docs for the write order. Opened
/// read-only (no lock, no journal handle) it can be read but not edited.
pub struct ProjectSession {
    project: Project,
    snapshot: Arc<Project>,
    stack: UndoStack,
    /// `None` for a read-only session.
    journal: Option<JournalFile>,
    paths: ProjectPaths,
    /// `None` for a read-only session.
    lock: Option<LockGuard>,
    warnings: Vec<JournalWarning>,
}

impl ProjectSession {
    /// Opens the project in `dir`: takes the lock, loads the project file and
    /// rebuilds the undo stack from the journal.
    pub fn open(dir: impl Into<PathBuf>) -> Result<ProjectSession, SessionError> {
        Self::open_with_clock(dir, Arc::new(SystemClock))
    }

    /// [`open`](Self::open) with an injected clock (tests).
    pub fn open_with_clock(
        dir: impl Into<PathBuf>,
        clock: Arc<dyn Clock>,
    ) -> Result<ProjectSession, SessionError> {
        let paths = ProjectPaths::new(dir);
        let lock = lock::acquire(&paths, None)?;
        let project = io::load(&paths)?;
        Self::assemble(project, paths, lock, clock)
    }

    /// Opens the project for reading only: no lock is taken and nothing is
    /// written (project saves are atomic, so a reader sees a whole revision).
    /// Every edit, undo and redo on it fails with [`SessionError::ReadOnly`].
    pub fn open_read_only(dir: impl Into<PathBuf>) -> Result<ProjectSession, SessionError> {
        let paths = ProjectPaths::new(dir);
        let project = io::load(&paths)?;
        let stack = JournalFile::read_stack(&paths, project.revision, Arc::new(SystemClock));
        Ok(ProjectSession {
            snapshot: Arc::new(project.clone()),
            project,
            stack,
            journal: None,
            paths,
            lock: None,
            warnings: Vec::new(),
        })
    }

    /// Creates a new project in `dir` (see `io::create`) and opens it.
    pub fn create(
        dir: impl Into<PathBuf>,
        settings: ProjectSettings,
    ) -> Result<ProjectSession, SessionError> {
        Self::create_with_clock(dir, settings, Arc::new(SystemClock))
    }

    /// [`create`](Self::create) with an injected clock (tests).
    pub fn create_with_clock(
        dir: impl Into<PathBuf>,
        settings: ProjectSettings,
        clock: Arc<dyn Clock>,
    ) -> Result<ProjectSession, SessionError> {
        let dir = dir.into();
        // Lock first, so two processes cannot create the same project.
        let lock = lock::acquire(&ProjectPaths::new(dir.clone()), None)?;
        let (project, paths) = io::create(dir, settings)?;
        Self::assemble(project, paths, lock, clock)
    }

    fn assemble(
        project: Project,
        paths: ProjectPaths,
        lock: LockGuard,
        clock: Arc<dyn Clock>,
    ) -> Result<ProjectSession, SessionError> {
        let loaded = JournalFile::open(&paths, project.revision, clock)?;
        for w in &loaded.warnings {
            tracing::warn!("{w}");
        }
        Ok(ProjectSession {
            snapshot: Arc::new(project.clone()),
            project,
            stack: loaded.stack,
            journal: Some(loaded.file),
            paths,
            lock: Some(lock),
            warnings: loaded.warnings,
        })
    }

    // ----- reading -----

    /// The project as of the last successful command.
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// A cheap shared copy of the project as of the last successful command,
    /// for readers (UI, API) that must not hold the session.
    pub fn snapshot(&self) -> Arc<Project> {
        Arc::clone(&self.snapshot)
    }

    /// The project revision; every successful command, undo and redo bumps
    /// it by one.
    pub fn revision(&self) -> u64 {
        self.project.revision
    }

    /// Where the project's files are.
    pub fn paths(&self) -> &ProjectPaths {
        &self.paths
    }

    /// The undo stack, read-only (labels, `can_undo`, history list).
    pub fn stack(&self) -> &UndoStack {
        &self.stack
    }

    /// Problems found while opening (a truncated or stale journal, ...).
    pub fn warnings(&self) -> &[JournalWarning] {
        &self.warnings
    }

    /// Records the API port in the lock file once the server is listening.
    pub fn set_api_port(&mut self, port: u16) -> Result<(), SessionError> {
        match self.lock.as_mut() {
            Some(l) => Ok(l.update_port(port)?),
            None => Err(SessionError::ReadOnly),
        }
    }

    /// Closes the session now: removes the lock file and turns the session
    /// read-only, so every later edit fails with [`SessionError::ReadOnly`].
    /// Handles that still share the session (an API request in flight) can
    /// no longer write to a project another process may be opening.
    /// Idempotent.
    pub fn close(&mut self) {
        self.journal = None;
        if let Some(lock) = self.lock.take()
            && let Err(e) = lock.release()
        {
            tracing::warn!("cannot remove the project lock: {e}");
        }
    }

    /// Lowers the journal compaction threshold (tests).
    #[doc(hidden)]
    pub fn set_journal_compact_threshold(&mut self, bytes: u64) {
        if let Some(j) = self.journal.as_mut() {
            j.set_compact_threshold(bytes);
        }
    }

    /// Changes how much undo history is kept: `max_entries` in memory and
    /// `keep_bytes` written by journal compaction (tests).
    #[doc(hidden)]
    pub fn set_history_limits(&mut self, max_entries: usize, keep_bytes: u64) {
        self.stack.set_max_entries(max_entries);
        if let Some(j) = self.journal.as_mut() {
            j.set_keep_bytes(keep_bytes);
        }
    }

    /// The journal file's current size and the size that triggers the next
    /// compaction (tests); `None` when read-only.
    #[doc(hidden)]
    pub fn journal_size(&self) -> Option<(u64, u64)> {
        self.journal.as_ref().map(|j| (j.size(), j.compact_at()))
    }

    // ----- groups -----

    /// Starts an undo group for `author` (decision Q5).
    pub fn begin_group(&mut self, author: Author, label: &str) -> GroupId {
        self.stack.begin_group(author, label)
    }

    /// Starts an undo group whose label is `prefix` plus the summary of its
    /// first applied command.
    pub fn begin_group_lazy(&mut self, author: Author, prefix: &str) -> GroupId {
        self.stack.begin_group_lazy(author, prefix)
    }

    /// The id and label of `author`'s open group, if any.
    pub fn open_group_of(&mut self, author: Author) -> Option<(GroupId, String)> {
        self.stack.open_group_of(author)
    }

    /// Whether the group was still open.
    pub fn end_group(&mut self, id: GroupId) -> bool {
        self.stack.end_group(id)
    }

    /// Who the open group `id` belongs to; `None` if it is closed (e.g. timed
    /// out) or unknown.
    pub fn open_group_author(&mut self, id: GroupId) -> Option<Author> {
        self.stack.open_group_author(id)
    }

    // ----- writing -----

    /// Runs `cmd` as `author` and makes it durable.
    ///
    /// - `group`: the group the command is meant to belong to. Entries join
    ///   their author's open group automatically; passing the id additionally
    ///   makes the call fail with [`SessionError::GroupNotOpen`] instead of
    ///   silently running ungrouped if the group has timed out.
    /// - `expected_revision`: optimistic concurrency for API clients; on a
    ///   mismatch nothing runs and `EditError::RevisionMismatch` is returned.
    pub fn execute(
        &mut self,
        cmd: EditCommand,
        author: Author,
        group: Option<GroupId>,
        expected_revision: Option<u64>,
    ) -> Result<Outcome, SessionError> {
        self.check_revision(expected_revision)?;
        if let Some(g) = group
            && self.stack.open_group_author(g) != Some(author)
        {
            return Err(SessionError::GroupNotOpen(g));
        }

        let before = self.project.clone();
        let applied = Executor::execute(&mut self.project, cmd, author)?;
        let (summary, notes) = (applied.summary.clone(), applied.notes.clone());
        let tail = self.stack.entries()[self.stack.cursor()..].to_vec();
        let entry = self.stack.record(applied).clone();
        match self.persist(|j| j.log_do(&entry)) {
            Ok(()) => Ok(self.finish(&before, summary, notes)),
            Err(e) => {
                self.stack.unrecord(tail);
                self.project = before;
                Err(e)
            }
        }
    }

    fn check_revision(&self, expected_revision: Option<u64>) -> Result<(), SessionError> {
        match expected_revision {
            Some(expected) if expected != self.project.revision => {
                Err(EditError::RevisionMismatch {
                    expected,
                    actual: self.project.revision,
                }
                .into())
            }
            _ => Ok(()),
        }
    }

    /// Undoes the top step (a group counts as one). `Ok(None)` if there is
    /// nothing to undo.
    pub fn undo(&mut self) -> Result<Option<Outcome>, SessionError> {
        self.undo_as(Author::User, None)
    }

    /// [`undo`](Self::undo) on behalf of `author`, recorded in the journal;
    /// `expected_revision` fails the call on a mismatch before anything runs.
    pub fn undo_as(
        &mut self,
        author: Author,
        expected_revision: Option<u64>,
    ) -> Result<Option<Outcome>, SessionError> {
        self.check_revision(expected_revision)?;
        let Some(seq) = self.stack.next_undo_seq() else {
            return Ok(None);
        };
        let (before, cursor) = (self.project.clone(), self.stack.cursor());
        let Some(applied) = self.stack.undo(&mut self.project)? else {
            return Ok(None);
        };
        self.finish_move(before, cursor, applied, |j, rev| {
            j.log_undo_by(seq, rev, author)
        })
        .map(Some)
    }

    /// Redoes the step after the cursor. `Ok(None)` if there is none.
    pub fn redo(&mut self) -> Result<Option<Outcome>, SessionError> {
        self.redo_as(Author::User, None)
    }

    /// [`redo`](Self::redo) on behalf of `author`; see [`undo_as`](Self::undo_as).
    pub fn redo_as(
        &mut self,
        author: Author,
        expected_revision: Option<u64>,
    ) -> Result<Option<Outcome>, SessionError> {
        self.check_revision(expected_revision)?;
        let Some(seq) = self.stack.next_redo_seq() else {
            return Ok(None);
        };
        let (before, cursor) = (self.project.clone(), self.stack.cursor());
        let Some(applied) = self.stack.redo(&mut self.project)? else {
            return Ok(None);
        };
        self.finish_move(before, cursor, applied, |j, rev| {
            j.log_redo_by(seq, rev, author)
        })
        .map(Some)
    }

    /// Undoes the top step if it is an agent group (decision Q6); the error
    /// says why not otherwise.
    pub fn undo_last_agent_group(&mut self) -> Result<Outcome, SessionError> {
        let seq = self.stack.next_undo_seq();
        let (before, cursor) = (self.project.clone(), self.stack.cursor());
        let applied = self.stack.undo_last_agent_group(&mut self.project)?;
        let seq = seq.expect("the stack undid a step, so there was one");
        self.finish_move(before, cursor, applied, |j, rev| j.log_undo(seq, rev))
    }

    /// Appends to the journal, then saves the project; if either fails the
    /// journal is cut back to its previous size.
    fn persist(
        &mut self,
        log: impl FnOnce(&mut JournalFile) -> Result<(), JournalError>,
    ) -> Result<(), SessionError> {
        let Some(journal) = self.journal.as_mut() else {
            return Err(SessionError::ReadOnly);
        };
        let size = journal.size();
        let result = log(journal)
            .map_err(SessionError::from)
            .and_then(|()| io::save(&self.project, &self.paths).map_err(SessionError::from));
        if result.is_err()
            && let Some(journal) = self.journal.as_mut()
            && let Err(e) = journal.truncate_to(size)
        {
            tracing::error!("could not cut the journal back after a failed save: {e}");
        }
        result
    }

    fn finish_move(
        &mut self,
        before: Project,
        cursor: usize,
        applied: crate::edit::Applied,
        log: impl FnOnce(&mut JournalFile, u64) -> Result<(), JournalError>,
    ) -> Result<Outcome, SessionError> {
        let revision = applied.revision;
        match self.persist(|j| log(j, revision)) {
            Ok(()) => Ok(self.finish(&before, applied.summary, applied.notes)),
            Err(e) => {
                self.stack.set_cursor(cursor);
                self.project = before;
                Err(e)
            }
        }
    }

    /// After a durable change: drop history past the limit, compact the
    /// journal if needed, refresh the snapshot, describe what changed.
    fn finish(&mut self, before: &Project, summary: String, notes: Vec<String>) -> Outcome {
        // Only now: until the change is durable, `unrecord` may need the
        // entries this would drop.
        self.stack.trim_history();
        if let Some(journal) = self.journal.as_mut()
            && let Err(e) = journal.compact_if_needed(&mut self.stack, self.project.revision)
        {
            // The change itself is durable; compaction can be retried.
            tracing::warn!("journal compaction failed: {e}");
        }
        self.snapshot = Arc::new(self.project.clone());
        Outcome {
            revision: self.project.revision,
            diff: diff(before, &self.project),
            summary,
            notes,
        }
    }
}
