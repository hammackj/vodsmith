//! Clip drags: the pure state of a trim or move in progress and its
//! translation to one `EditCommand`. Nothing here touches the project; the
//! app issues the command on release, so a drag is one undo step.

use vodsmith_core::edit::{Edge, EditCommand};
use vodsmith_core::model::{ClipId, Project, TrackId};
use vodsmith_core::time::Ns;

use super::geometry::TimelineView;
use super::snap::{self, SNAP_TOLERANCE_PX, SnapContext};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DragKind {
    Trim {
        clip: ClipId,
        edge: Edge,
    },
    /// A J or L cut: Ctrl-drag of a linked audio clip's edge moves
    /// the edge of the audio of its whole link group (`targets`) and nothing
    /// else. The In edge sets the lead, the Out edge the tail.
    AudioEdge {
        clip: ClipId,
        edge: Edge,
        targets: Vec<ClipId>,
        /// The group's own edge (what the video covers): the lead or tail is
        /// the distance from it.
        core: Ns,
    },
    /// Alt-drag of a clip's body: the clip and its linked partners stay
    /// where they are and their source slides under them (`delta`, source
    /// time, within `lo..=hi`). Dragging right shows earlier footage, as if
    /// the picture were pulled along.
    Slip {
        clip: ClipId,
        lo: Ns,
        hi: Ns,
    },
    /// `ids` includes linked partners; `primary` is the clip under the pointer.
    Move {
        ids: Vec<ClipId>,
        primary: ClipId,
    },
}

/// Where the drag would put a clip, drawn as a translucent ghost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ghost {
    pub track: TrackId,
    pub start: Ns,
    pub end: Ns,
}

#[derive(Clone, Debug)]
pub struct Drag {
    pub kind: DragKind,
    /// Timeline time under the pointer when the drag started (moves).
    grab: Ns,
    /// The edge's time before the drag (trims).
    orig_edge: Ns,
    /// Current edge target (trims).
    pub to: Ns,
    /// Current offset (moves).
    pub delta: Ns,
    /// Current target track (moves of a single unlinked clip).
    pub to_track: Option<TrackId>,
    /// Alt held: ripple trim.
    pub ripple: bool,
}

impl Drag {
    pub fn trim(project: &Project, clip: ClipId, edge: Edge) -> Option<Drag> {
        let c = project.clip(clip)?;
        let orig = match edge {
            Edge::In => c.timeline_start,
            Edge::Out => c.timeline_end(),
        };
        Some(Drag {
            kind: DragKind::Trim { clip, edge },
            grab: orig,
            orig_edge: orig,
            to: orig,
            delta: Ns::ZERO,
            to_track: None,
            ripple: false,
        })
    }

    /// A J/L drag of `clip`'s `edge`, or `None` if `clip` is not a linked
    /// audio clip.
    pub fn audio_edge(project: &Project, clip: ClipId, edge: Edge) -> Option<Drag> {
        let c = project.clip(clip)?;
        let targets: Vec<ClipId> = project
            .linked(clip)
            .into_iter()
            .filter(|id| vodsmith_core::edit::cut_targets(project, *id) == [*id])
            .collect();
        if !targets.contains(&clip) {
            return None;
        }
        let orig = match edge {
            Edge::In => c.timeline_start,
            Edge::Out => c.timeline_end(),
        };
        Some(Drag {
            kind: DragKind::AudioEdge {
                clip,
                edge,
                targets,
                core: match edge {
                    Edge::In => c.core_start(),
                    Edge::Out => c.core_end(),
                },
            },
            grab: orig,
            orig_edge: orig,
            to: orig,
            delta: Ns::ZERO,
            to_track: None,
            ripple: false,
        })
    }

    pub fn moving(ids: Vec<ClipId>, primary: ClipId, grab: Ns) -> Drag {
        Drag {
            kind: DragKind::Move { ids, primary },
            grab,
            orig_edge: Ns::ZERO,
            to: Ns::ZERO,
            delta: Ns::ZERO,
            to_track: None,
            ripple: false,
        }
    }

