//! `.vodsmith/journal.jsonl`: the undo stack, on disk.
//!
//! One JSON record per line, append-only:
//! `{"type":"do", ...entry}`, `{"type":"undo","seq":n,"revision":r}`,
//! `{"type":"redo","seq":n,"revision":r}`, `{"type":"checkpoint","revision":r}`.
//! `seq` of an undo/redo is the first `seq` of the step it moves over, and
//! `revision` is the project revision after the operation. (The `revision`
//! on undo/redo is an addition to the ticket's record shapes; the
//! consistency check needs it.)
//!
//! # Write order
//! On every operation the session first appends the record here (and
//! fsyncs), and only then saves the project atomically. A crash between the
//! two leaves the journal exactly one revision *ahead* of the project file;
//! [`JournalFile::open`] detects that (last record's revision is the
//! project's plus one), drops that one record and carries on, because the
//! change it describes never reached the project. The opposite order could
//! leave a project change with no journal entry, i.e. an edit that cannot be
//! undone and a stack whose inverses no longer fit the file.
//!
//! # Consistency
//! After replaying, the last record's revision must equal the project file's.
//! Otherwise (edited externally, restored from backup, ...) the journal is
//! renamed to `journal.<ms>.stale.jsonl`, a new one is started and a
//! [`JournalWarning::Stale`] is returned. A torn last line (crash mid-append)
//! is cut off with a warning. Corruption anywhere else counts as stale.
//!
//! # Compaction
//! Past [`COMPACT_THRESHOLD_BYTES`], [`JournalFile::compact_if_needed`]
//! rewrites the file atomically with one `do` per kept entry and a
//! `checkpoint`. The redo tail is dropped from file and stack, as the
//! records of undone-and-replaced entries already were. Only the kept
//! window is written: the stack is trimmed to its entry limit
//! ([`UndoStack::trim_history`]) and then the oldest steps are dropped until
//! the entries fit in [`HISTORY_KEEP_BYTES`] (the newest step is always
//! kept).
//!
//! The next compaction waits until the file is at least twice its size right
//! after this one (and past the threshold), so even if one huge step keeps
//! the compacted file above the threshold, compaction cannot run on every
//! edit: each rewrite is paid for by as many bytes of new appends.
//!
//! The file format is the same as before compaction existed; a journal that
//! holds more entries than the limit still opens, and the oldest steps are
//! dropped in memory after it is replayed.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::stack::{Clock, Entry, UndoStack};
use crate::io::ProjectPaths;
use crate::model::Author;

/// The journal is compacted once it grows past this size (50 MB).
pub const COMPACT_THRESHOLD_BYTES: u64 = 50 * 1024 * 1024;

/// Compaction keeps at most this many bytes of entries (plus the newest
/// step, whatever its size), so the rewritten file starts well below
/// [`COMPACT_THRESHOLD_BYTES`].
pub const HISTORY_KEEP_BYTES: u64 = COMPACT_THRESHOLD_BYTES / 2;

/// A journal read, write or encode failure.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    /// The file system refused an operation on `path`.
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// A record could not be serialized.
    #[error("cannot encode journal record: {0}")]
    Encode(#[from] serde_json::Error),
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> JournalError + '_ {
    move |source| JournalError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// One line of the journal. (Records are short-lived, so the size of the
/// `Do` variant does not matter.)
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Record {
    /// A command was applied and recorded as this entry.
    Do(Entry),
    /// `author` is who asked for the undo; journals written before it was
    /// recorded have none, which reads as the user.
    Undo {
        seq: u64,
        revision: u64,
        #[serde(default = "default_author")]
        author: Author,
    },
    /// The step starting at `seq` was redone.
    Redo {
        seq: u64,
        revision: u64,
        #[serde(default = "default_author")]
        author: Author,
    },
    /// Written by compaction: the project was at `revision`.
    Checkpoint { revision: u64 },
}

fn default_author() -> Author {
    Author::User
}

impl Record {
    fn revision(&self) -> u64 {
        match self {
            Record::Do(e) => e.revision,
            Record::Undo { revision, .. }
            | Record::Redo { revision, .. }
            | Record::Checkpoint { revision } => *revision,
        }
    }
}

/// Something the UI should tell the user about, found while opening.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum JournalWarning {
    #[error("the last journal line was incomplete and was ignored ({dropped_bytes} bytes)")]
    TruncatedLastLine { dropped_bytes: u64 },
    #[error(
        "the last journal record (revision {revision}) never reached the project file and was dropped"
    )]
    UncommittedRecordDropped { revision: u64 },
    #[error("undo history discarded ({reason}); the old journal was kept as {}", moved_to.display())]
    Stale { reason: String, moved_to: PathBuf },
}

