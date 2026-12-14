//! Linear undo with groups (decisions Q5, Q6, Q8, Q12), and its persistence.
//!
//! - [`UndoStack`] (`stack.rs`): entries, undo/redo, groups, the injectable
//!   [`Clock`].
//! - [`JournalFile`] (`file.rs`): the append-only `.vodsmith/journal.jsonl`
//!   that lets undo survive a restart.
//!
//! The stack never touches the disk and the file never touches a project:
//! the session calls both, in the order documented in `file.rs`.

mod file;
mod stack;

pub use file::{
    COMPACT_THRESHOLD_BYTES, HISTORY_KEEP_BYTES, JournalError, JournalFile, JournalWarning, Loaded,
    Record, commands_between,
};
#[cfg(any(test, feature = "testutil"))]
pub use stack::ManualClock;
pub use stack::{
    Clock, Entry, GROUP_IDLE_MS, GroupId, MAX_UNDO_ENTRIES, StackError, SystemClock, UndoStack,
};

#[cfg(test)]
mod file_tests;
#[cfg(test)]
mod stack_tests;
#[cfg(test)]
mod test_support;
