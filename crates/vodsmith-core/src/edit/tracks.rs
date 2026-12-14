//! `AddTrack`, `RestoreTrack`, `RemoveTrack`, `RenameTrack`, `MoveTrack` and
//! `SetTrackMix`.
//!
//! Tracks are ordered top to bottom (the user's order), so the position is
//! part of the state. `RemoveTrack` undoes into `RestoreTrack`, which puts the
//! very same track (id included) back at its old index; `AddTrack` allocates
//! an id, so the executor records its redo in that resolved form.

use crate::model::{AudioRole, Project, Track, TrackId, TrackKind, format_gain};

use super::{EditCommand, EditError, used_ids};

/// Highest track gain: +12 dB.
pub const MAX_TRACK_GAIN: f64 = 4.0;

fn index_of(p: &Project, id: TrackId) -> Result<usize, EditError> {
    p.tracks
        .iter()
        .position(|t| t.id == id)
        .ok_or(EditError::UnknownTrack(id))
}

fn check_name(name: &str) -> Result<(), EditError> {
    if name.trim().is_empty() {
        return Err(EditError::InvalidArgument("track name must not be empty"));
    }
    Ok(())
}

pub(super) fn valid_gain(gain: f64) -> bool {
    gain.is_finite() && (0.0..=MAX_TRACK_GAIN).contains(&gain)
}

pub(super) fn add_track(
    p: &mut Project,
    kind: TrackKind,
    name: String,
    role: Option<AudioRole>,
    index: Option<usize>,
) -> Result<EditCommand, EditError> {
    check_name(&name)?;
    if role.is_some() && kind != TrackKind::Audio {
        return Err(EditError::InvalidArgument("only audio tracks have a role"));
    }
    let index = index.unwrap_or(p.tracks.len());
    if index > p.tracks.len() {
        return Err(EditError::InvalidArgument("track index is out of range"));
    }
    let id = TrackId(p.alloc_id());
    p.tracks.insert(
        index,
        Track {
            id,
            kind,
            name,
            role,
            muted: false,
            solo: false,
            gain: 1.0,
        },
    );
    Ok(EditCommand::RemoveTrack { id })
}

pub(super) fn restore_track(
    p: &mut Project,
    track: Track,
    index: usize,
) -> Result<EditCommand, EditError> {
    if index > p.tracks.len() {
        return Err(EditError::InvalidArgument("track index is out of range"));
    }
    if used_ids(p, &Default::default()).contains(&track.id.0) {
        return Err(EditError::IdInUse(track.id.0));
    }
    check_name(&track.name)?;
    if !valid_gain(track.gain) {
        return Err(EditError::InvalidArgument(
            "track gain must be -inf to +12.04 dB (0.0 to 4.0 linear)",
        ));
    }
    let id = track.id;
    p.reserve_id(id.0);
    p.tracks.insert(index, track);
    Ok(EditCommand::RemoveTrack { id })
}

pub(super) fn remove_track(p: &mut Project, id: TrackId) -> Result<EditCommand, EditError> {
    let index = index_of(p, id)?;
    let clips: Vec<_> = p
        .clips
        .iter()
        .filter(|c| c.track == id)
        .map(|c| c.id)
        .collect();
    if !clips.is_empty() {
        return Err(EditError::TrackNotEmpty { track: id, clips });
    }
    let track = p.tracks.remove(index);
    Ok(EditCommand::RestoreTrack { track, index })
}

pub(super) fn rename_track(
    p: &mut Project,
    id: TrackId,
    name: String,
) -> Result<EditCommand, EditError> {
    check_name(&name)?;
    let index = index_of(p, id)?;
    if p.tracks[index].name == name {
        return Err(EditError::NothingToDo);
    }
    let old = std::mem::replace(&mut p.tracks[index].name, name);
    Ok(EditCommand::RenameTrack { id, name: old })
}

pub(super) fn move_track(
    p: &mut Project,
    id: TrackId,
    to: usize,
) -> Result<EditCommand, EditError> {
    let from = index_of(p, id)?;
    if to >= p.tracks.len() {
        return Err(EditError::InvalidArgument("track index is out of range"));
    }
    if from == to {
        return Err(EditError::NothingToDo);
    }
    let t = p.tracks.remove(from);
    p.tracks.insert(to, t);
    Ok(EditCommand::MoveTrack { id, index: from })
}