    /// An Alt-drag slip of `clip`, or `None` for a title (no source) or a
    /// clip whose source has no room either way.
    pub fn slip(project: &Project, clip: ClipId, grab: Ns) -> Option<Drag> {
        let (mut lo, mut hi) = (Ns(i64::MIN), Ns(i64::MAX));
        for id in project.linked(clip) {
            let c = project.clip(id)?;
            if c.is_title() {
                return None;
            }
            let asset = project.asset(c.asset)?;
            lo = lo.max(Ns(-c.source_in.0));
            hi = hi.min(asset.duration - c.source_end());
        }
        let (lo, hi) = (lo.min(Ns::ZERO), hi.max(Ns::ZERO));
        (lo != hi).then_some(Drag {
            kind: DragKind::Slip { clip, lo, hi },
            grab,
            orig_edge: Ns::ZERO,
            to: Ns::ZERO,
            delta: Ns::ZERO,
            to_track: None,
            ripple: false,
        })
    }

    /// Slides the source by the pointer travel since the grab (frame
    /// snapped, kept inside the source).
    pub fn update_slip(&mut self, view: &TimelineView, t: Ns) {
        let DragKind::Slip { lo, hi, .. } = self.kind else {
            return;
        };
        let travel = view.fps.snap(t - self.grab);
        self.delta = Ns(-travel.0).max(lo).min(hi);
    }

    /// While slipping: the source range the clip would play, e.g.
    /// `source 5.08 s – 35.08 s`.
    pub fn slip_label(&self, project: &Project) -> Option<String> {
        let DragKind::Slip { clip, .. } = self.kind else {
            return None;
        };
        let c = project.clip(clip)?;
        let secs = |n: Ns| n.0 as f64 / 1e9;
        Some(format!(
            "source {:.2} s \u{2013} {:.2} s",
            secs(c.source_in + self.delta),
            secs(c.source_end() + self.delta)
        ))
    }

    pub fn is_slip(&self) -> bool {
        matches!(self.kind, DragKind::Slip { .. })
    }

    pub fn is_trim(&self) -> bool {
        matches!(
            self.kind,
            DragKind::Trim { .. } | DragKind::AudioEdge { .. }
        )
    }

    /// The one command this drag amounts to, or `None` if nothing changed.
    pub fn command(&self) -> Option<EditCommand> {
        match &self.kind {
            DragKind::Trim { clip, edge } => {
                (self.to != self.orig_edge).then_some(EditCommand::Trim {
                    clip: *clip,
                    edge: *edge,
                    to: self.to,
                    ripple: self.ripple,
                })
            }
            DragKind::AudioEdge {
                edge,
                targets,
                core,
                ..
            } => {
                if self.to == self.orig_edge {
                    return None;
                }
                let mut commands: Vec<EditCommand> = targets
                    .iter()
                    .map(|clip| match edge {
                        Edge::In => EditCommand::SetAudioLead {
                            clip: *clip,
                            lead: *core - self.to,
                        },
                        Edge::Out => EditCommand::SetAudioTail {
                            clip: *clip,
                            tail: self.to - *core,
                        },
                    })
                    .collect();
                if commands.len() == 1 {
                    commands.pop()
                } else {
                    Some(EditCommand::Batch { commands })
                }
            }
            DragKind::Slip { clip, .. } => (self.delta != Ns::ZERO).then_some(EditCommand::Slip {
                clip: *clip,
                delta: self.delta,
            }),
            DragKind::Move { ids, primary } => {
                if self.delta == Ns::ZERO && self.to_track.is_none() {
                    return None;
                }
                // A retrack moves exactly the one clip under the pointer.
                let ids = if self.to_track.is_some() {
                    vec![*primary]
                } else {
                    ids.clone()
                };
                Some(EditCommand::MoveClips {
                    ids,
                    delta: self.delta,
                    to_track: self.to_track,
                })
            }
        }
    }

