//! Transitions at cuts: `AddTransition`, `SetTransition`,
//! `RemoveTransition`, the `ReplaceTransitions` primitive, and
//! [`fix_transitions`], which keeps every transition valid after any other
//! edit.
//!
//! # Geometry
//! A transition of `n` whole frames is centred on the cut (`left.end ==
//! right.start`) and never ripples: the timeline length does not change and
//! no overlap is stored. Of the `n` frames, `n / 2` (rounded down) lie in the
//! left clip and the rest (`n - n / 2`) in the right clip. A dissolve needs
//! source "handles" to build the overlap in the engine's own timeline only:
//! the left clip is extended by the right clip's share past its out point and
//! the right clip starts early by the left clip's share. A dip to black needs
//! no handles: the left clip fades out over its share, the right clip fades in
//! over its own.
//!
//! # Validity (checked by [`validate_transitions`])
//! - the track is a video track and both clips are media clips on it;
//! - the clips are adjacent and the pair has at most one transition;
//! - the duration is a whole number of frames, positive, at most the length of
//!   each clip;
//! - (so the shares of two transitions on the two sides of one clip fit in
//!   it together: `ceil(n1 / 2) + n2 / 2 <= clip length` when both are at
//!   most the clip length);
//! - a dissolve has a handle on both sides (at least one frame) and the
//!   extensions fit in them.
//!
//! # Keeping transitions valid
//! [`fix_transitions`] runs after every command (see `EditCommand::apply_as`).
//! Per transition: a missing clip, a clip that moved to
//! another track or is no longer a media clip, or clips that are no longer
//! adjacent remove the transition, except that when the left clip was split
//! (a clip that continues its source and ends where the right clip starts
//! now sits at the cut) the transition moves to that new right-hand piece.
//! Otherwise the duration is clamped down to what the clips and handles allow
//! now; a dissolve that lost a handle altogether is removed. Every change
//! adds a note. The command's inverse is wrapped so that undo puts the
//! transitions back exactly.

use std::collections::HashSet;

use crate::model::{
    Clip, ClipId, Project, TrackId, TrackKind, Transition, TransitionId, TransitionKind,
};
use crate::time::{FrameRate, Ns, Range};

use super::{EditCommand, EditError, used_ids};

/// Frames of a transition lying in the left clip.
fn in_left(n: i64) -> i64 {
    n / 2
}

/// Frames of a transition lying in the right clip.
fn in_right(n: i64) -> i64 {
    n - n / 2
}

fn to_frames(fps: FrameRate, t: Ns) -> i64 {
    fps.ns_to_frame_round(t)
}

fn name(t: &Transition) -> String {
    format!("transition {} ({})", t.id, t.kind.name())
}

/// Source available beyond a clip's edges, in whole frames: `(before the
/// in point, after the out point)`.
fn clip_handle_frames(p: &Project, c: &Clip) -> (i64, i64) {
    let fps = p.settings.fps;
    let Some(a) = p.asset(c.asset) else {
        return (0, 0);
    };
    // Handles are timeline frames: a sped-up clip has fewer of them.
    let before = c
        .speed
        .frames_to_timeline_floor(fps.ns_to_frame_floor(c.source_in))
        .max(0);
    let after = c
        .speed
        .frames_to_timeline_floor(fps.ns_to_frame_floor(a.duration - c.source_end()))
        .max(0);
    (before, after)
}

/// The two clips of a would-be transition, if they qualify (video track,
/// media clips on it, adjacent).
fn resolve(
    p: &Project,
    track: TrackId,
    left: ClipId,
    right: ClipId,
) -> Result<(&Clip, &Clip), String> {
    let tr = p.track(track).ok_or(format!("unknown track {track}"))?;
    if tr.kind != TrackKind::Video {
        return Err(format!(
            "track {track} is not a video track; transitions need one"
        ));
    }
    if left == right {
        return Err("a transition needs two different clips".to_string());
    }
    let l = p.clip(left).ok_or(format!("unknown clip {left}"))?;
    let r = p.clip(right).ok_or(format!("unknown clip {right}"))?;
    for c in [l, r] {
        if c.track != track {
            return Err(format!("clip {} is not on track {track}", c.id));
        }
        if c.is_title() {
            return Err(format!("clip {} is a title; transitions need media", c.id));
        }
    }
    let fps = p.settings.fps;
    let l_end = to_frames(fps, l.timeline_start) + to_frames(fps, l.duration);
    if l_end != to_frames(fps, r.timeline_start) {
        return Err(format!(
            "clips {left} and {right} are not adjacent (the transition sits on a cut)"
        ));
    }
    Ok((l, r))
}

/// The largest duration in frames a transition between `l` and `r` may
/// have. A transition never takes more than either clip's length, so the
/// shares of two transitions on the two sides of one clip (`ceil(n / 2)` and
/// `n / 2`) always fit in it together and need no further check.
fn max_frames(p: &Project, kind: TransitionKind, l: &Clip, r: &Clip) -> i64 {
    let fps = p.settings.fps;
    let mut m = to_frames(fps, l.duration).min(to_frames(fps, r.duration));
    if kind == TransitionKind::Dissolve {
        let (_, left_after) = clip_handle_frames(p, l);
        let (right_before, _) = clip_handle_frames(p, r);
        if left_after == 0 || right_before == 0 {
            return 0;
        }
        // The left clip extends by the right share, the right clip by the
        // left share.
        m = m.min(2 * left_after).min(2 * right_before + 1);
    }
    m.max(0)
}

fn no_handle_message(p: &Project, l: &Clip, r: &Clip) -> String {
    let (_, la) = clip_handle_frames(p, l);
    let (rb, _) = clip_handle_frames(p, r);
    format!(
        "a dissolve needs source after clip {} and before clip {} (handles: {} and {} frames); use dip_to_black instead",
        l.id, r.id, la, rb
    )
}

