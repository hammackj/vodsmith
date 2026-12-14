//! Read-only timeline queries and invariant checking.
//!
//! These are methods on [`Project`] (defined here to keep the model file
//! plain). They rely on `project.clips` being sorted by
//! (track, timeline_start), which `edit::normalize` guarantees;
//! [`check_invariants`] verifies it.
//!
//! "Video clip" below means a clip on a [`TrackKind::Video`] track. Overlay
//! clips (titles, graphics) are not source footage, so they take no part in
//! source mapping, and "topmost" means earliest in `project.tracks`.

use std::collections::{HashMap, HashSet};

use crate::model::{
    AssetId, Clip, ClipId, CutId, Project, SourceRange, SuggestedCut, TrackId, TrackKind,
};
use crate::time::{EDGE_TOLERANCE, Ns, Range};

impl Project {
    /// The clips on `track`, in time order. O(log n + k).
    pub fn clips_on_track(&self, track: TrackId) -> &[Clip] {
        let start = self.clips.partition_point(|c| c.track < track);
        let len = self.clips[start..].partition_point(|c| c.track == track);
        &self.clips[start..start + len]
    }

    /// The clip on `track` that covers time `t` (start inclusive, end
    /// exclusive). O(log n).
    pub fn clip_at(&self, track: TrackId, t: Ns) -> Option<&Clip> {
        let clips = self.clips_on_track(track);
        let after = clips.partition_point(|c| c.timeline_start <= t);
        let candidate = clips.get(after.checked_sub(1)?)?;
        (t < candidate.timeline_end_on(self.settings.fps)).then_some(candidate)
    }

    /// Every clip, on any track, that overlaps `range`.
    pub fn clips_in_range(&self, range: Range) -> Vec<&Clip> {
        self.clips
            .iter()
            .filter(|c| c.timeline_range().overlaps(range))
            .collect()
    }

    /// The ids of all clips sharing `clip_id`'s link group, including
    /// `clip_id` itself. An unlinked clip yields just itself; an unknown id
    /// yields nothing.
    pub fn linked(&self, clip_id: ClipId) -> Vec<ClipId> {
        let Some(clip) = self.clip(clip_id) else {
            return Vec::new();
        };
        match clip.link_group {
            None => vec![clip_id],
            Some(group) => self
                .clips
                .iter()
                .filter(|c| c.link_group == Some(group))
                .map(|c| c.id)
                .collect(),
        }
    }

    /// The end of the last clip, or zero for an empty timeline.
    pub fn timeline_duration(&self) -> Ns {
        let fps = self.settings.fps;
        self.clips
            .iter()
            .map(|c| c.timeline_end_on(fps))
            .max()
            .unwrap_or(Ns::ZERO)
    }

    /// Sorted, deduplicated clip starts and ends across all tracks.
    pub fn edit_points(&self) -> Vec<Ns> {
        let mut points: Vec<Ns> = self
            .clips
            .iter()
            .flat_map(|c| [c.timeline_start, c.timeline_end_on(self.settings.fps)])
            .collect();
        points.sort_unstable();
        points.dedup();
        points
    }

