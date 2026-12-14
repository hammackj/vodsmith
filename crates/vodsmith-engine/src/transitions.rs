//! Transitions and fades for the GES timeline.
//!
//! The project stores a transition as a cut plus a duration; it never stores
//! an overlap. GES needs the overlap, so this module turns a project into its
//! *effective* form, which is what [`crate::timeline`] builds and syncs:
//!
//! - **Dissolve:** the left video clip is extended past its end by the right
//!   share and the right video clip starts early by the left share (its
//!   in-point moves back by the same amount). The left clip, stacked above
//!   the right one (see [`Dissolve`]), fades its `alpha` out linearly over the
//!   whole overlap, so the picture is `(1 - w) * left + w * right`. The
//!   linked audio clips get the same extension, with a linear volume fade
//!   out over the overlap on the left and a fade in on the right (a
//!   crossfade).
//!
//!   A `GESTransitionClip` (`crossfade`) was tried first and measured: GES
//!   ramps the alpha of both sources, so the middle frame is `0.5 * right +
//!   0.25 * left` (left weight `(1 - w)^2`), not a 50/50 blend. Hence the
//!   explicit stacking and alpha fade.
//! - **Dip to black:** no overlap. The left clip fades out over its share and
//!   the right clip fades in over its own, on video (`alpha`) and on linked
//!   audio (`volume`).
//!
//! Fades of the effective clips are plain `fade_in`/`fade_out` values, so the
//! timeline applies them to video (`alpha`) and audio (`volume`) the same way
//! it applies a user's own fades. Where a user fade and a transition meet at
//! the same edge, the longer one wins.

use std::collections::HashMap;

use vodsmith_core::effect::EffectOwner;
use vodsmith_core::model::{
    Clip, ClipId, Project, TrackId, TrackKind, TransitionId, TransitionKind,
};
use vodsmith_core::time::{Ns, Range};

/// A dissolve's overlap in the effective timeline. The left clip must be
/// stacked above the right one for the left clip's alpha fade-out to reveal
/// the right clip (see [`crate::timeline::GesTimeline`]'s stacking step).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dissolve {
    pub id: TransitionId,
    pub track: TrackId,
    pub cut: Ns,
    pub left: ClipId,
    pub right: ClipId,
    /// `[cut - left share, cut + right share]`.
    pub overlap: Range,
}

/// The project as the GES timeline sees it, and its dissolves.
pub struct Effective {
    pub project: Project,
    pub dissolves: Vec<Dissolve>,
}

/// How a clip's times move for the overlap.
#[derive(Default, Clone, Copy)]
struct Delta {
    /// Frames of source/timeline added before the start.
    early: Ns,
    /// Added after the end.
    late: Ns,
    fade_in: Ns,
    fade_out: Ns,
}

impl Delta {
    fn merge(&mut self, other: Delta) {
        self.early = self.early.max(other.early);
        self.late = self.late.max(other.late);
        self.fade_in = self.fade_in.max(other.fade_in);
        self.fade_out = self.fade_out.max(other.fade_out);
    }
}

/// True if `c` can play `early` before its in-point and `late` after its
/// end without leaving its asset (or going before time zero).
fn fits(p: &Project, c: &Clip, early: Ns, late: Ns) -> bool {
    let Some(asset) = p.asset(c.asset) else {
        return false;
    };
    // `early` and `late` are timeline time; the source they reach is
    // speed times as long.
    c.source_in - c.speed.to_source(early) >= Ns::ZERO
        && c.timeline_start - early >= Ns::ZERO
        && c.source_end() + c.speed.to_source(late) <= asset.duration
}

/// Audio clips that move with `video` (same link group, same span).
fn linked_audio<'a>(p: &'a Project, video: &Clip) -> impl Iterator<Item = &'a Clip> {
    let group = video.link_group;
    let (start, duration) = (video.timeline_start, video.duration);
    p.clips.iter().filter(move |c| {
        group.is_some()
            && c.link_group == group
            && c.id != video.id
            && c.timeline_start == start
            && c.duration == duration
            && p.track(c.track).is_some_and(|t| t.kind == TrackKind::Audio)
    })
}