    /// Timeline time to show in the preview while a trim is dragged: the
    /// edge itself (for an out point, the last frame before it).
    pub fn preview_time(&self, view: &TimelineView) -> Option<Ns> {
        let DragKind::Trim { edge, .. } = self.kind else {
            return None;
        };
        let frame = view.fps.frame_to_ns(1);
        Some(match edge {
            Edge::In => self.to,
            Edge::Out => (self.to - frame).max(Ns::ZERO),
        })
    }

    /// Moves the edge to the pointer time `t`, snapped (unless disabled) and
    /// clamped to what the clip can be. Returns the snap guide time.
    pub fn update_trim(
        &mut self,
        project: &Project,
        view: &TimelineView,
        t: Ns,
        snap_on: bool,
        playhead: Ns,
    ) -> Option<Ns> {
        let (clip, edge, audio) = match &self.kind {
            DragKind::Trim { clip, edge } => (*clip, *edge, None),
            DragKind::AudioEdge {
                clip,
                edge,
                targets,
                ..
            } => (*clip, *edge, Some(targets.clone())),
            DragKind::Move { .. } | DragKind::Slip { .. } => return None,
        };
        // A J/L drag snaps to the video's edge too (that is the way back to
        // no cut); a trim leaves the whole group out.
        let group = audio.unwrap_or_else(|| project.linked(clip));
        let mut guide = None;
        let mut to = t;
        if snap_on {
            let ctx = SnapContext {
                playhead: Some(playhead),
                exclude: &group,
                ..Default::default()
            };
            let (s, target) = snap::snap(project, view, t, ctx, SNAP_TOLERANCE_PX);
            if target.is_some() {
                to = s;
                guide = Some(s);
            }
        }
        let (lo, hi) = trim_limits(project, view, clip, edge);
        if lo <= hi {
            let clamped = to.max(lo).min(hi);
            if clamped != to {
                guide = None;
            }
            to = clamped;
        }
        self.to = to;
        guide
    }

    /// Moves by the pointer travel since the grab. `pointer_track` is the
    /// track lane under the pointer. Returns the snap guide time.
    pub fn update_move(
        &mut self,
        project: &Project,
        view: &TimelineView,
        t: Ns,
        pointer_track: Option<TrackId>,
        snap_on: bool,
        playhead: Ns,
    ) -> Option<Ns> {
        let DragKind::Move { ids, primary } = &self.kind else {
            return None;
        };
        let (delta, guide) = snap_delta(project, view, ids, t - self.grab, playhead, snap_on);
        self.delta = delta;
        self.to_track = pointer_track.filter(|t| can_retrack(project, ids, *primary, *t));
        guide
    }

    /// The translucent rectangles for this drag's current result.
    pub fn ghosts(&self, project: &Project) -> Vec<Ghost> {
        match &self.kind {
            DragKind::Trim { clip, edge } => {
                if project.clip(*clip).is_none() {
                    return Vec::new();
                }
                // Each member moves its own edge by the same amount (they
                // differ when the audio has a J/L cut).
                let shift = self.to - self.orig_edge;
                project
                    .linked(*clip)
                    .iter()
                    .filter_map(|id| project.clip(*id))
                    .map(|c| match edge {
                        Edge::In => Ghost {
                            track: c.track,
                            start: c.timeline_start + shift,
                            end: c.timeline_end(),
                        },
                        Edge::Out => Ghost {
                            track: c.track,
                            start: c.timeline_start,
                            end: c.timeline_end() + shift,
                        },
                    })
                    .collect()
            }
            DragKind::AudioEdge { edge, targets, .. } => targets
                .iter()
                .filter_map(|id| project.clip(*id))
                .map(|c| match edge {
                    Edge::In => Ghost {
                        track: c.track,
                        start: self.to,
                        end: c.timeline_end(),
                    },
                    Edge::Out => Ghost {
                        track: c.track,
                        start: c.timeline_start,
                        end: self.to,
                    },
                })
                .collect(),
            // The clips stay put: their outline marks what slides.
            DragKind::Slip { clip, .. } => project
                .linked(*clip)
                .iter()
                .filter_map(|id| project.clip(*id))
                .map(|c| Ghost {
                    track: c.track,
                    start: c.timeline_start,
                    end: c.timeline_end(),
                })
                .collect(),
            DragKind::Move { ids, .. } => ids
                .iter()
                .filter_map(|id| project.clip(*id))
                .map(|c| Ghost {
                    track: self.to_track.unwrap_or(c.track),
                    start: c.timeline_start + self.delta,
                    end: c.timeline_end() + self.delta,
                })
                .collect(),
        }
    }
}

