//! Integration tests for `ProjectSession` on a real directory.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use vodsmith_core::edit::{EditCommand, EditError};
use vodsmith_core::io::{self, ProjectPaths};
use vodsmith_core::journal::{ManualClock, StackError};
use vodsmith_core::lock::{LockError, read_lock};
use vodsmith_core::model::{Author, ClipId, MarkerKind};
use vodsmith_core::session::{ProjectSession, SessionError};
use vodsmith_core::testutil::{V1, clip, project_with_assets, secs, settings};

fn new_session(dir: &Path) -> ProjectSession {
    let mut s = ProjectSession::create(dir, settings()).unwrap();
    // The testutil asset, via a command like everything else.
    let asset = project_with_assets().assets[0].clone();
    exec(&mut s, EditCommand::AddAsset { asset });
    s
}

fn exec(s: &mut ProjectSession, cmd: EditCommand) -> vodsmith_core::session::Outcome {
    s.execute(cmd, Author::User, None, None).unwrap()
}

fn insert(s: &mut ProjectSession, id: u64, start: i64, dur: i64) {
    exec(
        s,
        EditCommand::InsertClips {
            clips: vec![clip(id, V1, secs(start), secs(dur))],
        },
    );
}

fn split(at: i64) -> EditCommand {
    EditCommand::Split {
        at: secs(at),
        clips: None,
    }
}

/// What a fresh process would see on disk.
fn on_disk(dir: &Path) -> vodsmith_core::model::Project {
    io::load(&ProjectPaths::new(dir)).unwrap()
}

#[test]
fn create_edit_drop_reopen_and_undo() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 10);
    exec(&mut s, split(4));
    let edited = s.project().clone();
    assert_eq!(edited.revision, 3);
    drop(s);

    let mut s = ProjectSession::open(dir.path()).unwrap();
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    assert_eq!(*s.project(), edited);
    assert!(s.stack().can_undo());
    assert_eq!(s.stack().undo_label().unwrap(), "Split at 0:00:04.000");

    let out = s.undo().unwrap().unwrap();
    assert_eq!(s.project().clips.len(), 1);
    assert_eq!(out.revision, 4);
    assert_eq!(out.summary, "Undo Split at 0:00:04.000");
    assert!(!out.diff.is_empty());
    assert_eq!(on_disk(dir.path()), *s.project());

    // Undo survives another restart, and so does the redo tail.
    drop(s);
    let mut s = ProjectSession::open(dir.path()).unwrap();
    assert!(s.stack().can_redo());
    s.redo().unwrap().unwrap();
    assert_eq!(s.project().clips, edited.clips);
    assert!(s.redo().unwrap().is_none());
    s.undo().unwrap();
    s.undo().unwrap();
    assert!(s.project().clips.is_empty());
    s.undo().unwrap(); // the AddAsset
    assert!(s.project().assets.is_empty());
    assert!(s.undo().unwrap().is_none());
}

#[test]
fn every_command_is_durable_before_execute_returns() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    for (i, start) in [0, 20, 40].into_iter().enumerate() {
        insert(&mut s, 20 + i as u64, start, 10);
        // Project file and journal agree with memory at once, no drop needed.
        assert_eq!(on_disk(dir.path()), *s.project());
        let journal = fs::read_to_string(s.paths().journal_file()).unwrap();
        assert_eq!(journal.lines().count(), 2 + i);
        assert!(!s.paths().project_tmp_file().exists());
    }
    // A second reader (reading the same files) can rebuild the stack.
    let paths = s.paths().clone();
    let loaded = vodsmith_core::journal::JournalFile::open(
        &paths,
        s.revision(),
        Arc::new(ManualClock::new(0)),
    )
    .unwrap();
    assert!(loaded.warnings.is_empty());
    assert_eq!(loaded.stack.entries(), s.stack().entries());
}

#[test]
fn revision_mismatch_is_rejected_without_side_effects() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    let rev = s.revision();
    let before = s.project().clone();
    let journal = fs::read(s.paths().journal_file()).unwrap();

    let err = s
        .execute(split(1), Author::Agent, None, Some(rev + 7))
        .unwrap_err();
    assert!(
        matches!(
            err,
            SessionError::Edit(EditError::RevisionMismatch { expected, actual })
                if expected == rev + 7 && actual == rev
        ),
        "{err:?}"
    );
    assert_eq!(*s.project(), before);
    assert_eq!(fs::read(s.paths().journal_file()).unwrap(), journal);

    // The right revision works (and `None` skips the check).
    s.execute(
        EditCommand::InsertClips {
            clips: vec![clip(20, V1, secs(0), secs(5))],
        },
        Author::Agent,
        None,
        Some(rev),
    )
    .unwrap();
    assert_eq!(s.revision(), rev + 1);
}