/// Builds the effective project. Transitions that cannot be built (a missing
/// clip, a clip shorter than its share, too little source) are skipped with
/// a warning; a valid project has none.
pub fn effective(project: &Project) -> Effective {
    let mut deltas: HashMap<ClipId, Delta> = HashMap::new();
    let mut dissolves = Vec::new();
    for t in &project.transitions {
        let Some(g) = project.transition_geometry(t) else {
            tracing::warn!(transition = %t.id, "transition clips are missing; skipped");
            continue;
        };
        let (Some(l), Some(r)) = (project.clip(t.left), project.clip(t.right)) else {
            continue;
        };
        if l.duration < g.left_share || r.duration < g.right_share {
            tracing::warn!(transition = %t.id, "transition is longer than its clips; skipped");
            continue;
        }
        let dissolve = t.kind == TransitionKind::Dissolve;
        if dissolve
            && !(fits(project, l, Ns::ZERO, g.right_share)
                && fits(project, r, g.left_share, Ns::ZERO))
        {
            tracing::warn!(transition = %t.id, "not enough source for a dissolve; skipped");
            continue;
        }
        let mut plan: Vec<(ClipId, Delta)> = Vec::new();
        if dissolve {
            plan.push((
                l.id,
                Delta {
                    late: g.right_share,
                    fade_out: g.duration,
                    ..Delta::default()
                },
            ));
            plan.push((
                r.id,
                Delta {
                    early: g.left_share,
                    ..Delta::default()
                },
            ));
        } else {
            plan.push((
                l.id,
                Delta {
                    fade_out: g.left_fade_out,
                    ..Delta::default()
                },
            ));
            plan.push((
                r.id,
                Delta {
                    fade_in: g.right_fade_in,
                    ..Delta::default()
                },
            ));
        }
        // Linked audio: a crossfade when it has the source for the overlap,
        // else a dip over the shares.
        for (video, is_left) in [(l, true), (r, false)] {
            for a in linked_audio(project, video) {
                let d = if is_left {
                    if dissolve && fits(project, a, Ns::ZERO, g.right_share) {
                        Delta {
                            late: g.right_share,
                            fade_out: g.duration,
                            ..Delta::default()
                        }
                    } else {
                        Delta {
                            fade_out: g.left_share,
                            ..Delta::default()
                        }
                    }
                } else if dissolve && fits(project, a, g.left_share, Ns::ZERO) {
                    Delta {
                        early: g.left_share,
                        fade_in: g.duration,
                        ..Delta::default()
                    }
                } else {
                    Delta {
                        fade_in: g.right_share,
                        ..Delta::default()
                    }
                };
                plan.push((a.id, d));
            }
        }
        for (id, d) in plan {
            deltas.entry(id).or_default().merge(d);
        }
        if dissolve {
            dissolves.push(Dissolve {
                id: t.id,
                track: t.track,
                cut: g.cut,
                left: t.left,
                right: t.right,
                overlap: g.overlap,
            });
        }
    }
    let mut p = project.clone();
    for c in &mut p.clips {
        let Some(d) = deltas.get(&c.id) else {
            continue;
        };
        c.timeline_start -= d.early;
        c.source_in -= c.speed.to_source(d.early);
        c.duration += d.early + d.late;
        c.fade_in = c.fade_in.max(d.fade_in);
        c.fade_out = c.fade_out.max(d.fade_out);
        // The clip's effects keep their moment: keys are relative to the
        // clip's start, which moved by `early`.
        if d.early > Ns::ZERO || d.late > Ns::ZERO {
            let (id, len) = (c.id, c.duration);
            for e in &mut p.effects {
                if e.owner == EffectOwner::Clip(id) {
                    *e = e.windowed(-d.early, len);
                }
            }
        }
    }
    Effective {
        project: p,
        dissolves,
    }
}
