//! `SetAssetRoles`: change what an asset's audio streams are.
//!
//! Roles are chosen when a recording is added. This changes them afterwards,
//! for the streams listed; the others keep theirs. Clips are not touched: they
//! stay on the tracks they are on, so no clip moves. Only the asset changes,
//! which is what transcription and dead-air detection read to find the mic.
//! The inverse lists the same streams with their previous roles.

use crate::model::{AssetId, AudioRole, Project};

use super::{EditCommand, EditError};

pub(super) fn set_asset_roles(
    p: &mut Project,
    id: AssetId,
    roles: Vec<(u32, AudioRole)>,
) -> Result<EditCommand, EditError> {
    if roles.is_empty() {
        return Err(EditError::Nothing("no roles were given".into()));
    }
    let asset = p
        .assets
        .iter_mut()
        .find(|a| a.id == id)
        .ok_or(EditError::UnknownAsset(id))?;
    let mut seen = Vec::new();
    for (stream, _) in &roles {
        if seen.contains(stream) {
            return Err(EditError::Invalid(format!(
                "audio stream {stream} is listed twice"
            )));
        }
        seen.push(*stream);
        if !asset.audio.iter().any(|s| s.index == *stream) {
            return Err(EditError::Invalid(format!(
                "asset {id} has no audio stream {stream}"
            )));
        }
    }
    let mut changed = false;
    let mut previous = Vec::with_capacity(roles.len());
    for (stream, role) in roles {
        if let Some(s) = asset.audio.iter_mut().find(|s| s.index == stream) {
            previous.push((stream, s.role));
            changed |= s.role != role;
            s.role = role;
        }
    }
    if !changed {
        // Put nothing back: nothing was different.
        return Err(EditError::Nothing(format!(
            "asset {id} already has these roles"
        )));
    }
    Ok(EditCommand::SetAssetRoles {
        asset: id,
        roles: previous,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Executor;
    use crate::model::Author;
    use crate::testutil::{BROLL, GAME, assert_round_trip, project_with_assets};

    fn roles_of(p: &Project, id: AssetId) -> Vec<AudioRole> {
        p.asset(id).unwrap().audio.iter().map(|s| s.role).collect()
    }

    #[test]
    fn set_asset_roles_round_trip() {
        let p = project_with_assets();
        let before = roles_of(&p, GAME);
        assert_eq!(before[0], AudioRole::Mic);
        let cmd = EditCommand::SetAssetRoles {
            asset: GAME,
            roles: vec![(0, AudioRole::Other), (1, AudioRole::Mic)],
        };
        let after = assert_round_trip(&p, cmd.clone());
        assert_eq!(
            roles_of(&after, GAME)[..2],
            [AudioRole::Other, AudioRole::Mic]
        );
        // Streams not listed and other assets are unchanged, and no clip moved.
        assert_eq!(roles_of(&after, GAME)[2..], before[2..]);
        assert_eq!(roles_of(&after, BROLL), roles_of(&p, BROLL));
        assert_eq!(after.clips, p.clips);
        assert_eq!(after.tracks, p.tracks);
        // As one step of a batch.
        assert_round_trip(
            &p,
            EditCommand::Batch {
                commands: vec![
                    cmd,
                    EditCommand::SetAssetRoles {
                        asset: BROLL,
                        roles: vec![(0, AudioRole::Unused)],
                    },
                ],
            },
        );
    }

    #[test]
    fn set_asset_roles_records_the_author() {
        let mut p = project_with_assets();
        let cmd = EditCommand::SetAssetRoles {
            asset: GAME,
            roles: vec![(0, AudioRole::Music)],
        };
        let entry = Executor::execute(&mut p, cmd.clone(), Author::Agent).unwrap();
        assert_eq!(entry.author, Author::Agent);
        assert_eq!(entry.command, cmd);
        let entry = Executor::execute(
            &mut p,
            EditCommand::SetAssetRoles {
                asset: GAME,
                roles: vec![(0, AudioRole::Mic)],
            },
            Author::User,
        )
        .unwrap();
        assert_eq!(entry.author, Author::User);
    }

    #[test]
    fn set_asset_roles_rejects_bad_input_and_leaves_the_project_alone() {
        let p = project_with_assets();
        let bad = |roles: Vec<(u32, AudioRole)>, asset| {
            let mut q = p.clone();
            let cmd = EditCommand::SetAssetRoles { asset, roles };
            assert!(cmd.apply(&mut q).is_err());
            assert_eq!(q, p);
        };
        bad(vec![], GAME);
        bad(vec![(0, AudioRole::Mic)], GAME); // already the mic
        bad(vec![(99, AudioRole::Mic)], GAME);
        bad(vec![(0, AudioRole::Game), (0, AudioRole::Mic)], GAME);
        bad(vec![(0, AudioRole::Game)], AssetId(99));
        // A bad entry after a good one changes nothing either.
        bad(vec![(1, AudioRole::Music), (99, AudioRole::Mic)], GAME);
    }
}
