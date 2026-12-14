//! Selection model. Lives in app state; edit actions
//! read it. Click selects a clip and its linked partners, Shift-click adds,
//! a marquee on empty lane area selects a time range, Esc clears.

use std::collections::BTreeSet;

use vodsmith_core::model::{ClipId, CutId, CutStatus, MarkerId, Project, TransitionId};
use vodsmith_core::time::{Ns, Range};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub clips: BTreeSet<ClipId>,
    pub range: Option<Range>,
    /// A selected ruler marker. Exclusive with clips and range.
    pub marker: Option<MarkerId>,
    /// Selected suggested cuts. Exclusive with clips, range and
    /// marker, except that Shift-clicking cuts adds to this set.
    pub cuts: BTreeSet<CutId>,
    /// A selected transition. Exclusive with everything else.
    pub transition: Option<TransitionId>,
}

impl Selection {
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.clips.is_empty()
            && self.range.is_none()
            && self.marker.is_none()
            && self.cuts.is_empty()
            && self.transition.is_none()
    }

    pub fn contains(&self, id: ClipId) -> bool {
        self.clips.contains(&id)
    }

    pub fn clear(&mut self) {
        self.clips.clear();
        self.range = None;
        self.marker = None;
        self.cuts.clear();
        self.transition = None;
    }

    /// Selects only this transition.
    pub fn select_transition(&mut self, id: TransitionId) {
        self.clear();
        self.transition = Some(id);
    }

    /// Selects only this marker.
    pub fn select_marker(&mut self, id: MarkerId) {
        self.clear();
        self.marker = Some(id);
    }

    /// Selects `id` and every clip linked to it. Without `additive` the
    /// previous selection (clips and range) is replaced; with it, the clips
    /// are added and the range kept. Unknown ids are ignored.
    pub fn select_clip(&mut self, project: &Project, id: ClipId, additive: bool) {
        let linked = project.linked(id);
        if linked.is_empty() {
            return;
        }
        if !additive {
            self.clear();
        }
        self.marker = None;
        self.cuts.clear();
        self.transition = None;
        self.clips.extend(linked);
    }

    /// Selects the time range between `a` and `b` (either order) and drops
    /// the clip selection. An empty range clears the range.
    pub fn set_range(&mut self, a: Ns, b: Ns) {
        self.clips.clear();
        self.marker = None;
        self.cuts.clear();
        self.transition = None;
        let r = Range::new(a.min(b), a.max(b));
        self.range = (!r.is_empty()).then_some(r);
    }

    /// Selects a suggested cut. Without `additive` it replaces the whole
    /// selection; with it, the cut joins the selected cuts.
    pub fn select_cut(&mut self, id: CutId, additive: bool) {
        if !additive || !self.clips.is_empty() || self.marker.is_some() || self.transition.is_some()
        {
            self.clear();
        }
        self.range = None;
        self.cuts.insert(id);
    }

    /// Drops ids that no longer exist after an edit. Surviving ids stay
    /// selected, so a selection outlives edits that do not remove its clips.
    pub fn retain_existing(&mut self, project: &Project) {
        self.clips.retain(|id| project.clip(*id).is_some());
        if self
            .marker
            .is_some_and(|id| !project.markers.iter().any(|m| m.id == id))
        {
            self.marker = None;
        }
        if self
            .transition
            .is_some_and(|id| project.transition(id).is_none())
        {
            self.transition = None;
        }
        self.cuts.retain(|id| {
            project
                .suggested_cuts
                .iter()
                .any(|c| c.id == *id && c.status == CutStatus::Pending)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::timeline::testing::project_with_clips;
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::model::LinkId;
    use vodsmith_core::testutil::{A1, V1, clip, frames, insert, project_with_assets, run, secs};

    #[test]
    fn click_selects_one_and_replaces() {
        let p = project_with_clips(3);
        let ids: Vec<_> = p.clips.iter().map(|c| c.id).collect();
        let mut s = Selection::default();
        s.select_clip(&p, ids[0], false);
        s.select_clip(&p, ids[1], false);
        assert_eq!(s.clips, BTreeSet::from([ids[1]]));
    }

    #[test]
    fn shift_click_adds_and_keeps_range() {
        let p = project_with_clips(3);
        let ids: Vec<_> = p.clips.iter().map(|c| c.id).collect();
        let mut s = Selection::default();
        s.set_range(secs(1), secs(2));
        s.select_clip(&p, ids[0], true);
        s.select_clip(&p, ids[2], true);
        assert_eq!(s.clips, BTreeSet::from([ids[0], ids[2]]));
        assert!(s.range.is_some());
    }

    #[test]
    fn clicking_a_clip_selects_linked_partners() {
        let mut p = project_with_assets();
        let link = Some(LinkId(50));
        let mut v = clip(10, V1, secs(0), secs(2));
        let mut a = clip(11, A1, secs(0), secs(2));
        v.link_group = link;
        a.link_group = link;
        insert(&mut p, vec![v, a, clip(12, V1, secs(2), secs(2))]);
        let mut s = Selection::default();
        s.select_clip(&p, vodsmith_core::model::ClipId(10), false);
        assert_eq!(
            s.clips,
            BTreeSet::from([
                vodsmith_core::model::ClipId(10),
                vodsmith_core::model::ClipId(11)
            ])
        );
    }

    #[test]
    fn unknown_id_changes_nothing() {
        let p = project_with_clips(1);
        let mut s = Selection::default();
        s.select_clip(&p, p.clips[0].id, false);
        let before = s.clone();
        s.select_clip(&p, vodsmith_core::model::ClipId(9999), false);
        assert_eq!(s, before);
    }

    #[test]
    fn range_is_normalized_and_clears_clips() {
        let p = project_with_clips(2);
        let mut s = Selection::default();
        s.select_clip(&p, p.clips[0].id, false);
        s.set_range(secs(5), secs(2));
        assert!(s.clips.is_empty());
        assert_eq!(s.range, Some(Range::new(secs(2), secs(5))));
        s.set_range(secs(3), secs(3));
        assert_eq!(s.range, None);
    }

    #[test]
    fn clear_empties_everything() {
        let p = project_with_clips(2);
        let mut s = Selection::default();
        s.select_clip(&p, p.clips[0].id, false);
        s.set_range(secs(0), secs(1));
        assert!(!s.is_empty());
        s.clear();
        assert!(s.is_empty());
    }

    #[test]
    fn selection_survives_edits_and_drops_removed_ids() {
        let mut p = project_with_clips(3);
        let ids: Vec<_> = p.clips.iter().map(|c| c.id).collect();
        let mut s = Selection::default();
        s.select_clip(&p, ids[0], false);
        s.select_clip(&p, ids[1], true);

        // A split of another clip keeps both ids.
        run(
            &mut p,
            EditCommand::Split {
                at: secs(2) + frames(15),
                clips: None,
            },
        );
        s.retain_existing(&p);
        assert_eq!(s.clips, BTreeSet::from([ids[0], ids[1]]));

        // Removing one drops only that id.
        run(&mut p, EditCommand::RemoveClips { ids: vec![ids[1]] });
        s.retain_existing(&p);
        assert_eq!(s.clips, BTreeSet::from([ids[0]]));
    }

    #[test]
    fn cut_selection_is_exclusive_and_prunes_decided_cuts() {
        use vodsmith_core::model::{Author, SourceRange, SuggestedCut};
        let mut p = project_with_clips(2);
        let cut = |id: u64, status| SuggestedCut {
            id: CutId(id),
            source: SourceRange {
                asset: p.assets[0].id,
                range: Range::new(Ns(0), Ns(1)),
            },
            reason: String::new(),
            confidence: 0.5,
            author: Author::User,
            status,
        };
        p.suggested_cuts = vec![cut(7, CutStatus::Pending), cut(8, CutStatus::Pending)];
        let mut s = Selection::default();
        s.select_clip(&p, ClipId(100), false);
        s.select_cut(CutId(7), false);
        assert!(s.clips.is_empty());
        s.select_cut(CutId(8), true);
        assert_eq!(s.cuts.len(), 2);
        s.select_cut(CutId(7), false);
        assert_eq!(s.cuts.len(), 1);
        s.select_cut(CutId(8), true);
        p.suggested_cuts[0].status = CutStatus::Accepted;
        s.retain_existing(&p);
        assert_eq!(s.cuts.iter().copied().collect::<Vec<_>>(), vec![CutId(8)]);
        s.set_range(Ns(0), Ns(10));
        assert!(s.cuts.is_empty());
    }
}
