//! GES wrapper: preview playback and final render of a `vodsmith-core`
//! timeline.
//!
//! - [`timeline`]: builds a GES timeline from a [`vodsmith_core::model::Project`].
//! - [`render`]: the final render (NVENC or x264/x265) and AAC remux,
//!   range export, loudness normalisation.
//!   Audio mix (mute, solo, gain, fades) lives in [`timeline`].
//! - [`reframe`]: the 9:16 crop and burned-in captions of a vertical short,
//!   a video filter on the render pipeline.
//! - [`player`]: the preview engine thread, its command/event API and the
//!   frame hand-off to the UI, plus incremental timeline sync
//!   ([`Cmd::Sync`]).
//!
//! # Threading rule (decision 0003, bug 1)
//!
//! `UriClipAsset::request_sync` deadlocks if the calling thread has pushed its
//! own thread-default `MainContext`. Every thread that builds a timeline must
//! use the global default context and must not push another one. The player
//! thread owns and iterates the default context itself. A render thread
//! builds its own timeline the same way (no pushed context) and runs fine
//! beside the player (`tests/render.rs::render_runs_beside_the_player`).
//!
//! # GES's process-global state: one thread at a time
//!
//! Two pieces of GES state are process-global and not thread-safe, so
//! [`ges_lock`] serialises them:
//! - the discoverer manager (1.24+) counts in-flight discoveries per thread,
//!   keyed by the thread that started them, but decrements the count on
//!   whichever thread dispatches the "discovered" signal from the default
//!   context. With several threads iterating that context (two engines, or
//!   an engine beside a render or a test building a timeline), one thread's
//!   count went negative and GES aborted when it freed it:
//!   `ges_discoverer_data_free: assertion failed: (data->n_uri == 0 || !self)`.
//!   Asset loads (which run the default context until their discovery
//!   lands) and the player's dispatch loop both hold the lock, so a
//!   discovery is always dispatched by the thread that started it;
//! - the counter GES names new timeline elements with ("uriclip12") is an
//!   unlocked global, so two threads adding clips at once could hand out the
//!   same name and the second `add_asset` failed ("Already in the
//!   timeline"). Adding clips holds the lock.

mod censor;
mod effects;
pub mod error;
pub mod meter;
mod overlay;
pub mod player;
pub mod reframe;
pub mod render;
pub mod sinks;
pub mod timeline;
pub mod transitions;
mod zoom;

pub use error::{EngineError, Result};
pub use meter::{Level, Meter};
pub use player::{
    AudioOutput, Cmd, EngineConfig, EngineHandle, Event, PlayState, SHUTDOWN_TIMEOUT, SeekMode,
    SyncReport, spawn,
};
pub use reframe::{CaptionCue, Reframe, SHORT_SIZE, caption_cues};
pub use render::{
    EncoderPolicy, Loudness, LoudnessReport, MAX_CQ, MAX_CRF, MAX_LOUDNESS_GAIN_DB,
    MAX_TRUE_PEAK_DB, RenderJob, RenderProgress, RenderResult, RenderSettings, RenderStage,
    VideoCodec, check_output, export_project, parse_ebur128_summary, render,
};
pub use sinks::{Frame, FrameSlot, FrameStats, LATE_EDGES_MS};
pub use timeline::{
    GesTimeline, MediaResolver, MediaStream, Mode, SyncOutcome, SyncStats, build, proxy_resolver,
    render_resolver,
};

/// Makes a font file known to fontconfig (and so to the Pango that renders
/// titles) for this process. Call it before the first title is built; the app
/// uses it for the bundled Inter. Returns false if fontconfig rejected the
/// file.
#[allow(unsafe_code)] // FFI to fontconfig, justified in the body
pub fn register_font_file(path: &std::path::Path) -> bool {
    use std::ffi::CString;
    use std::os::raw::{c_int, c_uchar, c_void};
    use std::os::unix::ffi::OsStrExt;

    #[link(name = "fontconfig")]
    unsafe extern "C" {
        fn FcConfigAppFontAddFile(config: *mut c_void, file: *const c_uchar) -> c_int;
    }
    let Ok(file) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `FcConfigAppFontAddFile` takes the current configuration
    // (NULL) and a NUL-terminated path that stays valid for the call;
    // fontconfig copies it. GStreamer already links fontconfig through Pango,
    // so the symbol is present. There is no safe Rust binding in the tree.
    unsafe { FcConfigAppFontAddFile(std::ptr::null_mut(), file.as_ptr().cast()) != 0 }
}

static GES_GLOBAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

std::thread_local! {
    /// How many [`GesGuard`]s this thread holds (the lock is reentrant).
    static GES_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Held guard of [`ges_lock`]; releases on drop. Not `Send`.
pub(crate) struct GesGuard {
    _inner: Option<std::sync::MutexGuard<'static, ()>>,
}

impl Drop for GesGuard {
    fn drop(&mut self) {
        // Runs before `_inner` releases the mutex.
        GES_DEPTH.with(|d| d.set(d.get() - 1));
    }
}

fn ges_guard(inner: Option<std::sync::MutexGuard<'static, ()>>) -> GesGuard {
    GES_DEPTH.with(|d| d.set(d.get() + 1));
    GesGuard { _inner: inner }
}

/// Serialises GES's process-global state (see the crate docs): held while
/// loading assets, adding clips and dispatching the global default
/// `MainContext`. Reentrant on one thread.
pub(crate) fn ges_lock() -> GesGuard {
    if GES_DEPTH.with(|d| d.get()) > 0 {
        return ges_guard(None);
    }
    ges_guard(Some(GES_GLOBAL.lock().unwrap_or_else(|e| e.into_inner())))
}

/// [`ges_lock`] if no other thread holds it right now.
pub(crate) fn try_ges_lock() -> Option<GesGuard> {
    if GES_DEPTH.with(|d| d.get()) > 0 {
        return Some(ges_guard(None));
    }
    match GES_GLOBAL.try_lock() {
        Ok(g) => Some(ges_guard(Some(g))),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(ges_guard(Some(e.into_inner()))),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// Initialises GStreamer and GES. Idempotent.
pub fn init() -> Result<()> {
    gst::init().map_err(|e| EngineError::Gst(e.to_string()))?;
    ges::init().map_err(|e| EngineError::Gst(e.to_string()))?;
    Ok(())
}
