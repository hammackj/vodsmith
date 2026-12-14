//! `RelinkAsset`: point an asset at another file.
//!
//! Only `path` changes. The keys and the recording start are the asset's
//! identity and stay as they are, so proxies, waveforms, transcripts and log
//! events (all keyed by `cache_key`) remain valid. The core does no file I/O:
//! whether the new file is the same recording is checked by the caller.

use std::path::PathBuf;

use crate::model::{AssetId, Project};

use super::{EditCommand, EditError};

pub(super) fn relink_asset(
    p: &mut Project,
    id: AssetId,
    path: PathBuf,
) -> Result<EditCommand, EditError> {
    if path.as_os_str().is_empty() {
        return Err(EditError::Invalid("a relink path must not be empty".into()));
    }
    let asset = p
        .assets
        .iter_mut()
        .find(|a| a.id == id)
        .ok_or(EditError::UnknownAsset(id))?;
    if asset.path == path {
        return Err(EditError::Nothing(format!(
            "asset {id} already points at {}",
            path.display()
        )));
    }
    let old = std::mem::replace(&mut asset.path, path);
    Ok(EditCommand::RelinkAsset {
        asset: id,
        path: old,
    })
}
