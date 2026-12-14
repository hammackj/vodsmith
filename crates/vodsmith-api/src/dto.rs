//! Response shapes of the read endpoints. Serde structs shared with
//! the MCP tools and the CLI's `--json` output.
//!
//! Every time is given twice: `t` as `H:MM:SS.mmm` for reading and `t_ns` as
//! an exact integer. Ranges use `t`/`t_ns` for the start and `end`/`end_ns`
//! for the end. Ids print as in the CLI (`c42`, `t1`, `a1`, `s9`).

use serde::{Deserialize, Serialize};
use vodsmith_core::model::{Author, CutStatus};
use vodsmith_core::time::Ns;

/// `H:MM:SS.mmm` for `t`.
pub fn clock(t: Ns) -> String {
    t.to_clock()
}

/// One page of a list. `next_cursor` is `None` on the last page; pass it back
/// as `?cursor=` for the next one. A page ends early when it reaches the byte
/// budget (about 8 KB), so `limit` is a maximum, not a promise.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Items matching the query, over all pages.
    pub total: usize,
    pub next_cursor: Option<String>,
    /// Why the result may be incomplete, e.g. "no transcript for a.mov:
    /// transcription not run". Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackSummary {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub muted: bool,
    pub solo: bool,
    pub gain: f64,
    pub clips: usize,
}

/// Analysis state of one artifact kind for one asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ArtifactState {
    Ready,
    Failed,
    /// Not in the cache (not run yet, or running: the live job queue is not
    /// visible to the API yet).
    Missing,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssetAnalysis {
    pub asset: String,
    pub name: String,
    pub transcript: ArtifactState,
    pub silence: ArtifactState,
    pub activity: ArtifactState,
    pub events: ArtifactState,
}

/// `GET /v1/status`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Status {
    pub duration: String,
    pub duration_ns: i64,
    pub fps: String,
    pub width: u32,
    pub height: u32,
    pub tracks: Vec<TrackSummary>,
    pub clip_count: usize,
    pub asset_count: usize,
    pub marker_count: usize,
    #[serde(default)]
    pub transition_count: usize,
    pub pending_cuts: usize,
    pub undo_depth: usize,
    pub redo_depth: usize,
    pub analysis: Vec<AssetAnalysis>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipSummary {
    pub id: String,
    pub track: String,
    pub asset: String,
    pub t: String,
    pub t_ns: i64,
    pub end: String,
    pub end_ns: i64,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// Fade in, in nanoseconds (left out when there is none).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub fade_in_ns: i64,
    /// Fade out, in nanoseconds (left out when there is none).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub fade_out_ns: i64,
    /// Title clips only: the text shown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Title clips only: `lower_third`, `center` or `top`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    /// Title clips only: font size in pixels at 1080p.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    /// Image overlays only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay: Option<OverlaySummary>,
}

/// An image overlay's picture and place; fractions of the frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OverlaySummary {
    pub image: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub opacity: f64,
    /// Position keys (time from the clip start in nanoseconds), if any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<OverlayKeySummary>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OverlayKeySummary {
    pub at_ns: i64,
    pub x: f64,
    pub y: f64,
    pub width: f64,
}

impl OverlaySummary {
    /// The summary of a clip's content, if it is an image overlay.
    pub fn of(content: &vodsmith_core::model::ClipContent) -> Option<OverlaySummary> {
        let vodsmith_core::model::ClipContent::Image {
            image, place, keys, ..
        } = content
        else {
            return None;
        };
        Some(OverlaySummary {
            image: image.clone(),
            x: place.x,
            y: place.y,
            width: place.w,
            opacity: place.opacity,
            keys: keys
                .iter()
                .map(|k| OverlayKeySummary {
                    at_ns: k.at.0,
                    x: k.x,
                    y: k.y,
                    width: k.w,
                })
                .collect(),
        })
    }
}

/// `GET /v1/timeline`: `tracks` is always complete; `clips` is a page.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Timeline {
    pub duration: String,
    pub duration_ns: i64,
    pub tracks: Vec<TrackSummary>,
    pub clips: Page<ClipSummary>,
    /// Every transition, whatever the page or track filter.
    #[serde(default)]
    pub transitions: Vec<TransitionSummary>,
}

/// A transition at a cut. Centred on the cut `at`, it never changes the
/// timeline length. A dissolve needs source handles on both sides; a dip to
/// black does not.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransitionSummary {
    /// `x3`.
    pub id: String,
    pub track: String,
    /// The outgoing clip.
    pub left: String,
    /// The incoming clip.
    pub right: String,
    /// `dissolve` or `dip_to_black`.
    pub kind: String,
    /// The cut: where `right` starts.
    pub at: String,
    pub at_ns: i64,
    pub duration: String,
    pub duration_ns: i64,
    /// Unused source after the left clip's out point, in nanoseconds.
    pub left_handle_ns: i64,
    /// Unused source before the right clip's in point, in nanoseconds.
    pub right_handle_ns: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TranscriptLine {
    pub t: String,
    pub t_ns: i64,
    pub end_ns: i64,
    pub text: String,
    /// Only part of the line's source is on the timeline.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventSummary {
    pub kind: String,
    pub t: String,
    pub t_ns: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_ns: Option<i64>,
    pub label: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimeRange {
    pub t: String,
    pub t_ns: i64,
    pub end: String,
    pub end_ns: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SuggestedCutSummary {
    pub id: String,
    pub status: CutStatus,
    pub confidence: f32,
    pub reason: String,
    pub author: Author,
    pub asset: String,
    pub source_in_ns: i64,
    pub source_out_ns: i64,
    /// None of the cut's source is on the timeline any more.
    pub stale: bool,
    /// Where it lands on the timeline (several if the source is used twice).
    pub ranges: Vec<TimeRange>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HitKind {
    Transcript,
    Event,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FindHit {
    pub kind: HitKind,
    /// The event kind, for event hits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_kind: Option<String>,
    pub t: String,
    pub t_ns: i64,
    pub text: String,
}

fn is_zero(n: &i64) -> bool {
    *n == 0
}