/// Checks one transition against the project.
fn validate_one(p: &Project, t: &Transition) -> Result<(), String> {
    let (l, r) = resolve(p, t.track, t.left, t.right)?;
    let fps = p.settings.fps;
    if t.duration.0 <= 0 || !fps.is_aligned(t.duration) {
        return Err("duration must be a positive number of whole frames".to_string());
    }
    let n = to_frames(fps, t.duration);
    let max = max_frames(p, t.kind, l, r);
    if n > max {
        return Err(if t.kind == TransitionKind::Dissolve && max == 0 {
            no_handle_message(p, l, r)
        } else {
            format!("duration of {n} frames is more than the {max} frames that fit")
        });
    }
    Ok(())
}

/// Checks every transition of the project: what the property tests and
/// `check_invariants` rely on.
pub fn validate_transitions(p: &Project) -> Result<(), (TransitionId, String)> {
    let mut seen = HashSet::new();
    for t in &p.transitions {
        if !seen.insert((t.left, t.right)) {
            return Err((t.id, "a second transition at the same cut".to_string()));
        }
        validate_one(p, t).map_err(|e| (t.id, e))?;
    }
    Ok(())
}

fn snap_duration(p: &Project, duration: Ns) -> Result<i64, EditError> {
    if duration.0 <= 0 {
        return Err(EditError::InvalidArgument(
            "transition duration must be positive",
        ));
    }
    let n = to_frames(p.settings.fps, duration);
    if n <= 0 {
        return Err(EditError::InvalidArgument(
            "transition duration is shorter than one frame",
        ));
    }
    Ok(n)
}

/// The max for a new or changed transition, as an error when nothing fits.
fn limit(p: &Project, kind: TransitionKind, l: &Clip, r: &Clip) -> Result<i64, EditError> {
    let max = max_frames(p, kind, l, r);
    if max == 0 {
        return Err(EditError::Invalid(if kind == TransitionKind::Dissolve {
            no_handle_message(p, l, r)
        } else {
            format!("no room for a transition between {} and {}", l.id, r.id)
        }));
    }
    Ok(max)
}

pub(super) fn add_transition(
    p: &mut Project,
    track: TrackId,
    left: ClipId,
    right: ClipId,
    kind: TransitionKind,
    duration: Ns,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let wanted = snap_duration(p, duration)?;
    let (l, r) = resolve(p, track, left, right).map_err(EditError::Invalid)?;
    if p.transitions
        .iter()
        .any(|t| t.left == left && t.right == right)
    {
        return Err(EditError::Invalid(format!(
            "there is already a transition between {left} and {right}"
        )));
    }
    let max = limit(p, kind, l, r)?;
    let n = wanted.min(max);
    let fps = p.settings.fps;
    if n < wanted {
        notes.push(format!(
            "transition duration clamped from {} to {} to fit the clips and their handles",
            fps.frame_to_ns(wanted).to_clock(),
            fps.frame_to_ns(n).to_clock()
        ));
    }
    let id = TransitionId(p.alloc_id());
    p.transitions.push(Transition {
        id,
        track,
        left,
        right,
        kind,
        duration: fps.frame_to_ns(n),
    });
    Ok(EditCommand::RemoveTransition { id })
}

pub(super) fn set_transition(
    p: &mut Project,
    id: TransitionId,
    kind: Option<TransitionKind>,
    duration: Option<Ns>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    if kind.is_none() && duration.is_none() {
        return Err(EditError::NothingToDo);
    }
    let index = p
        .transitions
        .iter()
        .position(|t| t.id == id)
        .ok_or(EditError::UnknownTransition(id))?;
    let old = p.transitions[index].clone();
    let fps = p.settings.fps;
    let wanted = match duration {
        Some(d) => snap_duration(p, d)?,
        None => to_frames(fps, old.duration),
    };
    let new_kind = kind.unwrap_or(old.kind);
    let (l, r) = resolve(p, old.track, old.left, old.right).map_err(EditError::Invalid)?;
    let max = limit(p, new_kind, l, r)?;
    let n = wanted.min(max);
    if n < wanted {
        notes.push(format!(
            "transition duration clamped from {} to {} to fit the clips and their handles",
            fps.frame_to_ns(wanted).to_clock(),
            fps.frame_to_ns(n).to_clock()
        ));
    }
    let new = Transition {
        kind: new_kind,
        duration: fps.frame_to_ns(n),
        ..old.clone()
    };
    if new == old {
        return Err(EditError::Nothing(format!(
            "{} is already that",
            name(&old)
        )));
    }
    p.transitions[index] = new;
    Ok(EditCommand::ReplaceTransitions {
        remove: vec![id],
        insert: vec![old],
    })
}

pub(super) fn remove_transition(
    p: &mut Project,
    id: TransitionId,
) -> Result<EditCommand, EditError> {
    let index = p
        .transitions
        .iter()
        .position(|t| t.id == id)
        .ok_or(EditError::UnknownTransition(id))?;
    let old = p.transitions.remove(index);
    Ok(EditCommand::ReplaceTransitions {
        remove: Vec::new(),
        insert: vec![old],
    })
}