    fn video_clips(&self) -> impl Iterator<Item = &Clip> {
        let video: HashSet<TrackId> = self
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Video)
            .map(|t| t.id)
            .collect();
        self.clips.iter().filter(move |c| video.contains(&c.track))
    }

    /// Where source time `source_t` of `asset` appears on the timeline: one
    /// result per video clip showing it, sorted. Empty if it is not shown.
    pub fn source_to_timeline(&self, asset: AssetId, source_t: Ns) -> Vec<Ns> {
        self.source_to_timeline_with_speed(asset, source_t)
            .into_iter()
            .map(|(t, _)| t)
            .collect()
    }

    /// [`source_to_timeline`](Self::source_to_timeline) with the speed of the
    /// clip showing each result, so a caller can also map a source length
    /// (`Speed::to_timeline`).
    pub fn source_to_timeline_with_speed(
        &self,
        asset: AssetId,
        source_t: Ns,
    ) -> Vec<(Ns, crate::time::Speed)> {
        let mut out: Vec<(Ns, crate::time::Speed)> = self
            .video_clips()
            .filter(|c| c.asset == asset && c.source_range().range.contains(source_t))
            .map(|c| (c.source_to_timeline(source_t), c.speed))
            .collect();
        out.sort_unstable_by_key(|(t, _)| *t);
        out
    }

    /// What the topmost video clip shows at timeline time `t`, as
    /// `(asset, source time)`. `None` over a gap.
    pub fn timeline_to_source(&self, t: Ns) -> Option<(AssetId, Ns)> {
        self.tracks
            .iter()
            .filter(|tr| tr.kind == TrackKind::Video)
            .find_map(|tr| self.clip_at(tr.id, t))
            .map(|c| (c.asset, c.timeline_to_source(t)))
    }

    /// The timeline ranges onto which a source range maps: the parts of
    /// `source.range` that video clips actually show. The result is sorted
    /// and merged (touching or overlapping pieces become one range), so a
    /// source range that spans a cut between two source-contiguous clips maps
    /// to one range, while the same source used twice yields two.
    pub fn map_source_range(&self, source: SourceRange) -> Vec<Range> {
        self.map_source_range_covered(source)
            .into_iter()
            .map(|(r, _)| r)
            .collect()
    }

    /// [`map_source_range`](Self::map_source_range) with how much source
    /// each timeline range shows (more than its own length when sped up), so
    /// a caller can tell a range that shows only part of `source` from one
    /// that shows all of it at any speed.
    pub fn map_source_range_covered(&self, source: SourceRange) -> Vec<(Range, Ns)> {
        let mut pieces: Vec<(Range, Ns)> = self
            .video_clips()
            .filter(|c| c.asset == source.asset)
            .filter_map(|c| {
                let shown = c.source_range().range.intersect(source.range)?;
                Some((c.source_span_to_timeline(shown), shown.len()))
            })
            .collect();
        pieces.sort_by_key(|(r, _)| r.start);
        merge_covered(pieces)
    }

    /// An index of the video clips by asset and source time, for mapping many
    /// source ranges (a transcript's words, say) without rescanning every
    /// clip for each one. It borrows the project, so it cannot go stale.
    pub fn source_index(&self) -> SourceIndex<'_> {
        let mut by_asset: HashMap<AssetId, Vec<(Range, usize, &Clip)>> = HashMap::new();
        let video: HashSet<TrackId> = self
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Video)
            .map(|t| t.id)
            .collect();
        for (i, c) in self.clips.iter().enumerate() {
            if video.contains(&c.track) {
                by_asset
                    .entry(c.asset)
                    .or_default()
                    .push((c.source_range().range, i, c));
            }
        }
        let by_asset = by_asset
            .into_iter()
            .map(|(asset, mut clips)| {
                clips.sort_by_key(|(r, i, _)| (r.start, *i));
                let mut max_end = vec![Ns::ZERO; clips.len()];
                fill_max_end(&clips, &mut max_end, 0, clips.len());
                (asset, AssetClips { clips, max_end })
            })
            .collect();
        SourceIndex { by_asset }
    }

    // ----- suggested cuts (decision Q10: anchored in source time) -----

    /// Where the cut lands on the timeline, as frame-aligned ranges, sorted
    /// and merged. Pieces shorter than a frame are dropped. Empty if the cut
    /// is stale.
    pub fn cut_timeline_ranges(&self, cut: &SuggestedCut) -> Vec<Range> {
        let fps = self.settings.fps;
        let mut out: Vec<Range> = Vec::new();
        for r in self.map_source_range(cut.source) {
            let (s, e) = (fps.ns_to_frame_round(r.start), fps.ns_to_frame_round(r.end));
            if e > s {
                let r = Range::new(fps.frame_to_ns(s), fps.frame_to_ns(e));
                match out.last_mut() {
                    Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
                    _ => out.push(r),
                }
            }
        }
        out
    }

    /// A cut is stale when none of its source is on the timeline any more.
    pub fn is_stale(&self, cut: &SuggestedCut) -> bool {
        self.cut_timeline_ranges(cut).is_empty()
    }

    /// Ids of cuts (any status) that touch the timeline `range`, sorted.
    pub fn cuts_in_range(&self, range: Range) -> Vec<CutId> {
        self.suggested_cuts
            .iter()
            .filter(|c| {
                self.cut_timeline_ranges(c)
                    .iter()
                    .any(|r| r.overlaps(range))
            })
            .map(|c| c.id)
            .collect()
    }

    /// Ids of cuts (any status) with `confidence >= min`, sorted.
    pub fn cuts_with_confidence_at_least(&self, min: f32) -> Vec<CutId> {
        self.suggested_cuts
            .iter()
            .filter(|c| c.confidence >= min)
            .map(|c| c.id)
            .collect()
    }
}

