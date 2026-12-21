//! Applying an [`EditCommand`]: the time checks, the clean-ups after each
//! top-level command, and the dispatch of each command group to the module
//! that implements it.

use super::{
    EditCommand, EditError, add_asset, audio, bookends, cuts, delete, ducking, effects, episode,
    fades, identity, jl, link, logs, markers, metadata, moves, normalize, overlays, relink,
    remove_asset, replace_clips, replace_markers, roles, settings, shorts, slip, speed, split,
    titles, tracks, transitions, trim, zoom,
};
use crate::model::{Author, Project};
use crate::time::Ns;

impl EditCommand {
    /// Rejects absurd times (beyond [`crate::time::MAX_TIME`]) up front, so
    /// frame math further down never sees values near the i64 limits.
    fn check_times(&self) -> Result<(), EditError> {
        let times: Vec<Ns> = match self {
            EditCommand::Split { at, .. } => vec![*at],
            EditCommand::Trim { to, .. } => vec![*to],
            EditCommand::MoveClips { delta, .. } | EditCommand::Slip { delta, .. } => {
                vec![*delta]
            }
            EditCommand::RippleDelete { range } => vec![range.start, range.end],
            EditCommand::Duplicate { at, .. } => at.iter().copied().collect(),
            EditCommand::AddMarker { at, .. } => vec![*at],
            EditCommand::MoveMarker { to, .. } => vec![*to],
            EditCommand::AddTitle { range, .. }
            | EditCommand::AddOverlay { range, .. }
            | EditCommand::AddText { range, .. }
            | EditCommand::AddRoll { range, .. } => vec![range.start, range.end],
            EditCommand::EditOverlay {
                keys: Some(keys), ..
            } => keys.iter().map(|k| k.at).collect(),
            EditCommand::AddTransition { duration, .. } => vec![*duration],
            EditCommand::SetTransition { duration, .. } => duration.iter().copied().collect(),
            EditCommand::AddShort { range, max_len, .. } => {
                let mut v = vec![range.start, range.end];
                v.extend(max_len);
                v
            }
            EditCommand::EditShort { range, max_len, .. } => range
                .iter()
                .flat_map(|r| [r.start, r.end])
                .chain(max_len.iter().copied())
                .collect(),
            EditCommand::SetCropKeys { keys, .. } => keys.iter().map(|k| k.at).collect(),
            EditCommand::SetEffectKeys { keys, .. } => keys.iter().map(|k| k.at).collect(),
            EditCommand::PunchIn { at, duration, .. } => vec![*at, *duration],
            EditCommand::SetAudioLead { lead, .. } => vec![*lead],
            EditCommand::SetAudioTail { tail, .. } => vec![*tail],
            EditCommand::SetSpeech { spans, .. } => {
                spans.iter().flat_map(|r| [r.start, r.end]).collect()
            }
            EditCommand::SetVoiceOver { spans, full, .. } => spans
                .iter()
                .chain(full)
                .flat_map(|r| [r.start, r.end])
                .collect(),
            EditCommand::SetClipFades {
                fade_in, fade_out, ..
            } => fade_in.iter().chain(fade_out.iter()).copied().collect(),
            _ => Vec::new(),
        };
        // Positions on the timeline cannot be negative. (Deltas and ranges
        // have their own checks: a move may go backwards, a ripple delete
        // names its range.)
        if matches!(
            self,
            EditCommand::Split { .. }
                | EditCommand::Trim { .. }
                | EditCommand::AddMarker { .. }
                | EditCommand::MoveMarker { .. }
                | EditCommand::AddTitle { .. }
                | EditCommand::AddOverlay { .. }
                | EditCommand::AddText { .. }
                | EditCommand::AddRoll { .. }
        ) && let Some(t) = times.iter().find(|t| t.0 < 0)
        {
            return Err(EditError::Invalid(format!(
                "time {} is before the start of the timeline; times must not be negative",
                t.to_clock_exact()
            )));
        }
        if times.iter().all(|t| t.is_sane()) {
            Ok(())
        } else {
            Err(EditError::Invalid(
                "time is too large (the limit is 1000 hours)".to_string(),
            ))
        }
    }

