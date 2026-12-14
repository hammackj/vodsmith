use std::fs;
use std::sync::Arc;

use super::test_support::*;
use super::*;
use crate::io::ProjectPaths;
use crate::model::Author;
use crate::testutil::*;

fn paths(dir: &tempfile::TempDir) -> ProjectPaths {
    ProjectPaths::new(dir.path())
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(ManualClock::new(5_000))
}

fn open(paths: &ProjectPaths, revision: u64) -> Loaded {
    JournalFile::open(paths, revision, clock()).unwrap()
}

/// A session with a journal: split, split, undo, redo, undo, lift.
fn session(paths: &ProjectPaths) -> Sim {
    let loaded = open(paths, 0);
    let mut s = Sim::new(small_project()).with_file(loaded.stack, loaded.file);
    s.stack = UndoStack::with_clock(s.clock.clone());
    s.user(split(5));
    s.user(split(15));
    s.undo();
    s.redo();
    s.undo();
    let g = s.stack.begin_group(Author::Agent, "cleanup");
    s.agent(split(8));
    s.agent(EditCommand::Lift {
        ids: vec![crate::model::ClipId(11)],
    });
    s.stack.end_group(g);
    s
}

use crate::edit::EditCommand;

#[test]
fn replay_rebuilds_the_same_stack() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let s = session(&paths);
    let loaded = open(&paths, s.p.revision);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(loaded.stack.entries(), s.stack.entries());
    assert_eq!(loaded.stack.cursor(), s.stack.cursor());
    assert_eq!(loaded.stack.next_undo_seq(), s.stack.next_undo_seq());
    assert_eq!(loaded.stack.next_redo_seq(), s.stack.next_redo_seq());
    assert_eq!(loaded.stack.undo_label().as_deref(), Some("cleanup"));

    // And it really undoes: all the way back, one step per record.
    let mut stack = loaded.stack;
    let mut p = s.p.clone();
    while stack.undo(&mut p).unwrap().is_some() {}
    assert!(same_content(&p, &s.states[0]));
}

#[test]
fn group_ids_continue_after_reload() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let s = session(&paths);
    let old = s.stack.entries().last().unwrap().group.unwrap();
    let mut loaded = open(&paths, s.p.revision);
    let new = loaded.stack.begin_group(Author::Agent, "x");
    assert!(new > old);
}

#[test]
fn project_ahead_of_journal_makes_it_stale() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let s = session(&paths);
    let loaded = open(&paths, s.p.revision + 5);
    assert!(!loaded.stack.can_undo());
    assert_eq!(loaded.file.size(), 0);
    let [JournalWarning::Stale { moved_to, reason }] = &loaded.warnings[..] else {
        panic!("{:?}", loaded.warnings)
    };
    assert!(reason.contains("revision"), "{reason}");
    assert!(moved_to.exists());
    assert!(moved_to.to_string_lossy().ends_with(".stale.jsonl"));
    // The fresh journal is usable and consistent.
    drop(loaded);
    assert!(open(&paths, s.p.revision + 5).warnings.is_empty());
}

#[test]
fn journal_one_ahead_drops_the_uncommitted_record() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let mut s = session(&paths);
    // One more edit: journalled, but pretend the project save never happened.
    s.user(split(3));
    let saved_revision = s.p.revision - 1;
    let loaded = open(&paths, saved_revision);
    assert_eq!(
        loaded.warnings,
        [JournalWarning::UncommittedRecordDropped {
            revision: saved_revision + 1
        }]
    );
    let mut stack = loaded.stack;
    let mut p = s.states[saved_revision as usize].clone();
    // The last record was dropped from file and stack: the tail is intact.
    assert_eq!(stack.entries().len(), s.stack.entries().len() - 1);
    while stack.undo(&mut p).unwrap().is_some() {}
    assert!(same_content(&p, &s.states[0]));
    drop(loaded.file);
    assert!(open(&paths, saved_revision).warnings.is_empty());
}

