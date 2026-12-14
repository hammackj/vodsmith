//! The undo/redo stack.
//!
//! # Steps
//! Undo is strictly linear (Q6). One undo undoes one *step*: a single entry,
//! or a maximal run of consecutive entries that share a group id (Q5). A
//! group that is interleaved with other entries, e.g. an agent group during
//! which the user also edited, therefore forms several steps; the user's edit
//! in between is its own step and undo keeps strict reverse order.
//!
//! A step is undone as one executor call: a `Batch` of the entries' inverses
//! in reverse order (redo: the forward commands in order), so it is atomic and
//! bumps the revision once (Q12).
//!
//! # Redo and ids
//! `Entry::forward` is `Applied::command`, which the executor records in
//! resolved form when a command allocates ids, so redo recreates the same
//! ids even though `next_id` never goes back.
//!
//! # Groups
//! At most one group is open per author. `begin_group` implicitly closes the
//! author's previous one. An open group only collects entries by its own
//! author and closes itself after [`GROUP_IDLE_MS`] without a new entry (the
//! check is lazy: it runs on `record`, `begin_group`, `is_group_open` and
//! [`UndoStack::close_idle_groups`], using the injected [`Clock`]).
//!
//! An agent request that does not open a group is a single step only if the
//! caller wraps it: for each such request call `begin_group`, execute,
//! `end_group` (the API does this). An ungrouped agent entry is still undoable
//! with `undo`, but `undo_last_agent_group` refuses it.
//!
//! # History limit
//! The stack keeps at most [`MAX_UNDO_ENTRIES`] entries (see
//! [`UndoStack::set_max_entries`]). [`UndoStack::trim_history`] drops the
//! oldest *whole steps* past that, never the step `undo` would undo next, so
//! a group is never split. The session trims after each durable change and
//! after replaying a journal; the journal file keeps the dropped entries
//! until its next compaction, which writes only the kept window.

use std::fmt;
use std::sync::Arc;
#[cfg(any(test, feature = "testutil"))]
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::edit::{Applied, EditCommand, EditError, Executor};
use crate::model::{Author, Project};

/// Open groups close after this long without a new entry.
pub const GROUP_IDLE_MS: i64 = 60_000;

/// How many entries the undo history keeps by default; older steps are
/// dropped by [`UndoStack::trim_history`].
pub const MAX_UNDO_ENTRIES: usize = 1000;

/// Source of wall-clock milliseconds; injected so tests control time.
pub trait Clock: Send + Sync {
    /// Milliseconds since the Unix epoch (or any fixed origin, for tests).
    fn now_ms(&self) -> i64;
}

/// The real clock (Unix milliseconds).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64)
    }
}

/// A clock that only moves when told to. Shareable (`Arc`) between a test and
/// the stack it drives. Only built for tests and with the `testutil` feature.
#[cfg(any(test, feature = "testutil"))]
#[derive(Debug, Default)]
pub struct ManualClock(AtomicI64);

#[cfg(any(test, feature = "testutil"))]
impl ManualClock {
    /// A clock reading `start_ms`.
    pub fn new(start_ms: i64) -> ManualClock {
        ManualClock(AtomicI64::new(start_ms))
    }

    /// Jumps to `ms`.
    pub fn set(&self, ms: i64) {
        self.0.store(ms, Ordering::SeqCst);
    }

