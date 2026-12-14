//! Local axum HTTP server and MCP server over the live project session.
//!
//! - [`SharedSession`]: the one session every writer goes through,
//!   with change notifications.
//! - [`ApiServer`]: the localhost HTTP transport.
//! - [`dto`] and the read endpoints.
//! - The typed write endpoints and agent undo groups.
//! - [`cli`]: the endpoints and [`ApiClient`] the command line uses.
//! - [`mcp`]: the MCP tools over Streamable HTTP (`/mcp`) and stdio.
//! - [`update`]: the AppImage updater (GitHub releases).

mod agent_tools;
pub mod cli;
pub mod credit_roll;
mod description_defaults;
pub mod dto;
pub mod editor;
pub mod effects;
mod episode;
pub mod gain_preset;
pub mod hooks;
mod jlcut;
mod jobs;
mod keywords;
mod library;
pub mod live;
pub mod mcp;
#[cfg(feature = "nox")]
pub mod nox;
mod overlay;
pub mod preparer;
pub mod private_fs;
mod read;
pub mod recordings;
mod relink;
mod remote;
pub mod render_queue;
mod series_logo;
pub mod server;
pub mod shared;
pub mod shorts;
mod speed;
mod thumbnail;
mod thumbtemplate;
pub mod track_roles;
pub mod transitions;
pub mod trim_ends;
pub mod update;
mod write;
pub mod youtube;
pub mod zoom;

pub use cli::{ApiAnswer, ApiClient, ApiFault, EditParams, ProjectView, StepParams};
pub use dto::{OverlayKeySummary, OverlaySummary};
pub use effects::{
    AddEffectParams, AddEffectResult, EditEffectParams, EffectKindsResult, EffectView, EffectsList,
    EffectsQuery, KeyParam, KindOut, MoveEffectParams, RemoveEffectParams, SetEffectKeysParams,
};
pub use gain_preset::{GainPresetParams, GainPresetResult, PresetOut};
pub use jlcut::{SetAudioCutParams, SetAudioCutResult};
pub use jobs::{JobChange, JobIdParams, JobView, JobsView};
pub use mcp::{McpError, McpServer};
pub use overlay::{AddOverlayParams, EditOverlayParams, OverlayKeyParam, OverlayPresetParam};
pub use relink::{MediaStatus, RelinkParams, RelinkResult};
pub use series_logo::SetSeriesLogoParams;
pub use server::{
    ApiConfig, ApiError, ApiServer, StartError, router, router_with_jobs, router_with_library,
    router_with_media_dirs,
};
pub use shared::{AgentPresence, Change, SharedSession};

/// Renders the outro project in a folder to its current `outro.mp4`,
/// reporting progress (0..1), and returns that file. It gives up (and
/// returns an error) once the flag is set: the MCP server is going. The app
/// provides it (the presets and the render live there).
pub type OutroRenderHook = std::sync::Arc<
    dyn Fn(
            &std::path::Path,
            &dyn Fn(f32),
            &std::sync::atomic::AtomicBool,
        ) -> Result<std::path::PathBuf, String>
        + Send
        + Sync,
>;
pub use shorts::{
    ShortRenderHook, ShortSuggestion, ShortView, ShortsList, Suggested, SuggestionView,
    accept_command, suggest,
};
pub use speed::{SetSpeedParams, SetSpeedResult, SpeedAudioParam};
pub use thumbnail::{AuthorParam, FrameParams, FrameResult, MakeResult, MakeThumbnailParams};
pub use thumbtemplate::{
    LayoutInfo, RenderResult, RenderThumbnailParams, SlotAsset, SlotOut, ThumbRoute,
};
pub use track_roles::{
    AssetRolesOut, RoleName, RoleSetting, TrackRoleOut, TrackRolesParams, TrackRolesResult,
};
pub use trim_ends::{SpanOut, SpeechOut, TrimEndsParams, TrimEndsResult};
pub use write::parse_gain;
pub use zoom::{
    AcceptPunchInsParams, PunchInRequest, PunchInSuggestionItem, PunchInSuggestionView,
    RejectPunchInsParams, SuggestPunchInsParams, Suggested as PunchInSuggested,
    accept_command as accept_punch_in_command, suggest as suggest_punch_ins,
};
