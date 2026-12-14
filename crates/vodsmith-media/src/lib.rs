//! Probing, proxies, waveforms, transcripts, silence/scene detection and
//! game log import. Results are cached in SQLite keyed by asset hash.

pub mod activity;
pub mod bookends;
pub mod cache;
pub mod dead_air;
pub mod dirs;
#[cfg(feature = "eq-logs")]
pub mod eqlogs;
pub mod error;
pub mod fonts;
pub mod framegrab;
pub mod gain_presets;
pub mod gallery;
pub mod gamelog;
pub mod highlights;
pub mod identity;
pub mod ingest;
pub mod jobs;
pub mod jobspec;
pub mod keywords;
pub mod kra;
pub mod library;
pub mod logevents;
#[cfg(feature = "eq-logs")]
pub mod logfind;
pub mod logos;
pub mod logslice;
pub mod members;
pub mod models;
pub mod outro;
pub mod outros;
pub mod prepare;
pub mod probe;
pub mod proc;
pub mod proxy;
pub mod relink;
pub mod render_status;
pub mod resample;
pub mod roles;
pub mod roll;
pub mod series;
pub mod series_assets;
pub mod settings;
pub mod shorts;
pub mod silence;
pub mod sounds;
pub mod speech;
pub mod textblock;
pub mod thumb;
#[cfg(feature = "whisper")]
pub mod transcribe;
pub mod transcribing;
pub mod transcript;
pub mod upgrade;
pub mod videos;
pub mod voiceover;
pub mod wav;
pub mod waveform;
pub mod ytlink;
pub mod ytstats;

#[cfg(feature = "testsupport")]
pub mod testsupport;

pub use error::{MediaError, Result};
// The thumbnail modules' paths from before they moved under `thumb`.
pub use thumb::{
    candidates as thumbs, episode as thumbepisode, first_frame as thumbnail, kra as thumbkra,
    make as thumbmake, render as thumbrender,
};

/// Initialise GStreamer once (idempotent).
pub fn init() -> Result<()> {
    gst::init()?;
    Ok(())
}

/// A tiny video (AVI, MJPEG, 10 frames) made with GStreamer for the unit
/// tests; `None` when the elements are missing.
#[cfg(test)]
pub(crate) fn testsupport_video(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    use gst::prelude::*;
    init().unwrap();
    let p = dir.join(name);
    let desc = format!(
        "videotestsrc num-buffers=10 ! video/x-raw,width=64,height=48,framerate=10/1 \
         ! jpegenc ! avimux ! filesink location={}",
        p.display()
    );
    let pipe = gst::parse::launch(&desc).ok()?;
    pipe.set_state(gst::State::Playing).ok()?;
    let bus = pipe.bus()?;
    bus.timed_pop_filtered(
        gst::ClockTime::from_seconds(20),
        &[gst::MessageType::Eos, gst::MessageType::Error],
    )?;
    pipe.set_state(gst::State::Null).ok()?;
    p.is_file().then_some(p)
}

/// The file named by environment variable `var`, for the `#[ignore]`d tests
/// that run against a real recording on the developer's machine (e.g.
/// `VODSMITH_REAL_RECORDING=/path/to/obs.mkv cargo test -- --ignored`). Panics
/// when it is unset or not a file, so an explicit run never passes silently.
#[cfg(test)]
pub(crate) fn real_test_file(var: &str) -> std::path::PathBuf {
    let p = std::env::var_os(var)
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| panic!("set {var} to a real file to run this test"));
    assert!(p.is_file(), "{var}: {} is not a file", p.display());
    p
}

/// The synthetic test clips (`scripts/gen-fixtures.sh`) for unit tests;
/// `None` when they were not made.
#[cfg(test)]
pub(crate) fn testsupport_fixture_dir() -> Option<std::path::PathBuf> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/fixtures");
    if dir.join("a.mov").is_file() {
        Some(dir)
    } else {
        testsupport::missing_fixture(&dir.join("a.mov"));
        None
    }
}
