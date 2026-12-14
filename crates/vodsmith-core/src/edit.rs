//! The only way to change a [`Project`]: serializable [`EditCommand`]s.
//!
//! `apply` returns the inverse command (decision Q8), which is what the undo
//! stack stores. The [`Executor`] adds authorship and the revision bump.
//!
//! Adding a command: add an enum variant (`edit/command.rs`), dispatch it
//! in its group in `edit/apply.rs` to the module that implements it
//! (validate before mutating, return the inverse), and add apply + undo
//! tests using `testutil::assert_round_trip`. Prefer building complex
//! inverses from the primitives here (`ReplaceClips`, `Batch`).

use std::collections::HashSet;

use crate::model::{
    Asset, AssetId, Author, Clip, ClipId, CutId, EffectId, LogId, Marker, MarkerId, Project,
    ShortId, TrackId, TrackKind, TransitionId,
};
use crate::time::{EDGE_TOLERANCE, Range};

mod apply;
mod audio;
mod bookends;
mod command;
mod cuts;
mod delete;
mod describe;
mod ducking;
mod effects;
mod episode;
mod fade_times;
mod fades;
mod identity;
mod jl;
mod link;
mod logs;
mod markers;
mod metadata;
mod moves;
mod overlays;
mod plan;
mod relink;
mod roles;
mod settings;
mod shorts;
mod slip;
mod speed;
mod split;
mod titles;
mod tracks;
mod transitions;
mod trim;
mod zoom;

pub use bookends::join_transitions;
pub use command::{CaptionsEdit, Edge, EditCommand};
pub use effects::{fix_effects, validate_effects};
pub use episode::{MAX_EPISODE, MAX_SUBTITLE};
pub use jl::cut_targets;
pub use metadata::{
    MAX_DESCRIPTION, MAX_SUMMARY, MAX_TAGS, MAX_TITLE, MAX_TITLE_OPTIONS, YOUTUBE_DESCRIPTION,
    YOUTUBE_TAGS, YOUTUBE_TITLE, check_guide_url, check_release_date, description_with_summary,
    tags_chars, youtube_warnings,
};
pub use shorts::{
    CropRect, MAX_SHORT_NAME_CHARS, crop_at, crop_rect, crop_window_width, crop_x_bounds,
    fix_shorts, validate_shorts,
};
pub use speed::{plan_speed_up, plan_speed_up_cuts};
pub use tracks::MAX_TRACK_GAIN;
pub use transitions::{ExtendedClip, TransitionGeometry, fix_transitions, validate_transitions};