    /// Applies the command and returns its inverse. On error the project is
    /// unchanged. Does not bump the revision; use
    /// [`Executor::execute`](super::Executor::execute).
    pub fn apply(self, p: &mut Project) -> Result<EditCommand, EditError> {
        self.apply_noted(p, &mut Vec::new())
    }

    /// Like [`apply`](Self::apply), and appends human-readable notes about
    /// what the command adjusted (e.g. a trim clamped to the source length).
    pub fn apply_noted(
        self,
        p: &mut Project,
        notes: &mut Vec<String>,
    ) -> Result<EditCommand, EditError> {
        self.apply_as(p, notes, Author::User)
    }

    /// Like [`apply_noted`](Self::apply_noted), for a command issued by
    /// `author`. Only commands that record who made something
    /// (`ProposeCuts`) care; the [`Executor`](super::Executor) always goes
    /// through here.
    pub fn apply_as(
        self,
        p: &mut Project,
        notes: &mut Vec<String>,
        author: Author,
    ) -> Result<EditCommand, EditError> {
        // The transition primitive is also how an undo restores transitions
        // the clean-up below removed, so it must not be cleaned up itself.
        // The same goes for `ReplaceShorts`; the two primitives cannot affect
        // each other's validity, so either skips both clean-ups.
        let raw_transitions = matches!(
            self,
            EditCommand::ReplaceTransitions { .. }
                | EditCommand::ReplaceShorts { .. }
                | EditCommand::ReplaceEffects { .. }
        );
        let inverse = self.apply_step(p, notes, author)?;
        if raw_transitions {
            return Ok(inverse);
        }
        // Keep transitions valid, once per top-level command: the
        // steps of a `Batch` do not clean up between themselves, so an undo
        // that restores clips and transitions in several steps never sees a
        // half-restored state. If the clean-up changed any transition, the
        // inverse first puts them back as they were right after the edit and
        // then undoes the edit.
        let pre_fix = p.transitions.clone();
        let mut inverse = inverse;
        if transitions::fix_transitions(p, notes) {
            normalize(p);
            inverse = EditCommand::Batch {
                commands: vec![
                    EditCommand::ReplaceTransitions {
                        remove: p.transitions.iter().map(|t| t.id).collect(),
                        insert: pre_fix,
                    },
                    inverse,
                ],
            };
        }
        // Then shorts, the same way: they depend on the timeline
        // end, which the transition clean-up cannot change.
        let pre_fix = p.shorts.clone();
        if shorts::fix_shorts(p, notes) {
            normalize(p);
            inverse = EditCommand::Batch {
                commands: vec![
                    EditCommand::ReplaceShorts {
                        remove: p.shorts.iter().map(|s| s.id).collect(),
                        insert: pre_fix,
                    },
                    inverse,
                ],
            };
        }
        // Then effects: keys follow their clip, and an effect
        // whose owner is gone goes with it. Split, trim and duplicate have
        // already moved the keys themselves (see `edit::effects`).
        let pre_fix = p.effects.clone();
        if effects::fix_effects(p, notes) {
            inverse = EditCommand::Batch {
                commands: vec![EditCommand::ReplaceEffects { effects: pre_fix }, inverse],
            };
        }
        Ok(inverse)
    }