/// Merges timeline pieces sorted by start: touching or overlapping pieces
/// become one, and their source coverage adds up.
fn merge_covered(pieces: Vec<(Range, Ns)>) -> Vec<(Range, Ns)> {
    let mut merged: Vec<(Range, Ns)> = Vec::with_capacity(pieces.len());
    for (r, covered) in pieces {
        match merged.last_mut() {
            Some((last, total)) if r.start <= last.end => {
                last.end = last.end.max(r.end);
                *total += covered;
            }
            _ => merged.push((r, covered)),
        }
    }
    merged
}

/// The video clips of a project indexed by asset and source time; see
/// [`Project::source_index`].
pub struct SourceIndex<'a> {
    by_asset: HashMap<AssetId, AssetClips<'a>>,
}

/// One asset's video clips as an implicit interval tree: `clips` is sorted
/// by source start, the node for `lo..hi` is its middle element with the
/// halves either side as children, and `max_end[mid]` is the latest source
/// end in that node's subtree.
struct AssetClips<'a> {
    /// Source range, position in `project.clips`, and the clip.
    clips: Vec<(Range, usize, &'a Clip)>,
    max_end: Vec<Ns>,
}

/// Fills `max_end` for the subtree over `lo..hi` and returns its maximum.
fn fill_max_end(clips: &[(Range, usize, &Clip)], max_end: &mut [Ns], lo: usize, hi: usize) -> Ns {
    if lo >= hi {
        return Ns(i64::MIN);
    }
    let mid = lo + (hi - lo) / 2;
    let left = fill_max_end(clips, max_end, lo, mid);
    let right = fill_max_end(clips, max_end, mid + 1, hi);
    max_end[mid] = clips[mid].0.end.max(left).max(right);
    max_end[mid]
}

impl AssetClips<'_> {
    /// Pushes every clip in `lo..hi` whose source range may overlap `r`.
    /// Subtrees that end at or before `r.start`, and clips that start at or
    /// after `r.end`, are skipped; the caller still intersects.
    fn overlapping(&self, r: Range, lo: usize, hi: usize, out: &mut Vec<usize>) {
        if lo >= hi {
            return;
        }
        let mid = lo + (hi - lo) / 2;
        if self.max_end[mid] <= r.start {
            return;
        }
        self.overlapping(r, lo, mid, out);
        if self.clips[mid].0.start < r.end {
            out.push(mid);
            self.overlapping(r, mid + 1, hi, out);
        }
    }
}

impl SourceIndex<'_> {
    /// The same as [`Project::map_source_range_covered`], in time
    /// logarithmic in the asset's clip count plus the clips that overlap.
    pub fn map_source_range_covered(&self, source: SourceRange) -> Vec<(Range, Ns)> {
        let Some(asset) = self.by_asset.get(&source.asset) else {
            return Vec::new();
        };
        let mut hits = Vec::new();
        asset.overlapping(source.range, 0, asset.clips.len(), &mut hits);
        // Visit the clips in project order, as the full scan does, so the
        // stable sort below sees the pieces in the same order.
        hits.sort_unstable_by_key(|&h| asset.clips[h].1);
        let mut pieces: Vec<(Range, Ns)> = hits
            .into_iter()
            .filter_map(|h| {
                let (range, _, c) = asset.clips[h];
                let shown = range.intersect(source.range)?;
                Some((c.source_span_to_timeline(shown), shown.len()))
            })
            .collect();
        pieces.sort_by_key(|(r, _)| r.start);
        merge_covered(pieces)
    }
}

