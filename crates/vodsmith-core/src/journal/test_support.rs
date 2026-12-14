//! Helpers shared by the journal tests.

use std::sync::Arc;

use super::{JournalFile, ManualClock, UndoStack};
use crate::edit::{EditCommand, Executor};
use crate::journal::Clock;
use crate::model::{Author, Project};
use crate::testutil::*;

/// A project, its undo stack and a fake clock, driven the way the session
/// will drive them: execute, record.
pub struct Sim {
    pub p: Project,
    pub stack: UndoStack,
    pub clock: Arc<ManualClock>,
    pub file: Option<JournalFile>,
    /// `states[r]` is the project content at revision `r`.
    pub states: Vec<Project>,
}

impl Sim {
    pub fn new(p: Project) -> Sim {
        let clock = Arc::new(ManualClock::new(1_000_000));
        Sim {
            stack: UndoStack::with_clock(clock.clone() as Arc<dyn Clock>),
            states: vec![p.clone()],
            p,
            clock,
            file: None,
        }
    }

    pub fn with_file(mut self, stack: UndoStack, file: JournalFile) -> Sim {
        self.stack = stack;
        self.file = Some(file);
        self
    }

    pub fn exec(&mut self, cmd: EditCommand, author: Author) {
        let applied = Executor::execute(&mut self.p, cmd, author).expect("command applies");
        let entry = self.stack.record(applied).clone();
        if let Some(f) = &mut self.file {
            f.log_do(&entry).unwrap();
        }
        self.states.push(self.p.clone());
    }

    pub fn user(&mut self, cmd: EditCommand) {
        self.exec(cmd, Author::User);
    }

    pub fn agent(&mut self, cmd: EditCommand) {
        self.exec(cmd, Author::Agent);
    }

    pub fn undo(&mut self) -> bool {
        let seq = self.stack.next_undo_seq();
        match self.stack.undo(&mut self.p).unwrap() {
            Some(a) => {
                if let Some(f) = &mut self.file {
                    f.log_undo(seq.unwrap(), a.revision).unwrap();
                }
                self.states.push(self.p.clone());
                true
            }
            None => false,
        }
    }

    pub fn redo(&mut self) -> bool {
        let seq = self.stack.next_redo_seq();
        match self.stack.redo(&mut self.p).unwrap() {
            Some(a) => {
                if let Some(f) = &mut self.file {
                    f.log_redo(seq.unwrap(), a.revision).unwrap();
                }
                self.states.push(self.p.clone());
                true
            }
            None => false,
        }
    }
}

/// A project with a few clips to edit: c10 [0,10) and c11 [10,20) on V1.
pub fn small_project() -> Project {
    let mut p = project_with_assets();
    insert(
        &mut p,
        vec![
            clip(10, V1, secs(0), secs(10)),
            crate::model::Clip {
                source_in: secs(20),
                ..clip(11, V1, secs(10), secs(10))
            },
        ],
    );
    p.revision = 0;
    p
}

pub fn split(at: i64) -> EditCommand {
    EditCommand::Split {
        at: secs(at),
        clips: None,
    }
}