/// The result of [`JournalFile::open`].
#[derive(Debug)]
pub struct Loaded {
    /// The undo stack rebuilt from the journal (empty if it was stale).
    pub stack: UndoStack,
    /// The handle to append further records with.
    pub file: JournalFile,
    /// What the UI should tell the user.
    pub warnings: Vec<JournalWarning>,
}

/// The append handle on the journal file.
#[derive(Debug)]
pub struct JournalFile {
    path: PathBuf,
    /// The project folder: paths inside it are written relative to it.
    root: PathBuf,
    file: File,
    size: u64,
    /// Compaction never runs below this size.
    compact_threshold: u64,
    /// ... nor below this one: twice the size right after the last
    /// compaction.
    compact_floor: u64,
    /// Compaction writes at most this many bytes of entries.
    keep_bytes: u64,
}

impl JournalFile {
    /// Reads the journal (if any), rebuilds the undo stack from it without
    /// touching any project, and checks it against `project_revision`.
    pub fn open(
        paths: &ProjectPaths,
        project_revision: u64,
        clock: Arc<dyn Clock>,
    ) -> Result<Loaded, JournalError> {
        let path = paths.journal_file();
        let dir = paths.state_dir();
        fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(io_err(&path)(e)),
        };

        let mut warnings = Vec::new();
        let parsed = parse(&bytes, paths.root());
        let mut valid_len = parsed.valid_len;
        let mut records = parsed.records;
        let mut problem = parsed.corrupt;
        if problem.is_none() && parsed.valid_len < bytes.len() as u64 {
            warnings.push(JournalWarning::TruncatedLastLine {
                dropped_bytes: bytes.len() as u64 - parsed.valid_len,
            });
        }

        // The journal may be one operation ahead of the project (crash
        // between the journal append and the project save): drop that record.
        if problem.is_none() {
            let ahead = records.last().is_some_and(|(r, _)| {
                !matches!(r, Record::Checkpoint { .. }) && r.revision() == project_revision + 1
            });
            if ahead {
                let revision = project_revision + 1;
                records.pop();
                valid_len = records.last().map_or(0, |(_, end)| *end);
                warnings.push(JournalWarning::UncommittedRecordDropped { revision });
            }
        }

        let mut stack = UndoStack::with_clock(clock.clone());
        if problem.is_none() {
            problem = replay(&mut stack, &records);
        }
        if problem.is_none()
            && let Some((last, _)) = records.last()
            && last.revision() != project_revision
        {
            problem = Some(format!(
                "journal is at revision {} but the project is at {}",
                last.revision(),
                project_revision
            ));
        }

        if let Some(reason) = problem {
            let moved_to = paths.stale_journal_file(clock.now_ms());
            if path.exists() {
                fs::rename(&path, &moved_to).map_err(io_err(&path))?;
            }
            // Only the stale warning matters now.
            warnings = vec![JournalWarning::Stale { reason, moved_to }];
            let file = open_append(&path)?;
            sync_dir(&dir)?;
            return Ok(Loaded {
                stack: UndoStack::with_clock(clock),
                file: JournalFile {
                    path,
                    root: paths.root().to_path_buf(),
                    file,
                    size: 0,
                    compact_threshold: COMPACT_THRESHOLD_BYTES,
                    compact_floor: 0,
                    keep_bytes: HISTORY_KEEP_BYTES,
                },
                warnings,
            });
        }

        // A journal from before the history limit (or a larger limit) may
        // hold more than the stack keeps; the file sheds them on compaction.
        stack.trim_history();

