use super::test_support::*;
use super::*;
use crate::edit::{EditCommand, EditError, Executor};
use crate::model::{Author, ClipId};
use crate::testutil::*;
use crate::time::Range;

fn lift(id: u64) -> EditCommand {
    EditCommand::Lift {
        ids: vec![ClipId(id)],
    }
}

#[test]
fn linear_undo_redo() {
    let initial = small_project();
    let mut s = Sim::new(initial.clone());
    s.user(split(5));
    let after_split = s.p.clone();
    s.user(lift(11));
    assert!(s.stack.can_undo() && !s.stack.can_redo());

    assert!(s.undo());
    assert!(same_content(&s.p, &after_split));
    assert!(s.undo());
    assert!(same_content(&s.p, &initial));
    assert!(!s.undo());
    assert!(!s.stack.can_undo() && s.stack.can_redo());

    assert!(s.redo());
    assert!(same_content(&s.p, &after_split));
    assert!(s.redo());
    assert!(!s.redo());
    // Every undo and redo bumped the revision (Q12): 2 + 2 + 2.
    assert_eq!(s.p.revision, 6);
}

#[test]
fn new_edit_discards_the_redo_tail() {
    let mut s = Sim::new(small_project());
    s.user(split(5));
    s.user(split(15));
    s.undo();
    assert!(s.stack.can_redo());
    s.user(lift(10));
    assert!(!s.stack.can_redo());
    assert_eq!(s.stack.entries().len(), 2);
    assert!(!s.redo());
}

#[test]
fn redo_recreates_the_same_ids() {
    let mut s = Sim::new(small_project());
    s.user(split(5));
    let after = s.p.clone();
    let ids: Vec<_> = after.clips.iter().map(|c| c.id).collect();
    // A later command refers to the id the split created.
    s.user(lift(ids[1].0));
    let final_state = s.p.clone();
    s.undo();
    s.undo();
    s.redo();
    assert!(same_content(&s.p, &after));
    s.redo();
    assert!(same_content(&s.p, &final_state));
}

#[test]
fn entries_have_summaries_and_labels() {
    let mut s = Sim::new(small_project());
    s.user(split(5));
    let e = &s.stack.entries()[0];
    assert_eq!(e.summary, "Split at 0:00:05.000");
    assert_eq!(e.seq, 1);
    assert_eq!(e.revision, 1);
    assert_eq!(e.timestamp_ms, 1_000_000);
    assert_eq!(s.stack.undo_label().unwrap(), "Split at 0:00:05.000");
    s.undo();
    assert_eq!(s.stack.redo_label().unwrap(), "Split at 0:00:05.000");
    assert_eq!(s.stack.undo_label(), None);
}

#[test]
fn undo_failure_leaves_everything_alone() {
    let mut s = Sim::new(small_project());
    s.user(split(5));
    // Break the project behind the stack's back.
    let rev = s.p.revision;
    s.p.clips.clear();
    let before = s.p.clone();
    let err = s.stack.undo(&mut s.p).unwrap_err();
    assert!(matches!(err, EditError::UnknownClip(_)), "{err:?}");
    assert_eq!(s.p, before);
    assert_eq!(s.stack.cursor(), 1);
    assert_eq!(rev, s.p.revision);
}

#[test]
fn group_is_one_step() {
    let initial = small_project();
    let mut s = Sim::new(initial.clone());
    let g = s.stack.begin_group(Author::Agent, "Remove ums");
    s.agent(split(5));
    s.agent(split(15));
    s.agent(lift(11));
    assert!(s.stack.end_group(g));
    assert_eq!(
        s.stack
            .entries()
            .iter()
            .filter(|e| e.group == Some(g))
            .count(),
        3
    );
    assert_eq!(s.stack.undo_label().unwrap(), "Remove ums");

    let after = s.p.clone();
    let rev = s.p.revision;
    assert!(s.undo());
    assert!(same_content(&s.p, &initial));
    assert_eq!(s.p.revision, rev + 1);
    assert!(!s.stack.can_undo());
    assert!(s.redo());
    assert!(same_content(&s.p, &after));
    assert_eq!(s.p.revision, rev + 2);
}

#[test]
fn user_edit_during_an_agent_group_is_its_own_step() {
    let initial = small_project();
    let mut s = Sim::new(initial.clone());
    let g = s.stack.begin_group(Author::Agent, "agent work");
    s.agent(split(5));
    let after_a1 = s.p.clone();
    s.user(split(15));
    let after_u1 = s.p.clone();
    s.agent(lift(11));
    assert_eq!(s.stack.entries()[1].group, None);
    assert_eq!(s.stack.entries()[2].group, Some(g));
    s.stack.end_group(g);

    // Strict reverse order of steps.
    assert!(s.undo());
    assert!(same_content(&s.p, &after_u1));
    assert!(s.undo());
    assert!(same_content(&s.p, &after_a1));
    assert!(s.undo());
    assert!(same_content(&s.p, &initial));
}

