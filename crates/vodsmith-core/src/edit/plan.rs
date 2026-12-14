//! Shared machinery for the compound edit commands.
//!
//! A command copies the project's clips and markers into a [`Work`], edits
//! the copy in whole frames, and [`Work::commit`] turns the difference into
//! one `ReplaceClips` (and `ReplaceMarkers`), which doubles as the inverse.
//! So every compound command validates through the same checks as the
//! primitives and undoes through them too.
//!
//! All arithmetic is in integer frames and converted back with
//! `FrameRate::frame_to_ns`; adding two nanosecond values that are each on a
//! frame boundary does not in general land on one.

use std::collections::{HashMap, HashSet};

use crate::model::{Clip, ClipId, Effect, EffectId, EffectOwner, LinkId, Marker, Project, TrackId};
use crate::time::{FrameRate, Ns, Speed};

use super::{EditCommand, EditError, replace_clips, replace_markers};

/// A clip's placement in whole frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub start: i64,
    pub dur: i64,
    /// `source_in`.
    pub src: i64,
}

impl Span {
    pub fn end(self) -> i64 {
        self.start + self.dur
    }
}

pub(super) struct Work {
    pub fps: FrameRate,
    pub clips: Vec<Clip>,
    pub markers: Vec<Marker>,
    /// The effects, which follow their clips (see `edit::effects`).
    pub effects: Vec<Effect>,
    /// Local id allocator; the project's `next_id` only moves on commit, so a
    /// rejected command leaves it alone.
    next_id: u64,
}

impl Work {
    pub fn new(p: &Project) -> Work {
        Work {
            fps: p.settings.fps,
            clips: p.clips.clone(),
            markers: p.markers.clone(),
            effects: p.effects.clone(),
            next_id: p.next_id,
        }
    }