    /// Moves forward by `ms`.
    pub fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

#[cfg(any(test, feature = "testutil"))]
impl Clock for ManualClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Identifies an undo group (`g3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GroupId(pub u64);

impl fmt::Display for GroupId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "g{}", self.0)
    }
}

/// One undoable change: what was done and how to take it back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Unique and increasing within a journal; never reused.
    pub seq: u64,
    /// The project revision right after this entry was applied.
    pub revision: u64,
    /// The command as applied (ids resolved), replayed by redo.
    pub forward: EditCommand,
    /// The command that takes the change back, applied by undo.
    pub inverse: EditCommand,
    /// Who made the change.
    pub author: Author,
    /// The undo group the entry belongs to; consecutive entries of one group
    /// undo as one step.
    pub group: Option<GroupId>,
    /// The label given to `begin_group`, repeated on each entry of the group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_label: Option<String>,
    /// When the entry was recorded (the stack's [`Clock`]).
    pub timestamp_ms: i64,
    /// e.g. "Split c12 at 0:04:12.300".
    pub summary: String,
}

/// Why an undo-stack operation was refused.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum StackError {
    /// Applying the inverse (or forward) commands failed; nothing changed.
    #[error(transparent)]
    Edit(#[from] EditError),
    /// The stack has no applied entries.
    #[error("nothing to undo")]
    NothingToUndo,
    /// `undo_last_agent_group` was refused; the text says why.
    #[error("cannot undo the last agent group: {0}")]
    NotAgentGroup(String),
}

#[derive(Clone, Debug)]
struct OpenGroup {
    id: GroupId,
    author: Author,
    label: String,
    /// When set, the label is built from this prefix plus the summary of the
    /// group's first applied entry (so it names what was applied, not what
    /// was requested).
    lazy_prefix: Option<String>,
    last_activity_ms: i64,
}

/// Linear undo/redo history of a project: the applied entries plus a redo
/// tail, the open groups and the clock that times them out. See the module
/// docs for steps, groups and the history limit. It never touches the disk;
/// [`JournalFile`](super::JournalFile) persists it.
pub struct UndoStack {
    entries: Vec<Entry>,
    /// `entries[..cursor]` are applied, `entries[cursor..]` can be redone.
    cursor: usize,
    next_seq: u64,
    next_group: u64,
    open: Vec<OpenGroup>,
    clock: Arc<dyn Clock>,
    /// [`trim_history`](Self::trim_history) keeps at most this many entries.
    max_entries: usize,
}

impl Default for UndoStack {
    fn default() -> UndoStack {
        UndoStack::new()
    }
}

impl fmt::Debug for UndoStack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UndoStack")
            .field("entries", &self.entries.len())
            .field("cursor", &self.cursor)
            .finish()
    }
}

impl UndoStack {
    /// An empty stack on the system clock.
    pub fn new() -> UndoStack {
        UndoStack::with_clock(Arc::new(SystemClock))
    }

    /// An empty stack timing groups with `clock`.
    pub fn with_clock(clock: Arc<dyn Clock>) -> UndoStack {
        UndoStack {
            entries: Vec::new(),
            cursor: 0,
            next_seq: 1,
            next_group: 1,
            open: Vec::new(),
            clock,
            max_entries: MAX_UNDO_ENTRIES,
        }
    }

    /// Sets how many entries [`trim_history`](Self::trim_history) keeps
    /// (at least 1; default [`MAX_UNDO_ENTRIES`]). Does not trim by itself.
    pub fn set_max_entries(&mut self, max: usize) {
        self.max_entries = max.max(1);
    }

    /// How many entries [`trim_history`](Self::trim_history) keeps.
    pub fn max_entries(&self) -> usize {
        self.max_entries
    }

    /// Drops the oldest steps until at most [`max_entries`](Self::max_entries)
    /// entries remain. Whole steps only, and never the step `undo` would undo
    /// next, so one step larger than the limit is kept. The redo tail is never
    /// touched. Returns how many entries were dropped.
    pub fn trim_history(&mut self) -> usize {
        let mut dropped = 0;
        while self.entries.len() > self.max_entries {
            match self.drop_oldest_step() {
                Some(n) => dropped += n,
                None => break,
            }
        }
        dropped
    }

    /// Drops the oldest applied step if it is not the only one; returns how
    /// many entries it had.
    pub(crate) fn drop_oldest_step(&mut self) -> Option<usize> {
        let n = self.oldest_step_len()?;
        self.entries.drain(..n);
        self.cursor -= n;
        Some(n)
    }

    /// The length of the oldest applied step, or `None` if there is at most
    /// one applied step (that one is never dropped).
    fn oldest_step_len(&self) -> Option<usize> {
        let first = self.entries[..self.cursor].first()?;
        let mut end = 1;
        if let Some(g) = first.group {
            while end < self.cursor && self.entries[end].group == Some(g) {
                end += 1;
            }
        }
        (end < self.cursor).then_some(end)
    }

    /// All entries, oldest first, including the redo tail.
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// How many entries are applied; the rest is the redo tail.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// How many steps `undo` can take (a group counts as one), as opposed to
    /// [`cursor`](Self::cursor), which counts entries.
    pub fn undo_steps(&self) -> usize {
        self.count_steps(0..self.cursor)
    }

    /// How many steps `redo` can take.
    pub fn redo_steps(&self) -> usize {
        self.count_steps(self.cursor..self.entries.len())
    }

    fn count_steps(&self, r: std::ops::Range<usize>) -> usize {
        let mut n = 0;
        let mut prev: Option<GroupId> = None;
        for e in &self.entries[r] {
            // Consecutive entries of one group are a single step.
            if e.group.is_none() || e.group != prev {
                n += 1;
            }
            prev = e.group;
        }
        n
    }

    /// Whether there is an applied entry to undo.
    pub fn can_undo(&self) -> bool {
        self.cursor > 0
    }

    /// Whether there is a redo tail.
    pub fn can_redo(&self) -> bool {
        self.cursor < self.entries.len()
    }

    /// The author of the group the top entry belongs to, or `None` if the top
    /// entry is ungrouped (or the stack is empty).
    pub fn top_group_author(&self) -> Option<Author> {
        let top = self.entries[..self.cursor].last()?;
        top.group.map(|_| top.author)
    }

    /// The first `seq` of the step `undo` would undo (what the journal logs).
    pub fn next_undo_seq(&self) -> Option<u64> {
        let range = self.undo_step()?;
        Some(self.entries[range.start].seq)
    }

    /// The `seq` of the step `redo` would redo.
    pub fn next_redo_seq(&self) -> Option<u64> {
        self.redo_step().map(|r| self.entries[r.start].seq)
    }

    /// Menu text for the step `undo` would undo.
    pub fn undo_label(&self) -> Option<String> {
        self.undo_step().map(|r| self.step_label(r))
    }

    /// Menu text for the step `redo` would redo.
    pub fn redo_label(&self) -> Option<String> {
        self.redo_step().map(|r| self.step_label(r))
    }

    /// Adds an applied command as the new top entry and discards the redo
    /// tail. The entry joins the author's open group, if any.
    pub fn record(&mut self, applied: Applied) -> &Entry {
        let now = self.clock.now_ms();
        self.close_idle_groups();
        let (group, group_label) = match self.open.iter_mut().find(|g| g.author == applied.author) {
            Some(g) => {
                g.last_activity_ms = now;
                if let Some(prefix) = g.lazy_prefix.take() {
                    g.label = format!("{prefix}{}", applied.summary);
                }
                (Some(g.id), Some(g.label.clone()))
            }
            None => (None, None),
        };
        let entry = Entry {
            seq: self.next_seq,
            revision: applied.revision,
            forward: applied.command,
            inverse: applied.inverse,
            author: applied.author,
            group,
            group_label,
            timestamp_ms: now,
            summary: applied.summary,
        };
        self.push(entry)
    }

    fn push(&mut self, entry: Entry) -> &Entry {
        self.entries.truncate(self.cursor);
        self.next_seq = self.next_seq.max(entry.seq + 1);
        if let Some(g) = entry.group {
            self.next_group = self.next_group.max(g.0 + 1);
        }
        self.entries.push(entry);
        self.cursor = self.entries.len();
        &self.entries[self.cursor - 1]
    }

    /// Undoes the top step. `Ok(None)` if there is nothing to undo; on error
    /// the project and the stack are unchanged. The result is attributed to
    /// the step's author.
    pub fn undo(&mut self, p: &mut Project) -> Result<Option<Applied>, EditError> {
        let Some(range) = self.undo_step() else {
            return Ok(None);
        };
        let steps = &self.entries[range.clone()];
        let inverses: Vec<_> = steps.iter().rev().map(|e| e.inverse.clone()).collect();
        let author = steps[steps.len() - 1].author;
        let label = format!("Undo {}", self.step_label(range.clone()));
        let mut applied = Executor::execute(p, batch_of(inverses), author)?;
        applied.summary = label;
        self.cursor = range.start;
        Ok(Some(applied))
    }

    /// Redoes the step after the cursor. `Ok(None)` if the tail is empty.
    pub fn redo(&mut self, p: &mut Project) -> Result<Option<Applied>, EditError> {
        let Some(range) = self.redo_step() else {
            return Ok(None);
        };
        let steps = &self.entries[range.clone()];
        let forwards: Vec<_> = steps.iter().map(|e| e.forward.clone()).collect();
        let author = steps[0].author;
        let label = format!("Redo {}", self.step_label(range.clone()));
        let mut applied = Executor::execute(p, batch_of(forwards), author)?;
        applied.summary = label;
        self.cursor = range.end;
        Ok(Some(applied))
    }

    /// Undoes the top step, but only if it is an agent group (Q6). The error
    /// says why it was refused.
    pub fn undo_last_agent_group(&mut self, p: &mut Project) -> Result<Applied, StackError> {
        let Some(top) = self.entries[..self.cursor].last() else {
            return Err(StackError::NothingToUndo);
        };
        if top.author != Author::Agent {
            return Err(StackError::NotAgentGroup(format!(
                "the last step ({}) is a user edit; undo is linear, so it has to be undone first",
                top.summary
            )));
        }
        if top.group.is_none() {
            return Err(StackError::NotAgentGroup(format!(
                "the last step ({}) is not part of an agent group",
                top.summary
            )));
        }
        match self.undo(p)? {
            Some(applied) => Ok(applied),
            None => Err(StackError::NothingToUndo),
        }
    }

    /// Starts a group for `author`. Entries by that author join it until
    /// [`end_group`](Self::end_group), the idle timeout, or the next
    /// `begin_group` by the same author.
    pub fn begin_group(&mut self, author: Author, label: &str) -> GroupId {
        self.begin_group_inner(author, label, None)
    }

    /// Like [`begin_group`](Self::begin_group), but the label is `prefix`
    /// plus the summary of the first command applied in the group.
    pub fn begin_group_lazy(&mut self, author: Author, prefix: &str) -> GroupId {
        self.begin_group_inner(author, "", Some(prefix.to_string()))
    }

    fn begin_group_inner(
        &mut self,
        author: Author,
        label: &str,
        lazy_prefix: Option<String>,
    ) -> GroupId {
        self.close_idle_groups();
        self.open.retain(|g| g.author != author);
        let id = GroupId(self.next_group);
        self.next_group += 1;
        self.open.push(OpenGroup {
            id,
            author,
            label: label.to_string(),
            lazy_prefix,
            last_activity_ms: self.clock.now_ms(),
        });
        id
    }

    /// The id and label of `author`'s open group, if any.
    pub fn open_group_of(&mut self, author: Author) -> Option<(GroupId, String)> {
        self.close_idle_groups();
        self.open
            .iter()
            .find(|g| g.author == author)
            .map(|g| (g.id, g.label.clone()))
    }

    /// Closes a group. Returns whether it was still open (it may have timed
    /// out already); closing twice is harmless.
    pub fn end_group(&mut self, id: GroupId) -> bool {
        self.close_idle_groups();
        let before = self.open.len();
        self.open.retain(|g| g.id != id);
        self.open.len() != before
    }

    /// Who the open group `id` belongs to; `None` if it is closed or unknown.
    pub fn open_group_author(&mut self, id: GroupId) -> Option<Author> {
        self.close_idle_groups();
        self.open.iter().find(|g| g.id == id).map(|g| g.author)
    }

    /// Whether group `id` is still open (after closing idle groups).
    pub fn is_group_open(&mut self, id: GroupId) -> bool {
        self.close_idle_groups();
        self.open.iter().any(|g| g.id == id)
    }

    /// Closes groups idle for [`GROUP_IDLE_MS`]. Called by the other group
    /// methods; a host may also call it on a timer.
    pub fn close_idle_groups(&mut self) {
        let now = self.clock.now_ms();
        self.open
            .retain(|g| now - g.last_activity_ms <= GROUP_IDLE_MS);
    }

    /// Takes back the entry `record` just added, because it could not be made
    /// durable, and puts the redo tail it discarded back (`tail` is
    /// `entries()[cursor()..]` as it was before the `record`).
    pub(crate) fn unrecord(&mut self, tail: Vec<Entry>) {
        self.entries.truncate(self.cursor);
        self.entries.pop();
        self.cursor = self.entries.len();
        self.entries.extend(tail);
    }

    /// Moves the cursor back after an undo or redo that could not be made
    /// durable.
    pub(crate) fn set_cursor(&mut self, cursor: usize) {
        debug_assert!(cursor <= self.entries.len());
        self.cursor = cursor.min(self.entries.len());
    }

    /// Drops the redo tail (journal compaction keeps the live stack only).
    pub fn discard_redo(&mut self) {
        self.entries.truncate(self.cursor);
    }

    // ----- journal replay (no project involved) -----

    pub(crate) fn replay_do(&mut self, entry: Entry) -> Result<(), String> {
        if entry.seq < self.next_seq {
            return Err(format!("sequence {} is not increasing", entry.seq));
        }
        self.push(entry);
        Ok(())
    }

    pub(crate) fn replay_undo(&mut self, seq: u64) -> Result<(), String> {
        match self.undo_step() {
            Some(r) if self.entries[r.start].seq == seq => {
                self.cursor = r.start;
                Ok(())
            }
            _ => Err(format!("undo of {seq} does not match the top step")),
        }
    }

    pub(crate) fn replay_redo(&mut self, seq: u64) -> Result<(), String> {
        match self.redo_step() {
            Some(r) if self.entries[r.start].seq == seq => {
                self.cursor = r.end;
                Ok(())
            }
            _ => Err(format!("redo of {seq} does not match the next step")),
        }
    }

    // ----- steps -----

    /// The entries `undo` would undo: the run of equal groups ending at the
    /// cursor.
    fn undo_step(&self) -> Option<std::ops::Range<usize>> {
        let top = self.cursor.checked_sub(1)?;
        let mut start = top;
        if let Some(g) = self.entries[top].group {
            while start > 0 && self.entries[start - 1].group == Some(g) {
                start -= 1;
            }
        }
        Some(start..self.cursor)
    }

    fn redo_step(&self) -> Option<std::ops::Range<usize>> {
        let first = self.entries.get(self.cursor)?;
        let mut end = self.cursor + 1;
        if let Some(g) = first.group {
            while self.entries.get(end).is_some_and(|e| e.group == Some(g)) {
                end += 1;
            }
        }
        Some(self.cursor..end)
    }

    fn step_label(&self, r: std::ops::Range<usize>) -> String {
        let first = &self.entries[r.start];
        match (&first.group_label, r.len()) {
            (Some(label), _) if !label.is_empty() => label.clone(),
            (_, 1) => first.summary.clone(),
            (_, n) => format!("{} (+{} more)", first.summary, n - 1),
        }
    }
}

fn batch_of(mut commands: Vec<EditCommand>) -> EditCommand {
    if commands.len() == 1 {
        commands.remove(0)
    } else {
        EditCommand::Batch { commands }
    }
}