/// The gain a track contributes to the mix, with mute and solo applied.
///
/// Muted is always silent (0.0), even if soloed. If any audio track is
/// soloed, the other audio tracks are silent too. Solo only concerns audio:
/// a video or overlay track is just muted or not. An unknown track is 0.0.
pub fn effective_track_gain(p: &Project, track: TrackId) -> f64 {
    let Some(t) = p.track(track) else {
        return 0.0;
    };
    if t.muted {
        return 0.0;
    }
    if t.kind == TrackKind::Audio
        && !t.solo
        && p.tracks
            .iter()
            .any(|o| o.kind == TrackKind::Audio && o.solo)
    {
        return 0.0;
    }
    t.gain
}

/// A broken project invariant. These indicate a bug in a command (or a
/// hand-edited file), not a user mistake.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum InvariantError {
    #[error("clips are not sorted by (track, timeline_start) at index {index}")]
    Unsorted { index: usize },
    #[error("clips {a} and {b} overlap on track {track}")]
    Overlap {
        track: TrackId,
        a: ClipId,
        b: ClipId,
    },
    #[error("id {0} is used by more than one item")]
    DuplicateId(u64),
    #[error("id {id} is not below next_id ({next_id})")]
    IdNotAllocated { id: u64, next_id: u64 },
    #[error("clip {clip} is invalid: {source}")]
    InvalidClip {
        clip: ClipId,
        source: crate::edit::EditError,
    },
    #[error("linked clips {a} and {b} differ in timeline_start, duration or speed")]
    LinkMismatch { a: ClipId, b: ClipId },
    #[error("link group {0} has fewer than two clips")]
    SingletonLink(crate::model::LinkId),
    #[error("track {0} has an unusable gain")]
    BadTrackGain(TrackId),
    #[error("settings have a zero frame rate")]
    BadFrameRate,
    #[error("transition {id} is invalid: {reason}")]
    BadTransition {
        id: crate::model::TransitionId,
        reason: String,
    },
    #[error("short {id} is invalid: {reason}")]
    BadShort {
        id: crate::model::ShortId,
        reason: String,
    },
    #[error("effect {id} is invalid: {reason}")]
    BadEffect {
        id: crate::model::EffectId,
        reason: String,
    },
}

/// Checks everything the commands promise to preserve: sorted clips, no
/// overlaps per track, unique ids all below `next_id`, valid frame-aligned
/// clips, and linked clips that share start and duration.
pub fn check_invariants(p: &Project) -> Result<(), InvariantError> {
    check_invariants_with(p, true)
}

/// What a loaded file must satisfy before anything trusts it:
/// [`check_invariants`] without the frame-boundary checks, which older
/// files (shorts copied between frame rates) may fail harmlessly.
pub fn check_loaded(p: &Project) -> Result<(), InvariantError> {
    check_invariants_with(p, false)
}