/// Low-level primitive and the inverse of the others: removes `remove`, then
/// inserts `insert` exactly as given. Ids in `remove` that are not there are
/// skipped (the redo of an edit replays this after the edit has already
/// cleaned up), and validity is not checked (an undo passes through states
/// where the clips are not back yet); inserted ids must be unique.
pub(super) fn replace_transitions(
    p: &mut Project,
    remove: Vec<TransitionId>,
    insert: Vec<Transition>,
) -> Result<EditCommand, EditError> {
    let gone: HashSet<TransitionId> = remove.iter().copied().collect();
    if gone.len() != remove.len() {
        return Err(EditError::InvalidArgument(
            "a transition is listed twice for removal",
        ));
    }
    let mut taken = used_ids(p, &HashSet::new());
    for t in p.transitions.iter().filter(|t| gone.contains(&t.id)) {
        taken.remove(&t.id.0);
    }
    for t in &insert {
        if !taken.insert(t.id.0) {
            return Err(EditError::IdInUse(t.id.0));
        }
    }
    let inserted: Vec<TransitionId> = insert.iter().map(|t| t.id).collect();
    let mut removed = Vec::new();
    p.transitions.retain(|t| {
        if gone.contains(&t.id) {
            removed.push(t.clone());
            false
        } else {
            true
        }
    });
    removed.sort_by_key(|t| remove.iter().position(|id| *id == t.id));
    for t in insert {
        p.reserve_id(t.id.0);
        p.transitions.push(t);
    }
    Ok(EditCommand::ReplaceTransitions {
        remove: inserted,
        insert: removed,
    })
}

/// A clip that now sits at the cut where `left` used to end, continuing
/// `left`'s source: the right-hand piece of a split of `left`.
fn split_successor(p: &Project, left: &Clip, right: &Clip) -> Option<ClipId> {
    let fps = p.settings.fps;
    let want_src =
        to_frames(fps, left.source_in) + left.speed.frames_to_source(to_frames(fps, left.duration));
    let want_start = to_frames(fps, left.timeline_start) + to_frames(fps, left.duration);
    let want_end = to_frames(fps, right.timeline_start);
    p.clips
        .iter()
        .find(|c| {
            c.id != left.id
                && c.id != right.id
                && c.track == left.track
                && !c.is_title()
                && c.asset == left.asset
                && c.stream_index == left.stream_index
                && c.speed == left.speed
                && to_frames(fps, c.source_in) == want_src
                && to_frames(fps, c.timeline_start) == want_start
                && to_frames(fps, c.timeline_start) + to_frames(fps, c.duration) == want_end
        })
        .map(|c| c.id)
}

/// Makes every transition valid again after an edit (see the module docs for
/// the rules). Returns whether anything changed; each change adds a note.
pub fn fix_transitions(p: &mut Project, notes: &mut Vec<String>) -> bool {
    if p.transitions.is_empty() {
        return false;
    }
    let fps = p.settings.fps;
    let todo = std::mem::take(&mut p.transitions);
    let original = todo.clone();
    let mut done: Vec<Transition> = Vec::with_capacity(todo.len());
    for mut t in todo {
        let (mut l, r) = (t.left, t.right);
        let mut resolved = resolve(p, t.track, l, r);
        if resolved.is_err()
            && let (Some(lc), Some(rc)) = (p.clip(l), p.clip(r))
            && lc.track == t.track
            && rc.track == t.track
            && let Some(piece) = split_successor(p, lc, rc)
            && resolve(p, t.track, piece, r).is_ok()
        {
            notes.push(format!(
                "{} moved to the new right-hand piece {piece} of clip {l}",
                name(&t)
            ));
            l = piece;
            t.left = piece;
            resolved = resolve(p, t.track, l, r);
        }
        let (lc, rc) = match resolved {
            Ok(pair) => pair,
            Err(why) => {
                notes.push(format!("{} removed: {why}", name(&t)));
                continue;
            }
        };
        if done.iter().any(|d| d.left == l && d.right == r) {
            notes.push(format!("{} removed: duplicate at the same cut", name(&t)));
            continue;
        }
        let max = max_frames(p, t.kind, lc, rc);
        let n = to_frames(fps, t.duration);
        if max == 0 {
            let why = if t.kind == TransitionKind::Dissolve {
                no_handle_message(p, lc, rc)
            } else {
                "no room left for it".to_string()
            };
            notes.push(format!("{} removed: {why}", name(&t)));
            continue;
        }
        if n > max || !fps.is_aligned(t.duration) {
            let new = n.min(max);
            notes.push(format!(
                "{} shortened from {} to {} to fit the clips and their handles",
                name(&t),
                t.duration.to_clock(),
                fps.frame_to_ns(new).to_clock()
            ));
            t.duration = fps.frame_to_ns(new);
        }
        done.push(t);
    }
    let changed = original != done;
    p.transitions = done;
    changed
}

impl Project {
    /// The transition at the cut at time `at` on `track`, if any.
    pub fn transition_at_cut(&self, track: TrackId, at: Ns) -> Option<&Transition> {
        let fps = self.settings.fps;
        let f = to_frames(fps, at);
        self.transitions.iter().find(|t| {
            t.track == track
                && self
                    .clip(t.right)
                    .is_some_and(|r| to_frames(fps, r.timeline_start) == f)
        })
    }

    /// The longest duration a transition of `kind` between `left` and `right`
    /// may have now, in whole frames of time. `Ns::ZERO` means the kind is
    /// refused there (a dissolve with no handle on a side). `None` if a clip
    /// is missing. The adjacency of the clips is not checked.
    pub fn max_transition_duration(
        &self,
        kind: TransitionKind,
        left: ClipId,
        right: ClipId,
    ) -> Option<Ns> {
        let (l, r) = (self.clip(left)?, self.clip(right)?);
        Some(self.settings.fps.frame_to_ns(max_frames(self, kind, l, r)))
    }

    /// Source available beyond a clip's edges: `(before the in point, after
    /// the out point)`, in whole frames of time. Titles have none.
    pub fn clip_handles(&self, clip: ClipId) -> Option<(Ns, Ns)> {
        let c = self.clip(clip)?;
        if c.is_title() {
            return Some((Ns::ZERO, Ns::ZERO));
        }
        let (b, a) = clip_handle_frames(self, c);
        let fps = self.settings.fps;
        Some((fps.frame_to_ns(b), fps.frame_to_ns(a)))
    }