#[test]
fn groups_close_after_idle_time() {
    let mut s = Sim::new(small_project());
    let g = s.stack.begin_group(Author::Agent, "g");
    s.agent(split(5));
    // Exactly 60 s of silence keeps it open, and activity restarts the clock.
    s.clock.advance(GROUP_IDLE_MS);
    assert!(s.stack.is_group_open(g));
    s.agent(split(15));
    s.clock.advance(GROUP_IDLE_MS);
    s.agent(lift(10));
    assert!(s.stack.entries().iter().all(|e| e.group == Some(g)));
    // One millisecond longer closes it; the next entry is its own step.
    s.clock.advance(GROUP_IDLE_MS + 1);
    assert!(!s.stack.is_group_open(g));
    s.agent(lift(11));
    assert_eq!(s.stack.entries()[3].group, None);
    // end_group on a closed group is harmless.
    assert!(!s.stack.end_group(g));
}

#[test]
fn groups_are_per_author_and_replaced_by_begin() {
    let mut s = Sim::new(small_project());
    let ga = s.stack.begin_group(Author::Agent, "a");
    let gu = s.stack.begin_group(Author::User, "u");
    assert_ne!(ga, gu);
    s.agent(split(5));
    s.user(split(15));
    assert_eq!(s.stack.entries()[0].group, Some(ga));
    assert_eq!(s.stack.entries()[1].group, Some(gu));
    // A new group by the same author closes the old one.
    let ga2 = s.stack.begin_group(Author::Agent, "a2");
    assert!(!s.stack.is_group_open(ga));
    assert!(s.stack.is_group_open(ga2));
    assert!(s.stack.is_group_open(gu));
}

#[test]
fn undo_last_agent_group_rules() {
    let mut s = Sim::new(small_project());
    // Empty stack.
    assert_eq!(
        s.stack.undo_last_agent_group(&mut s.p),
        Err(StackError::NothingToUndo)
    );

    // User edit on top: refused, with a reason.
    s.user(split(5));
    let before = s.p.clone();
    let err = s.stack.undo_last_agent_group(&mut s.p).unwrap_err();
    assert!(
        matches!(&err, StackError::NotAgentGroup(m) if m.contains("user edit")),
        "{err}"
    );
    assert_eq!(s.p, before);

    // Ungrouped agent edit: also refused.
    s.agent(split(15));
    assert_eq!(s.stack.top_group_author(), None);
    let err = s.stack.undo_last_agent_group(&mut s.p).unwrap_err();
    assert!(
        matches!(&err, StackError::NotAgentGroup(m) if m.contains("not part of an agent group")),
        "{err}"
    );

    // Agent group on top: allowed.
    let g = s.stack.begin_group(Author::Agent, "cleanup");
    s.agent(lift(10));
    s.stack.end_group(g);
    assert_eq!(s.stack.top_group_author(), Some(Author::Agent));
    let applied = s.stack.undo_last_agent_group(&mut s.p).unwrap();
    assert_eq!(applied.summary, "Undo cleanup");
    assert_eq!(s.stack.top_group_author(), None);

    // A user edit after an agent group blocks it (Q6) until undone.
    let g = s.stack.begin_group(Author::Agent, "more");
    s.agent(lift(10));
    s.stack.end_group(g);
    s.user(split(16));
    let err = s.stack.undo_last_agent_group(&mut s.p).unwrap_err();
    assert!(
        matches!(&err, StackError::NotAgentGroup(m) if m.contains("user edit")),
        "{err}"
    );
    s.stack.undo(&mut s.p).unwrap();
    assert!(s.stack.undo_last_agent_group(&mut s.p).is_ok());
}

#[test]
fn replaying_forward_commands_reproduces_the_project() {
    let initial = small_project();
    let mut s = Sim::new(initial.clone());
    s.user(split(5));
    s.user(split(15));
    s.user(lift(11));
    s.undo();
    s.user(EditCommand::RippleDelete {
        range: Range::new(secs(2), secs(4)),
    });
    s.undo();
    s.redo();
    let mut replay = initial;
    for e in &s.stack.entries()[..s.stack.cursor()] {
        Executor::execute(&mut replay, e.forward.clone(), e.author).unwrap();
    }
    assert!(same_content(&replay, &s.p));
}

