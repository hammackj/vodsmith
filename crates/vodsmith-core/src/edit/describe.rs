//! Short human-readable summaries of commands, for the history list.

use super::{Edge, EditCommand};
use crate::model::{Author, ClipId, MarkerKind, Project, ProjectSettings, TrackKind};
use crate::time::{FrameRate, Ns, Range};

/// Facts about the project taken before a command runs, so the summary can
/// say what actually happened (clips really split, a trim's clamped result)
/// rather than what was asked for.
pub(super) enum Before {
    None,
    /// Requested clip ids and their durations.
    Split(Vec<(ClipId, Ns)>),
    /// The trimmed clip's `(timeline_start, source_in)`.
    Trim(Ns, Ns),
    /// The first requested clip's `timeline_start`.
    Move(Ns),
    /// The slipped clip's `source_in`.
    Slip(Ns),
    /// The end of the timeline.
    Delete(Ns),
    /// The id the new marker will get.
    Marker(u64),
    /// The project settings before `SetProjectSettings`.
    Settings(ProjectSettings),
}

fn fps_label(f: FrameRate) -> String {
    if f.den == 1 {
        f.num.to_string()
    } else {
        format!("{}/{}", f.num, f.den)
    }
}

/// `v` without repeats, in first-seen order.
fn dedup(v: &[ClipId]) -> Vec<ClipId> {
    let mut seen = Vec::with_capacity(v.len());
    for id in v {
        if !seen.contains(id) {
            seen.push(*id);
        }
    }
    seen
}

impl Before {
    pub(super) fn capture(p: &Project, cmd: &EditCommand) -> Before {
        match cmd {
            EditCommand::Split { clips: Some(v), .. } => Before::Split(
                dedup(v)
                    .iter()
                    .filter_map(|id| p.clip(*id).map(|c| (*id, c.duration)))
                    .collect(),
            ),
            EditCommand::Trim { clip, .. } => p.clip(*clip).map_or(Before::None, |c| {
                Before::Trim(c.timeline_start, c.source_in)
            }),
            EditCommand::MoveClips { ids, .. } => ids
                .first()
                .and_then(|id| p.clip(*id))
                .map_or(Before::None, |c| Before::Move(c.timeline_start)),
            EditCommand::Slip { clip, .. } => p
                .clip(*clip)
                .map_or(Before::None, |c| Before::Slip(c.source_in)),
            EditCommand::RippleDelete { .. } => Before::Delete(p.timeline_duration()),
            EditCommand::AddMarker { .. } => Before::Marker(p.next_id),
            EditCommand::SetProjectSettings { .. } => Before::Settings(p.settings.clone()),
            _ => Before::None,
        }
    }