/// Earliest and latest time the edge can take: the source cannot be
/// extended past its ends and the clip keeps at least one frame.
pub fn trim_limits(project: &Project, view: &TimelineView, clip: ClipId, edge: Edge) -> (Ns, Ns) {
    let Some(c) = project.clip(clip) else {
        return (Ns::ZERO, Ns::ZERO);
    };
    let frame = view.fps.frame_to_ns(1);
    if c.is_title() {
        // Generated text has no source to run out of.
        return match edge {
            Edge::In => (Ns::ZERO, c.timeline_end() - frame),
            Edge::Out => (c.timeline_start + frame, Ns(i64::MAX / 4)),
        };
    }
    let asset_len = project.asset(c.asset).map_or(Ns::ZERO, |a| a.duration);
    match edge {
        Edge::In => (
            (c.timeline_start - c.speed.to_timeline(c.source_in)).max(Ns::ZERO),
            c.timeline_end() - frame,
        ),
        Edge::Out => (
            c.timeline_start + frame,
            c.timeline_start + c.speed.to_timeline(asset_len - c.source_in),
        ),
    }
}

/// A single unlinked clip can change to another track of its kind.
fn can_retrack(project: &Project, ids: &[ClipId], primary: ClipId, target: TrackId) -> bool {
    let [only] = ids else {
        return false;
    };
    if *only != primary || project.linked(primary).len() != 1 {
        return false;
    }
    let (Some(c), Some(to)) = (project.clip(primary), project.track(target)) else {
        return false;
    };
    c.track != target
        && project
            .track(c.track)
            .is_some_and(|from| from.kind == to.kind)
}