#[test]
fn a_failed_command_changes_nothing_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 10);
    let project_file = fs::read(s.paths().project_file()).unwrap();
    let journal = fs::read(s.paths().journal_file()).unwrap();
    let err = s
        .execute(
            EditCommand::Lift {
                ids: vec![ClipId(404)],
            },
            Author::User,
            None,
            None,
        )
        .unwrap_err();
    assert!(matches!(err, SessionError::Edit(EditError::UnknownClip(_))));
    assert_eq!(fs::read(s.paths().project_file()).unwrap(), project_file);
    assert_eq!(fs::read(s.paths().journal_file()).unwrap(), journal);
}

#[test]
fn close_releases_the_lock_at_once_and_refuses_later_edits() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    let paths = s.paths().clone();
    s.close();
    assert!(!paths.lock_file().exists());
    // Still alive (as a clone held elsewhere would be), yet read-only now.
    let err = s
        .execute(
            EditCommand::SetMetadata {
                title: Some("x".into()),
                description: None,
                tags: None,
            },
            Author::User,
            None,
            None,
        )
        .err()
        .unwrap();
    assert!(matches!(err, SessionError::ReadOnly), "{err:?}");
    let mut other = ProjectSession::open(dir.path()).unwrap();
    s.close(); // idempotent, leaves the new owner's lock alone
    assert_eq!(read_lock(other.paths()).unwrap().pid, std::process::id());
    other.close();
}

#[test]
fn the_lock_is_held_while_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    let paths = s.paths().clone();
    assert_eq!(read_lock(&paths).unwrap().pid, std::process::id());

    let err = ProjectSession::open(dir.path()).err().unwrap();
    assert!(
        matches!(err, SessionError::Lock(LockError::Held { .. })),
        "{err:?}"
    );
    // The failed attempt did not disturb the owner's lock.
    assert!(paths.lock_file().exists());

    s.set_api_port(5150).unwrap();
    assert_eq!(read_lock(&paths).unwrap().port, Some(5150));

    drop(s);
    assert!(!paths.lock_file().exists());
    ProjectSession::open(dir.path()).unwrap();
}

#[test]
fn create_refuses_an_existing_project() {
    let dir = tempfile::tempdir().unwrap();
    drop(new_session(dir.path()));
    let err = ProjectSession::create(dir.path(), settings())
        .err()
        .unwrap();
    assert!(
        matches!(err, SessionError::Io(io::IoError::AlreadyExists(_))),
        "{err:?}"
    );
    // The failed create released the lock again.
    ProjectSession::open(dir.path()).unwrap();
}

#[test]
fn snapshots_are_stable_and_refreshed() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    let first = s.snapshot();
    assert_eq!(*first, *s.project());
    insert(&mut s, 20, 0, 10);
    // The old snapshot is untouched; a new one sees the change.
    assert!(first.clips.is_empty());
    let second = s.snapshot();
    assert_eq!(second.clips.len(), 1);
    assert_eq!(second.revision, s.revision());
    // Failed commands do not refresh it.
    let _ = s.execute(EditCommand::Lift { ids: vec![] }, Author::User, None, None);
    assert!(Arc::ptr_eq(&second, &s.snapshot()));
}

#[test]
fn outcome_describes_the_change() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 10);
    let out = exec(&mut s, split(4));
    assert_eq!(out.revision, s.revision());
    assert_eq!(out.summary, "Split at 0:00:04.000");
    assert_eq!(out.diff.clips.added.len(), 1);
    assert_eq!(out.diff.clips.changed.len(), 1);
    assert!(out.diff.summary().contains("~ clip c20: duration"));
    // Trim notes come through.
    let out = exec(
        &mut s,
        EditCommand::Trim {
            clip: ClipId(20),
            edge: vodsmith_core::edit::Edge::Out,
            to: secs(3),
            ripple: false,
        },
    );
    assert!(out.notes.is_empty());
}