    /// A replacement summary, or `None` to keep `cmd.describe()`.
    pub(super) fn describe_applied(&self, p: &Project, cmd: &EditCommand) -> Option<String> {
        match (self, cmd) {
            (Before::Split(before), EditCommand::Split { at, .. }) => {
                let at_applied = p.settings.fps.snap(*at);
                let split: Vec<ClipId> = before
                    .iter()
                    .filter(|(id, dur)| p.clip(*id).is_some_and(|c| c.duration < *dur))
                    .map(|(id, _)| *id)
                    .collect();
                // Linked partners split too, so the requested ids are not
                // always the ones that changed; only trim the list when some
                // requested clip was left alone.
                let trimmed = split.len() < before.len();
                if !trimmed && at_applied == *at {
                    return None;
                }
                Some(if trimmed && split.is_empty() {
                    format!("Split at {}", at_applied.to_clock())
                } else if trimmed {
                    format!("Split {} at {}", ids(&split), at_applied.to_clock())
                } else {
                    let all: Vec<ClipId> = before.iter().map(|(id, _)| *id).collect();
                    format!("Split {} at {}", ids(&all), at_applied.to_clock())
                })
            }
            (Before::Settings(old), EditCommand::SetProjectSettings { .. }) => {
                let new = &p.settings;
                let mut parts = Vec::new();
                if new.fps != old.fps {
                    parts.push(format!("fps to {}", fps_label(new.fps)));
                }
                if (new.width, new.height) != (old.width, old.height) {
                    parts.push(format!("size to {}x{}", new.width, new.height));
                }
                if new.proxy_codec != old.proxy_codec {
                    parts.push(format!("proxy codec to {}", new.proxy_codec.name()));
                }
                Some(if parts.is_empty() {
                    format!(
                        "Keep project settings {}x{} @ {} fps (no longer reset by the first recording)",
                        new.width,
                        new.height,
                        fps_label(new.fps)
                    )
                } else {
                    format!("Set project {}", parts.join(", "))
                })
            }
            (Before::None, EditCommand::AddTitle { text, range, .. }) => {
                let snapped = p.settings.fps.snap(range.start);
                (snapped != range.start)
                    .then(|| format!("Add title \"{text}\" at {}", snapped.to_clock()))
            }
            (Before::None, EditCommand::Split { at, clips: None }) => {
                let snapped = p.settings.fps.snap(*at);
                (snapped != *at).then(|| format!("Split at {}", snapped.to_clock()))
            }
            (
                Before::Trim(start, src),
                EditCommand::Trim {
                    clip,
                    edge,
                    to,
                    ripple,
                },
            ) => {
                let c = p.clip(*clip)?;
                let actual = match edge {
                    Edge::Out => c.timeline_end(),
                    Edge::In => *start + c.speed.to_timeline(c.source_in - *src),
                };
                (actual != *to).then(|| trim_label(*ripple, *clip, *edge, actual))
            }
            (
                Before::Move(start),
                EditCommand::MoveClips {
                    ids,
                    delta,
                    to_track,
                },
            ) => {
                let c = p.clip(*ids.first()?)?;
                let applied = c.timeline_start - *start;
                (applied != *delta).then(|| {
                    EditCommand::MoveClips {
                        ids: ids.clone(),
                        delta: applied,
                        to_track: *to_track,
                    }
                    .describe()
                })
            }
            (Before::Slip(src), EditCommand::Slip { clip, delta }) => {
                let applied = p.clip(*clip)?.source_in - *src;
                (applied != *delta).then(|| {
                    EditCommand::Slip {
                        clip: *clip,
                        delta: applied,
                    }
                    .describe()
                })
            }
            (Before::Delete(end), EditCommand::RippleDelete { range }) => {
                let fps = p.settings.fps;
                let applied = Range::new(fps.snap(range.start), fps.snap(range.end.min(*end)));
                (applied != *range).then(|| EditCommand::RippleDelete { range: applied }.describe())
            }
            (Before::Marker(id), EditCommand::AddMarker { at, name, kind }) => {
                let m = p.markers.iter().find(|m| m.id.0 == *id)?;
                (m.at != *at).then(|| {
                    EditCommand::AddMarker {
                        at: m.at,
                        name: name.clone(),
                        kind: *kind,
                    }
                    .describe()
                })
            }
            _ => None,
        }
    }
}

fn trim_label(ripple: bool, clip: ClipId, edge: Edge, to: Ns) -> String {
    format!(
        "{} {} {} to {}",
        if ripple { "Ripple trim" } else { "Trim" },
        clip,
        match edge {
            Edge::In => "start",
            Edge::Out => "end",
        },
        to.to_clock()
    )
}

fn ids(ids: &[ClipId]) -> String {
    let ids = &dedup(ids)[..];
    match ids {
        [] => "nothing".to_string(),
        [one] => one.to_string(),
        [a, b] => format!("{a}, {b}"),
        [a, rest @ ..] => format!("{a} and {} more", rest.len()),
    }
}