        // Cut off whatever was dropped, and end on a newline so the next
        // append starts a fresh line.
        let mut keep = bytes[..valid_len as usize].to_vec();
        if !keep.is_empty() && keep.last() != Some(&b'\n') {
            keep.push(b'\n');
        }
        if keep != bytes {
            write_atomic(&path, &keep)?;
        }
        let file = open_append(&path)?;
        Ok(Loaded {
            stack,
            file: JournalFile {
                path,
                root: paths.root().to_path_buf(),
                file,
                size: keep.len() as u64,
                compact_threshold: COMPACT_THRESHOLD_BYTES,
                compact_floor: 0,
                keep_bytes: HISTORY_KEEP_BYTES,
            },
            warnings,
        })
    }

    /// Rebuilds the undo stack from the journal without touching any file
    /// (for read-only openers that do not hold the lock). A journal that does
    /// not match `project_revision` gives an empty stack instead of being
    /// moved aside.
    pub fn read_stack(
        paths: &ProjectPaths,
        project_revision: u64,
        clock: Arc<dyn Clock>,
    ) -> UndoStack {
        let bytes = fs::read(paths.journal_file()).unwrap_or_default();
        let parsed = parse(&bytes, paths.root());
        let mut records = parsed.records;
        if parsed.corrupt.is_some() {
            return UndoStack::with_clock(clock);
        }
        let ahead = records.last().is_some_and(|(r, _)| {
            !matches!(r, Record::Checkpoint { .. }) && r.revision() == project_revision + 1
        });
        if ahead {
            records.pop();
        }
        let mut stack = UndoStack::with_clock(clock.clone());
        if replay(&mut stack, &records).is_some()
            || records
                .last()
                .is_some_and(|(r, _)| r.revision() != project_revision)
        {
            return UndoStack::with_clock(clock);
        }
        stack.trim_history();
        stack
    }

    /// Lowers the compaction threshold (tests). Also forgets the floor set
    /// by the last compaction.
    pub fn set_compact_threshold(&mut self, bytes: u64) {
        self.compact_threshold = bytes;
        self.compact_floor = 0;
    }

    /// Changes how many bytes of entries compaction keeps (tests).
    pub fn set_keep_bytes(&mut self, bytes: u64) {
        self.keep_bytes = bytes;
    }

    /// The size compaction waits for: the threshold, or twice the size the
    /// last compaction left, whichever is larger.
    pub fn compact_at(&self) -> u64 {
        self.compact_threshold.max(self.compact_floor)
    }

    /// The current file size in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Where the journal lives (`.vodsmith/journal.jsonl`).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Cuts the file back to `len` bytes (a size from [`size`](Self::size)),
    /// undoing appends whose project save then failed.
    pub fn truncate_to(&mut self, len: u64) -> Result<(), JournalError> {
        if len >= self.size {
            return Ok(());
        }
        // The handle appends, so later writes land at the new end.
        self.file.set_len(len).map_err(io_err(&self.path))?;
        self.file.sync_data().map_err(io_err(&self.path))?;
        self.size = len;
        Ok(())
    }

    /// Appends a `do` record for a newly recorded entry.
    pub fn log_do(&mut self, entry: &Entry) -> Result<(), JournalError> {
        self.append(&Record::Do(entry.clone()))
    }

    /// Appends an `undo` by the user of the step starting at `seq`.
    pub fn log_undo(&mut self, seq: u64, revision: u64) -> Result<(), JournalError> {
        self.log_undo_by(seq, revision, Author::User)
    }

    /// Appends an `undo` of the step starting at `seq`, asked for by `author`.
    pub fn log_undo_by(
        &mut self,
        seq: u64,
        revision: u64,
        author: Author,
    ) -> Result<(), JournalError> {
        self.append(&Record::Undo {
            seq,
            revision,
            author,
        })
    }

    /// Appends a `redo` by the user of the step starting at `seq`.
    pub fn log_redo(&mut self, seq: u64, revision: u64) -> Result<(), JournalError> {
        self.log_redo_by(seq, revision, Author::User)
    }

    /// Appends a `redo` of the step starting at `seq`, asked for by `author`.
    pub fn log_redo_by(
        &mut self,
        seq: u64,
        revision: u64,
        author: Author,
    ) -> Result<(), JournalError> {
        self.append(&Record::Redo {
            seq,
            revision,
            author,
        })
    }

    /// Appends a `checkpoint` at `revision`.
    pub fn log_checkpoint(&mut self, revision: u64) -> Result<(), JournalError> {
        self.append(&Record::Checkpoint { revision })
    }

    /// Appends one line and fsyncs it.
    fn append(&mut self, record: &Record) -> Result<(), JournalError> {
        let mut line = encode(record, &self.root)?;
        line.push('\n');
        self.file
            .write_all(line.as_bytes())
            .map_err(io_err(&self.path))?;
        self.file.sync_data().map_err(io_err(&self.path))?;
        self.size += line.len() as u64;
        Ok(())
    }

    /// Compacts if the file is past [`compact_at`](Self::compact_at). Call
    /// between operations, with the project at `revision`. Returns whether it
    /// compacted.
    pub fn compact_if_needed(
        &mut self,
        stack: &mut UndoStack,
        revision: u64,
    ) -> Result<bool, JournalError> {
        if self.size <= self.compact_at() {
            return Ok(false);
        }
        self.compact(stack, revision)?;
        Ok(true)
    }

    /// Rewrites the file atomically as the kept window of the live stack
    /// plus a checkpoint, and trims the stack to match: its redo tail and
    /// the oldest steps past the entry limit or [`HISTORY_KEEP_BYTES`] are
    /// dropped. Sets the next trigger to twice the new size.
    pub fn compact(&mut self, stack: &mut UndoStack, revision: u64) -> Result<(), JournalError> {
        stack.discard_redo();
        stack.trim_history();
        let mut lines = Vec::with_capacity(stack.entries().len());
        for entry in stack.entries() {
            let mut line = encode(&Record::Do(entry.clone()), &self.root)?;
            line.push('\n');
            lines.push(line);
        }
        let mut total: u64 = lines.iter().map(|l| l.len() as u64).sum();
        let mut skip = 0;
        while total > self.keep_bytes {
            let Some(n) = stack.drop_oldest_step() else {
                break;
            };
            total -= lines[skip..skip + n]
                .iter()
                .map(|l| l.len() as u64)
                .sum::<u64>();
            skip += n;
        }
        let mut out = Vec::with_capacity(total as usize + 64);
        for line in &lines[skip..] {
            out.extend_from_slice(line.as_bytes());
        }
        serde_json::to_writer(&mut out, &Record::Checkpoint { revision })?;
        out.push(b'\n');
        write_atomic(&self.path, &out)?;
        self.file = open_append(&self.path)?;
        self.size = out.len() as u64;
        self.compact_floor = self.size.saturating_mul(2);
        Ok(())
    }
}

