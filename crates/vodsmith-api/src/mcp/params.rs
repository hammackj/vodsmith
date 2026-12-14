//! The arguments of the tools that have no HTTP twin.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::library;
use crate::recordings;
use crate::server::ApiError;

/// Arguments of `open_in_editor`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenInEditorParams {
    /// The project folder (from list_episodes, list_videos or list_outros).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<String>,
    /// Series id, with `number`, instead of a folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
    /// Close the project open in the editor for it (saved first). Only
    /// when the user asked to switch.
    #[serde(default)]
    pub replace: bool,
}

/// Arguments of `set_default_preset`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetDefaultPresetParams {
    /// A preset name from list_presets.
    pub preset: String,
}

/// Arguments of the `transcribe` tool.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TranscribeArgs {
    /// Asset ids (`a1`) or recording paths; all recordings when omitted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<String>,
    /// Whisper model name; default: the app's Analysis setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Transcribe again even when that model's transcript is cached.
    #[serde(default)]
    pub force: bool,
}

/// Arguments of the `add_recordings` tool.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddRecordingsArgs {
    /// Recordings to put at the end of the timeline, in order (absolute
    /// paths).
    pub recordings: Vec<String>,
    /// Role of each audio stream, the same for every recording, e.g.
    /// `["mix", "mic", "game"]` (mix, mic, game, music, other, unused).
    /// Default: the roles remembered for that stream layout, else a guess.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// The `add_recordings` request: the roles are chosen here, where the saved
/// role defaults are, as `vodsmith add` does.
pub(super) fn recordings_request(
    a: AddRecordingsArgs,
) -> Result<recordings::AddRecordingsParams, ApiError> {
    if a.recordings.is_empty() {
        return Err(ApiError::BadRequest(
            "`recordings` must not be empty".into(),
        ));
    }
    let explicit = a.roles.as_deref().map(library::parse_roles).transpose()?;
    let defaults = vodsmith_media::roles::RoleDefaults::load_default()
        .unwrap_or_else(|_| vodsmith_media::roles::RoleDefaults::in_memory());
    let mut files = Vec::new();
    for path in &a.recordings {
        let prepared = vodsmith_media::ingest::prepare(std::path::Path::new(path))
            .map_err(|e| ApiError::BadRequest(format!("{path}: {e}")))?;
        let roles = match &explicit {
            Some(r) => vodsmith_media::ingest::check_roles(&prepared, r)
                .map_err(|e| ApiError::BadRequest(format!("{path}: {e}")))?,
            None => defaults.suggest(&prepared.probe),
        };
        files.push(recordings::RecordingSpec {
            path: prepared.path.display().to_string(),
            roles,
        });
    }
    Ok(recordings::AddRecordingsParams {
        files,
        only_roles: None,
        author: Some(vodsmith_core::model::Author::Agent),
        expected_revision: a.expected_revision,
        derived: true,
        wait: false,
    })
}
