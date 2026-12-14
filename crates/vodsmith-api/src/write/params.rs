//! The arguments and answers of the write endpoints.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::model::TitlePreset;

/// A span of the timeline.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TimeSpan {
    /// Start: `1:02:03.5`, `90s`, `5400f` (frames) or integer nanoseconds.
    pub start: String,
    /// End (exclusive), same formats as `start`.
    pub end: String,
}

/// A range to cut, on the timeline or in a source recording.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CutRange {
    /// Start: `1:02:03.5`, `90s`, `5400f` (frames) or integer nanoseconds.
    pub start: String,
    /// End (exclusive), same formats as `start`.
    pub end: String,
    /// Give an asset id (`a1`) to say that `start`/`end` are times in that
    /// recording's own clock (what transcript lines and events are anchored
    /// to). Leave it out for timeline times.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProposeCutsParams {
    /// Ranges to suggest cutting. They are only suggestions: nothing on the
    /// timeline changes until the user (or `apply_cuts`) accepts them.
    pub ranges: Vec<CutRange>,
    /// Why these should go (shown to the user), e.g. "dead air while loading".
    pub reason: String,
    /// How sure you are, 0.0 to 1.0 (default 0.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f32>,
    /// Fail unless the project is at this revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ApplyCutsParams {
    /// Ids of suggested cuts (`s9`) to accept. Give `ids` or `ranges`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ids: Option<Vec<String>>,
    /// Accept every pending suggestion that touches these timeline spans.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ranges: Option<Vec<TimeSpan>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitParams {
    /// Timeline time to cut at: `1:02:03.5`, `90s`, `5400f` or nanoseconds.
    pub at: String,
    /// Only split these clips (`c12`); default: every clip under `at`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clips: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RippleDeleteParams {
    /// Start of the span to remove from every track.
    pub start: String,
    /// End of the span (exclusive). Everything after moves left to close the gap.
    pub end: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum EdgeParam {
    In,
    Out,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrimParams {
    /// Clip id (`c12`). Linked clips (video with its audio) move together.
    pub clip: String,
    /// `in` moves the clip's start, `out` its end.
    pub edge: EdgeParam,
    /// New timeline time of that edge.
    pub to: String,
    /// Close the gap that opens (default false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ripple: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveClipParams {
    /// Clip ids (`c12`) to move; linked clips come along.
    pub clips: Vec<String>,
    /// Time to move by; negative moves earlier: `2s`, `-30f`, `-1.5s`.
    pub by: String,
    /// Move onto this track (`t1`) as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_track: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetVolumeParams {
    /// A track id (`t3`) or an audio clip id (`c12`).
    pub target: String,
    /// Linear (`0.5`, `1.5`; 1.0 is unchanged, max 4.0) or decibels (`-6db`).
    pub gain: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarkerParams {
    /// Timeline time of the marker.
    pub at: String,
    /// Marker text; a chapter title for `add_chapter`.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// Where a title sits on the frame.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TitlePresetParam {
    /// Bottom left, above the safe margin (the default).
    LowerThird,
    /// Centered on the frame.
    Center,
    /// Top of the frame.
    Top,
    /// Centred low, where a short's captions sit.
    Caption,
}

impl From<TitlePresetParam> for TitlePreset {
    fn from(p: TitlePresetParam) -> TitlePreset {
        match p {
            TitlePresetParam::LowerThird => TitlePreset::LowerThird,
            TitlePresetParam::Center => TitlePreset::Center,
            TitlePresetParam::Top => TitlePreset::Top,
            TitlePresetParam::Caption => TitlePreset::Caption,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddTitleParams {
    /// Overlay track id (`t2`). Default: the first overlay track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Timeline time the title appears: `1:02:03.5`, `90s`, `5400f` (frames).
    pub start: String,
    /// Timeline time it disappears (exclusive). Give this or `duration`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// How long it stays, e.g. `3s` or `90f`. Give this or `end`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    /// The text, 1 to 500 characters; newlines make lines.
    pub text: String,
    /// Placement (default `lower_third`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<TitlePresetParam>,
    /// Font size in pixels at 1080p, 8 to 400 (default 64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditTitleParams {
    /// Title clip id (`c12`).
    pub clip: String,
    /// New text, 1 to 500 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// New placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<TitlePresetParam>,
    /// New font size in pixels at 1080p, 8 to 400.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetMetadataParams {
    /// YouTube title (max 200 characters here).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Replaces the whole tag list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BeginGroupParams {
    /// What the group is, shown in the undo menu, e.g. "Tighten the intro".
    pub label: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EndGroupParams {
    /// The group to close (`g3`); default: the one that is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroupStarted {
    pub group_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroupEnded {
    /// False if it had already closed (closing twice is harmless).
    pub closed: bool,
}
