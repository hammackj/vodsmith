//! `Slip` and `Duplicate`.
//!
//! `Slip` moves the source window of a clip and its linked clips without
//! touching the timeline; the shift is snapped and clamped to the source
//! bounds of every member (reported in the notes).
//!
//! `Duplicate` copies clips (plus their linked partners) with new ids and a
//! new link group per original group. The copies keep their tracks and
//! relative offsets; the earliest copy starts at `at` (default: right after
//! the latest end of the originals). Like a move, copies overwrite whatever
//! they land on.

use std::collections::HashSet;

use crate::model::{Clip, ClipId, Project, TrackId};
use crate::time::Ns;

use super::plan::{Span, Work, expand_linked};
use super::{EditCommand, EditError};

pub(super) fn slip(
    p: &mut Project,
    clip: ClipId,
    delta: Ns,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    p.clip(clip).ok_or(EditError::UnknownClip(clip))?;
    let group = p.linked(clip);
    let mut w = Work::new(p);
    let wanted = w.frame(delta);

    // The shift keeps every member's source window inside its asset.
    let (mut lo, mut hi) = (i64::MIN, i64::MAX);
    for id in &group {
        let c = p.clip(*id).expect("linked clips exist");
        if c.is_title() {
            return Err(EditError::InvalidClip {
                clip: c.id,
                reason: "titles have no source to slip",
            });
        }
        let sp = w.span(c);
        let asset = p.asset(c.asset).ok_or(EditError::UnknownAsset(c.asset))?;
        lo = lo.max(-sp.src);
        // Largest source start such that src + duration fits in the asset.
        let latest = p
            .settings
            .fps
            .ns_to_frame_floor(asset.duration - c.source_len());
        hi = hi.min(latest - sp.src);
    }
    let used = wanted.clamp(lo.min(0), hi.max(0));
    if used != wanted {
        notes.push(format!(
            "slip of {clip} clamped to {}",
            w.ns(used).to_clock()
        ));
    }
    if used == 0 {
        return Err(EditError::Nothing(if wanted == 0 {
            "the slip is zero frames".to_string()
        } else {
            format!("{clip} cannot slip further: its source window is already at the limit")
        }));
    }
    for id in &group {
        let mut c = w.get(*id).clone();
        let mut sp = w.span(&c);
        sp.src += used;
        w.put(&mut c, sp);
        *w.get(*id) = c;
    }
    w.commit(p)
}