/// The commands that took the project from revision `from` to `to`, in the
/// order they were applied (an undo applies its entry's inverse, a redo its
/// forward). `None` when the journal does not hold every step (compacted,
/// damaged, or another history).
pub fn commands_between(
    paths: &ProjectPaths,
    from: u64,
    to: u64,
) -> Option<Vec<crate::edit::EditCommand>> {
    if from >= to {
        return Some(Vec::new());
    }
    let bytes = fs::read(paths.journal_file()).ok()?;
    let parsed = parse(&bytes, paths.root());
    if parsed.corrupt.is_some() {
        return None;
    }
    let mut by_seq: std::collections::HashMap<u64, &Entry> = std::collections::HashMap::new();
    let mut out = Vec::new();
    let mut next = from + 1;
    for (r, _) in &parsed.records {
        if let Record::Do(e) = r {
            by_seq.insert(e.seq, e);
        }
        let rev = r.revision();
        if rev <= from || rev > to {
            continue;
        }
        // Each revision once, in order; a gap means a step is missing.
        if rev != next {
            return None;
        }
        next += 1;
        out.push(match r {
            Record::Do(e) => e.forward.clone(),
            Record::Undo { seq, .. } => by_seq.get(seq)?.inverse.clone(),
            Record::Redo { seq, .. } => by_seq.get(seq)?.forward.clone(),
            Record::Checkpoint { .. } => return None,
        });
    }
    (next == to + 1).then_some(out)
}