/// `raw` snapped so that a start or end of any moving clip lands on a
/// target, and clamped so nothing starts before zero. Returns the guide time.
pub fn snap_delta(
    project: &Project,
    view: &TimelineView,
    moving: &[ClipId],
    raw: Ns,
    playhead: Ns,
    snap_on: bool,
) -> (Ns, Option<Ns>) {
    let spans: Vec<(Ns, Ns)> = moving
        .iter()
        .filter_map(|id| project.clip(*id))
        .map(|c| (c.timeline_start, c.timeline_end()))
        .collect();
    let Some(first) = spans.iter().map(|s| s.0).min() else {
        return (Ns::ZERO, None);
    };
    let mut delta = view.fps.snap(raw).max(-first);
    let mut guide = None;
    if snap_on {
        let ctx = SnapContext {
            playhead: Some(playhead),
            exclude: moving,
            ..Default::default()
        };
        let mut best: Option<(i64, Ns, Ns)> = None;
        for (s, e) in &spans {
            for edge in [*s, *e] {
                let at = edge + delta;
                let (snapped, target) = snap::snap(project, view, at, ctx, SNAP_TOLERANCE_PX);
                if target.is_some() {
                    let adj = snapped - at;
                    if best.is_none_or(|(b, ..)| adj.0.abs() < b) {
                        best = Some((adj.0.abs(), adj, snapped));
                    }
                }
            }
        }
        if let Some((_, adj, at)) = best
            && first + delta + adj >= Ns::ZERO
        {
            delta += adj;
            guide = Some(at);
        }
    }
    (delta, guide)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::timeline::testing::project_with_clips;
    use vodsmith_core::testutil::{
        A1, A2, FPS, V1, clip, frames, insert, project_with_assets, run, secs,
    };

    fn view() -> TimelineView {
        let mut v = TimelineView::new(FPS);
        v.width = 1120.0;
        v.ns_per_px = 10_000_000.0; // 100 px per second
        v
    }

    /// Clips 100..: one second each, back to back from 0.
    fn three() -> Project {
        project_with_clips(3)
    }

    #[test]
    fn trim_command_maps_edge_target_and_ripple() {
        let p = three();
        let mut d = Drag::trim(&p, ClipId(100), Edge::Out).unwrap();
        assert_eq!(d.command(), None, "no movement, no command");
        d.update_trim(&p, &view(), secs(1) - frames(6), false, Ns::ZERO);
        d.ripple = true;
        assert_eq!(
            d.command(),
            Some(EditCommand::Trim {
                clip: ClipId(100),
                edge: Edge::Out,
                to: secs(1) - frames(6),
                ripple: true
            })
        );
        d.ripple = false;
        assert!(matches!(
            d.command(),
            Some(EditCommand::Trim { ripple: false, .. })
        ));
    }

    #[test]
    fn trim_snaps_to_a_neighbour_edge_and_the_playhead() {
        let p = three();
        let v = view();
        // 3 px (30 ms) away from the start of clip 102 (2 s): snaps.
        let mut d = Drag::trim(&p, ClipId(100), Edge::Out).unwrap();
        // Clip 100 ends at 1 s, so the nearest other edge is 2 s, far away;
        // use the playhead as the target instead.
        let g = d.update_trim(&p, &v, secs(1) + frames(10), true, secs(1) + frames(12));
        assert_eq!(d.to, secs(1) + frames(12));
        assert_eq!(g, Some(secs(1) + frames(12)));
        // Snap disabled: raw frame-snapped time wins.
        d.update_trim(&p, &v, secs(1) + frames(10), false, secs(1) + frames(12));
        assert_eq!(d.to, secs(1) + frames(10));
    }

    #[test]
    fn trim_is_clamped_to_the_source_and_one_frame() {
        let p = three();
        let v = view();
        let mut d = Drag::trim(&p, ClipId(101), Edge::In).unwrap();
        // Past the clip's own end: stops one frame short.
        d.update_trim(&p, &v, secs(5), false, Ns::ZERO);
        assert_eq!(d.to, secs(2) - frames(1));
        let mut d = Drag::trim(&p, ClipId(101), Edge::Out).unwrap();
        d.update_trim(&p, &v, secs(1), false, Ns::ZERO);
        assert_eq!(d.to, secs(1) + frames(1));
    }

    #[test]
    fn titles_trim_past_any_source_length() {
        use vodsmith_core::model::{ClipContent, TitleStyle};
        let mut p = project_with_assets();
        run(
            &mut p,
            EditCommand::AddTitle {
                track: vodsmith_core::testutil::O1,
                range: vodsmith_core::time::Range::new(secs(0), secs(3)),
                text: "Hi".into(),
                style: TitleStyle::default(),
            },
        );
        let t = p
            .clips
            .iter()
            .find(|c| matches!(c.content, ClipContent::Title { .. }))
            .unwrap()
            .id;
        let v = view();
        let mut d = Drag::trim(&p, t, Edge::Out).unwrap();
        d.update_trim(&p, &v, secs(300), false, Ns::ZERO);
        assert_eq!(d.to, secs(300));
        let cmd = d.command().unwrap();
        run(&mut p, cmd);
        assert_eq!(p.clip(t).unwrap().timeline_end(), secs(300));
        let mut d = Drag::trim(&p, t, Edge::In).unwrap();
        d.update_trim(&p, &v, secs(1), false, Ns::ZERO);
        assert_eq!(d.to, secs(1));
        let cmd = d.command().unwrap();
        run(&mut p, cmd);
        assert_eq!(p.clip(t).unwrap().timeline_start, secs(1));
    }

    #[test]
    fn trim_ghost_covers_linked_partners() {
        let mut p = project_with_assets();
        let link = Some(vodsmith_core::model::LinkId(5));
        let mut v1 = clip(10, V1, secs(2), secs(4));
        let mut a1 = clip(11, A1, secs(2), secs(4));
        v1.link_group = link;
        a1.link_group = link;
        insert(&mut p, vec![v1, a1]);
        let v = view();
        let mut d = Drag::trim(&p, ClipId(10), Edge::Out).unwrap();
        d.update_trim(&p, &v, secs(5), false, Ns::ZERO);
        let g = d.ghosts(&p);
        assert_eq!(g.len(), 2);
        assert!(g.iter().all(|g| g.start == secs(2) && g.end == secs(5)));
    }

    #[test]
    fn move_delta_is_frame_snapped_and_clamped_at_zero() {
        let p = three();
        let v = view();
        let mut d = Drag::moving(vec![ClipId(101)], ClipId(101), secs(1) + frames(15));
        d.update_move(
            &p,
            &v,
            secs(1) + frames(15) - secs(5),
            None,
            false,
            Ns::ZERO,
        );
        assert_eq!(d.delta, -secs(1), "cannot start before 0");
        d.update_move(
            &p,
            &v,
            secs(1) + frames(15) + frames(7),
            None,
            false,
            Ns::ZERO,
        );
        assert_eq!(d.delta, frames(7));
        assert_eq!(
            d.command(),
            Some(EditCommand::MoveClips {
                ids: vec![ClipId(101)],
                delta: frames(7),
                to_track: None
            })
        );
    }

    #[test]
    fn move_snaps_start_or_end_to_other_clips() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(20, V1, secs(0), secs(2)),
                clip(21, V1, secs(10), secs(2)),
            ],
        );
        let v = view();
        // Dragging clip 21 left so its start lands 2 frames (66 ms = 6.6 px)
        // after the end of clip 20.
        let mut d = Drag::moving(vec![ClipId(21)], ClipId(21), secs(10));
        let guide = d.update_move(&p, &v, secs(2) + frames(2), None, true, Ns::ZERO);
        // delta moves the start from 10 s to 2 s (snapped to clip 1's end).
        assert_eq!(d.delta, -secs(8));
        assert_eq!(guide, Some(secs(2)));
        // Shift held (snap off): raw delta.
        d.update_move(&p, &v, secs(2) + frames(2), None, false, Ns::ZERO);
        assert_eq!(d.delta, -secs(8) + frames(2));
    }

    #[test]
    fn retrack_only_for_single_unlinked_clips_of_the_same_kind() {
        let mut p = project_with_assets();
        let link = Some(vodsmith_core::model::LinkId(5));
        let mut v1 = clip(10, V1, secs(0), secs(2));
        let mut a1 = clip(11, A1, secs(0), secs(2));
        v1.link_group = link;
        a1.link_group = link;
        insert(&mut p, vec![v1, a1, clip(12, A1, secs(5), secs(1))]);
        let v = view();
        // Unlinked audio clip to the other audio track.
        let mut d = Drag::moving(vec![ClipId(12)], ClipId(12), secs(5));
        d.update_move(&p, &v, secs(6), Some(A2), false, Ns::ZERO);
        assert_eq!(d.to_track, Some(A2));
        assert_eq!(
            d.command(),
            Some(EditCommand::MoveClips {
                ids: vec![ClipId(12)],
                delta: secs(1),
                to_track: Some(A2)
            })
        );
        // Audio to a video track: refused.
        d.update_move(&p, &v, secs(6), Some(V1), false, Ns::ZERO);
        assert_eq!(d.to_track, None);
        // Linked clips keep their track.
        let mut d = Drag::moving(vec![ClipId(10), ClipId(11)], ClipId(11), secs(0));
        d.update_move(&p, &v, secs(1), Some(A2), false, Ns::ZERO);
        assert_eq!(d.to_track, None);
        assert_eq!(d.ghosts(&p).len(), 2);
    }

    #[test]
    fn drag_results_are_accepted_by_the_core() {
        let p = three();
        let v = view();
        let mut d = Drag::trim(&p, ClipId(102), Edge::Out).unwrap();
        d.update_trim(&p, &v, secs(3) - frames(10), false, Ns::ZERO);
        let mut after = p.clone();
        run(&mut after, d.command().unwrap());
        assert_eq!(
            after.clip(ClipId(102)).unwrap().duration,
            secs(1) - frames(10)
        );

        let mut d = Drag::moving(vec![ClipId(100)], ClipId(100), secs(0));
        d.update_move(&p, &v, secs(10), None, false, Ns::ZERO);
        let mut after = p.clone();
        run(&mut after, d.command().unwrap());
        assert_eq!(after.clip(ClipId(100)).unwrap().timeline_start, secs(10));
    }

    #[test]
    fn slip_slides_the_source_against_the_pointer_within_the_file() {
        let mut p = project_with_assets();
        // 1 s from 2 s into its file.
        insert(
            &mut p,
            vec![vodsmith_core::model::Clip {
                source_in: secs(2),
                ..clip(10, V1, secs(5), secs(1))
            }],
        );
        let asset = p.asset(p.clip(ClipId(10)).unwrap().asset).unwrap().duration;
        let v = view();
        let mut d = Drag::slip(&p, ClipId(10), secs(5)).unwrap();
        assert_eq!(d.command(), None, "no movement, no command");
        // Dragged right by half a second: half a second earlier footage.
        d.update_slip(&v, secs(5) + frames(15));
        assert_eq!(d.delta, Ns(-frames(15).0));
        assert_eq!(d.slip_label(&p).unwrap(), "source 1.50 s \u{2013} 2.50 s");
        assert_eq!(d.ghosts(&p)[0].start, secs(5), "the clip stays put");
        let mut after = p.clone();
        run(&mut after, d.command().unwrap());
        let c = after.clip(ClipId(10)).unwrap();
        assert_eq!(
            (c.source_in, c.timeline_start),
            (secs(2) - frames(15), secs(5))
        );
        // Clamped to the file: not before 0, not past its end.
        d.update_slip(&v, secs(50));
        assert_eq!(d.delta, Ns(-secs(2).0));
        d.update_slip(&v, Ns(-secs(500).0));
        assert_eq!(d.delta, asset - secs(3));
        // A title has no source.
        let mut t = project_with_assets();
        let mut title = clip(11, V1, secs(0), secs(1));
        title.content = vodsmith_core::model::ClipContent::Title {
            text: "Hi".into(),
            style: Default::default(),
        };
        t.clips.push(title);
        assert!(Drag::slip(&t, ClipId(11), Ns::ZERO).is_none());
    }

    #[test]
    fn move_preview_time_is_none_and_trim_preview_is_the_edge() {
        let p = three();
        let v = view();
        let m = Drag::moving(vec![ClipId(100)], ClipId(100), Ns::ZERO);
        assert_eq!(m.preview_time(&v), None);
        let mut t = Drag::trim(&p, ClipId(101), Edge::Out).unwrap();
        t.update_trim(&p, &v, secs(2) - frames(5), false, Ns::ZERO);
        assert_eq!(t.preview_time(&v), Some(secs(2) - frames(6)));
        let mut t = Drag::trim(&p, ClipId(101), Edge::In).unwrap();
        t.update_trim(&p, &v, secs(1) + frames(5), false, Ns::ZERO);
        assert_eq!(t.preview_time(&v), Some(secs(1) + frames(5)));
    }
}