pub(super) fn duplicate(
    p: &mut Project,
    ids: Vec<ClipId>,
    at: Option<Ns>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let originals = expand_linked(p, &ids)?;
    let mut w = Work::new(p);

    let spans: Vec<Span> = originals
        .iter()
        .map(|id| w.span(p.clip(*id).expect("exists")))
        .collect();
    let first = spans.iter().map(|s| s.start).min().unwrap_or(0);
    let last = spans.iter().map(|s| s.end()).max().unwrap_or(0);
    let mut target = at.map_or(last, |t| w.frame(t));
    if target < 0 {
        target = 0;
        notes.push("duplicate position clamped to the start of the timeline".to_string());
    }
    let shift = target - first;

    let mut copies: Vec<Clip> = Vec::with_capacity(originals.len());
    for id in &originals {
        let mut c = p.clip(*id).expect("exists").clone();
        c.id = ClipId(w.alloc());
        let mut sp = w.span(&c);
        sp.start += shift;
        w.put(&mut c, sp);
        w.copy_effects(*id, c.id, Ns::ZERO, c.duration);
        copies.push(c);
    }
    let copy_ids: HashSet<ClipId> = copies.iter().map(|c| c.id).collect();
    let mut landings: Vec<(TrackId, i64, i64)> = Vec::new();
    for c in &copies {
        let sp = w.span(c);
        landings.push((c.track, sp.start, sp.end()));
    }
    w.clips.extend(copies);
    for (track, s, e) in landings {
        let tracks = HashSet::from([track]);
        // Splitting an overwritten clip makes new right halves too.
        let new = w.clear_span(Some(&tracks), s, e, &copy_ids);
        w.regroup_new(&new);
    }
    // The copies carry their originals' groups; give each set a new one.
    w.regroup_new(&copy_ids);
    w.commit(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LinkId;
    use crate::testutil::*;

    fn slip_cmd(clip: u64, delta: Ns) -> EditCommand {
        EditCommand::Slip {
            clip: ClipId(clip),
            delta,
        }
    }

    fn linked() -> Project {
        let mut p = project_with_assets();
        let mk = |id, track| Clip {
            source_in: secs(10),
            link_group: Some(LinkId(90)),
            ..clip(id, track, secs(5), secs(4))
        };
        insert(&mut p, vec![mk(10, V1), mk(11, A1), mk(12, A2)]);
        p
    }

    #[test]
    fn slip_moves_only_the_source_window() {
        let p = linked();
        let after = assert_round_trip(&p, slip_cmd(10, secs(3)));
        for id in [10, 11, 12] {
            let c = after.clip(ClipId(id)).unwrap();
            assert_eq!(c.source_in, secs(13));
            assert_eq!((c.timeline_start, c.duration), (secs(5), secs(4)));
        }
        assert_round_trip(&p, slip_cmd(10, secs(-3)));
        assert_round_trip(&p, slip_cmd(11, frames(-1)));
    }

    #[test]
    fn slip_clamps_to_the_source() {
        let p = linked();
        let mut w = p.clone();
        let a = crate::edit::Executor::execute(
            &mut w,
            slip_cmd(10, secs(-100)),
            crate::model::Author::User,
        )
        .unwrap();
        assert_eq!(w.clip(ClipId(10)).unwrap().source_in, secs(0));
        assert_eq!(a.notes.len(), 1);
        // GAME is 60 s, the clip 4 s long: latest source_in is 56 s.
        let mut w = p.clone();
        crate::edit::Executor::execute(&mut w, slip_cmd(12, secs(100)), crate::model::Author::User)
            .unwrap();
        assert_eq!(w.clip(ClipId(12)).unwrap().source_in, secs(56));
        assert_round_trip(&p, slip_cmd(10, secs(100)));
        // Already at the limit: nothing to do.
        let mut at_limit = p.clone();
        let _ = slip_cmd(10, secs(-100)).apply(&mut at_limit).unwrap();
        assert!(matches!(
            slip_cmd(10, secs(-100)).apply(&mut at_limit),
            Err(EditError::Nothing(m)) if m.contains("limit")
        ));
    }

    #[test]
    fn slip_errors() {
        let p = linked();
        assert_eq!(
            slip_cmd(99, secs(1)).apply(&mut p.clone()),
            Err(EditError::UnknownClip(ClipId(99)))
        );
        assert!(matches!(
            slip_cmd(10, Ns::ZERO).apply(&mut p.clone()),
            Err(EditError::Nothing(_))
        ));
    }

    #[test]
    fn duplicate_default_position_and_groups() {
        let p = linked();
        let cmd = EditCommand::Duplicate {
            ids: vec![ClipId(11)],
            at: None,
        };
        let after = assert_round_trip(&p, cmd);
        assert_eq!(after.clips.len(), 6);
        let copy = after
            .clips
            .iter()
            .find(|c| c.track == V1 && c.id.0 > 12)
            .unwrap();
        assert_eq!(copy.timeline_start, secs(9));
        assert_eq!(copy.source_in, secs(10));
        let group = copy.link_group.unwrap();
        assert_ne!(group, LinkId(90));
        assert_eq!(after.linked(copy.id).len(), 3);
        assert_eq!(after.linked(ClipId(10)).len(), 3);
    }

    #[test]
    fn duplicate_overwrites_at_the_target() {
        let mut p = linked();
        insert(&mut p, vec![clip(20, V1, secs(20), secs(10))]);
        // Copy lands at [22, 26) on V1 (and the audio tracks): c20 is split.
        let cmd = EditCommand::Duplicate {
            ids: vec![ClipId(10)],
            at: Some(secs(22)),
        };
        let after = assert_round_trip(&p, cmd);
        let v1: Vec<_> = after
            .clips_on_track(V1)
            .iter()
            .map(|c| (c.timeline_start, c.duration))
            .collect();
        assert_eq!(
            v1,
            [
                (secs(5), secs(4)),
                (secs(20), secs(2)),
                (secs(22), secs(4)),
                (secs(26), secs(4)),
            ]
        );
    }

    #[test]
    fn duplicate_unlinked_clip_stays_unlinked_and_errors() {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(2))]);
        let after = assert_round_trip(
            &p,
            EditCommand::Duplicate {
                ids: vec![ClipId(10)],
                at: Some(secs(5)),
            },
        );
        assert!(after.clips.iter().all(|c| c.link_group.is_none()));
        assert_eq!(
            EditCommand::Duplicate {
                ids: vec![],
                at: None
            }
            .apply(&mut p.clone()),
            Err(EditError::NothingToDo)
        );
        assert_eq!(
            EditCommand::Duplicate {
                ids: vec![ClipId(99)],
                at: None
            }
            .apply(&mut p.clone()),
            Err(EditError::UnknownClip(ClipId(99)))
        );
    }

    #[test]
    fn r07_clamped_slip_labels_show_the_applied_delta() {
        let mut p = linked();
        let a = crate::edit::Executor::execute(
            &mut p,
            slip_cmd(10, secs(-50)),
            crate::model::Author::User,
        )
        .unwrap();
        assert_eq!(a.summary, "Slip c10 by -0:00:10.000");
    }
}