pub(super) fn set_track_mix(
    p: &mut Project,
    id: TrackId,
    muted: Option<bool>,
    solo: Option<bool>,
    gain: Option<f64>,
) -> Result<EditCommand, EditError> {
    let index = index_of(p, id)?;
    if let Some(g) = gain
        && !valid_gain(g)
    {
        return Err(EditError::InvalidArgument(
            "track gain must be -inf to +12.04 dB (0.0 to 4.0 linear)",
        ));
    }
    if gain.is_some() && p.tracks[index].kind != TrackKind::Audio {
        let t = &p.tracks[index];
        return Err(EditError::NotAudioTrack {
            track: id,
            kind: match t.kind {
                TrackKind::Video => "a video",
                TrackKind::Audio => "an audio",
                TrackKind::Overlay => "an overlay",
            },
        });
    }
    // -0.0 passes the range check; store plain 0.0.
    let gain = gain.map(|g| g + 0.0);
    let t = &mut p.tracks[index];
    // Only fields that actually change go into the inverse.
    let mut inverse = (None, None, None);
    if let Some(m) = muted.filter(|m| *m != t.muted) {
        inverse.0 = Some(std::mem::replace(&mut t.muted, m));
    }
    if let Some(s) = solo.filter(|s| *s != t.solo) {
        inverse.1 = Some(std::mem::replace(&mut t.solo, s));
    }
    if let Some(g) = gain.filter(|g| *g != t.gain) {
        inverse.2 = Some(std::mem::replace(&mut t.gain, g));
    }
    if inverse == (None, None, None) {
        let mut why = Vec::new();
        if let Some(m) = muted {
            why.push(format!(
                "track {id} is already {}",
                if m { "muted" } else { "unmuted" }
            ));
        }
        if let Some(s) = solo {
            why.push(format!(
                "track {id} is already {}",
                if s { "soloed" } else { "not soloed" }
            ));
        }
        if let Some(g) = gain {
            why.push(format!("volume of {id} is already {}", format_gain(g)));
        }
        return Err(if why.is_empty() {
            EditError::NothingToDo
        } else {
            EditError::Nothing(why.join("; "))
        });
    }
    Ok(EditCommand::SetTrackMix {
        id,
        muted: inverse.0,
        solo: inverse.1,
        gain: inverse.2,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::effective_track_gain;
    use crate::testutil::*;

    fn names(p: &Project) -> Vec<&str> {
        p.tracks.iter().map(|t| t.name.as_str()).collect()
    }

    fn add(name: &str, index: Option<usize>) -> EditCommand {
        EditCommand::AddTrack {
            kind: TrackKind::Audio,
            name: name.into(),
            role: Some(AudioRole::Music),
            index,
        }
    }

    #[test]
    fn add_track_round_trip_and_redo_keeps_the_id() {
        let p = project_with_assets();
        let after = assert_round_trip(&p, add("A3 Music", None));
        assert_eq!(names(&after).last(), Some(&"A3 Music"));
        assert_eq!(after.tracks[4].id, TrackId(7));
        assert_eq!(after.tracks[4].role, Some(AudioRole::Music));
        let after = assert_round_trip(&p, add("Top", Some(0)));
        assert_eq!(names(&after)[0], "Top");

        // The executor records the redo in resolved form (same id).
        let mut work = p.clone();
        let applied =
            crate::edit::Executor::execute(&mut work, add("X", None), crate::model::Author::User)
                .unwrap();
        assert!(matches!(applied.command, EditCommand::RestoreTrack { .. }));
        assert_eq!(applied.summary, "Add audio track \"X\"");
    }

    #[test]
    fn add_track_rejects_bad_arguments() {
        let p = project_with_assets();
        for cmd in [
            add("  ", None),
            add("far", Some(5)),
            EditCommand::AddTrack {
                kind: TrackKind::Video,
                name: "V2".into(),
                role: Some(AudioRole::Mic),
                index: None,
            },
        ] {
            let mut work = p.clone();
            assert!(matches!(
                cmd.apply(&mut work),
                Err(EditError::InvalidArgument(_))
            ));
            assert_eq!(work, p);
        }
    }

    #[test]
    fn remove_track_only_when_empty() {
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(5)),
                clip(11, A1, secs(0), secs(5)),
            ],
        );
        let mut work = p.clone();
        assert_eq!(
            EditCommand::RemoveTrack { id: A1 }.apply(&mut work),
            Err(EditError::TrackNotEmpty {
                track: A1,
                clips: vec![crate::model::ClipId(11)]
            })
        );
        assert_eq!(work, p);
        assert_eq!(
            EditCommand::RemoveTrack { id: TrackId(99) }.apply(&mut work),
            Err(EditError::UnknownTrack(TrackId(99)))
        );
        // A middle track comes back at the same index.
        let after = assert_round_trip(&p, EditCommand::RemoveTrack { id: O1 });
        assert_eq!(after.tracks.len(), 3);
        assert_round_trip(&p, EditCommand::RemoveTrack { id: A2 });
    }

    #[test]
    fn rename_and_move_round_trip() {
        let p = project_with_assets();
        let after = assert_round_trip(
            &p,
            EditCommand::RenameTrack {
                id: A1,
                name: "Mic (Host)".into(),
            },
        );
        assert_eq!(after.track(A1).unwrap().name, "Mic (Host)");
        let after = assert_round_trip(&p, EditCommand::MoveTrack { id: A2, index: 0 });
        assert_eq!(after.tracks[0].id, A2);
        assert_eq!(
            after.tracks.iter().map(|t| t.id).collect::<Vec<_>>(),
            [A2, V1, O1, A1]
        );
        let after = assert_round_trip(&p, EditCommand::MoveTrack { id: V1, index: 3 });
        assert_eq!(after.tracks[3].id, V1);
    }

    #[test]
    fn rename_and_move_reject_no_ops_and_bad_input() {
        let p = project_with_assets();
        let same = p.track(A1).unwrap().name.clone();
        for (cmd, err) in [
            (
                EditCommand::RenameTrack { id: A1, name: same },
                EditError::NothingToDo,
            ),
            (
                EditCommand::RenameTrack {
                    id: A1,
                    name: "".into(),
                },
                EditError::InvalidArgument("track name must not be empty"),
            ),
            (
                EditCommand::MoveTrack { id: A1, index: 2 },
                EditError::NothingToDo,
            ),
            (
                EditCommand::MoveTrack { id: A1, index: 4 },
                EditError::InvalidArgument("track index is out of range"),
            ),
            (
                EditCommand::MoveTrack {
                    id: TrackId(9),
                    index: 0,
                },
                EditError::UnknownTrack(TrackId(9)),
            ),
        ] {
            assert_eq!(cmd.apply(&mut p.clone()), Err(err));
        }
    }

    #[test]
    fn set_track_mix_round_trip_and_partial_inverse() {
        let p = project_with_assets();
        let cmd = EditCommand::SetTrackMix {
            id: A1,
            muted: Some(true),
            solo: Some(false), // already false: not part of the change
            gain: Some(2.0),
        };
        let after = assert_round_trip(&p, cmd.clone());
        let t = after.track(A1).unwrap();
        assert!(t.muted && !t.solo && t.gain == 2.0);
        let inverse = cmd.apply(&mut p.clone()).unwrap();
        assert_eq!(
            inverse,
            EditCommand::SetTrackMix {
                id: A1,
                muted: Some(false),
                solo: None,
                gain: Some(1.0)
            }
        );
    }

    #[test]
    fn set_track_mix_validates() {
        let p = project_with_assets();
        let mix = |gain| EditCommand::SetTrackMix {
            id: A1,
            muted: None,
            solo: None,
            gain,
        };
        for bad in [-0.1, 4.1, f64::NAN, f64::INFINITY] {
            assert!(matches!(
                mix(Some(bad)).apply(&mut p.clone()),
                Err(EditError::InvalidArgument(_))
            ));
        }
        for ok in [0.0, 4.0] {
            assert!(mix(Some(ok)).apply(&mut p.clone()).is_ok());
        }
        assert_eq!(mix(None).apply(&mut p.clone()), Err(EditError::NothingToDo));
        assert_eq!(
            mix(Some(1.0)).apply(&mut p.clone()),
            Err(EditError::Nothing("volume of t3 is already 0.00 dB".into()))
        );
    }

    #[test]
    fn r15_idempotent_mixes_say_why() {
        let mut p = project_with_assets();
        let cmd = |muted, solo| EditCommand::SetTrackMix {
            id: A1,
            muted,
            solo,
            gain: None,
        };
        let msg = |c: EditCommand, p: &Project| c.apply(&mut p.clone()).unwrap_err().to_string();
        assert_eq!(
            msg(cmd(Some(false), None), &p),
            format!("nothing to do: track {A1} is already unmuted")
        );
        cmd(Some(true), Some(true)).apply(&mut p).unwrap();
        assert_eq!(
            msg(cmd(Some(true), Some(true)), &p),
            format!("nothing to do: track {A1} is already muted; track {A1} is already soloed")
        );
    }

    #[test]
    fn r14_negative_zero_gain_is_stored_as_zero() {
        let mut p = project_with_assets();
        EditCommand::SetTrackMix {
            id: A1,
            muted: None,
            solo: None,
            gain: Some(-0.0),
        }
        .apply(&mut p)
        .unwrap();
        let g = p.track(A1).unwrap().gain;
        assert_eq!(g, 0.0);
        assert!(g.is_sign_positive());
    }

    #[test]
    fn r17_overlay_track_article() {
        let p = project_with_assets();
        let overlay = p
            .tracks
            .iter()
            .find(|t| t.kind == TrackKind::Overlay)
            .unwrap()
            .id;
        let e = EditCommand::SetTrackMix {
            id: overlay,
            muted: None,
            solo: None,
            gain: Some(0.3),
        }
        .apply(&mut p.clone())
        .unwrap_err();
        assert!(e.to_string().contains("is an overlay track"), "{e}");
    }

    /// Mute and solo truth table over two audio tracks.
    #[test]
    fn effective_gain_truth_table() {
        let mut p = project_with_assets();
        p.tracks[2].gain = 0.5; // A1
        p.tracks[3].gain = 2.0; // A2
        // (a1 muted, a1 solo, a2 muted, a2 solo) -> (a1, a2)
        let cases = [
            ((false, false, false, false), (0.5, 2.0)),
            ((true, false, false, false), (0.0, 2.0)),
            ((false, true, false, false), (0.5, 0.0)),
            ((false, false, false, true), (0.0, 2.0)),
            // Muted wins over solo.
            ((true, true, false, false), (0.0, 0.0)),
            ((true, true, false, true), (0.0, 2.0)),
            ((false, true, false, true), (0.5, 2.0)),
            ((false, true, true, true), (0.5, 0.0)),
            ((true, true, true, true), (0.0, 0.0)),
        ];
        for ((m1, s1, m2, s2), (g1, g2)) in cases {
            p.tracks[2].muted = m1;
            p.tracks[2].solo = s1;
            p.tracks[3].muted = m2;
            p.tracks[3].solo = s2;
            assert_eq!(
                (effective_track_gain(&p, A1), effective_track_gain(&p, A2)),
                (g1, g2),
                "{:?}",
                (m1, s1, m2, s2)
            );
        }
    }

    #[test]
    fn effective_gain_ignores_solo_for_video_and_unknown_tracks() {
        let mut p = project_with_assets();
        p.tracks[3].solo = true; // A2 soloed
        assert_eq!(effective_track_gain(&p, V1), 1.0);
        p.tracks[0].muted = true;
        assert_eq!(effective_track_gain(&p, V1), 0.0);
        assert_eq!(effective_track_gain(&p, TrackId(99)), 0.0);
    }

    #[test]
    fn gain_only_on_audio_tracks() {
        let p = project_with_assets();
        for t in [V1, O1] {
            let cmd = EditCommand::SetTrackMix {
                id: t,
                muted: None,
                solo: None,
                gain: Some(0.5),
            };
            let err = cmd.apply(&mut p.clone()).unwrap_err();
            assert!(err.to_string().contains("only audio tracks"), "{err}");
        }
        // Muting a video track is still fine.
        let mute = EditCommand::SetTrackMix {
            id: V1,
            muted: Some(true),
            solo: None,
            gain: None,
        };
        assert_round_trip(&p, mute);
    }

    #[test]
    fn volume_on_a_video_track_is_not_audio_track() {
        let mut p = project_with_assets();
        let e = EditCommand::SetTrackMix {
            id: V1,
            muted: None,
            solo: None,
            gain: Some(0.5),
        }
        .apply(&mut p)
        .unwrap_err();
        assert!(matches!(e, EditError::NotAudioTrack { .. }), "{e}");
    }
}