#[test]
fn agent_groups_through_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 20);
    let user_state = s.project().clone();

    let g = s.begin_group(Author::Agent, "Tidy up");
    let marker = |at, name: &str| EditCommand::AddMarker {
        at: secs(at),
        name: name.into(),
        kind: MarkerKind::Chapter,
    };
    s.execute(split(5), Author::Agent, Some(g), None).unwrap();
    s.execute(marker(2, "Intro"), Author::Agent, Some(g), None)
        .unwrap();
    // A group of the other author, or no such group, is refused up front.
    assert!(matches!(
        s.execute(split(9), Author::User, Some(g), None),
        Err(SessionError::GroupNotOpen(_))
    ));
    s.end_group(g);
    assert!(matches!(
        s.execute(split(9), Author::Agent, Some(g), None),
        Err(SessionError::GroupNotOpen(_))
    ));

    // One undo for the whole group.
    let out = s.undo_last_agent_group().unwrap();
    assert_eq!(out.summary, "Undo Tidy up");
    assert_eq!(s.project().clips, user_state.clips);
    assert!(s.project().markers.is_empty());
    assert_eq!(on_disk(dir.path()), *s.project());

    // A user edit on top blocks it (Q6).
    s.execute(split(3), Author::User, None, None).unwrap();
    assert!(matches!(
        s.undo_last_agent_group(),
        Err(SessionError::Stack(StackError::NotAgentGroup(_)))
    ));
}

#[test]
fn t24_lazy_group_label_names_the_applied_summary() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 20);
    let g = s.begin_group_lazy(Author::Agent, "Agent: ");
    // 1.0083 s snaps to 1.000 s.
    let at = vodsmith_core::time::Ns(1_008_300_000);
    s.execute(
        EditCommand::Split { at, clips: None },
        Author::Agent,
        Some(g),
        None,
    )
    .unwrap();
    s.end_group(g);
    let out = s.undo_last_agent_group().unwrap();
    assert_eq!(out.summary, "Undo Agent: Split at 0:00:01.000");
}

#[test]
fn group_timeout_uses_the_injected_clock() {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(0));
    let mut s = ProjectSession::create_with_clock(dir.path(), settings(), clock.clone()).unwrap();
    s.execute(
        EditCommand::AddAsset {
            asset: project_with_assets().assets[0].clone(),
        },
        Author::User,
        None,
        None,
    )
    .unwrap();
    let g = s.begin_group(Author::Agent, "g");
    clock.advance(vodsmith_core::journal::GROUP_IDLE_MS + 1);
    assert!(matches!(
        s.execute(
            EditCommand::InsertClips {
                clips: vec![clip(20, V1, secs(0), secs(5))]
            },
            Author::Agent,
            Some(g),
            None
        ),
        Err(SessionError::GroupNotOpen(_))
    ));
}

#[test]
fn a_failed_save_rolls_everything_back() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 10);
    exec(&mut s, split(4));
    s.undo().unwrap();
    let paths = s.paths().clone();
    let before = s.project().clone();
    let journal = fs::read(paths.journal_file()).unwrap();
    let entries = s.stack().entries().to_vec();
    let cursor = s.stack().cursor();
    assert!(s.stack().can_redo());

    // A directory where the temp file goes makes every save fail.
    fs::create_dir(paths.project_tmp_file()).unwrap();

    let err = s.execute(split(6), Author::User, None, None).unwrap_err();
    assert!(matches!(err, SessionError::Io(_)), "{err:?}");
    assert_eq!(*s.project(), before);
    assert_eq!(fs::read(paths.journal_file()).unwrap(), journal);
    // The stack, redo tail included, is as it was.
    assert_eq!(s.stack().cursor(), cursor);
    assert_eq!(s.stack().entries(), &entries[..]);
    assert!(s.stack().can_redo());

    let err = s.redo().unwrap_err();
    assert!(matches!(err, SessionError::Io(_)), "{err:?}");
    assert_eq!(s.stack().cursor(), cursor);
    let err = s.undo().unwrap_err();
    assert!(matches!(err, SessionError::Io(_)), "{err:?}");
    assert_eq!(*s.project(), before);
    assert_eq!(s.stack().cursor(), cursor);
    assert_eq!(fs::read(paths.journal_file()).unwrap(), journal);

    // Once the disk works again the session carries on and stays consistent.
    fs::remove_dir(paths.project_tmp_file()).unwrap();
    s.redo().unwrap().unwrap();
    s.undo().unwrap();
    exec(&mut s, split(6));
    s.undo().unwrap();
    let after = s.project().clone();
    drop(s);
    let s = ProjectSession::open(dir.path()).unwrap();
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    assert_eq!(*s.project(), after);
}

