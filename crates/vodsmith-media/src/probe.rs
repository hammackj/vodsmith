//! Asset probing via `gstreamer_pbutils::Discoverer`.
//!
//! Stream titles: GStreamer exposes the Matroska per-stream `title` tag, so
//! MKV (what OBS writes) needs nothing else. For QuickTime it only exposes
//! the stream name as an opaque "QT atom" buffer, not as a title. When any
//! audio stream lacks a title we therefore fall back to
//! `ffprobe -show_streams -of json` for titles only (`title`, then
//! `handler_name`, ignoring ffmpeg's generic default handler names), as the
//! ticket allows. Without ffprobe on PATH the titles stay `None`.

use std::path::Path;
use std::process::Command;

use gst::prelude::*;
use gst_pbutils::prelude::*;
use gst_pbutils::{Discoverer, DiscovererResult};
use serde::{Deserialize, Serialize};
use vodsmith_core::model::{Asset, AssetId, AudioRole, AudioStreamInfo, VideoStreamInfo};
use vodsmith_core::time::{FrameRate, Ns};

use crate::error::{MediaError, Result};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProbeVideo {
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub fps: FrameRate,
    /// Raw format when the caps carry one, else "<chroma> <bits>-bit"
    /// (e.g. "4:2:0 8-bit"); `None` when the demuxer reports neither.
    pub pixel_format: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProbeAudio {
    /// Position among the file's audio streams, container order.
    pub index: u32,
    pub codec: String,
    pub channels: u32,
    pub sample_rate: u32,
    pub title: Option<String>,
    pub language: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub container: String,
    pub duration: Ns,
    pub video: Option<ProbeVideo>,
    pub audio: Vec<ProbeAudio>,
    /// RFC 3339 / ISO 8601 from the container `datetime` tag when present.
    pub recorded_at: Option<String>,
}

impl ProbeResult {
    /// Build the project's `Asset`. `roles` is matched by audio index; missing
    /// entries become `Unused` (see `roles::suggest_roles`).
    pub fn to_asset(
        &self,
        id: AssetId,
        path: impl Into<std::path::PathBuf>,
        cache_key: impl Into<String>,
        roles: &[AudioRole],
    ) -> Asset {
        Asset {
            id,
            path: path.into(),
            cache_key: cache_key.into(),
            duration: self.duration,
            video: self.video.as_ref().map(|v| VideoStreamInfo {
                width: v.width,
                height: v.height,
                fps: v.fps,
                codec: v.codec.clone(),
            }),
            audio: self
                .audio
                .iter()
                .map(|a| AudioStreamInfo {
                    index: a.index,
                    title: a.title.clone(),
                    channels: a.channels,
                    sample_rate: a.sample_rate,
                    role: roles
                        .get(a.index as usize)
                        .copied()
                        .unwrap_or(AudioRole::Unused),
                })
                .collect(),
            recorded_at: self.recorded_at.clone(),
            content_key: None,
            size: None,
            recorded_start: None,
        }
    }
}

fn probe_err(path: &Path, msg: impl Into<String>) -> MediaError {
    MediaError::Probe {
        path: path.to_owned(),
        msg: msg.into(),
    }
}

fn codec_name(info: &impl IsA<gst_pbutils::DiscovererStreamInfo>) -> String {
    if let Some(t) = info.tags() {
        if let Some(c) = t.get::<gst::tags::VideoCodec>() {
            return c.get().to_string();
        }
        if let Some(c) = t.get::<gst::tags::AudioCodec>() {
            return c.get().to_string();
        }
    }
    info.caps()
        .and_then(|c| c.structure(0).map(|s| s.name().to_string()))
        .unwrap_or_default()
}

fn pixel_format(info: &gst_pbutils::DiscovererVideoInfo) -> Option<String> {
    let caps = info.caps()?;
    let s = caps.structure(0)?;
    if let Ok(f) = s.get::<&str>("format") {
        return Some(f.to_string());
    }
    let chroma = s.get::<&str>("chroma-format").ok()?;
    let bits = s.get::<u32>("bit-depth-luma").ok();
    Some(match bits {
        Some(b) => format!("{chroma} {b}-bit"),
        None => chroma.to_string(),
    })
}

/// Whether the discoverer failed because the file's type could not be
/// determined (a text file, an empty file, ...).
fn is_unknown_format(e: &gst::glib::Error) -> bool {
    e.matches(gst::StreamError::TypeNotFound)
        || e.matches(gst::StreamError::WrongType)
        || e.message().contains("Could not determine type of stream")
}

/// Probe a media file.
pub fn probe(path: &Path) -> Result<ProbeResult> {
    crate::init()?;
    let abs = std::fs::canonicalize(path).map_err(|e| MediaError::io(path, e))?;
    let uri = gst::glib::filename_to_uri(&abs, None).map_err(|e| probe_err(path, e.to_string()))?;
    let discoverer = Discoverer::new(gst::ClockTime::from_seconds(30))?;
    let info = discoverer.discover_uri(&uri).map_err(|e| {
        if is_unknown_format(&e) {
            probe_err(path, "not a media file (could not detect its format)")
        } else {
            probe_err(path, e.to_string())
        }
    })?;
    match info.result() {
        DiscovererResult::Ok => {}
        other => return Err(probe_err(path, format!("discoverer result {other:?}"))),
    }

    let container_tags = info.stream_info().and_then(|s| s.tags());
    let container = container_tags
        .as_ref()
        .and_then(|t| t.get::<gst::tags::ContainerFormat>())
        .map(|v| v.get().to_string())
        .or_else(|| {
            info.stream_info()
                .and_then(|s| s.caps())
                .and_then(|c| c.structure(0).map(|s| s.name().to_string()))
        })
        .unwrap_or_default();
    // The creation date may sit on the container or on a stream.
    let recorded_at = container_tags
        .into_iter()
        .chain(info.stream_list().iter().filter_map(|s| s.tags()))
        .find_map(|t| t.get::<gst::tags::DateTime>().map(|v| v.get()))
        .and_then(|d| d.to_iso8601_string().ok())
        .map(|s| s.to_string());

    let video = info.video_streams().first().map(|v| {
        let fr = v.framerate();
        ProbeVideo {
            codec: codec_name(v),
            width: v.width(),
            height: v.height(),
            fps: FrameRate::new(fr.numer().max(0) as u32, fr.denom().max(1) as u32),
            pixel_format: pixel_format(v),
        }
    });

    let mut audio: Vec<ProbeAudio> = info
        .audio_streams()
        .iter()
        .enumerate()
        .map(|(i, a)| ProbeAudio {
            index: i as u32,
            codec: codec_name(a),
            channels: a.channels(),
            sample_rate: a.sample_rate(),
            title: a
                .tags()
                .and_then(|t| t.get::<gst::tags::Title>().map(|v| v.get().to_string())),
            language: a.language().map(|s| s.to_string()).filter(|s| s != "und"),
        })
        .collect();

    if audio.iter().any(|a| a.title.is_none()) {
        match ffprobe_titles(&abs) {
            Some(titles) if titles.len() == audio.len() => {
                for (a, t) in audio.iter_mut().zip(titles) {
                    if a.title.is_none() {
                        a.title = t;
                    }
                }
            }
            Some(titles) => tracing::warn!(
                "ffprobe found {} audio streams, GStreamer {}; leaving titles unset",
                titles.len(),
                audio.len()
            ),
            None => tracing::debug!("ffprobe unavailable; stream titles left unset"),
        }
    }

    Ok(ProbeResult {
        container,
        duration: Ns(info.duration().map(|d| d.nseconds() as i64).unwrap_or(0)),
        video,
        audio,
        recorded_at,
    })
}

/// Handler names ffmpeg/other muxers write when nothing was set.
fn is_generic_handler(s: &str) -> bool {
    matches!(
        s,
        "SoundHandler"
            | "VideoHandler"
            | "Core Media Audio"
            | "Core Media Video"
            | "Sound Media Handler"
    )
}

/// How long `ffprobe` may take to list a file's streams (a slow network
/// share, not a big file, is what makes it slow).
const FFPROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// Titles of the audio streams in order, from `ffprobe`. `None` if ffprobe is
/// missing, fails or hangs.
fn ffprobe_titles(path: &Path) -> Option<Vec<Option<String>>> {
    let mut cmd = Command::new("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-select_streams",
        "a",
        "-show_streams",
        "-of",
        "json",
    ])
    .arg(path);
    let out = crate::proc::output_with_timeout(&mut cmd, FFPROBE_TIMEOUT)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::TimedOut => tracing::warn!("ffprobe {}: {e}", path.display()),
            _ => tracing::debug!("ffprobe {}: {e}", path.display()),
        })
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let streams = v.get("streams")?.as_array()?;
    Some(
        streams
            .iter()
            .map(|s| {
                let tags = s.get("tags")?;
                let get = |k: &str| {
                    tags.get(k)
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                };
                get("title").or_else(|| get("handler_name").filter(|h| !is_generic_handler(h)))
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::require_fixtures;

    fn titles(p: &ProbeResult) -> Vec<Option<&str>> {
        p.audio.iter().map(|a| a.title.as_deref()).collect()
    }

    #[test]
    fn a_mov() {
        let dir = require_fixtures!();
        let p = probe(&dir.join("a.mov")).unwrap();
        let v = p.video.as_ref().unwrap();
        assert_eq!((v.width, v.height), (640, 360));
        assert_eq!(v.fps, FrameRate::new(60, 1));
        assert_eq!(p.audio.len(), 3);
        assert_eq!(titles(&p), [Some("Mix"), Some("Game"), Some("Voice")]);
        assert!(
            p.audio
                .iter()
                .all(|a| a.channels == 2 && a.sample_rate == 48_000)
        );
        assert_eq!(p.duration, Ns(6_000_000_000));
        eprintln!("{p:#?}");
    }

    #[test]
    fn hevc_mkv() {
        let dir = require_fixtures!();
        let p = probe(&dir.join("hevc.mkv")).unwrap();
        let v = p.video.as_ref().unwrap();
        assert_eq!(v.codec, "HEVC");
        assert_eq!(p.audio.len(), 2);
        assert_eq!(titles(&p), [Some("Game"), Some("Voice")]);
        assert!(p.audio.iter().all(|a| a.codec.contains("AAC")));
        eprintln!("{p:#?}");
    }

    /// Probes a real OBS recording (`$VODSMITH_REAL_RECORDING`) and prints
    /// what it found, e.g. to check the track titles of a multi-track setup.
    #[test]
    #[ignore = "needs a real recording: set VODSMITH_REAL_RECORDING"]
    fn real_obs_recording() {
        let p = probe(&crate::real_test_file("VODSMITH_REAL_RECORDING")).unwrap();
        eprintln!("audio tracks: {:?}", titles(&p));
        eprintln!("{p:#?}");
        assert!(p.video.is_some(), "no video stream");
        assert!(!p.audio.is_empty(), "no audio streams");
    }

    #[test]
    fn missing_file_errors() {
        assert!(probe(Path::new("/nonexistent/x.mkv")).is_err());
    }

    #[test]
    fn to_asset_maps_roles() {
        let dir = require_fixtures!();
        let p = probe(&dir.join("a.mov")).unwrap();
        let a = p.to_asset(
            AssetId(1),
            "/x/a.mov",
            "k",
            &[AudioRole::Mix, AudioRole::Game],
        );
        assert_eq!(a.audio[1].role, AudioRole::Game);
        assert_eq!(a.audio[2].role, AudioRole::Unused);
    }
}