    pub fn alloc(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    pub fn frame(&self, t: Ns) -> i64 {
        self.fps.ns_to_frame_round(t)
    }

    pub fn ns(&self, frame: i64) -> Ns {
        self.fps.frame_to_ns(frame)
    }

    pub fn span(&self, c: &Clip) -> Span {
        Span {
            start: self.frame(c.timeline_start),
            dur: self.frame(c.duration),
            src: self.frame(c.source_in),
        }
    }

    pub fn put(&self, c: &mut Clip, s: Span) {
        c.timeline_start = self.ns(s.start);
        c.duration = self.ns(s.dur);
        // Titles have no source; the arithmetic on `src` is meaningless.
        c.source_in = if c.is_title() {
            Ns::ZERO
        } else {
            self.ns(s.src)
        };
        clamp_fades(c);
    }

    /// Keeps a clip's J/L offsets right after `cut_left` frames
    /// were cut from its start and `cut_right` from its end by an operation
    /// that cuts every track at once (a split, an overwrite). The group's
    /// range is cut the same way, so the offsets shrink with it, down to
    /// zero: a cut that goes past the shared edge takes the shared edge with
    /// it. Offsets that end up with no shared range are cleared by
    /// [`repair_links`].
    pub fn cut_offsets(&self, c: &mut Clip, cut_left: i64, cut_right: i64) {
        if c.jl.is_zero() {
            return;
        }
        if cut_left > 0 {
            c.jl.lead = self.ns((self.frame(c.jl.lead) - cut_left).max(0));
        }
        if cut_right > 0 {
            c.jl.tail = self.ns((self.frame(c.jl.tail) - cut_right).max(0));
        }
    }

    /// A clip that lies outside the cut `[s, e)` (every track) but whose
    /// link group's range reaches into it, because the audio is shorter than
    /// its video (a negative offset): the group's range was cut, so
    /// the offset follows to the new edge.
    fn keep_group_edge(&self, c: &mut Clip, s: i64, e: i64) {
        if c.jl.is_zero() {
            return;
        }
        let sp = self.span(c);
        let (lead, tail) = (self.frame(c.jl.lead), self.frame(c.jl.tail));
        if sp.start >= e && sp.start + lead < e {
            c.jl.lead = self.ns(e - sp.start);
        }
        if sp.end() <= s && sp.end() - tail > s {
            c.jl.tail = self.ns(s - sp.end());
        }
    }

    pub fn get(&mut self, id: ClipId) -> &mut Clip {
        self.clips
            .iter_mut()
            .find(|c| c.id == id)
            .expect("clip is in the working copy")
    }

    /// Cuts `c` at frame `at` (strictly inside it). The left half keeps the
    /// id and `fade_in`; the right half gets a new id and keeps `fade_out`.
    /// The right half keeps the original link group; call
    /// [`regroup_new`](Self::regroup_new) once all halves exist.
    pub fn split_clip(&mut self, c: Clip, at: i64) -> (Clip, Clip) {
        let sp = self.span(&c);
        debug_assert!(sp.start < at && at < sp.end());
        let mut right = c.clone();
        right.id = ClipId(self.alloc());
        right.fade_in = Ns::ZERO;
        self.put(
            &mut right,
            Span {
                start: at,
                dur: sp.end() - at,
                src: sp.src + c.speed.frames_to_source(at - sp.start),
            },
        );
        let mut left = c;
        left.fade_out = Ns::ZERO;
        self.put(
            &mut left,
            Span {
                dur: at - sp.start,
                ..sp
            },
        );
        // J/L offsets: each half is cut from one side (see `cut_offsets`).
        self.cut_offsets(&mut left, 0, sp.end() - at);
        self.cut_offsets(&mut right, at - sp.start, 0);
        // Effects: the right half gets copies with the keys shifted, the
        // left half keeps its own, clipped to its new length.
        self.copy_effects(left.id, right.id, self.ns(at - sp.start), right.duration);
        self.window_effects(left.id, Ns::ZERO, left.duration);
        (left, right)
    }

    /// Gives clip `to` copies (new ids) of the effects of clip `from`, seen
    /// through the window of `from` that starts `offset` in and is `len`
    /// long (see [`Effect::windowed`]).
    pub fn copy_effects(&mut self, from: ClipId, to: ClipId, offset: Ns, len: Ns) {
        let copies: Vec<Effect> = self
            .effects
            .iter()
            .filter(|e| e.owner == EffectOwner::Clip(from))
            .cloned()
            .collect();
        for e in copies {
            let mut e = e.windowed(offset, len);
            e.id = EffectId(self.alloc());
            e.owner = EffectOwner::Clip(to);
            self.effects.push(e);
        }
    }

    /// Re-windows the effects of `clip` in place: the clip now starts
    /// `offset` further into its old content and is `len` long.
    pub fn window_effects(&mut self, clip: ClipId, offset: Ns, len: Ns) {
        for e in &mut self.effects {
            if e.owner == EffectOwner::Clip(clip) {
                *e = e.windowed(offset, len);
            }
        }
    }

    /// Gives the `new` clips (right halves, copies) their link groups: those
    /// that still carry the same old group become one new group together, or
    /// stand alone if they are the only one.
    pub fn regroup_new(&mut self, new: &HashSet<ClipId>) {
        let mut by_group: HashMap<LinkId, Vec<usize>> = HashMap::new();
        for (i, c) in self.clips.iter().enumerate() {
            if let (true, Some(g)) = (new.contains(&c.id), c.link_group) {
                by_group.entry(g).or_default().push(i);
            }
        }
        let mut groups: Vec<_> = by_group.into_iter().collect();
        groups.sort_by_key(|(g, _)| *g);
        for (_, members) in groups {
            let fresh = (members.len() >= 2).then(|| LinkId(self.alloc()));
            for i in members {
                self.clips[i].link_group = fresh;
            }
        }
    }

    /// Makes room for something to be placed on `tracks` (all tracks if
    /// `None`) over frames `[s, e)`: clips there are removed, trimmed or split
    /// around the span. `keep` clips are left alone. Returns the ids of new
    /// right halves.
    pub fn clear_span(
        &mut self,
        tracks: Option<&HashSet<TrackId>>,
        s: i64,
        e: i64,
        keep: &HashSet<ClipId>,
    ) -> HashSet<ClipId> {
        let old = std::mem::take(&mut self.clips);
        let mut out = Vec::with_capacity(old.len() + 1);
        let mut new_ids = HashSet::new();
        for c in old {
            let skip = keep.contains(&c.id) || tracks.is_some_and(|t| !t.contains(&c.track));
            let sp = self.span(&c);
            if skip || sp.end() <= s || sp.start >= e {
                let mut c = c;
                if !skip {
                    self.keep_group_edge(&mut c, s, e);
                }
                out.push(c);
                continue;
            }
            let (left, right) = (sp.start < s, sp.end() > e);
            match (left, right) {
                (false, false) => {}
                (true, false) => {
                    let mut l = c;
                    l.fade_out = Ns::ZERO;
                    self.put(
                        &mut l,
                        Span {
                            dur: s - sp.start,
                            ..sp
                        },
                    );
                    self.cut_offsets(&mut l, 0, sp.end() - s);
                    out.push(l);
                }
                (false, true) => {
                    let adv = c.speed.frames_to_source(e - sp.start);
                    let mut r = c;
                    r.fade_in = Ns::ZERO;
                    self.put(
                        &mut r,
                        Span {
                            start: e,
                            dur: sp.end() - e,
                            src: sp.src + adv,
                        },
                    );
                    self.cut_offsets(&mut r, e - sp.start, 0);
                    self.window_effects(r.id, self.ns(e - sp.start), r.duration);
                    out.push(r);
                }
                (true, true) => {
                    let (l, mut r) = self.split_clip(c, s);
                    let rs = self.span(&r);
                    let adv = r.speed.frames_to_source(e - rs.start);
                    r.fade_in = Ns::ZERO;
                    self.put(
                        &mut r,
                        Span {
                            start: e,
                            dur: rs.end() - e,
                            src: rs.src + adv,
                        },
                    );
                    self.cut_offsets(&mut r, e - rs.start, 0);
                    self.window_effects(r.id, self.ns(e - rs.start), r.duration);
                    new_ids.insert(r.id);
                    out.push(l);
                    out.push(r);
                }
            }
        }
        self.clips = out;
        new_ids
    }

    /// Shifts every clip selected by `pick` by `delta` frames. `pick` sees
    /// the clip's span with its start at the link group's start (a J cut's
    /// early audio belongs with the clip it is cut with).
    pub fn shift_clips(&mut self, delta: i64, pick: impl Fn(&Clip, Span) -> bool) {
        for i in 0..self.clips.len() {
            let sp = self.span(&self.clips[i]);
            let seen = Span {
                start: sp.start + self.frame(self.clips[i].jl.lead),
                ..sp
            };
            if pick(&self.clips[i], seen) {
                let mut c = self.clips[i].clone();
                self.put(
                    &mut c,
                    Span {
                        start: sp.start + delta,
                        ..sp
                    },
                );
                self.clips[i] = c;
            }
        }
    }

    /// Markers at or after `from` move by `delta` frames. Done in frames, like
    /// clips, so a marker that sat on a frame boundary stays on one.
    pub fn shift_markers_from(&mut self, from: Ns, delta: i64) {
        for i in 0..self.markers.len() {
            if self.markers[i].at >= from {
                self.markers[i].at = self.ns(self.frame(self.markers[i].at) + delta);
            }
        }
    }

    /// Writes the working copy back. Returns the inverse command.
    pub fn commit(mut self, p: &mut Project) -> Result<EditCommand, EditError> {
        repair_links(&mut self.clips, self.fps);

        let (remove, insert) = diff(&p.clips, &self.clips, |c| c.id);
        let (mremove, minsert) = diff(&p.markers, &self.markers, |m| m.id);
        let effects_changed = p.effects != self.effects;
        if remove.is_empty()
            && insert.is_empty()
            && mremove.is_empty()
            && minsert.is_empty()
            && !effects_changed
        {
            return Err(EditError::NothingToDo);
        }

        let clip_inverse = if remove.is_empty() && insert.is_empty() {
            None
        } else {
            let inserted = insert.iter().map(|c| c.id).collect();
            let removed = replace_clips(p, remove, insert)?;
            Some(EditCommand::ReplaceClips {
                remove: inserted,
                insert: removed,
            })
        };
        let marker_inverse = if mremove.is_empty() && minsert.is_empty() {
            None
        } else {
            let inserted = minsert.iter().map(|m| m.id).collect();
            // Markers only change by position or removal here, so the only
            // way this fails is a bug; the clip half is rolled back anyway.
            let removed = match replace_markers(p, mremove, minsert) {
                Ok(r) => r,
                Err(e) => {
                    if let Some(inv) = clip_inverse {
                        let _ = inv.apply(p);
                    }
                    return Err(e);
                }
            };
            Some(EditCommand::ReplaceMarkers {
                remove: inserted,
                insert: removed,
            })
        };
        p.next_id = p.next_id.max(self.next_id);
        let effect_inverse = effects_changed.then(|| EditCommand::ReplaceEffects {
            effects: std::mem::replace(&mut p.effects, self.effects),
        });
        let mut parts: Vec<EditCommand> = Vec::new();
        parts.extend(effect_inverse);
        parts.extend(marker_inverse);
        parts.extend(clip_inverse);
        Ok(if parts.len() == 1 {
            parts.remove(0)
        } else {
            EditCommand::Batch { commands: parts }
        })
    }
}

/// Items to remove (ids of old versions) and insert (new versions) to turn
/// `old` into `new`; unchanged items appear in neither.
fn diff<T: Clone + PartialEq, I: Ord + Copy + std::hash::Hash>(
    old: &[T],
    new: &[T],
    id: impl Fn(&T) -> I,
) -> (Vec<I>, Vec<T>) {
    let old_by_id: HashMap<I, &T> = old.iter().map(|t| (id(t), t)).collect();
    let new_by_id: HashMap<I, &T> = new.iter().map(|t| (id(t), t)).collect();
    let mut remove: Vec<I> = old
        .iter()
        .filter(|t| new_by_id.get(&id(t)).is_none_or(|n| *n != *t))
        .map(&id)
        .collect();
    let mut insert: Vec<T> = new
        .iter()
        .filter(|t| old_by_id.get(&id(t)).is_none_or(|o| *o != *t))
        .cloned()
        .collect();
    remove.sort();
    insert.sort_by_key(|t| id(t));
    (remove, insert)
}

/// The most timeline frames clip `c` can last without playing past the end
/// of its asset (`asset` long), given its source in-point and speed.
pub(super) fn max_duration_frames(fps: FrameRate, c: &Clip, asset: Ns) -> i64 {
    let avail = fps.ns_to_frame_floor(asset - c.source_in);
    let mut d = c.speed.frames_to_timeline_floor(avail);
    // The source end is computed in nanoseconds; step back if rounding there
    // puts it past the asset.
    while d > 0 && c.source_in + c.speed.to_source(fps.frame_to_ns(d)) > asset {
        d -= 1;
    }
    d
}

/// Fades must fit in the clip: shrink them if it got shorter.
pub(super) fn clamp_fades(c: &mut Clip) {
    c.fade_in = c.fade_in.min(c.duration);
    c.fade_out = c.fade_out.min(c.duration - c.fade_in);
}

/// Restores the link invariants after an edit: within each group, the
/// members that no longer share the group's start and duration are
/// unlinked (the largest set that still agrees stays; ties go to the set with
/// the lowest id), and a group left with one member is dissolved.
///
/// "The group's start and duration" are the shared ("core") range of
/// A linked audio clip with a J/L cut differs from its video in its
/// real range, not in the core one. Compared in frames, as the offsets are
/// whole frames but their sums are not on the nanosecond grid. A clip whose
/// offsets leave no overlap between its real range and the core range is
/// unlinked, and clips that are not linked (any more) lose their offsets.
pub(super) fn repair_links(clips: &mut [Clip], fps: FrameRate) {
    let frame = |t: Ns| fps.ns_to_frame_round(t);
    let core = |c: &Clip| {
        let start = frame(c.timeline_start);
        let (lead, tail) = (frame(c.jl.lead), frame(c.jl.tail));
        let end = start + frame(c.duration);
        (start + lead, end - tail)
    };
    for c in clips.iter_mut() {
        if !c.jl.is_zero() {
            let (cs, ce) = core(c);
            let s = frame(c.timeline_start);
            let e = s + frame(c.duration);
            if ce <= cs || cs >= e || ce <= s {
                c.link_group = None;
            }
        }
    }
    let mut groups: HashMap<LinkId, Vec<usize>> = HashMap::new();
    for (i, c) in clips.iter().enumerate() {
        if let Some(g) = c.link_group {
            groups.entry(g).or_default().push(i);
        }
    }
    for members in groups.into_values() {
        let mut buckets: HashMap<(i64, i64, Speed), Vec<usize>> = HashMap::new();
        for &i in &members {
            buckets
                .entry((core(&clips[i]).0, core(&clips[i]).1, clips[i].speed))
                .or_default()
                .push(i);
        }
        let best = buckets
            .values()
            .max_by_key(|b| {
                (
                    b.len(),
                    std::cmp::Reverse(b.iter().map(|&i| clips[i].id).min()),
                )
            })
            .cloned()
            .unwrap_or_default();
        let keep = best.len() >= 2;
        for &i in &members {
            if !(keep && best.contains(&i)) {
                clips[i].link_group = None;
            }
        }
    }
    for c in clips.iter_mut() {
        if c.link_group.is_none() {
            c.jl = Default::default();
        }
    }
}

/// Validates `ids`, adds their linked clips, removes duplicates. Sorted by id.
pub(super) fn expand_linked(p: &Project, ids: &[ClipId]) -> Result<Vec<ClipId>, EditError> {
    if ids.is_empty() {
        return Err(EditError::NothingToDo);
    }
    let mut out: HashSet<ClipId> = HashSet::new();
    for id in ids {
        if p.clip(*id).is_none() {
            return Err(EditError::UnknownClip(*id));
        }
        out.extend(p.linked(*id));
    }
    let mut v: Vec<ClipId> = out.into_iter().collect();
    v.sort();
    Ok(v)
}