#[test]
fn a_failed_redo_save_restores_the_cursor() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 10);
    s.undo().unwrap();
    let paths = s.paths().clone();
    let before = s.project().clone();
    fs::create_dir(paths.project_tmp_file()).unwrap();
    assert!(s.redo().is_err());
    assert_eq!(*s.project(), before);
    assert!(s.stack().can_redo());
    fs::remove_dir(paths.project_tmp_file()).unwrap();
    s.redo().unwrap().unwrap();
    assert_eq!(s.project().clips.len(), 1);
}

#[test]
fn journal_compaction_happens_between_operations() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 20);
    exec(&mut s, split(5));
    s.undo().unwrap();
    s.set_journal_compact_threshold(1);
    // This command discards the redo tail and then triggers compaction.
    exec(&mut s, split(7));
    let journal = fs::read_to_string(s.paths().journal_file()).unwrap();
    // One `do` per live entry (AddAsset, insert, split) plus a checkpoint.
    assert_eq!(journal.lines().count(), 4, "{journal}");
    assert!(journal.lines().last().unwrap().contains("checkpoint"));
    let state = s.project().clone();
    drop(s);

    let mut s = ProjectSession::open(dir.path()).unwrap();
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    assert_eq!(*s.project(), state);
    s.undo().unwrap();
    assert_eq!(s.project().clips.len(), 1);
}

#[test]
fn undo_history_is_capped_and_compaction_does_not_run_on_every_edit() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 20);
    s.set_history_limits(30, u64::MAX);
    s.set_journal_compact_threshold(1);
    let mut compactions = 0;
    let mut last_size = s.journal_size().unwrap().0;
    for i in 0..120 {
        let cmd = EditCommand::AddMarker {
            at: secs(1) + vodsmith_core::time::Ns(i * 1_000_000),
            name: format!("m{i}"),
            kind: MarkerKind::Note,
        };
        exec(&mut s, cmd);
        let (size, _) = s.journal_size().unwrap();
        if size < last_size {
            compactions += 1;
        }
        last_size = size;
        assert!(s.stack().entries().len() <= 30);
    }
    // The next compaction waits for the file to double, and once the window
    // is full (30 entries) that is about every 30 edits.
    assert!((2..=10).contains(&compactions), "{compactions} compactions");
    let state = s.project().clone();
    drop(s);

    let mut s = ProjectSession::open(dir.path()).unwrap();
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    assert_eq!(*s.project(), state);
    // The limit is per session; reopened, the stack holds what the journal
    // kept since its last compaction (the 30-entry window and later edits),
    // and all of it undoes cleanly.
    let kept = s.stack().entries().len();
    assert!((30..=120).contains(&kept), "{kept}");
    let mut undone = 0;
    while s.undo().unwrap().is_some() {
        undone += 1;
    }
    assert_eq!(undone, kept);
}

#[test]
fn a_journal_that_is_one_record_ahead_is_repaired_on_open() {
    // The crash window in the documented write order: journal appended,
    // project not yet saved. Simulated by keeping the older project file.
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 10);
    let paths = s.paths().clone();
    let old_project = fs::read(paths.project_file()).unwrap();
    exec(&mut s, split(4));
    drop(s);
    fs::write(paths.project_file(), old_project).unwrap();

    let s = ProjectSession::open(dir.path()).unwrap();
    assert_eq!(s.warnings().len(), 1, "{:?}", s.warnings());
    assert_eq!(s.project().clips.len(), 1);
    // The undo stack matches the project: the dropped split is not on it.
    assert_eq!(s.stack().entries().len(), 2);
    assert_eq!(s.revision(), 2);
}

