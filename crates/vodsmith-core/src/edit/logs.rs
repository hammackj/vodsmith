//! `AttachLog`, `SetLogOffset`, `DetachLog` and the primitive `RestoreLog`.
//!
//! A log is attached to assets; `offset` corrects the clock skew between the
//! game log and the recording (see [`LogAttachment`]). Removing an asset does
//! not touch logs that mention it: the events job skips assets that no longer
//! exist.

use std::path::PathBuf;

use crate::model::{AssetId, LogAttachment, LogId, Project};
use crate::time::Ns;

use super::{EditCommand, EditError};

pub(super) fn attach_log(
    p: &mut Project,
    path: PathBuf,
    parser_id: String,
    character: Option<String>,
    offset: Ns,
    mut applies_to: Vec<AssetId>,
) -> Result<EditCommand, EditError> {
    if path.as_os_str().is_empty() {
        return Err(EditError::InvalidArgument("a log needs a path"));
    }
    if parser_id.trim().is_empty() {
        return Err(EditError::InvalidArgument("a log needs a parser id"));
    }
    if applies_to.is_empty() {
        return Err(EditError::InvalidArgument(
            "a log must apply to at least one asset",
        ));
    }
    applies_to.sort();
    applies_to.dedup();
    for a in &applies_to {
        if p.asset(*a).is_none() {
            return Err(EditError::UnknownAsset(*a));
        }
    }
    let id = LogId(p.alloc_id());
    p.logs.push(LogAttachment {
        id,
        path,
        parser_id,
        character,
        offset_ns: offset,
        applies_to,
    });
    Ok(EditCommand::DetachLog { id })
}

pub(super) fn set_log_offset(
    p: &mut Project,
    id: LogId,
    offset: Ns,
) -> Result<EditCommand, EditError> {
    let log = p
        .logs
        .iter_mut()
        .find(|l| l.id == id)
        .ok_or(EditError::UnknownLog(id))?;
    if log.offset_ns == offset {
        return Err(EditError::NothingToDo);
    }
    let old = std::mem::replace(&mut log.offset_ns, offset);
    Ok(EditCommand::SetLogOffset { id, offset: old })
}

pub(super) fn detach_log(p: &mut Project, id: LogId) -> Result<EditCommand, EditError> {
    let i = p
        .logs
        .iter()
        .position(|l| l.id == id)
        .ok_or(EditError::UnknownLog(id))?;
    Ok(EditCommand::RestoreLog {
        log: p.logs.remove(i),
    })
}

pub(super) fn restore_log(p: &mut Project, log: LogAttachment) -> Result<EditCommand, EditError> {
    if p.logs.iter().any(|l| l.id == log.id) {
        return Err(EditError::DuplicateLog(log.id));
    }
    if super::used_ids(p, &Default::default()).contains(&log.id.0) {
        return Err(EditError::IdInUse(log.id.0));
    }
    let id = log.id;
    p.logs.push(log);
    Ok(EditCommand::DetachLog { id })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Author;
    use crate::testutil::*;

    fn attach(offset: Ns, assets: Vec<AssetId>) -> EditCommand {
        EditCommand::AttachLog {
            path: "/logs/eqlog_Bob_srv.txt".into(),
            parser_id: "eq".into(),
            character: Some("Bob".into()),
            offset,
            applies_to: assets,
        }
    }

    fn with_log() -> Project {
        let mut p = project_with_assets();
        run(&mut p, attach(secs(5), vec![BROLL, GAME, GAME]));
        p
    }

    #[test]
    fn attach_round_trip_sorts_and_dedups_assets() {
        let p = project_with_assets();
        let after = assert_round_trip(&p, attach(secs(5), vec![BROLL, GAME, GAME]));
        assert_eq!(after.logs.len(), 1);
        let l = &after.logs[0];
        assert_eq!(l.applies_to, [GAME, BROLL]);
        assert_eq!(l.offset_ns, secs(5));
        assert_eq!(l.character.as_deref(), Some("Bob"));
        assert_eq!(l.id, LogId(7));
    }

    #[test]
    fn attach_redo_restores_the_same_id() {
        let mut p = project_with_assets();
        let applied =
            crate::edit::Executor::execute(&mut p, attach(Ns::ZERO, vec![GAME]), Author::User)
                .unwrap();
        assert!(matches!(applied.command, EditCommand::RestoreLog { .. }));
        assert_eq!(applied.summary, "Attach log eqlog_Bob_srv.txt to a5");
        crate::edit::Executor::execute(&mut p, applied.inverse, Author::User).unwrap();
        crate::edit::Executor::execute(&mut p, applied.command, Author::User).unwrap();
        assert_eq!(p.logs[0].id, LogId(7));
    }

    #[test]
    fn set_offset_round_trip_including_negative() {
        let p = with_log();
        let id = p.logs[0].id;
        let after = assert_round_trip(
            &p,
            EditCommand::SetLogOffset {
                id,
                offset: secs(-3),
            },
        );
        assert_eq!(after.logs[0].offset_ns, secs(-3));
    }

    #[test]
    fn detach_round_trip() {
        let p = with_log();
        let id = p.logs[0].id;
        let after = assert_round_trip(&p, EditCommand::DetachLog { id });
        assert!(after.logs.is_empty());
    }

    #[test]
    fn restore_round_trip() {
        let p = with_log();
        let mut log = p.logs[0].clone();
        log.id = LogId(15);
        let mut q = p.clone();
        q.next_id = 20;
        let after = assert_round_trip(&q, EditCommand::RestoreLog { log });
        assert_eq!(after.logs.len(), 2);
    }

    #[test]
    fn validation() {
        let p = with_log();
        let id = p.logs[0].id;
        let fails = |cmd: EditCommand| {
            let mut w = p.clone();
            cmd.apply(&mut w).unwrap_err()
        };
        assert_eq!(
            fails(attach(Ns::ZERO, vec![AssetId(99)])),
            EditError::UnknownAsset(AssetId(99))
        );
        assert!(matches!(
            fails(attach(Ns::ZERO, vec![])),
            EditError::InvalidArgument(_)
        ));
        assert_eq!(
            fails(EditCommand::SetLogOffset {
                id: LogId(99),
                offset: Ns::ZERO
            }),
            EditError::UnknownLog(LogId(99))
        );
        assert_eq!(
            fails(EditCommand::SetLogOffset {
                id,
                offset: secs(5)
            }),
            EditError::NothingToDo
        );
        assert_eq!(
            fails(EditCommand::DetachLog { id: LogId(99) }),
            EditError::UnknownLog(LogId(99))
        );
        assert_eq!(
            fails(EditCommand::RestoreLog {
                log: p.logs[0].clone()
            }),
            EditError::DuplicateLog(id)
        );
    }
}