    /// The handle on each side of a transition's cut: `(source after the
    /// left clip's out point, source before the right clip's in point)`.
    pub fn transition_handles(&self, t: &Transition) -> Option<(Ns, Ns)> {
        let (_, after) = self.clip_handles(t.left)?;
        let (before, _) = self.clip_handles(t.right)?;
        Some((after, before))
    }

    /// The shape of a transition for the engine, or `None` if its clips are
    /// missing (a valid project always has them).
    pub fn transition_geometry(&self, t: &Transition) -> Option<TransitionGeometry> {
        let fps = self.settings.fps;
        let (l, r) = (self.clip(t.left)?, self.clip(t.right)?);
        let n = to_frames(fps, t.duration);
        let (left_share, right_share) = (in_left(n), in_right(n));
        let cut_frame = to_frames(fps, r.timeline_start);
        let cut = fps.frame_to_ns(cut_frame);
        let dissolve = t.kind == TransitionKind::Dissolve;
        // The left clip extends by the right clip's share; the right clip
        // starts early by the left clip's share.
        let (left_extend, right_extend) = if dissolve {
            (fps.frame_to_ns(right_share), fps.frame_to_ns(left_share))
        } else {
            (Ns::ZERO, Ns::ZERO)
        };
        Some(TransitionGeometry {
            kind: t.kind,
            cut,
            duration: fps.frame_to_ns(n),
            left_share: fps.frame_to_ns(left_share),
            right_share: fps.frame_to_ns(right_share),
            overlap: Range::new(
                fps.frame_to_ns(cut_frame - left_share),
                fps.frame_to_ns(cut_frame + right_share),
            ),
            left: ExtendedClip {
                clip: l.id,
                timeline: Range::new(l.timeline_start, l.timeline_end() + left_extend),
                source_in: l.source_in,
            },
            right: ExtendedClip {
                clip: r.id,
                timeline: Range::new(r.timeline_start - right_extend, r.timeline_end()),
                source_in: r.source_in - r.speed.to_source(right_extend),
            },
            left_fade_out: if dissolve {
                Ns::ZERO
            } else {
                fps.frame_to_ns(left_share)
            },
            right_fade_in: if dissolve {
                Ns::ZERO
            } else {
                fps.frame_to_ns(right_share)
            },
        })
    }
}

/// A clip as the engine's own timeline places it for a transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtendedClip {
    pub clip: ClipId,
    /// Where it plays in the engine's timeline (extended for a dissolve).
    pub timeline: Range,
    /// The source position at `timeline.start`.
    pub source_in: Ns,
}