#[test]
fn torn_last_line_is_ignored_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let s = session(&paths);
    let path = paths.journal_file();
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(br#"{"type":"do","seq":99,"rev"#);
    fs::write(&path, &bytes).unwrap();

    let mut loaded = open(&paths, s.p.revision);
    assert!(matches!(
        loaded.warnings[..],
        [JournalWarning::TruncatedLastLine { dropped_bytes: 26 }]
    ));
    assert_eq!(loaded.stack.entries(), s.stack.entries());
    // Appending afterwards starts a clean line.
    loaded.file.log_checkpoint(s.p.revision).unwrap();
    drop(loaded);
    let again = open(&paths, s.p.revision);
    assert!(again.warnings.is_empty(), "{:?}", again.warnings);
}

#[test]
fn corruption_in_the_middle_is_stale() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let s = session(&paths);
    let path = paths.journal_file();
    let text = fs::read_to_string(&path).unwrap();
    let mut lines: Vec<_> = text.lines().collect();
    lines[1] = "not json";
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    let loaded = open(&paths, s.p.revision);
    assert!(matches!(
        &loaded.warnings[..],
        [JournalWarning::Stale { .. }]
    ));
    assert!(!loaded.stack.can_undo());
}

#[test]
fn records_that_do_not_fit_are_stale() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let mut loaded = open(&paths, 0);
    loaded.file.log_undo(7, 1).unwrap();
    drop(loaded);
    let loaded = open(&paths, 1);
    assert!(matches!(
        &loaded.warnings[..],
        [JournalWarning::Stale { .. }]
    ));
}

#[test]
fn compaction_keeps_the_live_stack_working() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let mut s = session(&paths);
    // Leave a redo tail, then compact.
    s.undo();
    let live: Vec<_> = s.stack.entries()[..s.stack.cursor()].to_vec();
    let before = s.file.as_ref().unwrap().size();
    let mut file = s.file.take().unwrap();
    file.set_compact_threshold(10);
    assert!(file.compact_if_needed(&mut s.stack, s.p.revision).unwrap());
    assert!(file.size() < before);
    assert_eq!(s.stack.entries(), &live[..]);
    assert!(!s.stack.can_redo());
    drop(file);

    let loaded = open(&paths, s.p.revision);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(loaded.stack.entries(), &live[..]);
    let mut stack = loaded.stack;
    let mut p = s.p.clone();
    while stack.undo(&mut p).unwrap().is_some() {}
    assert!(same_content(&p, &s.states[0]));

    // Below the threshold nothing happens.
    let mut file = loaded.file;
    assert!(!file.compact_if_needed(&mut stack, s.p.revision).unwrap());
}

/// Cut the journal off after every byte, as a crash mid-write would, and open
/// it against the project as saved at that moment (and one revision behind,
/// when the journal got ahead of the project save).
#[test]
fn kill_at_any_byte_never_misapplies_an_inverse() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let s = session(&paths);
    let full = fs::read(paths.journal_file()).unwrap();
    // Offsets just after each complete line, and the revision they reach.
    let mut ends = vec![(0usize, 0u64)];
    let text = String::from_utf8(full.clone()).unwrap();
    let mut off = 0;
    for line in text.split_inclusive('\n') {
        off += line.len();
        let rec: Record = serde_json::from_str(line).unwrap();
        ends.push((
            off,
            match rec {
                Record::Do(e) => e.revision,
                Record::Undo { revision, .. } | Record::Redo { revision, .. } => revision,
                Record::Checkpoint { revision } => revision,
            },
        ));
    }

    let probe = tempfile::tempdir().unwrap();
    let probe_paths = ProjectPaths::new(probe.path());
    for cut in 0..=full.len() {
        let &(_, revision) = ends.iter().rev().find(|(o, _)| *o <= cut).unwrap();
        for saved in [revision, revision.saturating_sub(1)] {
            fs::create_dir_all(probe_paths.state_dir()).unwrap();
            fs::write(probe_paths.journal_file(), &full[..cut]).unwrap();
            let loaded = JournalFile::open(&probe_paths, saved, clock()).unwrap();
            let mut stack = loaded.stack;
            let mut p = s.states[saved as usize].clone();
            if loaded
                .warnings
                .iter()
                .any(|w| matches!(w, JournalWarning::Stale { .. }))
            {
                // Only allowed when the project does not match any prefix.
                assert!(!stack.can_undo());
                continue;
            }
            while stack.undo(&mut p).unwrap().is_some() {}
            assert!(
                same_content(&p, &s.states[0]),
                "cut {cut}, saved revision {saved}"
            );
            // Not stale means the journal was usable at the right revision.
            if saved == revision {
                assert!(
                    !loaded
                        .warnings
                        .iter()
                        .any(|w| matches!(w, JournalWarning::Stale { .. })),
                    "cut {cut}"
                );
            }
            drop(loaded.file);
            let _ = fs::remove_dir_all(probe_paths.state_dir());
        }
    }
}