/// Why a command was rejected. Variants carry ids so the API can say which
/// thing was wrong. A rejected command leaves the project unchanged.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum EditError {
    #[error("unknown asset {0}")]
    UnknownAsset(AssetId),
    #[error("unknown track {0}")]
    UnknownTrack(TrackId),
    #[error("unknown clip {0}")]
    UnknownClip(ClipId),
    #[error("asset {0} already exists")]
    DuplicateAsset(AssetId),
    #[error("clip {0} appears more than once or already exists")]
    DuplicateClip(ClipId),
    #[error("id {0} is already used by another item")]
    IdInUse(u64),
    #[error("asset {asset} is still used by clips {clips:?}")]
    AssetInUse { asset: AssetId, clips: Vec<ClipId> },
    #[error("clip {clip} does not fit track {track} ({reason})")]
    TrackKindMismatch {
        clip: ClipId,
        track: TrackId,
        reason: &'static str,
    },
    #[error("clip {clip}: asset {asset} has no audio stream {stream}")]
    NoSuchStream {
        clip: ClipId,
        asset: AssetId,
        stream: u32,
    },
    #[error("clip {clip}: source range is outside asset {asset}")]
    SourceOutOfRange { clip: ClipId, asset: AssetId },
    #[error("clip {clip}: {field} is not on a frame boundary")]
    NotFrameAligned { clip: ClipId, field: &'static str },
    #[error("clip {clip}: {reason}")]
    InvalidClip { clip: ClipId, reason: &'static str },
    #[error("clips {a} and {b} overlap on track {track}")]
    Overlap {
        track: TrackId,
        a: ClipId,
        b: ClipId,
    },
    #[error("track {track} still holds clips {clips:?}")]
    TrackNotEmpty { track: TrackId, clips: Vec<ClipId> },
    #[error("unknown suggested cut {0}")]
    UnknownCut(CutId),
    #[error("suggested cut {0} appears more than once or already exists")]
    DuplicateCut(CutId),
    /// Every cut asked for is stale, i.e. its source is not on the timeline.
    #[error("cuts {0:?} are stale: their source is no longer on the timeline")]
    StaleCuts(Vec<CutId>),
    #[error("revision mismatch: expected {expected}, the project is at {actual}")]
    RevisionMismatch { expected: u64, actual: u64 },
    #[error("clip {0} is not an audio clip; only audio clips have a volume")]
    NotAudioClip(ClipId),
    #[error("track {track} is {kind} track; only audio tracks have a volume")]
    NotAudioTrack { track: TrackId, kind: &'static str },
    #[error("clip {0} is an audio clip; audio fades use set_clip_audio")]
    NotVideoClip(ClipId),
    #[error("unknown transition {0}")]
    UnknownTransition(TransitionId),
    #[error("unknown short {0}")]
    UnknownShort(ShortId),
    #[error("unknown effect {0}")]
    UnknownEffect(EffectId),
    #[error("unknown marker {0}")]
    UnknownMarker(MarkerId),
    #[error("marker {0} appears more than once or already exists")]
    DuplicateMarker(MarkerId),
    #[error("unknown log {0}")]
    UnknownLog(LogId),
    #[error("log {0} already exists")]
    DuplicateLog(LogId),
    /// An argument is unusable regardless of the project state.
    #[error("invalid argument: {0}")]
    InvalidArgument(&'static str),
    /// The command would change nothing (e.g. a split at a clip edge).
    #[error("nothing to do")]
    NothingToDo,
    /// Like [`NothingToDo`](Self::NothingToDo), with the reason.
    #[error("nothing to do: {0}")]
    Nothing(String),
    /// Like [`InvalidArgument`](Self::InvalidArgument), with a message that
    /// names the offending item.
    #[error("invalid argument: {0}")]
    Invalid(String),
}

/// Restores the sort orders documented on [`Project`]'s fields.
pub fn normalize(p: &mut Project) {
    p.assets.sort_by_key(|a| a.id);
    p.clips.sort_by_key(|c| (c.track, c.timeline_start, c.id));
    p.markers.sort_by_key(|m| (m.at, m.id));
    p.suggested_cuts.sort_by_key(|s| s.id);
    p.logs.sort_by_key(|l| l.id);
    p.transitions.sort_by_key(|t| t.id);
    p.shorts.sort_by_key(|s| s.id);
}

/// The outcome of [`Executor::execute`], i.e. one journal entry's worth.
#[derive(Clone, Debug, PartialEq)]
pub struct Applied {
    /// The project revision after this command.
    pub revision: u64,
    /// The command as it was applied (what redo replays).
    pub command: EditCommand,
    /// Undoes `command`.
    pub inverse: EditCommand,
    pub author: Author,
    /// One line for the history list, e.g. "Split c12 at 0:04:12.300".
    pub summary: String,
    /// What the command adjusted on the way (clamped trims, skipped items).
    pub notes: Vec<String>,
}

/// Runs commands against a project. Stateless: it exists so that "apply,
/// bump the revision, record who did it" has exactly one implementation.
pub struct Executor;

impl Executor {
    /// Applies `cmd`, bumps `p.revision` (also for undo/redo, Q12) and returns
    /// what was done. On error the project is unchanged.
    ///
    /// `Applied::command` is what redo replays, so it must produce the very
    /// same result later. Commands that allocate ids (split, duplicate, ...)
    /// would hand out *new* ids on a replay, because `next_id` never goes
    /// back; such commands are therefore recorded in their resolved form (the
    /// inverse of the inverse: an exact `ReplaceClips`, ...). `describe()` of
    /// the original is kept in `summary`. Detection is automatic: any command
    /// that moved `next_id` is resolved.
    pub fn execute(
        p: &mut Project,
        cmd: EditCommand,
        author: Author,
    ) -> Result<Applied, EditError> {
        let mut summary = cmd.describe();
        let facts = describe::Before::capture(p, &cmd);
        let next_id_before = p.next_id;
        let mut notes = Vec::new();
        let inverse = cmd.clone().apply_as(p, &mut notes, author)?;
        if let Some(actual) = facts.describe_applied(p, &cmd) {
            summary = actual;
        }
        let command = if p.next_id == next_id_before {
            cmd
        } else {
            let mut scratch = p.clone();
            match inverse.clone().apply(&mut scratch) {
                Ok(redo) => redo,
                Err(e) => {
                    tracing::error!("could not resolve {summary:?} for redo: {e}");
                    cmd
                }
            }
        };
        p.revision += 1;
        Ok(Applied {
            revision: p.revision,
            command,
            inverse,
            author,
            summary,
            notes,
        })
    }
}

/// Every id in use, of any kind, ignoring the given clips.
fn used_ids(p: &Project, ignoring: &HashSet<ClipId>) -> HashSet<u64> {
    used_ids_except(p, ignoring, &HashSet::new())
}

/// Like [`used_ids`], also ignoring some markers.
fn used_ids_except(
    p: &Project,
    ignoring: &HashSet<ClipId>,
    ignoring_markers: &HashSet<MarkerId>,
) -> HashSet<u64> {
    let mut ids = HashSet::new();
    ids.extend(p.assets.iter().map(|a| a.id.0));
    ids.extend(p.tracks.iter().map(|t| t.id.0));
    ids.extend(
        p.clips
            .iter()
            .filter(|c| !ignoring.contains(&c.id))
            .map(|c| c.id.0),
    );
    ids.extend(
        p.markers
            .iter()
            .filter(|m| !ignoring_markers.contains(&m.id))
            .map(|m| m.id.0),
    );
    ids.extend(p.suggested_cuts.iter().map(|s| s.id.0));
    ids.extend(p.logs.iter().map(|l| l.id.0));
    ids.extend(p.transitions.iter().map(|t| t.id.0));
    ids.extend(p.shorts.iter().map(|s| s.id.0));
    ids.extend(p.effects.iter().map(|e| e.id.0));
    ids
}

fn add_asset(p: &mut Project, asset: Asset) -> Result<EditCommand, EditError> {
    if p.asset(asset.id).is_some() {
        return Err(EditError::DuplicateAsset(asset.id));
    }
    if used_ids(p, &HashSet::new()).contains(&asset.id.0) {
        return Err(EditError::IdInUse(asset.id.0));
    }
    let id = asset.id;
    p.reserve_id(id.0);
    p.assets.push(asset);
    Ok(EditCommand::RemoveAsset { id })
}

fn remove_asset(p: &mut Project, id: AssetId) -> Result<EditCommand, EditError> {
    let index = p
        .assets
        .iter()
        .position(|a| a.id == id)
        .ok_or(EditError::UnknownAsset(id))?;
    let users: Vec<ClipId> = p
        .clips
        .iter()
        .filter(|c| c.asset == id)
        .map(|c| c.id)
        .collect();
    if !users.is_empty() {
        return Err(EditError::AssetInUse {
            asset: id,
            clips: users,
        });
    }
    let asset = p.assets.remove(index);
    Ok(EditCommand::AddAsset { asset })
}

/// Checks one clip against the project's assets and tracks. Does not look at
/// other clips (overlap is checked per track by the caller).
pub fn validate_clip(p: &Project, c: &Clip) -> Result<(), EditError> {
    validate_clip_with(p, c, true)
}

/// [`validate_clip`]; `frames: false` leaves out the frame-boundary checks,
/// which an older file may fail without being unsafe to use.
pub fn validate_clip_with(p: &Project, c: &Clip, frames: bool) -> Result<(), EditError> {
    let track = p.track(c.track).ok_or(EditError::UnknownTrack(c.track))?;
    if c.is_title() {
        if !c.speed.is_normal() {
            return Err(EditError::InvalidClip {
                clip: c.id,
                reason: "a title or image overlay cannot change speed",
            });
        }
        return titles::validate_title(p, c, track.kind, frames);
    }
    let asset = p.asset(c.asset).ok_or(EditError::UnknownAsset(c.asset))?;
    let mismatch = |reason| EditError::TrackKindMismatch {
        clip: c.id,
        track: c.track,
        reason,
    };
    match (track.kind, c.stream_index) {
        (TrackKind::Audio, Some(stream)) => {
            if !asset.audio.iter().any(|a| a.index == stream) {
                return Err(EditError::NoSuchStream {
                    clip: c.id,
                    asset: c.asset,
                    stream,
                });
            }
        }
        (TrackKind::Audio, None) => return Err(mismatch("audio clips need a stream_index")),
        (_, Some(_)) => return Err(mismatch("only audio clips have a stream_index")),
        (_, None) => {
            if asset.video.is_none() {
                return Err(mismatch("asset has no video stream"));
            }
        }
    }

    let invalid = |reason| EditError::InvalidClip { clip: c.id, reason };
    if c.duration.0 <= 0 {
        return Err(invalid("duration must be positive"));
    }
    if !c.speed.is_valid() {
        return Err(invalid("speed must be between 0.25x and 16x"));
    }
    if c.source_in.0 < 0 || c.source_end() > asset.duration {
        return Err(EditError::SourceOutOfRange {
            clip: c.id,
            asset: c.asset,
        });
    }
    if c.timeline_start.0 < 0 {
        return Err(invalid("timeline_start must not be negative"));
    }
    let fps = p.settings.fps;
    for (field, t) in [
        ("timeline_start", c.timeline_start),
        ("duration", c.duration),
        ("source_in", c.source_in),
    ] {
        if frames && !fps.is_aligned(t) {
            return Err(EditError::NotFrameAligned { clip: c.id, field });
        }
    }
    if !c.gain.is_finite() || c.gain < 0.0 {
        return Err(invalid("gain must be finite and not negative"));
    }
    if c.fade_in.0 < 0 || c.fade_out.0 < 0 || c.fade_in + c.fade_out > c.duration {
        return Err(invalid("fades must be non-negative and fit in the clip"));
    }
    if !c.jl.is_zero() {
        if c.link_group.is_none() || track.kind != TrackKind::Audio {
            return Err(invalid("only a linked audio clip has J/L offsets"));
        }
        for (field, t) in [("jl.lead", c.jl.lead), ("jl.tail", c.jl.tail)] {
            if frames && !fps.is_aligned(t) {
                return Err(EditError::NotFrameAligned { clip: c.id, field });
            }
        }
        if !(c.jl.lead.is_sane() && c.jl.tail.is_sane())
            || c.core_duration().0 <= 0
            || c.core_start() >= c.timeline_end()
            || c.core_end() <= c.timeline_start
        {
            return Err(invalid(
                "J/L offsets must leave the clip inside its link group",
            ));
        }
    }
    Ok(())
}

/// Removes `remove` then inserts `insert`, validating the result first.
/// Returns the removed clips (in the order of `remove`).
fn replace_clips(
    p: &mut Project,
    remove: Vec<ClipId>,
    insert: Vec<Clip>,
) -> Result<Vec<Clip>, EditError> {
    if remove.is_empty() && insert.is_empty() {
        return Err(EditError::NothingToDo);
    }
    let mut removing = HashSet::new();
    for id in &remove {
        if p.clip(*id).is_none() {
            return Err(EditError::UnknownClip(*id));
        }
        if !removing.insert(*id) {
            return Err(EditError::DuplicateClip(*id));
        }
    }

    let mut taken = used_ids(p, &removing);
    for c in &insert {
        if !taken.insert(c.id.0) {
            // Distinguish "same clip twice" from a clash with another kind.
            let clash = p
                .clips
                .iter()
                .any(|e| e.id == c.id && !removing.contains(&e.id))
                || insert.iter().filter(|o| o.id == c.id).count() > 1;
            return Err(if clash {
                EditError::DuplicateClip(c.id)
            } else {
                EditError::IdInUse(c.id.0)
            });
        }
        validate_clip(p, c)?;
    }

    // Overlap check on every track that gets a new clip: remaining clips plus
    // the new ones, sorted by start, neighbours must not overlap.
    let tracks: HashSet<TrackId> = insert.iter().map(|c| c.track).collect();
    for track in tracks {
        let mut spans: Vec<(Range, ClipId)> = p
            .clips
            .iter()
            .filter(|c| c.track == track && !removing.contains(&c.id))
            .chain(insert.iter().filter(|c| c.track == track))
            .map(|c| (c.timeline_range_on(p.settings.fps), c.id))
            .collect();
        spans.sort_by_key(|(r, id)| (r.start, *id));
        for pair in spans.windows(2) {
            if pair[0].0.end - pair[1].0.start > EDGE_TOLERANCE {
                return Err(EditError::Overlap {
                    track,
                    a: pair[0].1,
                    b: pair[1].1,
                });
            }
        }
    }

    // All checks passed: mutate.
    let mut removed: Vec<Clip> = Vec::with_capacity(remove.len());
    for id in &remove {
        if let Some(i) = p.clips.iter().position(|c| c.id == *id) {
            removed.push(p.clips.remove(i));
        }
    }
    for c in &insert {
        p.reserve_id(c.id.0);
    }
    p.clips.extend(insert);
    Ok(removed)
}

/// Removes `remove` then inserts `insert`. Returns the removed markers (in
/// the order of `remove`). Validates everything before mutating.
fn replace_markers(
    p: &mut Project,
    remove: Vec<MarkerId>,
    insert: Vec<Marker>,
) -> Result<Vec<Marker>, EditError> {
    if remove.is_empty() && insert.is_empty() {
        return Err(EditError::NothingToDo);
    }
    let mut removing = HashSet::new();
    for id in &remove {
        if !p.markers.iter().any(|m| m.id == *id) {
            return Err(EditError::UnknownMarker(*id));
        }
        if !removing.insert(*id) {
            return Err(EditError::DuplicateMarker(*id));
        }
    }
    let mut taken = used_ids_except(p, &HashSet::new(), &removing);
    for m in &insert {
        if !taken.insert(m.id.0) {
            let clash = p
                .markers
                .iter()
                .any(|e| e.id == m.id && !removing.contains(&e.id))
                || insert.iter().filter(|o| o.id == m.id).count() > 1;
            return Err(if clash {
                EditError::DuplicateMarker(m.id)
            } else {
                EditError::IdInUse(m.id.0)
            });
        }
    }
    let mut removed = Vec::with_capacity(remove.len());
    for id in &remove {
        if let Some(i) = p.markers.iter().position(|m| m.id == *id) {
            removed.push(p.markers.remove(i));
        }
    }
    for m in &insert {
        p.reserve_id(m.id.0);
    }
    p.markers.extend(insert);
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::check_invariants;
    use crate::testutil::*;
    use crate::time::Ns;

    fn base() -> Project {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(5)),
                clip(11, A1, secs(0), secs(5)),
            ],
        );
        p
    }

    /// Asserts that the command fails with `err` and the project is unchanged.
    fn rejects(p: &Project, cmd: EditCommand, err: EditError) {
        let mut work = p.clone();
        let before = serde_json::to_string(&work).unwrap();
        assert_eq!(
            Executor::execute(&mut work, cmd, Author::User).unwrap_err(),
            err
        );
        assert_eq!(serde_json::to_string(&work).unwrap(), before);
    }

    #[test]
    fn executor_records_and_bumps_revision() {
        let mut p = project_with_assets();
        let cmd = EditCommand::InsertClips {
            clips: vec![clip(10, V1, secs(0), secs(5))],
        };
        let a = Executor::execute(&mut p, cmd.clone(), Author::Agent).unwrap();
        assert_eq!((a.revision, p.revision), (1, 1));
        assert_eq!(a.author, Author::Agent);
        assert_eq!(a.command, cmd);
        // A failing command does not bump the revision.
        let _ = Executor::execute(&mut p, cmd, Author::User).unwrap_err();
        assert_eq!(p.revision, 1);
    }

    #[test]
    fn relink_asset_round_trip() {
        let p = project_with_assets();
        let old = p.asset(GAME).unwrap().clone();
        let cmd = EditCommand::RelinkAsset {
            asset: GAME,
            path: "/new/place/game.mkv".into(),
        };
        let after = assert_round_trip(&p, cmd.clone());
        let a = after.asset(GAME).unwrap();
        assert_eq!(a.path, std::path::Path::new("/new/place/game.mkv"));
        // Only the path changed.
        let mut expect = old.clone();
        expect.path = a.path.clone();
        assert_eq!(*a, expect);
        // As one step of a batch.
        assert_round_trip(
            &p,
            EditCommand::Batch {
                commands: vec![
                    cmd.clone(),
                    EditCommand::RelinkAsset {
                        asset: BROLL,
                        path: "/new/place/broll.mkv".into(),
                    },
                ],
            },
        );
        // Same path and unknown asset are rejected without changing anything.
        let mut q = after.clone();
        assert!(cmd.apply(&mut q).is_err());
        let same = EditCommand::RelinkAsset {
            asset: GAME,
            path: old.path.clone(),
        };
        assert!(same.apply(&mut p.clone()).is_err());
        let missing = EditCommand::RelinkAsset {
            asset: AssetId(99),
            path: "/x.mkv".into(),
        };
        assert!(missing.apply(&mut p.clone()).is_err());
        let empty = EditCommand::RelinkAsset {
            asset: GAME,
            path: "".into(),
        };
        assert!(empty.apply(&mut p.clone()).is_err());
    }

    #[test]
    fn set_asset_identity_round_trip() {
        use crate::model::{RecordedSource, RecordedStart};
        let p = project_with_assets();
        let start = RecordedStart {
            local_secs: 1_700_000_000,
            source: RecordedSource::ObsFilename,
        };
        let cmd = EditCommand::SetAssetIdentity {
            id: GAME,
            content_key: Some("abc".into()),
            recorded_start: Some(start),
            size: Some(99),
        };
        let after = assert_round_trip(&p, cmd.clone());
        assert_eq!(
            after.asset(GAME).unwrap().content_key.as_deref(),
            Some("abc")
        );
        assert_eq!(after.asset(GAME).unwrap().recorded_start, Some(start));
        assert_eq!(after.asset(GAME).unwrap().size, Some(99));
        // Within a batch (the fill-in step) it is one undo.
        assert_round_trip(
            &p,
            EditCommand::Batch {
                commands: vec![
                    cmd.clone(),
                    EditCommand::SetAssetIdentity {
                        id: BROLL,
                        content_key: Some("def".into()),
                        recorded_start: None,
                        size: None,
                    },
                ],
            },
        );
        // Keys are never replaced by different ones, and unknown assets fail.
        let mut q = after.clone();
        let other = EditCommand::SetAssetIdentity {
            id: GAME,
            content_key: Some("zzz".into()),
            recorded_start: Some(start),
            size: Some(99),
        };
        assert!(other.apply(&mut q).is_err());
        assert_eq!(q, after);
        let mut q = p.clone();
        let missing = EditCommand::SetAssetIdentity {
            id: AssetId(99),
            content_key: None,
            recorded_start: None,
            size: None,
        };
        assert!(missing.apply(&mut q).is_err());
        assert!(cmd.clone().apply(&mut q).is_ok());
        assert!(cmd.apply(&mut q).is_err()); // unchanged
    }

    #[test]
    fn add_remove_asset_round_trip() {
        let p = project_with_assets();
        let mut extra = p.assets[0].clone();
        extra.id = AssetId(7);
        let after = assert_round_trip(&p, EditCommand::AddAsset { asset: extra });
        assert_eq!(after.assets.len(), 3);
        assert_eq!(after.next_id, 8);
        assert_round_trip(&p, EditCommand::RemoveAsset { id: BROLL });
        // Removing from the middle restores the original order.
        assert_round_trip(&p, EditCommand::RemoveAsset { id: GAME });
    }

    #[test]
    fn asset_errors() {
        let p = base();
        rejects(
            &p,
            EditCommand::RemoveAsset { id: AssetId(99) },
            EditError::UnknownAsset(AssetId(99)),
        );
        rejects(
            &p,
            EditCommand::RemoveAsset { id: GAME },
            EditError::AssetInUse {
                asset: GAME,
                clips: vec![ClipId(10), ClipId(11)],
            },
        );
        let dup = p.assets[0].clone();
        rejects(
            &p,
            EditCommand::AddAsset { asset: dup },
            EditError::DuplicateAsset(GAME),
        );
        let mut clash = p.assets[0].clone();
        clash.id = AssetId(V1.0); // same number as a track
        rejects(
            &p,
            EditCommand::AddAsset { asset: clash },
            EditError::IdInUse(V1.0),
        );
    }

    #[test]
    fn insert_remove_round_trip() {
        let p = base();
        let new = vec![
            clip(20, V1, secs(5), secs(3)),
            Clip {
                source_in: secs(2),
                ..clip(21, A2, secs(1), secs(2))
            },
        ];
        let after = assert_round_trip(&p, EditCommand::InsertClips { clips: new });
        assert_eq!(after.clips.len(), 4);
        assert_eq!(after.next_id, 22);
        assert_round_trip(
            &p,
            EditCommand::RemoveClips {
                ids: vec![ClipId(11), ClipId(10)],
            },
        );
    }

    #[test]
    fn replace_round_trip_can_reuse_ids() {
        let p = base();
        // Shorten c10 and add a second piece.
        let cmd = EditCommand::ReplaceClips {
            remove: vec![ClipId(10)],
            insert: vec![
                clip(10, V1, secs(0), secs(2)),
                Clip {
                    source_in: secs(3),
                    ..clip(30, V1, secs(2), secs(2))
                },
            ],
        };
        let after = assert_round_trip(&p, cmd);
        assert_eq!(after.clip(ClipId(10)).unwrap().duration, secs(2));
    }

    #[test]
    fn batch_round_trip_and_atomicity() {
        let p = base();
        let cmd = EditCommand::Batch {
            commands: vec![
                EditCommand::RemoveClips {
                    ids: vec![ClipId(10)],
                },
                EditCommand::InsertClips {
                    clips: vec![clip(40, V1, secs(0), secs(9))],
                },
                EditCommand::RemoveClips {
                    ids: vec![ClipId(11)],
                },
            ],
        };
        let after = assert_round_trip(&p, cmd);
        assert_eq!(after.clips.len(), 1);

        // The second step fails: nothing from the first step may stick.
        let bad = EditCommand::Batch {
            commands: vec![
                EditCommand::RemoveClips {
                    ids: vec![ClipId(10)],
                },
                EditCommand::RemoveClips {
                    ids: vec![ClipId(10)],
                },
            ],
        };
        rejects(&p, bad, EditError::UnknownClip(ClipId(10)));
        assert_round_trip(&p, EditCommand::Batch { commands: vec![] });
    }

    #[test]
    fn insert_validation_errors() {
        let p = base();
        let ins = |c: Clip| EditCommand::InsertClips { clips: vec![c] };
        let c = ClipId(50);
        rejects(
            &p,
            ins(Clip {
                track: TrackId(99),
                ..clip(50, V1, secs(9), secs(1))
            }),
            EditError::UnknownTrack(TrackId(99)),
        );
        rejects(
            &p,
            ins(Clip {
                asset: AssetId(99),
                ..clip(50, V1, secs(9), secs(1))
            }),
            EditError::UnknownAsset(AssetId(99)),
        );
        rejects(
            &p,
            ins(clip(10, V1, secs(9), secs(1))),
            EditError::DuplicateClip(ClipId(10)),
        );
        rejects(
            &p,
            ins(clip(1, V1, secs(9), secs(1))),
            EditError::IdInUse(1),
        );
        rejects(
            &p,
            ins(Clip {
                stream_index: Some(0),
                ..clip(50, V1, secs(9), secs(1))
            }),
            EditError::TrackKindMismatch {
                clip: c,
                track: V1,
                reason: "only audio clips have a stream_index",
            },
        );
        rejects(
            &p,
            ins(Clip {
                stream_index: None,
                ..clip(50, A1, secs(9), secs(1))
            }),
            EditError::TrackKindMismatch {
                clip: c,
                track: A1,
                reason: "audio clips need a stream_index",
            },
        );
        rejects(
            &p,
            ins(Clip {
                stream_index: Some(7),
                ..clip(50, A1, secs(9), secs(1))
            }),
            EditError::NoSuchStream {
                clip: c,
                asset: GAME,
                stream: 7,
            },
        );
        rejects(
            &p,
            ins(Clip {
                source_in: secs(59),
                ..clip(50, V1, secs(9), secs(2))
            }),
            EditError::SourceOutOfRange {
                clip: c,
                asset: GAME,
            },
        );
        rejects(
            &p,
            ins(Clip {
                source_in: Ns(-1),
                ..clip(50, V1, secs(9), secs(2))
            }),
            EditError::SourceOutOfRange {
                clip: c,
                asset: GAME,
            },
        );
        rejects(
            &p,
            ins(clip(50, V1, Ns(1), secs(1))),
            EditError::NotFrameAligned {
                clip: c,
                field: "timeline_start",
            },
        );
        rejects(
            &p,
            ins(clip(50, V1, secs(9), Ns(5))),
            EditError::NotFrameAligned {
                clip: c,
                field: "duration",
            },
        );
        rejects(
            &p,
            ins(Clip {
                source_in: Ns(7),
                ..clip(50, V1, secs(9), secs(1))
            }),
            EditError::NotFrameAligned {
                clip: c,
                field: "source_in",
            },
        );
        let invalid = |reason| EditError::InvalidClip { clip: c, reason };
        rejects(
            &p,
            ins(clip(50, V1, secs(9), Ns(0))),
            invalid("duration must be positive"),
        );
        rejects(
            &p,
            ins(clip(50, V1, secs(-1), secs(1))),
            invalid("timeline_start must not be negative"),
        );
        rejects(
            &p,
            ins(Clip {
                gain: f64::NAN,
                ..clip(50, V1, secs(9), secs(1))
            }),
            invalid("gain must be finite and not negative"),
        );
        rejects(
            &p,
            ins(Clip {
                fade_in: secs(1),
                fade_out: secs(1),
                ..clip(50, V1, secs(9), secs(1))
            }),
            invalid("fades must be non-negative and fit in the clip"),
        );
    }

    #[test]
    fn video_clip_needs_video_stream() {
        let mut p = base();
        p.assets[1].video = None;
        let c = Clip {
            asset: BROLL,
            ..clip(50, V1, secs(9), secs(1))
        };
        rejects(
            &p,
            EditCommand::InsertClips { clips: vec![c] },
            EditError::TrackKindMismatch {
                clip: ClipId(50),
                track: V1,
                reason: "asset has no video stream",
            },
        );
    }

    #[test]
    fn overlap_and_duplicate_errors() {
        let p = base();
        let overlap = EditError::Overlap {
            track: V1,
            a: ClipId(10),
            b: ClipId(50),
        };
        rejects(
            &p,
            EditCommand::InsertClips {
                clips: vec![clip(50, V1, secs(4), secs(2))],
            },
            overlap,
        );
        // Touching is fine.
        assert_round_trip(
            &p,
            EditCommand::InsertClips {
                clips: vec![clip(50, V1, secs(5), secs(2))],
            },
        );
        // Overlap between the new clips themselves.
        rejects(
            &p,
            EditCommand::InsertClips {
                clips: vec![
                    clip(50, V1, secs(6), secs(2)),
                    clip(51, V1, secs(7), secs(2)),
                ],
            },
            EditError::Overlap {
                track: V1,
                a: ClipId(50),
                b: ClipId(51),
            },
        );
        rejects(
            &p,
            EditCommand::InsertClips {
                clips: vec![
                    clip(50, V1, secs(6), secs(1)),
                    clip(50, V1, secs(8), secs(1)),
                ],
            },
            EditError::DuplicateClip(ClipId(50)),
        );
        rejects(
            &p,
            EditCommand::InsertClips { clips: vec![] },
            EditError::NothingToDo,
        );
    }

    #[test]
    fn remove_and_replace_errors() {
        let p = base();
        rejects(
            &p,
            EditCommand::RemoveClips {
                ids: vec![ClipId(99)],
            },
            EditError::UnknownClip(ClipId(99)),
        );
        rejects(
            &p,
            EditCommand::RemoveClips {
                ids: vec![ClipId(10), ClipId(10)],
            },
            EditError::DuplicateClip(ClipId(10)),
        );
        rejects(
            &p,
            EditCommand::RemoveClips { ids: vec![] },
            EditError::NothingToDo,
        );
        // Replace validates the result, so the removal is rolled back with it.
        rejects(
            &p,
            EditCommand::ReplaceClips {
                remove: vec![ClipId(10)],
                insert: vec![Clip {
                    track: TrackId(99),
                    ..clip(10, V1, secs(0), secs(1))
                }],
            },
            EditError::UnknownTrack(TrackId(99)),
        );
    }

    #[test]
    fn replace_markers_round_trip_and_errors() {
        use crate::model::MarkerKind;
        let mut p = base();
        let m = |id, at| Marker {
            id: MarkerId(id),
            at,
            name: "m".into(),
            kind: MarkerKind::Chapter,
        };
        p.markers = vec![m(20, secs(1)), m(21, secs(3))];
        p.next_id = 30;
        let cmd = EditCommand::ReplaceMarkers {
            remove: vec![MarkerId(21)],
            insert: vec![m(21, secs(2)), m(40, secs(9))],
        };
        let after = assert_round_trip(&p, cmd);
        assert_eq!(after.markers.len(), 3);
        assert_eq!(after.next_id, 41);
        rejects(
            &p,
            EditCommand::ReplaceMarkers {
                remove: vec![MarkerId(99)],
                insert: vec![],
            },
            EditError::UnknownMarker(MarkerId(99)),
        );
        rejects(
            &p,
            EditCommand::ReplaceMarkers {
                remove: vec![],
                insert: vec![m(20, secs(5))],
            },
            EditError::DuplicateMarker(MarkerId(20)),
        );
        rejects(
            &p,
            EditCommand::ReplaceMarkers {
                remove: vec![],
                insert: vec![m(10, secs(5))],
            },
            EditError::IdInUse(10),
        );
        rejects(
            &p,
            EditCommand::ReplaceMarkers {
                remove: vec![],
                insert: vec![],
            },
            EditError::NothingToDo,
        );
    }

    #[test]
    fn one_ns_edge_overlap_is_tolerated() {
        // Frames 2 and 4 of 30 fps: 66_666_667 + 66_666_667 > 133_333_333.
        let mut p = project_with_assets();
        let a = Clip {
            timeline_start: frames(2),
            duration: frames(2),
            ..clip(10, V1, secs(0), secs(1))
        };
        let b = clip(11, V1, frames(4), frames(2));
        assert_eq!(a.timeline_end() - b.timeline_start, Ns(1));
        insert(&mut p, vec![a, b]);
        check_invariants(&p).unwrap();
    }

    #[test]
    fn commands_serialize_with_op_tag() {
        let cmd = EditCommand::RemoveClips {
            ids: vec![ClipId(3)],
        };
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(json, r#"{"op":"remove_clips","ids":[3]}"#);
        assert_eq!(serde_json::from_str::<EditCommand>(&json).unwrap(), cmd);
    }

    #[test]
    fn normalize_sorts_by_track_then_start() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(12, A1, secs(0), secs(1)),
                clip(11, V1, secs(5), secs(1)),
                clip(10, V1, secs(0), secs(1)),
            ],
        );
        let order: Vec<u64> = p.clips.iter().map(|c| c.id.0).collect();
        assert_eq!(order, [10, 11, 12]);
    }
}