    /// One command without the transition clean-up (see
    /// [`apply_as`](Self::apply_as)).
    fn apply_step(
        self,
        p: &mut Project,
        notes: &mut Vec<String>,
        author: Author,
    ) -> Result<EditCommand, EditError> {
        use EditCommand as E;
        self.check_times()?;
        let inverse = match self {
            E::Batch { commands } => Self::apply_batch(p, commands, notes, author)?,
            c @ (E::AddAsset { .. }
            | E::SetAssetIdentity { .. }
            | E::RelinkAsset { .. }
            | E::SetAssetRoles { .. }
            | E::RemoveAsset { .. }) => c.apply_asset(p)?,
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
            | E::InsertGap { .. }) => c.apply_clips(p, notes)?,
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
            | E::BakeDuck { .. }) => c.apply_tracks_audio(p, notes)?,
            c @ (E::AddTransition { .. }
            | E::SetTransition { .. }
            | E::RemoveTransition { .. }
            | E::ReplaceTransitions { .. }) => c.apply_transitions(p, notes)?,
            c @ (E::AddShort { .. }
            | E::EditShort { .. }
            | E::SetCropKeys { .. }
            | E::RemoveShort { .. }
            | E::ReplaceShorts { .. }) => c.apply_shorts(p, notes, author)?,
            c @ (E::AddEffect { .. }
            | E::EditEffect { .. }
            | E::SetEffectKeys { .. }
            | E::RemoveEffect { .. }
            | E::MoveEffect { .. }
            | E::ReplaceEffects { .. }) => c.apply_effects(p)?,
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
            | E::ReplaceCuts { .. }) => c.apply_markers_cuts(p, notes, author)?,
            c @ (E::AttachLog { .. }
            | E::SetLogOffset { .. }
            | E::DetachLog { .. }
            | E::RestoreLog { .. }) => c.apply_logs(p)?,
            c @ (E::AddTitle { .. }
            | E::EditTitle { .. }
            | E::AddOverlay { .. }
            | E::EditOverlay { .. }
            | E::AddText { .. }
            | E::EditText { .. }
            | E::AddRoll { .. }
            | E::EditRoll { .. }) => c.apply_graphics(p, notes)?,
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
            | E::SetBookends { .. }) => c.apply_project_info(p)?,
        };
        // Normalizing here (not only in the executor) keeps the sort-order
        // promise between the steps of a Batch, which queries rely on.
        normalize(p);
        Ok(inverse)
    }

    /// `Batch`: every step on a copy, so a failure halfway leaves `p`
    /// untouched. The inverse undoes the steps in reverse order.
    fn apply_batch(
        p: &mut Project,
        commands: Vec<EditCommand>,
        notes: &mut Vec<String>,
        author: Author,
    ) -> Result<EditCommand, EditError> {
        let mut work = p.clone();
        let mut inverses = Vec::with_capacity(commands.len());
        let mut inner_notes = Vec::new();
        for c in commands {
            inverses.push(c.apply_step(&mut work, &mut inner_notes, author)?);
        }
        inverses.reverse();
        *p = work;
        notes.extend(inner_notes);
        Ok(EditCommand::Batch { commands: inverses })
    }

    /// The asset commands.
    fn apply_asset(self, p: &mut Project) -> Result<EditCommand, EditError> {
        Ok(match self {
            EditCommand::AddAsset { asset } => add_asset(p, asset)?,
            EditCommand::SetAssetIdentity {
                id,
                content_key,
                recorded_start,
                size,
            } => identity::set_asset_identity(p, id, content_key, recorded_start, size)?,
            EditCommand::RelinkAsset { asset, path } => relink::relink_asset(p, asset, path)?,
            EditCommand::SetAssetRoles { asset, roles } => roles::set_asset_roles(p, asset, roles)?,
            EditCommand::RemoveAsset { id } => remove_asset(p, id)?,
            _ => unreachable!("not an asset command"),
        })
    }

    /// The commands that place, cut, move or retime clips on the timeline.
    fn apply_clips(
        self,
        p: &mut Project,
        notes: &mut Vec<String>,
    ) -> Result<EditCommand, EditError> {
        Ok(match self {
            EditCommand::InsertClips { clips } => {
                let ids = clips.iter().map(|c| c.id).collect();
                replace_clips(p, Vec::new(), clips)?;
                EditCommand::RemoveClips { ids }
            }
            EditCommand::RemoveClips { ids } => {
                let removed = replace_clips(p, ids, Vec::new())?;
                EditCommand::InsertClips { clips: removed }
            }
            EditCommand::ReplaceClips { remove, insert } => {
                let inserted = insert.iter().map(|c| c.id).collect();
                let removed = replace_clips(p, remove, insert)?;
                EditCommand::ReplaceClips {
                    remove: inserted,
                    insert: removed,
                }
            }
            EditCommand::Split { at, clips } => split::split(p, at, clips, notes)?,
            EditCommand::Trim {
                clip,
                edge,
                to,
                ripple,
            } => trim::trim(p, clip, edge, to, ripple, notes)?,
            EditCommand::MoveClips {
                ids,
                delta,
                to_track,
            } => moves::move_clips(p, ids, delta, to_track, notes)?,
            EditCommand::RippleDelete { range } => delete::ripple_delete(p, range, notes)?,
            EditCommand::RippleDeleteClips { ids } => delete::ripple_delete_clips(p, ids, notes)?,
            EditCommand::Lift { ids } => delete::lift(p, ids)?,
            EditCommand::Slip { clip, delta } => slip::slip(p, clip, delta, notes)?,
            EditCommand::Duplicate { ids, at } => slip::duplicate(p, ids, at, notes)?,
            EditCommand::Link { ids } => link::link(p, ids)?,
            EditCommand::Unlink { ids } => link::unlink(p, ids)?,
            EditCommand::SetClipSpeed {
                clips,
                speed,
                audio,
            } => speed::set_clip_speed(p, clips, speed, audio, notes)?,
            EditCommand::SetAudioLead { clip, lead } => jl::set_audio_lead(p, clip, lead, notes)?,
            EditCommand::SetAudioTail { clip, tail } => jl::set_audio_tail(p, clip, tail, notes)?,
            EditCommand::PunchIn {
                clip,
                at,
                duration,
                scale,
                cx,
                cy,
            } => zoom::punch_in(p, clip, at, duration, scale, cx, cy, notes)?,
            EditCommand::InsertGap { at, len } => bookends::insert_gap(p, at, len)?,
            _ => unreachable!("not a clip command"),
        })
    }

    /// The track commands and the audio of clips: mix, fades, ducking.
    fn apply_tracks_audio(
        self,
        p: &mut Project,
        notes: &mut Vec<String>,
    ) -> Result<EditCommand, EditError> {
        Ok(match self {
            EditCommand::AddTrack {
                kind,
                name,
                role,
                index,
            } => tracks::add_track(p, kind, name, role, index)?,
            EditCommand::RestoreTrack { track, index } => tracks::restore_track(p, track, index)?,
            EditCommand::RemoveTrack { id } => tracks::remove_track(p, id)?,
            EditCommand::RenameTrack { id, name } => tracks::rename_track(p, id, name)?,
            EditCommand::MoveTrack { id, index } => tracks::move_track(p, id, index)?,
            EditCommand::SetTrackMix {
                id,
                muted,
                solo,
                gain,
            } => tracks::set_track_mix(p, id, muted, solo, gain)?,
            EditCommand::SetClipAudio {
                ids,
                gain,
                fade_in,
                fade_out,
            } => audio::set_clip_audio(p, ids, gain, fade_in, fade_out, notes)?,
            EditCommand::SetClipFades {
                clips,
                fade_in,
                fade_out,
            } => fades::set_clip_fades(p, clips, fade_in, fade_out, notes)?,
            EditCommand::SetSpeech {
                asset,
                stream,
                spans,
            } => ducking::set_speech(p, asset, stream, spans)?,
            EditCommand::SetVoiceOver {
                asset,
                stream,
                spans,
                full,
            } => ducking::set_voice_over(p, asset, stream, spans, full)?,
            EditCommand::BakeDuck { id } => ducking::bake_duck(p, id)?,
            _ => unreachable!("not a track or audio command"),
        })
    }

    /// The transition commands.
    fn apply_transitions(
        self,
        p: &mut Project,
        notes: &mut Vec<String>,
    ) -> Result<EditCommand, EditError> {
        Ok(match self {
            EditCommand::AddTransition {
                track,
                left,
                right,
                kind,
                duration,
            } => transitions::add_transition(p, track, left, right, kind, duration, notes)?,
            EditCommand::SetTransition { id, kind, duration } => {
                transitions::set_transition(p, id, kind, duration, notes)?
            }
            EditCommand::RemoveTransition { id } => transitions::remove_transition(p, id)?,
            EditCommand::ReplaceTransitions { remove, insert } => {
                transitions::replace_transitions(p, remove, insert)?
            }
            _ => unreachable!("not a transition command"),
        })
    }

    /// The shorts commands.
    fn apply_shorts(
        self,
        p: &mut Project,
        notes: &mut Vec<String>,
        author: Author,
    ) -> Result<EditCommand, EditError> {
        Ok(match self {
            EditCommand::AddShort {
                name,
                range,
                captions,
                max_len,
            } => shorts::add_short(p, name, range, captions, max_len, author, notes)?,
            EditCommand::EditShort {
                id,
                name,
                range,
                captions,
                max_len,
                hide_titles,
            } => shorts::edit_short(
                p,
                id,
                shorts::ShortFields {
                    name,
                    range,
                    captions,
                    hide_titles,
                },
                max_len,
                notes,
            )?,
            EditCommand::SetCropKeys { id, keys } => shorts::set_crop_keys(p, id, keys, notes)?,
            EditCommand::RemoveShort { id } => shorts::remove_short(p, id)?,
            EditCommand::ReplaceShorts { remove, insert } => {
                shorts::replace_shorts(p, remove, insert)?
            }
            _ => unreachable!("not a shorts command"),
        })
    }

    /// The effect commands.
    fn apply_effects(self, p: &mut Project) -> Result<EditCommand, EditError> {
        Ok(match self {
            EditCommand::AddEffect {
                owner,
                params,
                index,
            } => effects::add_effect(p, owner, params, index)?,
            EditCommand::EditEffect {
                id,
                enabled,
                params,
            } => effects::edit_effect(p, id, enabled, params)?,
            EditCommand::SetEffectKeys { id, param, keys } => {
                effects::set_effect_keys(p, id, param, keys)?
            }
            EditCommand::RemoveEffect { id } => effects::remove_effect(p, id)?,
            EditCommand::MoveEffect { id, index } => effects::move_effect(p, id, index)?,
            EditCommand::ReplaceEffects { effects } => effects::replace_effects(p, effects)?,
            _ => unreachable!("not an effect command"),
        })
    }

    /// The marker and suggested-cut commands.
    fn apply_markers_cuts(
        self,
        p: &mut Project,
        notes: &mut Vec<String>,
        author: Author,
    ) -> Result<EditCommand, EditError> {
        Ok(match self {
            EditCommand::ReplaceMarkers { remove, insert } => {
                let inserted = insert.iter().map(|m| m.id).collect();
                let removed = replace_markers(p, remove, insert)?;
                EditCommand::ReplaceMarkers {
                    remove: inserted,
                    insert: removed,
                }
            }
            EditCommand::AddMarker { at, name, kind } => {
                markers::add_marker(p, at, name, kind, notes)?
            }
            EditCommand::RenameMarker { id, name } => markers::rename_marker(p, id, name)?,
            EditCommand::MoveMarker { id, to } => markers::move_marker(p, id, to)?,
            EditCommand::DeleteMarker { id } => markers::delete_marker(p, id)?,
            EditCommand::SetMarkerKind { id, kind } => markers::set_marker_kind(p, id, kind)?,
            EditCommand::ProposeCuts { cuts } => cuts::propose_cuts(p, cuts, author)?,
            EditCommand::AcceptCuts { ids } => cuts::accept_cuts(p, ids, notes)?,
            EditCommand::RejectCuts { ids } => cuts::reject_cuts(p, ids, notes)?,
            EditCommand::KeepAsVoiceOver { ids } => cuts::keep_as_voice_over(p, ids, notes)?,
            EditCommand::ClearPendingCuts { author: only } => cuts::clear_pending_cuts(p, only)?,
            EditCommand::ReplaceCuts { remove, insert } => cuts::replace_cuts(p, remove, insert)?,
            _ => unreachable!("not a marker or cut command"),
        })
    }

    /// The game log commands.
    fn apply_logs(self, p: &mut Project) -> Result<EditCommand, EditError> {
        Ok(match self {
            EditCommand::AttachLog {
                path,
                parser_id,
                character,
                offset,
                applies_to,
            } => logs::attach_log(p, path, parser_id, character, offset, applies_to)?,
            EditCommand::SetLogOffset { id, offset } => logs::set_log_offset(p, id, offset)?,
            EditCommand::DetachLog { id } => logs::detach_log(p, id)?,
            EditCommand::RestoreLog { log } => logs::restore_log(p, log)?,
            _ => unreachable!("not a log command"),
        })
    }

    /// Titles, image overlays, text and credit rolls.
    fn apply_graphics(
        self,
        p: &mut Project,
        notes: &mut Vec<String>,
    ) -> Result<EditCommand, EditError> {
        Ok(match self {
            EditCommand::AddTitle {
                track,
                range,
                text,
                style,
            } => titles::add_title(p, track, range, text, style, notes)?,
            EditCommand::EditTitle { clip, text, style } => {
                titles::edit_title(p, clip, text, style)?
            }
            EditCommand::AddOverlay {
                track,
                range,
                image,
                place,
                keys,
            } => overlays::add_overlay(p, track, range, image, place, keys, notes)?,
            EditCommand::EditOverlay {
                clip,
                image,
                place,
                keys,
            } => overlays::edit_overlay(p, clip, image, place, keys)?,
            EditCommand::AddText {
                track,
                range,
                text,
                image,
                y,
            } => overlays::add_text(p, track, range, text, image, y, notes)?,
            EditCommand::EditText { clip, text, image } => {
                overlays::edit_text(p, clip, text, image)?
            }
            EditCommand::AddRoll {
                track,
                range,
                roll,
                image,
            } => overlays::add_roll(p, track, range, roll, image, notes)?,
            EditCommand::EditRoll { clip, roll, image } => {
                overlays::edit_roll(p, clip, roll, image)?
            }
            _ => unreachable!("not a title or overlay command"),
        })
    }

    /// The project's settings, metadata, episode and bookends.
    fn apply_project_info(self, p: &mut Project) -> Result<EditCommand, EditError> {
        Ok(match self {
            EditCommand::SetMetadata {
                title,
                description,
                tags,
            } => metadata::set_metadata(p, title, description, tags)?,
            EditCommand::SetProjectSettings {
                fps,
                width,
                height,
                explicit,
                proxy_codec,
            } => settings::set_project_settings(p, fps, width, height, explicit, proxy_codec)?,
            EditCommand::SetProjectFont { font } => settings::set_project_font(p, font)?,
            EditCommand::SetReleaseDate { date } => metadata::set_release_date(p, date)?,
            EditCommand::SetSeriesLogo { number } => metadata::set_series_logo(p, number)?,
            EditCommand::SetGuideUrl { url } => metadata::set_guide_url(p, url)?,
            EditCommand::SetYoutubeChannel { channel } => {
                metadata::set_youtube_channel(p, channel)?
            }
            EditCommand::SetSummary { text } => metadata::set_summary(p, text)?,
            EditCommand::SetTitleOptions { options } => metadata::set_title_options(p, options)?,
            EditCommand::SetEpisode {
                series,
                episode,
                subtitle,
            } => episode::set_episode(p, series, episode, subtitle)?,
            EditCommand::SetBookends {
                intro,
                outro,
                transition,
            } => bookends::set_bookends(p, intro, outro, transition)?,
            _ => unreachable!("not a project info command"),
        })
    }
}
