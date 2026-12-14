//! The stable `--json` shapes of the CLI. Times are integer nanoseconds
//! (`*_ns`) next to a human timecode string; ids are strings such as `c12`.
//!
//! - `vodsmith new`: [`NewOut`]
//! - `vodsmith status`: [`StatusOut`]
//! - `vodsmith timeline`: [`TimelineOut`]
//! - every write (`undo`, `redo`, `split`, `cut`, ...): [`WriteOut`]
//! - `vodsmith add`: [`AddOut`]
//! - `vodsmith render`: [`RenderOut`]

use serde::Serialize;

use vodsmith_core::model::{Clip, Project, Track, TrackKind, Transition, TransitionKind};
use vodsmith_core::time::{FrameRate, Ns};

#[derive(Serialize)]
pub struct RateOut {
    pub num: u32,
    pub den: u32,
}

impl From<FrameRate> for RateOut {
    fn from(r: FrameRate) -> Self {
        RateOut {
            num: r.num,
            den: r.den,
        }
    }
}

#[derive(Serialize)]
pub struct NewOut {
    pub path: String,
    /// Things worth knowing (e.g. the project is inside another).
    pub notes: Vec<String>,
    pub revision: u64,
    pub fps: RateOut,
    pub width: u32,
    pub height: u32,
    pub tracks: Vec<TrackOut>,
}

#[derive(Serialize)]
pub struct TrackOut {
    pub id: String,
    pub name: String,
    pub kind: &'static str,
    pub role: Option<String>,
    pub muted: bool,
    pub solo: bool,
    pub gain: f64,
    pub clips: usize,
}

pub fn kind_name(k: TrackKind) -> &'static str {
    match k {
        TrackKind::Video => "video",
        TrackKind::Audio => "audio",
        TrackKind::Overlay => "overlay",
    }
}

pub fn track_out(p: &Project, t: &Track) -> TrackOut {
    TrackOut {
        id: t.id.to_string(),
        name: t.name.clone(),
        kind: kind_name(t.kind),
        role: t.role.map(|r| format!("{r:?}").to_lowercase()),
        muted: t.muted,
        solo: t.solo,
        gain: t.gain,
        clips: p.clips.iter().filter(|c| c.track == t.id).count(),
    }
}

