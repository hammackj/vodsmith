//! `Link` and `Unlink`.
//!
//! Groups of one never persist: unlinking (or linking a clip out of an old
//! group) dissolves any group left with a single member.

use std::collections::HashSet;

use crate::model::{ClipId, LinkId, Project};

use super::plan::Work;
use super::{EditCommand, EditError};

pub(super) fn link(p: &mut Project, ids: Vec<ClipId>) -> Result<EditCommand, EditError> {
    let unique: HashSet<ClipId> = ids.iter().copied().collect();
    for id in &unique {
        p.clip(*id).ok_or(EditError::UnknownClip(*id))?;
    }
    if unique.len() < 2 {
        return Err(EditError::InvalidArgument(
            "linking needs at least two clips",
        ));
    }
    let clips: Vec<_> = unique.iter().filter_map(|id| p.clip(*id)).collect();
    let first = clips[0];
    if clips
        .iter()
        .any(|c| (c.timeline_start, c.duration) != (first.timeline_start, first.duration))
    {
        return Err(EditError::InvalidArgument(
            "linked clips must have the same start and duration",
        ));
    }
    let tracks: HashSet<_> = clips.iter().map(|c| c.track).collect();
    if tracks.len() != clips.len() {
        return Err(EditError::InvalidArgument(
            "linked clips must be on different tracks",
        ));
    }

    let mut w = Work::new(p);
    let group = LinkId(w.alloc());
    for c in &mut w.clips {
        if unique.contains(&c.id) {
            c.link_group = Some(group);
            // The new group is made of clips with the same range.
            c.jl = Default::default();
        }
    }
    // Commit dissolves groups the clips left behind with one member. If the
    // clips were already exactly one group, nothing but the id changes; treat
    // that as nothing to do.
    let same = clips
        .iter()
        .all(|c| c.link_group.is_some() && c.link_group == first.link_group)
        && p.linked(first.id).len() == clips.len();
    if same {
        return Err(EditError::NothingToDo);
    }
    w.commit(p)
}

pub(super) fn unlink(p: &mut Project, ids: Vec<ClipId>) -> Result<EditCommand, EditError> {
    let unique: HashSet<ClipId> = ids.iter().copied().collect();
    for id in &unique {
        p.clip(*id).ok_or(EditError::UnknownClip(*id))?;
    }
    let mut w = Work::new(p);
    for c in &mut w.clips {
        if unique.contains(&c.id) {
            c.link_group = None;
        }
    }
    w.commit(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::check_invariants;
    use crate::testutil::*;

    fn pair() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(4)),
                clip(11, A1, secs(0), secs(4)),
                clip(12, A2, secs(0), secs(4)),
                clip(13, V1, secs(4), secs(4)),
            ],
        );
        p
    }

    fn link_cmd(ids: &[u64]) -> EditCommand {
        EditCommand::Link {
            ids: ids.iter().map(|i| ClipId(*i)).collect(),
        }
    }

    #[test]
    fn link_and_unlink_round_trip() {
        let p = pair();
        let linked = assert_round_trip(&p, link_cmd(&[10, 11, 12]));
        assert_eq!(linked.linked(ClipId(10)).len(), 3);
        // The new id comes from the shared counter.
        assert_eq!(
            linked.clip(ClipId(10)).unwrap().link_group,
            Some(LinkId(p.next_id))
        );
        assert_eq!(linked.next_id, p.next_id + 1);

        let unlinked = assert_round_trip(
            &linked,
            EditCommand::Unlink {
                ids: vec![ClipId(10), ClipId(11), ClipId(12)],
            },
        );
        assert!(unlinked.clips.iter().all(|c| c.link_group.is_none()));
    }

    #[test]
    fn unlinking_one_of_two_dissolves_the_group() {
        let p = pair();
        let mut linked = p.clone();
        run(&mut linked, link_cmd(&[10, 11]));
        let after = assert_round_trip(
            &linked,
            EditCommand::Unlink {
                ids: vec![ClipId(11)],
            },
        );
        assert_eq!(after.clip(ClipId(10)).unwrap().link_group, None);
        check_invariants(&after).unwrap();
        // Unlinking one of three leaves the other two linked.
        let mut three = p.clone();
        run(&mut three, link_cmd(&[10, 11, 12]));
        let after = assert_round_trip(
            &three,
            EditCommand::Unlink {
                ids: vec![ClipId(12)],
            },
        );
        assert_eq!(after.linked(ClipId(10)).len(), 2);
    }

    #[test]
    fn relinking_a_clip_leaves_no_singleton_behind() {
        let mut p = pair();
        run(&mut p, link_cmd(&[10, 11]));
        // 11 moves from its pair into a new one with 12: 10 is alone.
        let after = assert_round_trip(&p, link_cmd(&[11, 12]));
        assert_eq!(after.clip(ClipId(10)).unwrap().link_group, None);
        assert_eq!(after.linked(ClipId(11)).len(), 2);
    }

    #[test]
    fn link_errors() {
        let p = pair();
        let err = |cmd: EditCommand| cmd.apply(&mut p.clone()).unwrap_err();
        assert!(matches!(
            err(link_cmd(&[10])),
            EditError::InvalidArgument(_)
        ));
        assert!(matches!(
            err(link_cmd(&[10, 10])),
            EditError::InvalidArgument(_)
        ));
        assert_eq!(err(link_cmd(&[10, 99])), EditError::UnknownClip(ClipId(99)));
        // Different start.
        assert!(matches!(
            err(link_cmd(&[11, 13])),
            EditError::InvalidArgument(_)
        ));
        // Already exactly one group.
        let mut linked = p.clone();
        run(&mut linked, link_cmd(&[10, 11]));
        assert_eq!(
            link_cmd(&[10, 11]).apply(&mut linked.clone()),
            Err(EditError::NothingToDo)
        );
        // Unlink with nothing linked.
        assert_eq!(
            EditCommand::Unlink {
                ids: vec![ClipId(10)]
            }
            .apply(&mut p.clone()),
            Err(EditError::NothingToDo)
        );
        assert_eq!(
            EditCommand::Unlink { ids: vec![] }.apply(&mut p.clone()),
            Err(EditError::NothingToDo)
        );
    }

    #[test]
    fn rejected_link_leaves_next_id_alone() {
        let p = pair();
        let mut work = p.clone();
        let _ = link_cmd(&[11, 13]).apply(&mut work);
        assert_eq!(work, p);
    }
}