// The randomized do/undo/redo/group model test lives in
// `tests/model_props.rs`, together with the tests of every other command.

#[test]
fn step_counts_treat_a_group_as_one_step() {
    let mut s = Sim::new(small_project());
    s.user(split(2));
    let g = s.stack.begin_group(Author::Agent, "three");
    s.agent(split(5));
    s.agent(split(15));
    s.agent(lift(11));
    s.stack.end_group(g);
    assert_eq!(s.stack.cursor(), 4);
    assert_eq!((s.stack.undo_steps(), s.stack.redo_steps()), (2, 0));
    assert!(s.undo());
    assert_eq!((s.stack.undo_steps(), s.stack.redo_steps()), (1, 1));
    assert!(s.undo());
    assert_eq!((s.stack.undo_steps(), s.stack.redo_steps()), (0, 2));
}

#[test]
fn open_group_of_names_the_open_group() {
    let mut s = Sim::new(small_project());
    assert!(s.stack.open_group_of(Author::Agent).is_none());
    let g = s.stack.begin_group(Author::Agent, "tidy");
    assert_eq!(
        s.stack.open_group_of(Author::Agent),
        Some((g, "tidy".to_string()))
    );
    assert!(s.stack.open_group_of(Author::User).is_none());
}

/// Records `n` splits by `author` at distinct times past `from` seconds.
fn splits_by(s: &mut Sim, author: Author, from: i64, n: i64) {
    for i in 0..n {
        let cmd = EditCommand::Split {
            at: secs(from) + crate::time::Ns(i * 100_000_000),
            clips: None,
        };
        s.exec(cmd, author);
    }
}

fn splits(s: &mut Sim, from: i64, n: i64) {
    splits_by(s, Author::User, from, n);
}

#[test]
fn trim_history_drops_the_oldest_steps_and_keeps_undo_working() {
    let mut s = Sim::new(small_project());
    splits(&mut s, 1, 6);
    s.stack.set_max_entries(4);
    let kept: Vec<_> = s.stack.entries()[2..].to_vec();
    assert_eq!(s.stack.trim_history(), 2);
    assert_eq!(s.stack.entries(), &kept[..]);
    assert_eq!(s.stack.cursor(), 4);
    // The four kept steps undo back to the state after the second split.
    let mut undone = 0;
    while s.undo() {
        undone += 1;
    }
    assert_eq!(undone, 4);
    assert!(same_content(&s.p, &s.states[2]));
    // Trimming again does nothing.
    assert_eq!(s.stack.trim_history(), 0);
}

#[test]
fn trim_history_never_splits_a_group_or_drops_the_top_step() {
    let mut s = Sim::new(small_project());
    let g = s.stack.begin_group(Author::Agent, "batch");
    splits_by(&mut s, Author::Agent, 1, 3);
    s.stack.end_group(g);
    let g = s.stack.begin_group(Author::User, "mine");
    splits(&mut s, 5, 3);
    s.stack.end_group(g);
    s.user(lift(11));

    // Dropping one entry would split the first group: the whole group goes.
    s.stack.set_max_entries(6);
    assert_eq!(s.stack.trim_history(), 3);
    assert_eq!(s.stack.entries().len(), 4);
    assert_eq!(s.stack.undo_steps(), 2);

    // With a limit of 1 the second group goes, but the top step stays.
    s.stack.set_max_entries(1);
    assert_eq!(s.stack.trim_history(), 3);
    assert_eq!(s.stack.entries().len(), 1);
    assert!(s.undo());
    assert!(!s.stack.can_undo());

    // A single step larger than the limit is kept whole.
    let mut s = Sim::new(small_project());
    let g = s.stack.begin_group(Author::User, "big");
    splits(&mut s, 1, 5);
    s.stack.end_group(g);
    s.stack.set_max_entries(2);
    assert_eq!(s.stack.trim_history(), 0);
    assert_eq!(s.stack.undo_steps(), 1);
}

#[test]
fn trim_history_leaves_the_redo_tail_alone() {
    let mut s = Sim::new(small_project());
    splits(&mut s, 1, 5);
    s.undo();
    s.undo();
    s.stack.set_max_entries(3);
    // Two applied steps can drop one; the two redo entries stay.
    assert_eq!(s.stack.trim_history(), 2);
    assert_eq!(s.stack.cursor(), 1);
    assert_eq!(s.stack.redo_steps(), 2);
    assert!(s.redo() && s.redo());
    assert!(same_content(&s.p, &s.states[5]));
}