fn kind_word(kind: TrackKind) -> &'static str {
    match kind {
        TrackKind::Video => "video",
        TrackKind::Audio => "audio",
        TrackKind::Overlay => "overlay",
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

impl EditCommand {
    /// A short summary such as "Split c12 at 0:04:12.300".
    pub fn describe(&self) -> String {
        use EditCommand as E;
        match self {
            E::Batch { commands } => match commands.as_slice() {
                [one] => one.describe(),
                many => format!("{} edits", many.len()),
            },
            c @ (E::AddAsset { .. }
            | E::SetAssetIdentity { .. }
            | E::RelinkAsset { .. }
            | E::SetAssetRoles { .. }
            | E::RemoveAsset { .. }) => c.describe_asset(),
            c @ (E::InsertClips { .. }
            | E::RemoveClips { .. }
            | E::ReplaceClips { .. }
            | E::Split { .. }
            | E::Trim { .. }
            | E::MoveClips { .. }
            | E::RippleDelete { .. }
            | E::RippleDeleteClips { .. }
            | E::Lift { .. }
            | E::Slip { .. }
            | E::Duplicate { .. }
            | E::Link { .. }
            | E::Unlink { .. }
            | E::SetClipSpeed { .. }
            | E::SetAudioLead { .. }
            | E::SetAudioTail { .. }
            | E::PunchIn { .. }
            | E::InsertGap { .. }) => c.describe_clips(),
            c @ (E::AddTrack { .. }
            | E::RestoreTrack { .. }
            | E::RemoveTrack { .. }
            | E::RenameTrack { .. }
            | E::MoveTrack { .. }
            | E::SetTrackMix { .. }
            | E::SetClipAudio { .. }
            | E::SetClipFades { .. }
            | E::SetSpeech { .. }
            | E::SetVoiceOver { .. }
            | E::BakeDuck { .. }) => c.describe_tracks_audio(),
            c @ (E::AddTransition { .. }
            | E::SetTransition { .. }
            | E::RemoveTransition { .. }
            | E::ReplaceTransitions { .. }) => c.describe_transitions(),
            c @ (E::AddShort { .. }
            | E::EditShort { .. }
            | E::SetCropKeys { .. }
            | E::RemoveShort { .. }
            | E::ReplaceShorts { .. }) => c.describe_shorts(),
            c @ (E::AddEffect { .. }
            | E::EditEffect { .. }
            | E::SetEffectKeys { .. }
            | E::RemoveEffect { .. }
            | E::MoveEffect { .. }
            | E::ReplaceEffects { .. }) => c.describe_effects(),
            c @ (E::ReplaceMarkers { .. }
            | E::AddMarker { .. }
            | E::RenameMarker { .. }
            | E::MoveMarker { .. }
            | E::DeleteMarker { .. }
            | E::SetMarkerKind { .. }
            | E::ProposeCuts { .. }
            | E::AcceptCuts { .. }
            | E::RejectCuts { .. }
            | E::KeepAsVoiceOver { .. }
            | E::ClearPendingCuts { .. }
            | E::ReplaceCuts { .. }) => c.describe_markers_cuts(),
            c @ (E::AttachLog { .. }
            | E::SetLogOffset { .. }
            | E::DetachLog { .. }
            | E::RestoreLog { .. }) => c.describe_logs(),
            c @ (E::AddTitle { .. }
            | E::EditTitle { .. }
            | E::AddOverlay { .. }
            | E::EditOverlay { .. }
            | E::AddText { .. }
            | E::EditText { .. }
            | E::AddRoll { .. }
            | E::EditRoll { .. }) => c.describe_graphics(),
            c @ (E::SetMetadata { .. }
            | E::SetProjectSettings { .. }
            | E::SetProjectFont { .. }
            | E::SetReleaseDate { .. }
            | E::SetSeriesLogo { .. }
            | E::SetGuideUrl { .. }
            | E::SetYoutubeChannel { .. }
            | E::SetSummary { .. }
            | E::SetTitleOptions { .. }
            | E::SetEpisode { .. }
            | E::SetBookends { .. }) => c.describe_project_info(),
        }
    }

    /// The asset commands.
    fn describe_asset(&self) -> String {
        match self {
            EditCommand::AddAsset { asset } => format!("Add asset {}", asset.id),
            EditCommand::SetAssetIdentity { id, .. } => format!("Set identity of asset {id}"),
            EditCommand::RelinkAsset { asset, path } => {
                format!("Relink asset {asset} to {}", path.display())
            }
            EditCommand::SetAssetRoles { asset, .. } => {
                format!("Change audio track roles of asset {asset}")
            }
            EditCommand::RemoveAsset { id } => format!("Remove asset {id}"),
            _ => unreachable!("not an asset command"),
        }
    }

    /// The commands that place, cut, move or retime clips.
    fn describe_clips(&self) -> String {
        match self {
            EditCommand::InsertClips { clips } => {
                format!("Insert {}", plural(clips.len(), "clip", "clips"))
            }
            EditCommand::RemoveClips { ids: v } => format!("Remove {}", ids(v)),
            EditCommand::ReplaceClips { remove, insert } => {
                format!("Replace {} with {}", remove.len(), insert.len())
            }
            EditCommand::Split { at, clips } => match clips {
                Some(v) => format!("Split {} at {}", ids(&dedup(v)), at.to_clock()),
                None => format!("Split at {}", at.to_clock()),
            },
            EditCommand::Trim {
                clip,
                edge,
                to,
                ripple,
            } => trim_label(*ripple, *clip, *edge, *to),
            EditCommand::MoveClips {
                ids: v,
                delta,
                to_track,
            } => {
                let mut s = format!("Move {} by {}", ids(v), delta.to_clock());
                if let Some(t) = to_track {
                    s.push_str(&format!(" to {t}"));
                }
                s
            }
            EditCommand::RippleDelete { range } => format!(
                "Ripple delete {} - {}",
                range.start.to_clock(),
                range.end.to_clock()
            ),
            EditCommand::RippleDeleteClips { ids: v } => format!("Ripple delete {}", ids(v)),
            EditCommand::Lift { ids: v } => format!("Lift {}", ids(v)),
            EditCommand::Slip { clip, delta } => {
                format!("Slip {clip} by {}", delta.to_clock())
            }
            EditCommand::Duplicate { ids: v, at } => match at {
                Some(t) => format!("Duplicate {} at {}", ids(v), t.to_clock()),
                None => format!("Duplicate {}", ids(v)),
            },
            EditCommand::Link { ids: v } => format!("Link {}", ids(v)),
            EditCommand::Unlink { ids: v } => format!("Unlink {}", ids(v)),
            EditCommand::SetClipSpeed { clips, speed, .. } => {
                if speed.is_normal() {
                    format!("Normal speed for {}", plural(clips.len(), "clip", "clips"))
                } else {
                    format!(
                        "Speed {} for {}",
                        speed.label(),
                        plural(clips.len(), "clip", "clips")
                    )
                }
            }
            EditCommand::SetAudioLead { clip, lead } => {
                format!(
                    "Audio of {clip} starts {} before its video (J cut)",
                    lead.to_clock()
                )
            }
            EditCommand::SetAudioTail { clip, tail } => {
                format!(
                    "Audio of {clip} ends {} after its video (L cut)",
                    tail.to_clock()
                )
            }
            EditCommand::PunchIn {
                clip, at, scale, ..
            } => format!("Punch in {scale:.2}x on {clip} at {}", at.to_clock()),
            EditCommand::InsertGap { at, len } => {
                format!("Insert {} gap at {}", len.to_clock(), at.to_clock())
            }
            _ => unreachable!("not a clip command"),
        }
    }

    /// The track commands and the audio of clips.
    fn describe_tracks_audio(&self) -> String {
        match self {
            EditCommand::AddTrack { kind, name, .. } => {
                format!("Add {} track \"{name}\"", kind_word(*kind))
            }
            EditCommand::RestoreTrack { track, .. } => format!("Restore track {}", track.id),
            EditCommand::RemoveTrack { id } => format!("Remove track {id}"),
            EditCommand::RenameTrack { id, name } => format!("Rename track {id} to \"{name}\""),
            EditCommand::MoveTrack { id, index } => format!("Move track {id} to position {index}"),
            EditCommand::SetTrackMix {
                id,
                muted,
                solo,
                gain,
            } => {
                let mut parts = Vec::new();
                if let Some(m) = muted {
                    parts.push(if *m { "mute" } else { "unmute" }.to_string());
                }
                if let Some(s) = solo {
                    parts.push(if *s { "solo" } else { "unsolo" }.to_string());
                }
                if let Some(g) = gain {
                    parts.push(format!("gain {}", crate::model::format_gain(*g)));
                }
                format!("Track {id}: {}", parts.join(", "))
            }
            EditCommand::SetClipAudio {
                ids: v,
                gain,
                fade_in,
                fade_out,
            } => {
                let mut parts = Vec::new();
                if let Some(g) = gain {
                    parts.push(format!("gain {}", crate::model::format_gain(*g)));
                }
                if let Some(f) = fade_in {
                    parts.push(format!("fade in {}", f.to_clock()));
                }
                if let Some(f) = fade_out {
                    parts.push(format!("fade out {}", f.to_clock()));
                }
                format!("Audio {}: {}", ids(v), parts.join(", "))
            }
            EditCommand::SetClipFades {
                clips: v,
                fade_in,
                fade_out,
            } => {
                let mut parts = Vec::new();
                if let Some(f) = fade_in {
                    parts.push(format!("fade in {}", f.to_clock()));
                }
                if let Some(f) = fade_out {
                    parts.push(format!("fade out {}", f.to_clock()));
                }
                format!("Fades {}: {}", ids(v), parts.join(", "))
            }
            EditCommand::SetSpeech { asset, spans, .. } => {
                format!("Set the mic speech of {asset} ({} spans)", spans.len())
            }
            EditCommand::SetVoiceOver { asset, spans, .. } => {
                format!("Set the voice-over of {asset} ({} spans)", spans.len())
            }
            EditCommand::BakeDuck { id } => format!("Bake {id} to keyframes"),
            _ => unreachable!("not a track or audio command"),
        }
    }

    /// The transition commands.
    fn describe_transitions(&self) -> String {
        match self {
            EditCommand::AddTransition {
                left,
                right,
                kind,
                duration,
                ..
            } => format!(
                "Add {} of {} between {left} and {right}",
                kind.name(),
                duration.to_clock()
            ),
            EditCommand::SetTransition { id, kind, duration } => {
                let mut parts = Vec::new();
                if let Some(k) = kind {
                    parts.push(k.name().to_string());
                }
                if let Some(d) = duration {
                    parts.push(d.to_clock());
                }
                format!("Set transition {id}: {}", parts.join(", "))
            }
            EditCommand::RemoveTransition { id } => format!("Remove transition {id}"),
            EditCommand::ReplaceTransitions { remove, insert } => {
                format!("Replace transitions ({} to {})", remove.len(), insert.len())
            }
            _ => unreachable!("not a transition command"),
        }
    }

    /// The shorts commands.
    fn describe_shorts(&self) -> String {
        match self {
            EditCommand::AddShort { name, range, .. } => format!(
                "Add short \"{name}\" {} to {}",
                range.start.to_clock(),
                range.end.to_clock()
            ),
            EditCommand::EditShort {
                id,
                name,
                range,
                captions,
                ..
            } => {
                let mut parts = Vec::new();
                if let Some(n) = name {
                    parts.push(format!("name \"{n}\""));
                }
                if let Some(r) = range {
                    parts.push(format!(
                        "range {} to {}",
                        r.start.to_clock(),
                        r.end.to_clock()
                    ));
                }
                match captions {
                    Some(super::CaptionsEdit::Set(c)) => {
                        parts.push(format!("captions on ({})", c.style.name()))
                    }
                    Some(super::CaptionsEdit::Off) => parts.push("captions off".to_string()),
                    None => {}
                }
                if let EditCommand::EditShort {
                    hide_titles: Some(h),
                    ..
                } = self
                {
                    parts.push(if *h { "titles hidden" } else { "titles shown" }.to_string());
                }
                format!("Edit short {id}: {}", parts.join(", "))
            }
            EditCommand::SetCropKeys { id, keys } => {
                format!("Set {} crop key(s) of short {id}", keys.len())
            }
            EditCommand::RemoveShort { id } => format!("Remove short {id}"),
            EditCommand::ReplaceShorts { remove, insert } => {
                format!("Replace shorts ({} to {})", remove.len(), insert.len())
            }
            _ => unreachable!("not a shorts command"),
        }
    }

    /// The effect commands.
    fn describe_effects(&self) -> String {
        match self {
            EditCommand::AddEffect { owner, params, .. } => {
                format!("Add {} effect to {owner}", params.kind().name())
            }
            EditCommand::EditEffect {
                id,
                enabled,
                params,
            } => {
                let mut parts = Vec::new();
                if let Some(e) = enabled {
                    parts.push(if *e { "on" } else { "off" }.to_string());
                }
                if params.is_some() {
                    parts.push("settings".to_string());
                }
                format!("Edit effect {id}: {}", parts.join(", "))
            }
            EditCommand::SetEffectKeys { id, param, keys } => {
                if keys.is_empty() {
                    format!("Clear {} keys of effect {id}", param.name())
                } else {
                    format!("Set {} {} keys of effect {id}", keys.len(), param.name())
                }
            }
            EditCommand::RemoveEffect { id } => format!("Remove effect {id}"),
            EditCommand::MoveEffect { id, index } => {
                format!("Move effect {id} to position {}", index + 1)
            }
            EditCommand::ReplaceEffects { effects } => {
                format!("Replace effects ({})", effects.len())
            }
            _ => unreachable!("not an effect command"),
        }
    }

    /// The marker and suggested-cut commands.
    fn describe_markers_cuts(&self) -> String {
        match self {
            EditCommand::ReplaceMarkers { remove, insert } => {
                format!("Replace markers ({} to {})", remove.len(), insert.len())
            }
            EditCommand::AddMarker { at, name, kind } => format!(
                "Add {} \"{name}\" at {}",
                match kind {
                    MarkerKind::Note => "marker",
                    MarkerKind::Chapter => "chapter",
                    MarkerKind::Thumbnail => "thumbnail marker",
                },
                at.to_clock()
            ),
            EditCommand::RenameMarker { id, name } => format!("Rename marker {id} to \"{name}\""),
            EditCommand::MoveMarker { id, to } => format!("Move marker {id} to {}", to.to_clock()),
            EditCommand::DeleteMarker { id } => format!("Delete marker {id}"),
            EditCommand::SetMarkerKind { id, kind } => format!(
                "Make marker {id} a {}",
                match kind {
                    MarkerKind::Note => "note",
                    MarkerKind::Chapter => "chapter",
                    MarkerKind::Thumbnail => "thumbnail marker",
                }
            ),
            EditCommand::ProposeCuts { cuts } => {
                format!("Propose {}", plural(cuts.len(), "cut", "cuts"))
            }
            EditCommand::AcceptCuts { ids: v } => {
                format!("Accept {}", plural(v.len(), "cut", "cuts"))
            }
            EditCommand::RejectCuts { ids: v } => {
                format!("Reject {}", plural(v.len(), "cut", "cuts"))
            }
            EditCommand::KeepAsVoiceOver { ids: v } => {
                format!("Keep {} as voice-over", plural(v.len(), "cut", "cuts"))
            }
            EditCommand::ClearPendingCuts { author } => match author {
                Some(Author::User) => "Clear pending cuts by the user".to_string(),
                Some(Author::Agent) => "Clear pending cuts by the agent".to_string(),
                None => "Clear pending cuts".to_string(),
            },
            EditCommand::ReplaceCuts { remove, insert } => {
                format!("Replace cuts ({} to {})", remove.len(), insert.len())
            }
            _ => unreachable!("not a marker or cut command"),
        }
    }

    /// The game log commands.
    fn describe_logs(&self) -> String {
        match self {
            EditCommand::AttachLog {
                path, applies_to, ..
            } => format!(
                "Attach log {} to {}",
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy(),
                applies_to
                    .iter()
                    .map(|a| a.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            EditCommand::SetLogOffset { id, offset } => {
                format!("Set log {id} offset to {}", offset.to_clock())
            }
            EditCommand::DetachLog { id } => format!("Detach log {id}"),
            EditCommand::RestoreLog { log } => format!("Restore log {}", log.id),
            _ => unreachable!("not a log command"),
        }
    }

    /// Titles, image overlays, text and credit rolls.
    fn describe_graphics(&self) -> String {
        match self {
            EditCommand::AddTitle { text, range, .. } => {
                format!("Add title \"{text}\" at {}", range.start.to_clock())
            }
            EditCommand::EditTitle { clip, .. } => format!("Edit title {clip}"),
            EditCommand::AddOverlay { image, range, .. } => format!(
                "Add image overlay {} at {}",
                std::path::Path::new(image)
                    .file_name()
                    .map_or_else(|| image.clone(), |n| n.to_string_lossy().into_owned()),
                range.start.to_clock()
            ),
            EditCommand::EditOverlay { clip, .. } => format!("Edit image overlay {clip}"),
            EditCommand::AddText { text, range, .. } => format!(
                "Add text \"{}\" at {}",
                text.lines
                    .iter()
                    .map(|l| l.text.trim())
                    .find(|t| !t.is_empty())
                    .unwrap_or(""),
                range.start.to_clock()
            ),
            EditCommand::EditText { clip, .. } => format!("Edit text {clip}"),
            EditCommand::AddRoll { roll, range, .. } => format!(
                "Add credit roll ({} lines) at {}",
                roll.block.lines.len(),
                range.start.to_clock()
            ),
            EditCommand::EditRoll { clip, .. } => format!("Edit credit roll {clip}"),
            _ => unreachable!("not a title or overlay command"),
        }
    }

    /// The project's settings, metadata, episode and bookends.
    fn describe_project_info(&self) -> String {
        match self {
            EditCommand::SetMetadata {
                title,
                description,
                tags,
            } => {
                let mut parts = Vec::new();
                if let Some(t) = title {
                    parts.push(format!("title \"{t}\""));
                }
                if description.is_some() {
                    parts.push("description".to_string());
                }
                if tags.is_some() {
                    parts.push("tags".to_string());
                }
                format!("Set {}", parts.join(", "))
            }
            EditCommand::SetProjectSettings {
                fps,
                width,
                height,
                proxy_codec,
                ..
            } => {
                let mut parts = Vec::new();
                if let Some(f) = fps {
                    parts.push(format!("{}/{} fps", f.num, f.den));
                }
                if width.is_some() || height.is_some() {
                    parts.push("size".to_string());
                }
                if proxy_codec.is_some() {
                    parts.push("proxy codec".to_string());
                }
                if parts.is_empty() {
                    parts.push("settings".to_string());
                }
                format!("Set project {}", parts.join(", "))
            }
            EditCommand::SetProjectFont { font } => {
                match font.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
                    Some(f) => format!("Project font {f}"),
                    None => "Project font: the default".to_string(),
                }
            }
            EditCommand::SetReleaseDate { date } => match date {
                Some(d) => format!("Release date {}", d.trim()),
                None => "Clear the release date".to_string(),
            },
            EditCommand::SetSeriesLogo { number } => {
                format!("Use series logo {}", number.unwrap_or(1))
            }
            EditCommand::SetGuideUrl { url } => match url {
                Some(u) => format!("Written guide {}", u.trim()),
                None => "Clear the written guide link".to_string(),
            },
            EditCommand::SetYoutubeChannel { channel } => match channel {
                Some(c) => format!("Upload to the YouTube channel {}", c.trim()),
                None => "Upload to the series' YouTube channel".to_string(),
            },
            EditCommand::SetSummary { text } => match text {
                Some(_) => "Set the summary".to_string(),
                None => "Clear the summary".to_string(),
            },
            EditCommand::SetTitleOptions { options } => match options.len() {
                0 => "Clear the title ideas".to_string(),
                n => format!("{n} title ideas"),
            },
            EditCommand::SetEpisode {
                series,
                episode,
                subtitle,
            } => match (series, episode) {
                (Some(s), Some(e)) => format!(
                    "Set episode {s} #{e}{}",
                    subtitle
                        .as_ref()
                        .map(|t| format!(" \"{t}\""))
                        .unwrap_or_default()
                ),
                (Some(s), None) => format!("Set series {s}"),
                (None, Some(e)) => format!("Set episode #{e}"),
                (None, None) => "Clear series and episode".to_string(),
            },
            EditCommand::SetBookends { intro, outro, .. } => {
                if intro.is_empty() && outro.is_empty() {
                    "Remove intro and outro".to_string()
                } else {
                    "Set intro and outro".to_string()
                }
            }
            _ => unreachable!("not a project info command"),
        }
    }
}