#[derive(Serialize)]
pub struct StatusOut {
    pub path: String,
    pub revision: u64,
    pub duration_ns: i64,
    pub duration: String,
    pub fps: RateOut,
    pub width: u32,
    pub height: u32,
    pub tracks: Vec<TrackOut>,
    pub clips: usize,
    pub assets: usize,
    pub markers: usize,
    /// Transitions at cuts.
    pub transitions: usize,
    /// Steps `undo` can still take.
    pub undo_depth: usize,
    /// Steps `redo` can take.
    pub redo_depth: usize,
    /// Series id, episode and subtitle, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// One entry per asset with its durable identity.
    pub media: Vec<MediaOut>,
    /// Metadata YouTube would reject or cut (an over-long title, say).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// An asset's identity: the keys taken when it was added and the stored
/// recording start. `null` for an old project whose file was missing.
#[derive(Serialize)]
pub struct MediaOut {
    pub asset: String,
    pub path: String,
    /// Names the proxies and analysis (size + mtime + content).
    pub cache_key: String,
    /// Size + content, no mtime; survives a move or copy.
    pub content_key: Option<String>,
    pub recorded_start: Option<RecordedStartOut>,
}

#[derive(Serialize)]
pub struct RecordedStartOut {
    /// Local wall-clock time, `YYYY-MM-DD HH:MM:SS`.
    pub local: String,
    /// Seconds since 1970-01-01 of the local calendar time.
    pub local_secs: i64,
    /// `obs_filename`, `creation_time` or `mtime_minus_duration`.
    pub source: &'static str,
}

pub fn media_out(a: &vodsmith_core::model::Asset) -> MediaOut {
    use vodsmith_core::model::RecordedSource as S;
    MediaOut {
        asset: a.id.to_string(),
        path: a.path.display().to_string(),
        cache_key: a.cache_key.clone(),
        content_key: a.content_key.clone(),
        recorded_start: a.recorded_start.map(|r| RecordedStartOut {
            local: format_local_secs(r.local_secs),
            local_secs: r.local_secs,
            source: match r.source {
                S::ObsFilename => "obs_filename",
                S::CreationTime => "creation_time",
                S::MtimeMinusDuration => "mtime_minus_duration",
            },
        }),
    }
}

/// `YYYY-MM-DD HH:MM:SS` for seconds of the local pseudo-epoch.
fn format_local_secs(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[derive(Serialize)]
pub struct ClipOut {
    pub id: String,
    /// Null for a title (it has no recording).
    pub asset: Option<String>,
    /// Source file of the asset (empty for a title).
    pub source: String,
    pub stream_index: Option<u32>,
    pub start_ns: i64,
    pub end_ns: i64,
    pub duration_ns: i64,
    pub start: String,
    pub end: String,
    pub source_in_ns: i64,
    pub link_group: Option<String>,
    pub gain: f64,
    /// Fades in nanoseconds (left out when there are none).
    #[serde(skip_serializing_if = "is_zero")]
    pub fade_in_ns: i64,
    #[serde(skip_serializing_if = "is_zero")]
    pub fade_out_ns: i64,
    pub label: Option<String>,
    /// Titles only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    /// Image overlays only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlay: Option<vodsmith_api::OverlaySummary>,
}

pub fn clip_out(p: &Project, c: &Clip) -> ClipOut {
    let rate = p.settings.fps;
    let end = c.timeline_end_on(rate);
    let title = match &c.content {
        vodsmith_core::model::ClipContent::Title { text, style } => Some((text, style)),
        vodsmith_core::model::ClipContent::Media
        | vodsmith_core::model::ClipContent::Image { .. } => None,
    };
    ClipOut {
        id: c.id.to_string(),
        asset: title.is_none().then(|| c.asset.to_string()),
        source: p
            .asset(c.asset)
            .map(|a| a.path.display().to_string())
            .unwrap_or_default(),
        stream_index: c.stream_index,
        start_ns: c.timeline_start.0,
        end_ns: end.0,
        // From the frame-computed end, so start + duration == end.
        duration_ns: end.0 - c.timeline_start.0,
        start: c.timeline_start.to_timecode(rate),
        end: end.to_timecode(rate),
        source_in_ns: c.source_in.0,
        link_group: c.link_group.map(|l| l.to_string()),
        gain: c.gain,
        fade_in_ns: c.fade_in.0,
        fade_out_ns: c.fade_out.0,
        // A title has no file name: show its text instead.
        label: match &c.content {
            vodsmith_core::model::ClipContent::Title { text, .. } => {
                Some(format!("title: {}", text.replace('\n', " / ")))
            }
            vodsmith_core::model::ClipContent::Media => c.label.clone(),
            vodsmith_core::model::ClipContent::Image { image, .. } => Some(format!(
                "image: {}",
                std::path::Path::new(image)
                    .file_name()
                    .map_or_else(|| image.clone(), |n| n.to_string_lossy().into_owned())
            )),
        },
        text: title.map(|(t, _)| t.clone()),
        style: title.map(|(_, s)| {
            match s.preset {
                vodsmith_core::model::TitlePreset::LowerThird => "lower_third",
                vodsmith_core::model::TitlePreset::Center => "center",
                vodsmith_core::model::TitlePreset::Top => "top",
                vodsmith_core::model::TitlePreset::Caption => "caption",
            }
            .to_string()
        }),
        size: title.map(|(_, s)| s.size),
        overlay: vodsmith_api::OverlaySummary::of(&c.content),
    }
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}

/// A transition at a cut.
#[derive(Serialize)]
pub struct TransitionOut {
    pub id: String,
    pub track: String,
    pub left: String,
    pub right: String,
    /// `dissolve` or `dip_to_black`.
    pub kind: &'static str,
    /// The cut: where the right clip starts.
    pub at: String,
    pub at_ns: i64,
    pub duration: String,
    pub duration_ns: i64,
    /// Unused source after the left clip's out point / before the right
    /// clip's in point.
    pub left_handle_ns: i64,
    pub right_handle_ns: i64,
}

pub fn transition_out(p: &Project, t: &Transition) -> TransitionOut {
    let rate = p.settings.fps;
    let at = p.clip(t.right).map_or(Ns::ZERO, |r| r.timeline_start);
    let (left_handle, right_handle) = p.transition_handles(t).unwrap_or_default();
    TransitionOut {
        id: t.id.to_string(),
        track: t.track.to_string(),
        left: t.left.to_string(),
        right: t.right.to_string(),
        kind: match t.kind {
            TransitionKind::Dissolve => "dissolve",
            TransitionKind::DipToBlack => "dip_to_black",
        },
        at: at.to_timecode(rate),
        at_ns: at.0,
        duration: t.duration.to_timecode(rate),
        duration_ns: t.duration.0,
        left_handle_ns: left_handle.0,
        right_handle_ns: right_handle.0,
    }
}

#[derive(Serialize)]
pub struct TimelineTrackOut {
    #[serde(flatten)]
    pub track: TrackOut,
    pub items: Vec<ClipOut>,
}

#[derive(Serialize)]
pub struct MarkerOut {
    pub id: String,
    pub at_ns: i64,
    pub at: String,
    pub name: String,
    pub kind: &'static str,
}

#[derive(Serialize)]
pub struct TimelineOut {
    pub revision: u64,
    pub fps: RateOut,
    pub duration_ns: i64,
    pub tracks: Vec<TimelineTrackOut>,
    pub markers: Vec<MarkerOut>,
    pub transitions: Vec<TransitionOut>,
}

/// Result of any command that changes the project.
#[derive(Serialize)]
pub struct WriteOut {
    pub revision: u64,
    /// One-line description of what ran (`null` when there was nothing to
    /// undo or redo).
    pub summary: Option<String>,
    /// Adjustments the command made (clamped trims, skipped cuts).
    pub notes: Vec<String>,
    /// Null when there was nothing to undo or redo.
    pub diff: Option<serde_json::Value>,
}

#[derive(Serialize)]
pub struct AddedFileOut {
    pub path: String,
    pub asset: String,
    /// False when the project already had this file.
    pub asset_added: bool,
    pub cache_key: String,
    pub roles: Vec<String>,
    /// Where the roles came from: `explicit` (--roles), `remembered` (a
    /// previous add with the same stream layout) or `heuristic`; `existing`
    /// when the project already had the file and kept the roles it has.
    pub roles_source: &'static str,
    pub link_group: Option<String>,
    pub clips: Vec<String>,
    pub start_ns: i64,
    pub duration_ns: i64,
    /// Audio streams that were not placed, and why.
    pub skipped: Vec<String>,
    /// Informational notes (settings adopted, muted tracks, mismatches).
    pub notes: Vec<String>,
}

#[derive(Serialize)]
pub struct AddOut {
    pub revision: u64,
    pub files: Vec<AddedFileOut>,
    /// False with `--no-wait`: no proxy or waveform jobs were run.
    pub jobs_run: bool,
    pub job_failures: Vec<String>,
}

#[derive(Serialize)]
pub struct RenderOut {
    pub output: String,
    pub preset: String,
    /// The video encoder that actually ran (`nvh264enc`).
    pub encoder: String,
    pub width: u32,
    pub height: u32,
    pub fps: RateOut,
    /// The preset's bitrate; 0 for a CRF render.
    pub bitrate_kbps: u32,
    /// Constant quality of a CRF render.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crf: Option<u8>,
    /// NVENC constant quality of a CQ render (`bitrate_kbps` is its cap).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cq: Option<u8>,
    pub duration_ns: i64,
    pub duration: String,
    pub total_frames: i64,
    /// Both steps, from start to the finished file.
    pub wall_seconds: f64,
    /// Timeline build and NVENC encode.
    pub encode_seconds: f64,
    /// ffmpeg AAC remux.
    pub remux_seconds: f64,
    /// Media seconds per wall second.
    pub realtime_factor: f64,
    pub file_bytes: u64,
    /// With `--normalize`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loudness: Option<LoudnessOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loudness_note: Option<String>,
    /// The `.srt` written by `--srt`; null when not asked for or not written
    /// (see `warnings`).
    pub captions: Option<String>,
    /// For a whole outro: its `outro.mp4`, which this render now is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outro: Option<String>,
    /// Things that did not go as asked but did not fail the render.
    pub warnings: Vec<String>,
}

#[derive(Serialize)]
pub struct LoudnessOut {
    pub target_lufs: f64,
    pub measured_lufs: f64,
    pub measured_true_peak_db: f64,
    pub gain_db: f64,
    /// The boost was capped; the output is quieter than the target.
    pub gain_capped: bool,
    /// Where the output should land (the target).
    pub expected_lufs: f64,
    /// A true-peak limiter followed the gain.
    pub limiter_used: bool,
    /// Measured on the final file.
    pub output_lufs: Option<f64>,
    pub output_true_peak_db: Option<f64>,
}

#[cfg(test)]
mod identity_tests {
    use super::format_local_secs;

    #[test]
    fn formats_local_seconds() {
        assert_eq!(format_local_secs(0), "1970-01-01 00:00:00");
        assert_eq!(format_local_secs(1_700_000_000), "2023-11-14 22:13:20");
    }
}