#[test]
fn undo_records_carry_an_author_and_old_ones_read_as_user() {
    let old: Record = serde_json::from_str(r#"{"type":"undo","seq":3,"revision":9}"#).unwrap();
    assert_eq!(
        old,
        Record::Undo {
            seq: 3,
            revision: 9,
            author: Author::User
        }
    );
    let new = Record::Redo {
        seq: 3,
        revision: 9,
        author: Author::Agent,
    };
    let line = serde_json::to_string(&new).unwrap();
    assert!(line.contains(r#""author":"agent""#), "{line}");
    assert_eq!(serde_json::from_str::<Record>(&line).unwrap(), new);
}

/// The commands between two revisions, undo and redo included, for "is the
/// render still current".
#[test]
fn commands_between_lists_what_changed_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let loaded = open(&paths, 0);
    let mut s = Sim::new(small_project()).with_file(loaded.stack, loaded.file);
    s.stack = UndoStack::with_clock(s.clock.clone());
    let rev0 = s.p.revision;
    s.user(EditCommand::SetMetadata {
        title: Some("A title".into()),
        description: None,
        tags: None,
    });
    let after_title = s.p.revision;
    let only_title = commands_between(&paths, rev0, after_title).unwrap();
    assert_eq!(only_title.len(), 1);
    assert!(!only_title.iter().any(EditCommand::changes_render));
    s.user(split(5));
    s.undo();
    let cmds = commands_between(&paths, after_title, s.p.revision).unwrap();
    assert_eq!(cmds.len(), 2, "the split and its undo");
    assert!(cmds.iter().all(EditCommand::changes_render));
    assert_eq!(commands_between(&paths, 3, 3), Some(Vec::new()));
    // Beyond the journal: unknown.
    assert_eq!(commands_between(&paths, rev0, s.p.revision + 5), None);
}

/// A user edit that never fails: a marker at `i` ms.
fn marker(i: i64) -> EditCommand {
    EditCommand::AddMarker {
        at: crate::time::Ns(i * 1_000_000),
        name: format!("m{i}"),
        kind: crate::model::MarkerKind::Note,
    }
}

/// A journal-backed sim with `n` user edits.
fn many_splits(paths: &ProjectPaths, n: i64) -> Sim {
    let loaded = open(paths, 0);
    let mut s = Sim::new(small_project()).with_file(loaded.stack, loaded.file);
    s.stack = UndoStack::with_clock(s.clock.clone());
    for i in 1..=n {
        s.user(marker(i));
    }
    s
}

#[test]
fn compaction_writes_only_the_kept_window() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let mut s = many_splits(&paths, 40);
    let mut file = s.file.take().unwrap();
    let line = file.size() / 40;
    file.set_compact_threshold(1);
    file.set_keep_bytes(line * 10);
    assert!(file.compact_if_needed(&mut s.stack, s.p.revision).unwrap());
    let kept = s.stack.entries().to_vec();
    assert!((8..=10).contains(&kept.len()), "{}", kept.len());
    assert_eq!(kept.last().unwrap().seq, 40);
    let text = fs::read_to_string(paths.journal_file()).unwrap();
    assert_eq!(text.lines().count(), kept.len() + 1);
    drop(file);

    // The kept window reloads and undoes back to where it starts.
    let loaded = open(&paths, s.p.revision);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    assert_eq!(loaded.stack.entries(), &kept[..]);
    let mut stack = loaded.stack;
    let mut p = s.p.clone();
    while stack.undo(&mut p).unwrap().is_some() {}
    assert!(same_content(&p, &s.states[40 - kept.len()]));
}

/// The old failure: live entries alone above the threshold made every edit
/// rewrite the whole file. Now the next compaction waits for the file to
/// double, so 200 edits compact a handful of times, not 200.
#[test]
fn compaction_cannot_fire_on_every_edit() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let mut s = many_splits(&paths, 1);
    let mut file = s.file.take().unwrap();
    // Everything is kept, and everything is over the threshold.
    file.set_compact_threshold(1);
    let mut compactions = 0;
    let mut last = 0;
    for i in 2..=200 {
        s.user(marker(i));
        file.log_do(s.stack.entries().last().unwrap()).unwrap();
        if file.compact_if_needed(&mut s.stack, s.p.revision).unwrap() {
            compactions += 1;
            // Never twice in a row.
            assert!(i > last + 1 || last == 0, "compacted at {last} and {i}");
            last = i;
            assert_eq!(file.compact_at(), file.size() * 2);
        }
    }
    assert!((1..=9).contains(&compactions), "{compactions} compactions");
    assert_eq!(s.stack.entries().len(), 200);
}