/// Pure data describing a transition for the engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitionGeometry {
    pub kind: TransitionKind,
    /// The cut: `left.end == right.start` in the project.
    pub cut: Ns,
    pub duration: Ns,
    /// The part of the duration inside the left clip (`duration / 2`
    /// rounded down in frames) and inside the right clip (the rest).
    pub left_share: Ns,
    pub right_share: Ns,
    /// `[cut - left_share, cut + right_share]`: where the effect plays.
    pub overlap: Range,
    /// The left clip; a dissolve extends its end by `right_share`.
    pub left: ExtendedClip,
    /// The right clip; a dissolve starts it early by `left_share`.
    pub right: ExtendedClip,
    /// Dip to black: the left clip's linear fade out and the right clip's
    /// linear fade in. Zero for a dissolve.
    pub left_fade_out: Ns,
    pub right_fade_in: Ns,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{Edge, Executor};
    use crate::model::{Author, ClipContent};
    use crate::query::check_invariants;
    use crate::testutil::*;

    /// The first id after the clips inserted by `base`.
    const X: TransitionId = TransitionId(21);

    /// V1: c10 [0,10) of GAME from 10 s, c11 [10,20) of GAME from 10 s,
    /// c12 [20,25) from 30 s. A1 has c20 [0,20) (for linked/audio cases).
    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                crate::model::Clip {
                    source_in: secs(10),
                    ..clip(10, V1, secs(0), secs(10))
                },
                crate::model::Clip {
                    source_in: secs(10),
                    ..clip(11, V1, secs(10), secs(10))
                },
                crate::model::Clip {
                    source_in: secs(30),
                    ..clip(12, V1, secs(20), secs(5))
                },
                clip(20, A1, secs(0), secs(20)),
            ],
        );
        p
    }

    fn add(kind: TransitionKind, dur: Ns) -> EditCommand {
        EditCommand::AddTransition {
            track: V1,
            left: ClipId(10),
            right: ClipId(11),
            kind,
            duration: dur,
        }
    }

    fn with_dissolve() -> Project {
        let mut p = base();
        run(&mut p, add(TransitionKind::Dissolve, secs(2)));
        assert_eq!(p.transitions[0].id, X);
        p
    }

    /// Runs `cmd` on `p`, checks invariants, undoes it and checks the undo is
    /// exact. Returns the project after the command and its notes.
    fn run_undo(p: &Project, cmd: EditCommand) -> (Project, Vec<String>) {
        let mut w = p.clone();
        let applied = Executor::execute(&mut w, cmd.clone(), Author::User).expect("apply");
        check_invariants(&w).expect("invariants after apply");
        let after = w.clone();
        // Redo of the recorded command lands on the same state.
        let mut redo = p.clone();
        Executor::execute(&mut redo, applied.command.clone(), Author::User).expect("redo");
        assert!(same_content(&redo, &after), "redo differs");
        Executor::execute(&mut w, applied.inverse, Author::User).expect("undo");
        check_invariants(&w).expect("invariants after undo");
        assert!(same_content(&w, p), "undo did not restore the project");
        (after, applied.notes)
    }

    fn note_has(notes: &[String], what: &str) {
        assert!(
            notes.iter().any(|n| n.contains(what)),
            "no note with {what:?} in {notes:?}"
        );
    }

    #[test]
    fn add_set_remove_round_trip() {
        let p = base();
        let after = assert_round_trip(&p, add(TransitionKind::Dissolve, secs(2)));
        let t = &after.transitions[0];
        assert_eq!(
            (t.track, t.left, t.right, t.kind, t.duration),
            (
                V1,
                ClipId(10),
                ClipId(11),
                TransitionKind::Dissolve,
                secs(2)
            )
        );
        assert_eq!(after.next_id, p.next_id + 1);

        let p = with_dissolve();
        let after = assert_round_trip(
            &p,
            EditCommand::SetTransition {
                id: X,
                kind: Some(TransitionKind::DipToBlack),
                duration: Some(secs(3)),
            },
        );
        assert_eq!(after.transitions[0].kind, TransitionKind::DipToBlack);
        assert_eq!(after.transitions[0].duration, secs(3));
        // Each field alone.
        assert_round_trip(
            &p,
            EditCommand::SetTransition {
                id: X,
                kind: None,
                duration: Some(frames(7)),
            },
        );
        let after = assert_round_trip(&p, EditCommand::RemoveTransition { id: X });
        assert!(after.transitions.is_empty());
    }

    #[test]
    fn transition_commands_work_inside_a_batch() {
        let p = base();
        let batch = EditCommand::Batch {
            commands: vec![
                add(TransitionKind::Dissolve, secs(2)),
                EditCommand::SetTransition {
                    id: X,
                    kind: None,
                    duration: Some(secs(1)),
                },
                EditCommand::SetClipFades {
                    clips: vec![ClipId(12)],
                    fade_in: Some(secs(1)),
                    fade_out: None,
                },
            ],
        };
        let after = assert_round_trip(&p, batch);
        assert_eq!(after.transitions[0].duration, secs(1));
        // Removal inside a batch, and a batch that also edits clips.
        let p = with_dissolve();
        assert_round_trip(
            &p,
            EditCommand::Batch {
                commands: vec![
                    EditCommand::RemoveTransition { id: X },
                    EditCommand::Lift {
                        ids: vec![ClipId(12)],
                    },
                ],
            },
        );
        assert_round_trip(
            &p,
            EditCommand::Batch {
                commands: vec![
                    EditCommand::Lift {
                        ids: vec![ClipId(11)],
                    },
                    EditCommand::Split {
                        at: secs(5),
                        clips: Some(vec![ClipId(10)]),
                    },
                ],
            },
        );
    }

    #[test]
    fn duration_is_snapped_and_clamped_with_a_note() {
        let p = base();
        // 0.1 s is 3 frames; 0.101 s snaps to 3 frames as well.
        let after = assert_round_trip(&p, add(TransitionKind::Dissolve, Ns(101_000_000)));
        assert_eq!(after.transitions[0].duration, frames(3));

        // Longer than a clip: clamped to the clip.
        let (after, notes) = run_undo(&p, add(TransitionKind::DipToBlack, secs(50)));
        assert_eq!(after.transitions[0].duration, secs(10));
        note_has(&notes, "clamped");

        // Too little handle: c11 starts 0.5 s into GAME.
        let mut q = base();
        run(
            &mut q,
            EditCommand::Slip {
                clip: ClipId(11),
                delta: Ns(-9_500_000_000),
            },
        );
        let (after, notes) = run_undo(&q, add(TransitionKind::Dissolve, secs(2)));
        // 15 frames of handle before the right clip: floor(n / 2) <= 15.
        assert_eq!(after.transitions[0].duration, frames(31));
        note_has(&notes, "clamped");
        // Dip to black needs no handle.
        let after = assert_round_trip(&q, add(TransitionKind::DipToBlack, secs(2)));
        assert_eq!(after.transitions[0].duration, secs(2));
    }

    #[test]
    fn dissolve_without_a_handle_is_refused() {
        let mut p = base();
        run(
            &mut p,
            EditCommand::Slip {
                clip: ClipId(11),
                delta: secs(-10),
            },
        );
        let mut w = p.clone();
        match add(TransitionKind::Dissolve, secs(1)).apply(&mut w) {
            Err(EditError::Invalid(m)) => assert!(m.contains("dip_to_black"), "{m}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(w, p);
        // Same on the other side: the left clip ends at the end of GAME.
        let mut q = base();
        run(
            &mut q,
            EditCommand::Slip {
                clip: ClipId(10),
                delta: secs(40),
            },
        );
        assert!(matches!(
            add(TransitionKind::Dissolve, secs(1)).apply(&mut q.clone()),
            Err(EditError::Invalid(_))
        ));
        // Switching an existing dip to a dissolve is refused the same way.
        run(&mut p, add(TransitionKind::DipToBlack, secs(1)));
        let id = p.transitions[0].id;
        let mut w = p.clone();
        assert!(matches!(
            EditCommand::SetTransition {
                id,
                kind: Some(TransitionKind::Dissolve),
                duration: None
            }
            .apply(&mut w),
            Err(EditError::Invalid(_))
        ));
        assert_eq!(w, p);
    }

    #[test]
    fn add_validation() {
        let p = with_dissolve();
        let mut w = p.clone();
        let mut bad = |cmd: EditCommand| {
            let e = cmd.apply(&mut w);
            assert!(matches!(e, Err(EditError::Invalid(_))), "{e:?}");
        };
        // Already one at this cut.
        bad(add(TransitionKind::DipToBlack, secs(1)));
        // Not adjacent (c10 and c12 are two clips apart), same clip twice,
        // wrong track, audio track.
        bad(EditCommand::AddTransition {
            track: V1,
            left: ClipId(10),
            right: ClipId(12),
            kind: TransitionKind::DipToBlack,
            duration: secs(1),
        });
        bad(EditCommand::AddTransition {
            track: V1,
            left: ClipId(11),
            right: ClipId(11),
            kind: TransitionKind::DipToBlack,
            duration: secs(1),
        });
        bad(EditCommand::AddTransition {
            track: O1,
            left: ClipId(11),
            right: ClipId(12),
            kind: TransitionKind::DipToBlack,
            duration: secs(1),
        });
        bad(EditCommand::AddTransition {
            track: A1,
            left: ClipId(20),
            right: ClipId(20),
            kind: TransitionKind::DipToBlack,
            duration: secs(1),
        });
        for d in [Ns::ZERO, Ns(-5), Ns(1_000)] {
            assert!(matches!(
                EditCommand::AddTransition {
                    track: V1,
                    left: ClipId(11),
                    right: ClipId(12),
                    kind: TransitionKind::DipToBlack,
                    duration: d,
                }
                .apply(&mut w),
                Err(EditError::InvalidArgument(_))
            ));
        }
        assert_eq!(
            EditCommand::SetTransition {
                id: TransitionId(99),
                kind: Some(TransitionKind::Dissolve),
                duration: None
            }
            .apply(&mut w),
            Err(EditError::UnknownTransition(TransitionId(99)))
        );
        assert_eq!(
            EditCommand::RemoveTransition {
                id: TransitionId(99)
            }
            .apply(&mut w),
            Err(EditError::UnknownTransition(TransitionId(99)))
        );
        assert_eq!(
            EditCommand::SetTransition {
                id: X,
                kind: None,
                duration: None
            }
            .apply(&mut w),
            Err(EditError::NothingToDo)
        );
        assert!(matches!(
            EditCommand::SetTransition {
                id: X,
                kind: Some(TransitionKind::Dissolve),
                duration: Some(secs(2))
            }
            .apply(&mut w),
            Err(EditError::Nothing(_))
        ));
        assert_eq!(w, p);
        // Both neighbours can have one: c11 is the right clip of one and the
        // left clip of the next.
        let mut q = p.clone();
        run(
            &mut q,
            EditCommand::AddTransition {
                track: V1,
                left: ClipId(11),
                right: ClipId(12),
                kind: TransitionKind::Dissolve,
                duration: secs(3),
            },
        );
        check_invariants(&q).unwrap();
    }

    #[test]
    fn titles_cannot_have_transitions() {
        let mut p = base();
        run(
            &mut p,
            EditCommand::AddTitle {
                track: O1,
                range: Range::new(secs(0), secs(2)),
                text: "a".into(),
                style: Default::default(),
            },
        );
        run(
            &mut p,
            EditCommand::AddTitle {
                track: O1,
                range: Range::new(secs(2), secs(4)),
                text: "b".into(),
                style: Default::default(),
            },
        );
        let ids: Vec<ClipId> = p
            .clips
            .iter()
            .filter(|c| matches!(c.content, ClipContent::Title { .. }))
            .map(|c| c.id)
            .collect();
        assert!(matches!(
            EditCommand::AddTransition {
                track: O1,
                left: ids[0],
                right: ids[1],
                kind: TransitionKind::DipToBlack,
                duration: secs(1)
            }
            .apply(&mut p),
            Err(EditError::Invalid(_))
        ));
    }

    // ---------------------------------------------- keeping them valid

    #[test]
    fn ripple_delete_keeps_moves_or_removes() {
        let p = with_dissolve();
        // Before the pair: both shift, the transition is untouched.
        let mut q = base();
        run(
            &mut q,
            EditCommand::MoveClips {
                ids: vec![ClipId(10), ClipId(11), ClipId(12), ClipId(20)],
                delta: secs(5),
                to_track: None,
            },
        );
        run(&mut q, add(TransitionKind::Dissolve, secs(2)));
        let (after, notes) = run_undo(
            &q,
            EditCommand::RippleDelete {
                range: Range::new(secs(0), secs(3)),
            },
        );
        assert_eq!(after.transitions.len(), 1);
        assert_eq!(after.transitions[0].duration, secs(2));
        assert!(notes.is_empty(), "{notes:?}");

        // Deleting the middle of the left clip: the cut's left clip is not
        // the one that was adjacent any more.
        let (after, notes) = run_undo(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(secs(2), secs(4)),
            },
        );
        assert!(after.transitions.is_empty());
        note_has(&notes, "removed");

        // Deleting a whole clip.
        let (after, notes) = run_undo(
            &p,
            EditCommand::RippleDeleteClips {
                ids: vec![ClipId(10)],
            },
        );
        assert!(after.transitions.is_empty());
        note_has(&notes, "removed");

        // Deleting the tail of the left clip keeps the pair adjacent and the
        // transition (the right clip's handle is unchanged; the left clip's
        // grew).
        let (after, _) = run_undo(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(secs(5), secs(10)),
            },
        );
        assert_eq!(after.transitions.len(), 1);

        // Deleting after the pair leaves it alone.
        let (after, notes) = run_undo(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(secs(21), secs(23)),
            },
        );
        assert_eq!(after.transitions, p.transitions);
        assert!(notes.is_empty());
    }

    #[test]
    fn undo_restores_transitions_when_the_inverse_has_several_steps() {
        // Deleting a clip with a marker on it: the inverse restores markers
        // and clips in separate steps, and the transition after them.
        let mut p = with_dissolve();
        run(
            &mut p,
            EditCommand::AddMarker {
                at: secs(3),
                name: "m".into(),
                kind: crate::model::MarkerKind::Note,
            },
        );
        let (after, _) = run_undo(
            &p,
            EditCommand::RippleDeleteClips {
                ids: vec![ClipId(10)],
            },
        );
        assert!(after.transitions.is_empty());
    }

    #[test]
    fn ripple_delete_clamps_to_the_shorter_clip() {
        let p = with_dissolve();
        // Leave 1 s of the left clip: a 2 s transition no longer fits in it.
        let (after, notes) = run_undo(
            &p,
            EditCommand::RippleDelete {
                range: Range::new(secs(1), secs(10)),
            },
        );
        assert_eq!(after.transitions[0].duration, secs(1));
        note_has(&notes, "shortened");
    }

    #[test]
    fn lift_and_remove_clips_remove_the_transition() {
        let p = with_dissolve();
        for cmd in [
            EditCommand::Lift {
                ids: vec![ClipId(11)],
            },
            EditCommand::RemoveClips {
                ids: vec![ClipId(10)],
            },
        ] {
            let (after, notes) = run_undo(&p, cmd);
            assert!(after.transitions.is_empty());
            note_has(&notes, "removed");
        }
        // Lifting a clip elsewhere keeps it.
        let (after, notes) = run_undo(
            &p,
            EditCommand::Lift {
                ids: vec![ClipId(12)],
            },
        );
        assert_eq!(after.transitions, p.transitions);
        assert!(notes.is_empty());
    }

    #[test]
    fn move_keeps_a_pair_moved_together_and_removes_otherwise() {
        let mut p = base();
        run(
            &mut p,
            EditCommand::Lift {
                ids: vec![ClipId(12), ClipId(20)],
            },
        );
        run(&mut p, add(TransitionKind::Dissolve, secs(2)));
        let (after, notes) = run_undo(
            &p,
            EditCommand::MoveClips {
                ids: vec![ClipId(10), ClipId(11)],
                delta: secs(7),
                to_track: None,
            },
        );
        assert_eq!(after.transitions.len(), 1);
        assert!(notes.is_empty(), "{notes:?}");

        let (after, notes) = run_undo(
            &p,
            EditCommand::MoveClips {
                ids: vec![ClipId(11)],
                delta: secs(1),
                to_track: None,
            },
        );
        assert!(after.transitions.is_empty());
        note_has(&notes, "not adjacent");
    }

    #[test]
    fn trim_keeps_clamps_or_removes() {
        let p = with_dissolve();
        // Right clip's out edge to 11 s: it is 1 s long, the transition is
        // clamped to it.
        let (after, notes) = run_undo(
            &p,
            EditCommand::Trim {
                clip: ClipId(11),
                edge: Edge::Out,
                to: secs(11),
                ripple: false,
            },
        );
        assert_eq!(after.transitions[0].duration, secs(1));
        note_has(&notes, "shortened");

        // Left clip's out edge earlier without ripple leaves a gap.
        let (after, notes) = run_undo(
            &p,
            EditCommand::Trim {
                clip: ClipId(10),
                edge: Edge::Out,
                to: secs(8),
                ripple: false,
            },
        );
        assert!(after.transitions.is_empty());
        note_has(&notes, "removed");

        // With ripple the pair stays adjacent and the transition is kept.
        let (after, notes) = run_undo(
            &p,
            EditCommand::Trim {
                clip: ClipId(10),
                edge: Edge::Out,
                to: secs(8),
                ripple: true,
            },
        );
        assert_eq!(after.transitions, p.transitions);
        assert!(notes.is_empty(), "{notes:?}");

        // The right clip's in edge moves its start: the cut is gone.
        let (after, _) = run_undo(
            &p,
            EditCommand::Trim {
                clip: ClipId(11),
                edge: Edge::In,
                to: secs(12),
                ripple: false,
            },
        );
        assert!(after.transitions.is_empty());
    }

    #[test]
    fn slip_clamps_to_the_new_handles_or_removes_a_dissolve() {
        let p = with_dissolve();
        // Right clip from 0.5 s: 15 frames of handle, floor(n / 2) <= 15.
        let (after, notes) = run_undo(
            &p,
            EditCommand::Slip {
                clip: ClipId(11),
                delta: Ns(-9_500_000_000),
            },
        );
        assert_eq!(after.transitions[0].duration, frames(31));
        note_has(&notes, "shortened");

        // Right clip from 0: no handle, the dissolve goes.
        let (after, notes) = run_undo(
            &p,
            EditCommand::Slip {
                clip: ClipId(11),
                delta: secs(-10),
            },
        );
        assert!(after.transitions.is_empty());
        note_has(&notes, "dip_to_black");

        // Left clip slipped to the end of GAME: no handle after it.
        let (after, _) = run_undo(
            &p,
            EditCommand::Slip {
                clip: ClipId(10),
                delta: secs(40),
            },
        );
        assert!(after.transitions.is_empty());

        // A dip to black does not care about handles.
        let mut q = base();
        run(&mut q, add(TransitionKind::DipToBlack, secs(2)));
        let (after, notes) = run_undo(
            &q,
            EditCommand::Slip {
                clip: ClipId(11),
                delta: secs(-10),
            },
        );
        assert_eq!(after.transitions, q.transitions);
        assert!(notes.is_empty());
    }

    #[test]
    fn split_moves_the_transition_to_the_new_right_hand_piece() {
        let p = with_dissolve();
        let (after, notes) = run_undo(
            &p,
            EditCommand::Split {
                at: secs(6),
                clips: Some(vec![ClipId(10)]),
            },
        );
        let t = &after.transitions[0];
        assert_eq!(t.id, X);
        assert_ne!(t.left, ClipId(10));
        assert_eq!(after.clip(t.left).unwrap().timeline_start, secs(6));
        assert_eq!(t.right, ClipId(11));
        assert_eq!(t.duration, secs(2));
        note_has(&notes, "moved");

        // A piece shorter than the transition: moved and shortened.
        let (after, notes) = run_undo(
            &p,
            EditCommand::Split {
                at: secs(9),
                clips: Some(vec![ClipId(10)]),
            },
        );
        assert_eq!(after.transitions[0].duration, secs(1));
        assert_ne!(after.transitions[0].left, ClipId(10));
        note_has(&notes, "moved");
        note_has(&notes, "shortened");

        // Splitting the right clip keeps the transition where it is.
        let (after, notes) = run_undo(
            &p,
            EditCommand::Split {
                at: secs(15),
                clips: Some(vec![ClipId(11)]),
            },
        );
        assert_eq!(after.transitions, p.transitions);
        assert!(notes.is_empty());

        // Splitting every clip at once (linked audio included) works too.
        let (after, _) = run_undo(
            &p,
            EditCommand::Split {
                at: secs(4),
                clips: None,
            },
        );
        assert_eq!(after.transitions.len(), 1);
    }

    #[test]
    fn remove_track_after_its_clips_leaves_no_transition() {
        let p = with_dissolve();
        let batch = EditCommand::Batch {
            commands: vec![
                EditCommand::RemoveClips {
                    ids: vec![ClipId(10), ClipId(11), ClipId(12)],
                },
                EditCommand::RemoveTrack { id: V1 },
            ],
        };
        let (after, _) = run_undo(&p, batch);
        assert!(after.transitions.is_empty());
        assert!(after.track(V1).is_none());
        // Removing a track that has no transition on it changes nothing.
        let (after, notes) = run_undo(&p, EditCommand::RemoveTrack { id: O1 });
        assert_eq!(after.transitions, p.transitions);
        assert!(notes.is_empty());
    }

    #[test]
    fn replace_transitions_primitive() {
        let p = with_dissolve();
        let mut w = p.clone();
        let t = p.transitions[0].clone();
        // An id that is not there is skipped; an id in use is refused.
        assert!(
            EditCommand::ReplaceTransitions {
                remove: vec![TransitionId(99)],
                insert: vec![]
            }
            .apply(&mut w)
            .is_ok()
        );
        assert_eq!(w, p);
        assert_eq!(
            EditCommand::ReplaceTransitions {
                remove: vec![],
                insert: vec![t.clone()]
            }
            .apply(&mut w),
            Err(EditError::IdInUse(X.0))
        );
        assert_eq!(w, p);
        assert_round_trip(
            &p,
            EditCommand::ReplaceTransitions {
                remove: vec![X],
                insert: vec![Transition {
                    kind: TransitionKind::DipToBlack,
                    ..t
                }],
            },
        );
    }

    // ------------------------------------------------------- helpers

    #[test]
    fn handles_cut_lookup_and_geometry() {
        let p = with_dissolve();
        let t = p.transitions[0].clone();
        // c10 is GAME 10..20 of 60 s, c11 is GAME 10..20.
        assert_eq!(p.clip_handles(ClipId(10)), Some((secs(10), secs(40))));
        assert_eq!(p.transition_handles(&t), Some((secs(40), secs(10))));
        assert_eq!(p.transition_at_cut(V1, secs(10)), Some(&t));
        assert_eq!(p.transition_at_cut(V1, secs(11)), None);
        assert_eq!(p.transition_at_cut(O1, secs(10)), None);

        let g = p.transition_geometry(&t).unwrap();
        assert_eq!(g.cut, secs(10));
        assert_eq!(g.overlap, Range::new(secs(9), secs(11)));
        assert_eq!(g.left.timeline, Range::new(secs(0), secs(11)));
        assert_eq!(g.left.source_in, secs(10));
        assert_eq!(g.right.timeline, Range::new(secs(9), secs(20)));
        assert_eq!(g.right.source_in, secs(9));
        assert_eq!((g.left_fade_out, g.right_fade_in), (Ns::ZERO, Ns::ZERO));

        // Dip to black: no extension, fades over the halves.
        let mut q = base();
        run(&mut q, add(TransitionKind::DipToBlack, secs(2)));
        let g = q.transition_geometry(&q.transitions[0]).unwrap();
        assert_eq!(g.left.timeline, Range::new(secs(0), secs(10)));
        assert_eq!(g.right.timeline, Range::new(secs(10), secs(20)));
        assert_eq!((g.left_fade_out, g.right_fade_in), (secs(1), secs(1)));

        // An odd number of frames: the left clip gets the smaller share.
        let mut q = base();
        run(&mut q, add(TransitionKind::Dissolve, frames(5)));
        let g = q.transition_geometry(&q.transitions[0]).unwrap();
        assert_eq!(g.left_share, frames(2));
        assert_eq!(g.right_share, frames(3));
        assert_eq!(g.left.timeline.end - g.cut, frames(3));
        assert_eq!(g.cut - g.right.timeline.start, frames(2));
    }

    #[test]
    fn validate_transitions_flags_a_broken_project() {
        let mut p = with_dissolve();
        assert!(validate_transitions(&p).is_ok());
        p.transitions[0].duration = secs(11);
        assert!(validate_transitions(&p).is_err());
        let mut p = with_dissolve();
        p.transitions[0].right = ClipId(12);
        assert!(validate_transitions(&p).is_err());
        let mut p = with_dissolve();
        let mut dup = p.transitions[0].clone();
        dup.id = TransitionId(50);
        p.transitions.push(dup);
        assert!(validate_transitions(&p).is_err());
        let mut p = with_dissolve();
        p.transitions[0].duration = Ns(secs(1).0 + 5);
        assert!(validate_transitions(&p).is_err());
    }
}