/// The undo history follows the project folder when it moves.
#[test]
fn undo_and_redo_after_moving_the_project_use_the_new_folder() {
    let t = tempfile::tempdir().unwrap();
    let old = t.path().join("old");
    let mut s = ProjectSession::create(&old, settings()).unwrap();
    fs::write(old.join("a.mp4"), b"a").unwrap();
    fs::write(old.join("b.mp4"), b"b").unwrap();
    fs::write(old.join("game.log"), b"log").unwrap();
    let mut asset = project_with_assets().assets[0].clone();
    asset.path = old.join("a.mp4");
    let id = asset.id;
    exec(&mut s, EditCommand::AddAsset { asset });
    exec(
        &mut s,
        EditCommand::RelinkAsset {
            asset: id,
            path: old.join("b.mp4"),
        },
    );
    exec(
        &mut s,
        EditCommand::AttachLog {
            path: old.join("game.log"),
            parser_id: "everquest".into(),
            character: None,
            offset: secs(0),
            applies_to: vec![id],
        },
    );
    drop(s);
    let new = t.path().join("new");
    fs::rename(&old, &new).unwrap();

    let mut s = ProjectSession::open(&new).unwrap();
    let asset_path = |s: &ProjectSession| s.project().assets[0].path.clone();
    assert_eq!(asset_path(&s), new.join("b.mp4"));
    assert_eq!(s.project().logs[0].path, new.join("game.log"));
    s.undo().unwrap(); // the log
    s.undo().unwrap(); // the relink
    assert_eq!(asset_path(&s), new.join("a.mp4"), "not old/a.mp4");
    s.redo().unwrap();
    assert_eq!(asset_path(&s), new.join("b.mp4"));
    s.redo().unwrap();
    assert_eq!(s.project().logs[0].path, new.join("game.log"));
    // AddAsset's own redo too.
    s.undo().unwrap();
    s.undo().unwrap();
    s.undo().unwrap();
    assert!(s.project().assets.is_empty());
    s.redo().unwrap();
    assert_eq!(asset_path(&s), new.join("a.mp4"));
    // And what was saved reads back under the new folder.
    drop(s);
    assert_eq!(on_disk(&new).assets[0].path, new.join("a.mp4"));
    let journal = fs::read_to_string(ProjectPaths::new(&new).journal_file()).unwrap();
    // (The undo labels keep the text they were made with.)
    let old_path = format!("\"path\":\"{}", old.display());
    assert!(!journal.contains(&old_path), "{journal}");
}

/// Turns a project made by this build into one as the app made it before the
/// rename to VODsmith: `project.cutline.json` and `.cutline/`.
fn make_legacy(dir: &Path) {
    fs::rename(
        dir.join("project.vodsmith.json"),
        dir.join("project.cutline.json"),
    )
    .unwrap();
    fs::rename(dir.join(".vodsmith"), dir.join(".cutline")).unwrap();
}

#[test]
fn a_new_project_gets_the_new_names() {
    let dir = tempfile::tempdir().unwrap();
    let s = new_session(dir.path());
    assert!(!s.paths().is_legacy());
    assert!(dir.path().join("project.vodsmith.json").is_file());
    assert!(dir.path().join(".vodsmith/lock").is_file());
    assert!(dir.path().join(".vodsmith/journal.jsonl").is_file());
    assert!(!dir.path().join("project.cutline.json").exists());
    assert!(!dir.path().join(".cutline").exists());
}

#[test]
fn a_legacy_project_opens_edits_and_keeps_its_names() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = new_session(dir.path());
    insert(&mut s, 20, 0, 10);
    drop(s);
    make_legacy(dir.path());

    let mut s = ProjectSession::open(dir.path()).unwrap();
    assert!(s.paths().is_legacy());
    assert_eq!(
        s.paths().project_file(),
        dir.path().join("project.cutline.json")
    );
    assert_eq!(s.paths().state_dir(), dir.path().join(".cutline"));
    // The lock and the undo journal are the old folder's.
    assert!(dir.path().join(".cutline/lock").is_file());
    assert!(s.stack().can_undo(), "the journal in .cutline/ is read");
    exec(&mut s, split(4));
    let edited = s.project().clone();
    drop(s);

    // Saved where it was; nothing under the new names.
    assert!(!dir.path().join("project.vodsmith.json").exists());
    assert!(!dir.path().join(".vodsmith").exists());
    let raw = fs::read_to_string(dir.path().join("project.cutline.json")).unwrap();
    assert!(raw.contains(&format!("\"revision\": {}", edited.revision)));
    assert_eq!(on_disk(dir.path()), edited);

    // And it stays legacy across reopens, with its history.
    let mut s = ProjectSession::open(dir.path()).unwrap();
    assert!(s.paths().is_legacy());
    assert_eq!(s.stack().undo_label().unwrap(), "Split at 0:00:04.000");
    s.undo().unwrap().unwrap();
    assert_eq!(s.project().clips.len(), 1);
    drop(s);
    assert!(!dir.path().join(".vodsmith").exists());
}