/// With the shipped ratio (keep half the threshold), the file stays near the
/// threshold and each compaction is paid for by at least half a threshold of
/// new appends.
#[test]
fn compaction_keeps_the_file_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let mut s = many_splits(&paths, 1);
    let mut file = s.file.take().unwrap();
    let threshold = 4_000;
    file.set_compact_threshold(threshold);
    file.set_keep_bytes(threshold / 2);
    let (mut appended, mut compactions, mut biggest_line) = (0, 0, 0);
    for i in 2..=600 {
        s.user(marker(i));
        let before = file.size();
        file.log_do(s.stack.entries().last().unwrap()).unwrap();
        appended += file.size() - before;
        biggest_line = biggest_line.max(file.size() - before);
        assert!(file.size() <= threshold + 100 + biggest_line);
        if file.compact_if_needed(&mut s.stack, s.p.revision).unwrap() {
            compactions += 1;
            assert!(file.size() <= threshold / 2 + 100);
        }
    }
    assert!(compactions >= 2);
    assert!(
        compactions <= appended / (threshold / 2 - 100) + 1,
        "{compactions} compactions for {appended} bytes"
    );
}

#[test]
fn a_journal_longer_than_the_history_limit_still_opens() {
    let dir = tempfile::tempdir().unwrap();
    let paths = paths(&dir);
    let n = MAX_UNDO_ENTRIES as i64 + 100;
    let mut s = many_splits(&paths, n);
    for _ in 0..50 {
        assert!(s.undo());
    }
    drop(s.file.take());

    // Replayed in full (so the old undo records fit), then trimmed.
    let loaded = open(&paths, s.p.revision);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let mut stack = loaded.stack;
    assert_eq!(stack.entries().len(), MAX_UNDO_ENTRIES);
    assert_eq!(stack.cursor(), MAX_UNDO_ENTRIES - 50);
    assert_eq!(stack.redo_steps(), 50);
    let mut p = s.p.clone();
    while stack.undo(&mut p).unwrap().is_some() {}
    assert!(same_content(&p, &s.states[100]));

    // A read-only opener trims the same way.
    let read = JournalFile::read_stack(&paths, s.p.revision, clock());
    assert_eq!(read.entries().len(), MAX_UNDO_ENTRIES);
}