fn check_invariants_with(p: &Project, frames: bool) -> Result<(), InvariantError> {
    if !p.settings.fps.is_valid() {
        return Err(InvariantError::BadFrameRate);
    }

    let ids = p
        .assets
        .iter()
        .map(|a| a.id.0)
        .chain(p.tracks.iter().map(|t| t.id.0))
        .chain(p.clips.iter().map(|c| c.id.0))
        .chain(p.markers.iter().map(|m| m.id.0))
        .chain(p.suggested_cuts.iter().map(|s| s.id.0))
        .chain(p.logs.iter().map(|l| l.id.0))
        .chain(p.transitions.iter().map(|t| t.id.0))
        .chain(p.shorts.iter().map(|s| s.id.0))
        .chain(p.effects.iter().map(|e| e.id.0));
    let mut seen = HashSet::new();
    for id in ids {
        if id >= p.next_id {
            return Err(InvariantError::IdNotAllocated {
                id,
                next_id: p.next_id,
            });
        }
        if !seen.insert(id) {
            return Err(InvariantError::DuplicateId(id));
        }
    }

    for t in &p.tracks {
        if !(t.gain.is_finite() && (0.0..=crate::edit::MAX_TRACK_GAIN).contains(&t.gain)) {
            return Err(InvariantError::BadTrackGain(t.id));
        }
    }

    for (i, pair) in p.clips.windows(2).enumerate() {
        let key = |c: &Clip| (c.track, c.timeline_start);
        if key(&pair[0]) > key(&pair[1]) {
            return Err(InvariantError::Unsorted { index: i + 1 });
        }
        if pair[0].track == pair[1].track
            && pair[0].timeline_end_on(p.settings.fps) - pair[1].timeline_start > EDGE_TOLERANCE
        {
            return Err(InvariantError::Overlap {
                track: pair[0].track,
                a: pair[0].id,
                b: pair[1].id,
            });
        }
    }

    for c in &p.clips {
        crate::edit::validate_clip_with(p, c, frames)
            .map_err(|source| InvariantError::InvalidClip { clip: c.id, source })?;
    }

    // Linked clips: compare each with the first clip of its group.
    let mut first_of_group = std::collections::HashMap::new();
    for c in &p.clips {
        if let Some(group) = c.link_group {
            let first = first_of_group.entry(group).or_insert(c);
            // The group shares its core range; a J/L cut makes the audio's
            // own range differ.
            let fps = p.settings.fps;
            let key = |c: &Clip| {
                (
                    fps.ns_to_frame_round(c.core_start()),
                    fps.ns_to_frame_round(c.core_duration()),
                    c.speed,
                )
            };
            if key(first) != key(c) {
                return Err(InvariantError::LinkMismatch {
                    a: first.id,
                    b: c.id,
                });
            }
        }
    }
    let mut sizes: std::collections::HashMap<crate::model::LinkId, usize> =
        std::collections::HashMap::new();
    for c in &p.clips {
        if let Some(group) = c.link_group {
            *sizes.entry(group).or_default() += 1;
        }
    }
    if let Some((group, _)) = sizes.into_iter().filter(|(_, n)| *n < 2).min() {
        return Err(InvariantError::SingletonLink(group));
    }

    crate::edit::validate_transitions(p)
        .map_err(|(id, reason)| InvariantError::BadTransition { id, reason })?;
    crate::edit::validate_shorts(p)
        .map_err(|(id, reason)| InvariantError::BadShort { id, reason })?;
    crate::edit::validate_effects(p)
        .map_err(|(id, reason)| InvariantError::BadEffect { id, reason })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::LinkId;
    use crate::testutil::*;
    use crate::time::FrameRate;

    /// V1: [0,5) game 0.. , [10,15) game 20..  ; A1: [0,5) ; O1 nothing.
    fn timeline() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(5)),
                Clip {
                    source_in: secs(20),
                    ..clip(11, V1, secs(10), secs(5))
                },
                clip(12, A1, secs(0), secs(5)),
            ],
        );
        p
    }

    #[test]
    fn appended_off_grid_clips_never_overlap_and_stay_on_grid() {
        let fps = FrameRate::new(60, 1);
        let mut p = project_with_assets();
        p.settings.fps = fps;
        let dur = |n| fps.frame_to_ns(n);
        for (i, n) in [241, 241, 241, 360].into_iter().enumerate() {
            let start = p.timeline_duration();
            assert!(fps.is_aligned(start), "start {start:?} off grid");
            insert(&mut p, vec![clip(20 + i as u64, V1, start, dur(n))]);
        }
        check_invariants(&p).unwrap();
        let last = p.clips.last().unwrap();
        assert_eq!(p.timeline_duration(), last.timeline_end_on(fps));
        assert!(fps.is_aligned(p.timeline_duration()));
        for pair in p.clips.windows(2) {
            assert!(pair[0].timeline_end_on(fps) <= pair[1].timeline_start);
        }
    }

    #[test]
    fn track_queries() {
        let p = timeline();
        let ids = |cs: &[Clip]| cs.iter().map(|c| c.id.0).collect::<Vec<_>>();
        assert_eq!(ids(p.clips_on_track(V1)), [10, 11]);
        assert_eq!(ids(p.clips_on_track(A1)), [12]);
        assert!(p.clips_on_track(A2).is_empty());
        assert!(p.clips_on_track(TrackId(99)).is_empty());

        assert_eq!(p.clip_at(V1, secs(0)).unwrap().id, ClipId(10));
        assert_eq!(p.clip_at(V1, secs(5) - Ns(1)).unwrap().id, ClipId(10));
        assert!(p.clip_at(V1, secs(5)).is_none()); // end exclusive; also a gap
        assert!(p.clip_at(V1, secs(7)).is_none());
        assert_eq!(p.clip_at(V1, secs(10)).unwrap().id, ClipId(11));
        assert!(p.clip_at(V1, secs(15)).is_none());
        assert!(p.clip_at(V1, Ns(-1)).is_none());
        assert!(p.clip_at(A2, secs(1)).is_none());
    }

    #[test]
    fn range_duration_and_edit_points() {
        let p = timeline();
        let hits = p.clips_in_range(Range::new(secs(4), secs(11)));
        let mut ids: Vec<_> = hits.iter().map(|c| c.id.0).collect();
        ids.sort();
        assert_eq!(ids, [10, 11, 12]);
        assert!(p.clips_in_range(Range::new(secs(5), secs(10))).is_empty());
        assert_eq!(p.timeline_duration(), secs(15));
        assert_eq!(p.edit_points(), [secs(0), secs(5), secs(10), secs(15)]);

        let empty = project_with_assets();
        assert_eq!(empty.timeline_duration(), Ns::ZERO);
        assert!(empty.edit_points().is_empty());
    }

    #[test]
    fn linked_clips() {
        let mut p = timeline();
        assert_eq!(p.linked(ClipId(10)), [ClipId(10)]);
        assert!(p.linked(ClipId(99)).is_empty());
        for c in &mut p.clips {
            if c.id.0 == 10 || c.id.0 == 12 {
                c.link_group = Some(LinkId(8));
            }
        }
        assert_eq!(p.linked(ClipId(12)), [ClipId(10), ClipId(12)]);
        check_invariants(&p).unwrap();
    }

    #[test]
    fn mapping_with_gap() {
        let p = timeline();
        assert_eq!(p.source_to_timeline(GAME, secs(2)), [secs(2)]);
        assert_eq!(p.source_to_timeline(GAME, secs(22)), [secs(12)]);
        assert!(p.source_to_timeline(GAME, secs(7)).is_empty()); // cut out
        assert!(p.source_to_timeline(BROLL, secs(2)).is_empty());
        assert_eq!(p.timeline_to_source(secs(12)), Some((GAME, secs(22))));
        assert_eq!(p.timeline_to_source(secs(0)), Some((GAME, secs(0))));
        assert_eq!(p.timeline_to_source(secs(7)), None);
        // Audio and gaps: audio clips do not count as video.
        assert_eq!(p.timeline_to_source(secs(5)), None);
    }

    #[test]
    fn same_source_used_twice() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(5)),
                clip(11, V1, secs(8), secs(5)), // source 0..5 again
            ],
        );
        assert_eq!(p.source_to_timeline(GAME, secs(1)), [secs(1), secs(9)]);
        let src = SourceRange {
            asset: GAME,
            range: Range::new(secs(1), secs(3)),
        };
        assert_eq!(
            p.map_source_range(src),
            [Range::new(secs(1), secs(3)), Range::new(secs(9), secs(11))]
        );
    }

    #[test]
    fn source_range_spanning_a_cut() {
        let mut p = project_with_assets();
        // Source 0..10 split into two adjacent clips, then a piece removed
        // from the source's later part.
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(4)),
                Clip {
                    source_in: secs(4),
                    ..clip(11, V1, secs(4), secs(2))
                },
                Clip {
                    source_in: secs(8),
                    ..clip(12, V1, secs(6), secs(2))
                },
            ],
        );
        let src = |a, b| SourceRange {
            asset: GAME,
            range: Range::new(secs(a), secs(b)),
        };
        // Across the contiguous cut at 4: one merged range.
        assert_eq!(
            p.map_source_range(src(3, 5)),
            [Range::new(secs(3), secs(5))]
        );
        // Source 5..9 touches c11 (shows 5..6) and c12 (shows 8..9), which are
        // adjacent on the timeline (5..6 and 6..7), so they merge.
        assert_eq!(
            p.map_source_range(src(5, 9)),
            [Range::new(secs(5), secs(7))]
        );
        // A hole in the source (6..8) is not on the timeline.
        assert!(p.map_source_range(src(6, 8)).is_empty());
        assert!(
            p.map_source_range(SourceRange {
                asset: BROLL,
                range: Range::new(secs(0), secs(9))
            })
            .is_empty()
        );
    }

    #[test]
    fn upper_video_track_wins_and_overlay_is_ignored() {
        let mut p = project_with_assets();
        // A second video track *above* V1.
        let top = TrackId(p.alloc_id());
        p.tracks.insert(
            0,
            crate::model::Track {
                id: top,
                kind: TrackKind::Video,
                name: "V2".into(),
                role: None,
                muted: false,
                solo: false,
                gain: 1.0,
            },
        );
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(5)),
                Clip {
                    asset: BROLL,
                    ..clip(11, top, secs(2), secs(2))
                },
                Clip {
                    asset: BROLL,
                    ..clip(12, O1, secs(0), secs(5))
                },
            ],
        );
        assert_eq!(p.timeline_to_source(secs(3)), Some((BROLL, secs(1))));
        assert_eq!(p.timeline_to_source(secs(1)), Some((GAME, secs(1))));
        // Overlay clips are not source footage.
        assert!(p.source_to_timeline(BROLL, secs(4)).is_empty());
        check_invariants(&p).unwrap();
    }

    #[test]
    fn invariants_hold_for_valid_and_catch_breakage() {
        let p = timeline();
        check_invariants(&p).unwrap();

        let mut q = p.clone();
        q.clips.swap(0, 1);
        assert!(matches!(
            check_invariants(&q),
            Err(InvariantError::Unsorted { .. })
        ));

        let mut q = p.clone();
        q.clips[1].timeline_start = secs(3); // overlaps c10, still sorted
        assert!(matches!(
            check_invariants(&q),
            Err(InvariantError::Overlap { .. })
        ));

        let mut q = p.clone();
        q.clips[0].id = ClipId(1); // a track id
        assert_eq!(check_invariants(&q), Err(InvariantError::DuplicateId(1)));

        let mut q = p.clone();
        q.next_id = 10;
        assert!(matches!(
            check_invariants(&q),
            Err(InvariantError::IdNotAllocated { .. })
        ));

        let mut q = p.clone();
        q.clips[0].timeline_start = Ns(1);
        assert!(matches!(
            check_invariants(&q),
            Err(InvariantError::InvalidClip { .. })
        ));

        let mut q = p.clone();
        q.clips[0].link_group = Some(LinkId(8));
        q.clips[2].link_group = Some(LinkId(8));
        q.clips[2].duration = secs(4);
        assert!(matches!(
            check_invariants(&q),
            Err(InvariantError::LinkMismatch { .. })
        ));

        let mut q = p;
        q.settings.fps.den = 0;
        assert_eq!(check_invariants(&q), Err(InvariantError::BadFrameRate));
    }

    #[test]
    fn r01_placing_clips_back_to_back_stays_on_the_frame_grid() {
        use crate::edit::EditCommand;
        let mut p = project_with_assets();
        p.settings.fps = crate::time::FrameRate::new(60, 1);
        let fps = p.settings.fps;
        // hevc.mkv-like: 241 frames at 60 fps, each end rounded separately.
        for (i, frames) in [241, 241, 241, 150].into_iter().enumerate() {
            let start = p.timeline_duration();
            assert!(fps.is_aligned(start), "clip {i} would start at {start:?}");
            let c = Clip {
                duration: fps.frame_to_ns(frames),
                ..clip(20 + i as u64, V1, start, Ns::ZERO)
            };
            run(&mut p, EditCommand::InsertClips { clips: vec![c] });
        }
        assert!(fps.is_aligned(p.timeline_duration()));
    }
}