struct Parsed {
    /// Each record with the byte offset just after its line.
    records: Vec<(Record, u64)>,
    /// Bytes up to the end of the last good line.
    valid_len: u64,
    /// A bad line that is not the last one.
    corrupt: Option<String>,
}

/// The JSON line of `record`. Asset, log and relink paths (`"path"`)
/// inside the project folder are written relative to it, as the
/// project file does, so the history still works after the folder moves.
fn encode(record: &Record, root: &Path) -> Result<String, JournalError> {
    let mut v = serde_json::to_value(record)?;
    rewrite_paths(&mut v, &|p| {
        p.strip_prefix(root)
            .ok()
            .filter(|rel| !rel.as_os_str().is_empty())
            .map(Path::to_path_buf)
    });
    Ok(serde_json::to_string(&v)?)
}

/// A record from its line: relative paths are resolved against the project
/// folder where it is now. (Older journals have absolute paths, used as
/// they are; compaction writes them relative.)
fn decode(line: &[u8], root: &Path) -> Result<Record, serde_json::Error> {
    let mut v: serde_json::Value = serde_json::from_slice(line)?;
    rewrite_paths(&mut v, &|p| {
        (p.is_relative() && !p.as_os_str().is_empty()).then(|| root.join(p))
    });
    serde_json::from_value(v)
}

/// Replaces every string under a `"path"` key for which `f` gives a new path.
fn rewrite_paths(v: &mut serde_json::Value, f: &dyn Fn(&Path) -> Option<PathBuf>) {
    match v {
        serde_json::Value::Object(map) => {
            for (k, val) in map.iter_mut() {
                if k == "path"
                    && let serde_json::Value::String(s) = val
                {
                    if let Some(new) = f(Path::new(s.as_str())) {
                        *s = new.to_string_lossy().into_owned();
                    }
                } else {
                    rewrite_paths(val, f);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                rewrite_paths(item, f);
            }
        }
        _ => {}
    }
}

fn parse(bytes: &[u8], root: &Path) -> Parsed {
    let mut records = Vec::new();
    let mut offset = 0usize;
    let mut valid_len = 0u64;
    while offset < bytes.len() {
        let line_end = bytes[offset..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(bytes.len(), |i| offset + i);
        let next = (line_end + 1).min(bytes.len());
        let line = &bytes[offset..line_end];
        if line.iter().all(u8::is_ascii_whitespace) {
            offset = next;
            valid_len = next as u64;
            continue;
        }
        match decode(line, root) {
            Ok(r) => {
                records.push((r, next as u64));
                valid_len = next as u64;
            }
            Err(e) => {
                let is_last = bytes[next..].iter().all(u8::is_ascii_whitespace);
                if is_last {
                    // A torn final append.
                    return Parsed {
                        records,
                        valid_len,
                        corrupt: None,
                    };
                }
                return Parsed {
                    records,
                    valid_len,
                    corrupt: Some(format!("bad record at byte {offset}: {e}")),
                };
            }
        }
        offset = next;
    }
    Parsed {
        records,
        valid_len,
        corrupt: None,
    }
}

/// Rebuilds the stack; returns a description of what did not fit.
fn replay(stack: &mut UndoStack, records: &[(Record, u64)]) -> Option<String> {
    for (record, _) in records {
        let result = match record {
            Record::Do(entry) => stack.replay_do(entry.clone()),
            Record::Undo { seq, .. } => stack.replay_undo(*seq),
            Record::Redo { seq, .. } => stack.replay_redo(*seq),
            Record::Checkpoint { .. } => Ok(()),
        };
        if let Err(e) = result {
            return Some(e);
        }
    }
    None
}

fn open_append(path: &Path) -> Result<File, JournalError> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(io_err(path))
}

/// Writes `bytes` to `path` via a synced temp file and a rename.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), JournalError> {
    crate::atomic::write_atomic(path, &path.with_extension("jsonl.tmp"), bytes)
        .map_err(|(path, source)| JournalError::Io { path, source })
}

fn sync_dir(dir: &Path) -> Result<(), JournalError> {
    crate::atomic::sync_dir(dir).map_err(|(path, source)| JournalError::Io { path, source })
}
