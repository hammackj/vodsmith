use vodsmith_core::model::{AssetId, ClipId};

/// Everything the engine (preview player and render) can fail with.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    /// GStreamer or GES refused something (element missing, state change
    /// failed, ...).
    #[error("gstreamer: {0}")]
    Gst(String),
    /// A media file could not be loaded as a GES asset.
    #[error("loading asset {uri}: {msg}")]
    Asset { uri: String, msg: String },
    /// An asset has no usable stream of the kind a clip needs.
    #[error("no media for asset {asset} ({what})")]
    NoMedia { asset: AssetId, what: String },
    /// A clip could not be placed on the timeline.
    #[error("clip {clip}: {msg}")]
    Clip { clip: ClipId, msg: String },
    /// The project cannot be built into a timeline.
    #[error("invalid project: {0}")]
    Invalid(String),
    /// The export range is unusable (a user-facing message, no prefix).
    #[error("{0}")]
    Range(String),
    /// The render failed (encoder, muxer, ffmpeg, output file, ...).
    #[error("render: {0}")]
    Render(String),
    /// The render was cancelled through its job handle.
    #[error("render cancelled")]
    Cancelled,
    /// The engine's worker thread has exited, so the request cannot be
    /// answered.
    #[error("engine thread is gone")]
    Disconnected,
}

impl From<gst::glib::BoolError> for EngineError {
    fn from(e: gst::glib::BoolError) -> Self {
        EngineError::Gst(e.to_string())
    }
}

impl From<gst::StateChangeError> for EngineError {
    fn from(e: gst::StateChangeError) -> Self {
        EngineError::Gst(e.to_string())
    }
}

/// `Result` with [`EngineError`] as the default error.
pub type Result<T, E = EngineError> = std::result::Result<T, E>;
