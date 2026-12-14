//! `SetAssetIdentity`: store an asset's durable identity.
//!
//! The keys are taken once, from the file, by whoever adds the asset (or by
//! the one-time fill-in for a project from before schema 6). They are never
//! recomputed afterwards, so this command refuses to replace a stored value
//! with a different one. It sets both fields exactly, which also makes its
//! inverse (the previous values, possibly `None`) a plain `SetAssetIdentity`.

use crate::model::{AssetId, Project, RecordedStart};

use super::{EditCommand, EditError};

pub(super) fn set_asset_identity(
    p: &mut Project,
    id: AssetId,
    content_key: Option<String>,
    recorded_start: Option<RecordedStart>,
    size: Option<u64>,
) -> Result<EditCommand, EditError> {
    let asset = p
        .assets
        .iter_mut()
        .find(|a| a.id == id)
        .ok_or(EditError::UnknownAsset(id))?;
    if asset.content_key == content_key
        && asset.recorded_start == recorded_start
        && asset.size == size
    {
        return Err(EditError::Nothing(format!(
            "asset {id} already has this identity"
        )));
    }
    if asset.content_key.is_some() && content_key.is_some() && asset.content_key != content_key {
        return Err(EditError::Invalid(format!(
            "asset {id} already has a content key; identity keys are never recomputed"
        )));
    }
    if asset.recorded_start.is_some()
        && recorded_start.is_some()
        && asset.recorded_start != recorded_start
    {
        return Err(EditError::Invalid(format!(
            "asset {id} already has a recording start; it is never recomputed"
        )));
    }
    if asset.size.is_some() && size.is_some() && asset.size != size {
        return Err(EditError::Invalid(format!(
            "asset {id} already has a size; it is never recomputed"
        )));
    }
    let inverse = EditCommand::SetAssetIdentity {
        id,
        content_key: asset.content_key.take(),
        recorded_start: asset.recorded_start.take(),
        size: asset.size.take(),
    };
    asset.content_key = content_key;
    asset.recorded_start = recorded_start;
    asset.size = size;
    Ok(inverse)
}
