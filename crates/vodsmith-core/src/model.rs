//! Plain serde types for the project. Behaviour is limited to small helpers.
//!
//! Fields are `pub` for reading. **All writes go through
//! [`EditCommand`](crate::edit::EditCommand)** so they are validated, undoable
//! and attributed; do not mutate a `Project` directly from UI or agent code.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use crate::effect::{
    Effect, EffectKind, EffectOwner, EffectParam, EffectParams, GainParams, Key, ParamKeys,
};
use crate::time::{FrameRate, Ns, Range, Speed};

mod ids;

pub use ids::{
    AssetId, ClipId, CutId, EffectId, IdParseError, LinkId, LogId, MarkerId, ShortId, TrackId,
    TransitionId,
};

/// The schema version this build reads and writes.
pub const CURRENT_SCHEMA_VERSION: u32 = 9;

/// Who made a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Author {
    User,
    Agent,
}

/// What a [`Transition`] does at its cut. The enum leaves room for
/// wipes and slides later.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKind {
    /// Cross-dissolve: needs source handles on both sides of the cut.
    Dissolve,
    /// The outgoing clip fades to black, the incoming one fades up from it.
    /// Needs no handles.
    DipToBlack,
}

impl TransitionKind {
    pub fn name(self) -> &'static str {
        match self {
            TransitionKind::Dissolve => "dissolve",
            TransitionKind::DipToBlack => "dip to black",
        }
    }
}

/// A transition at the cut between two adjacent clips of one video track
/// (schema 7). Centred on the cut and never a ripple: the clips
/// stay where they are and no overlap is stored. Edits keep it valid (see
/// `edit::transitions`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Transition {
    pub id: TransitionId,
    pub track: TrackId,
    /// The outgoing clip; `left.end == right.start`.
    pub left: ClipId,
    pub right: ClipId,
    pub kind: TransitionKind,
    /// Whole frames; the span centred on the cut.
    pub duration: Ns,
}

/// The default longest short; the per-user setting is passed in
/// with the command.
pub const DEFAULT_SHORT_LIMIT: Ns = Ns(60 * 1_000_000_000);

/// A horizontal crop keyframe of a [`Short`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CropKey {
    /// Relative to the short's start, `0 ..= range.len()`.
    pub at: Ns,
    /// The centre of the 9:16 window as a fraction of the frame width,
    /// clamped so the window stays inside the frame (see
    /// `edit::crop_x_bounds`).
    pub x: f64,
}

/// How a short's captions are laid out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaptionLayout {
    /// Wrapped lines of the whole caption.
    #[default]
    Lines,
    /// Groups of one to three words, the spoken word highlighted.
    Words,
}

impl CaptionLayout {
    pub fn name(self) -> &'static str {
        match self {
            CaptionLayout::Lines => "lines",
            CaptionLayout::Words => "words",
        }
    }
}

/// Burned-in captions of a [`Short`], drawn from the mic transcript in the
/// lower third.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionStyle {
    /// At most this many lines at a time.
    pub max_lines: u8,
    /// At most this many characters per line.
    pub max_chars: u8,
    /// Font size in pixels of the 1080x1920 output.
    pub size: u32,
    /// Lines or highlighted word groups; older files read `lines`.
    #[serde(default)]
    pub style: CaptionLayout,
}

impl Default for CaptionStyle {
    fn default() -> Self {
        CaptionStyle {
            max_lines: 2,
            max_chars: 32,
            size: 72,
            style: CaptionLayout::Lines,
        }
    }
}

/// A vertical short cut from the episode's edited timeline (
/// schema 8). It keeps its timeline range when the timeline changes, except
/// that the range is clamped to the timeline end, or the short removed when
/// nothing is left (see `edit::shorts`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Short {
    pub id: ShortId,
    /// Also the output file name, so it has no path separators.
    pub name: String,
    /// Timeline time, `0 <= start < end <= timeline end`.
    pub range: Range,
    /// Sorted by `at`, strictly increasing; empty means centred, one key is
    /// static, linear in between.
    #[serde(default)]
    pub crop: Vec<CropKey>,
    #[serde(default)]
    pub captions: Option<CaptionStyle>,
    /// The render leaves out the episode's title clips (they are not
    /// reframed, so they rarely fit 9:16). Older files
    /// read as `false`.
    #[serde(default)]
    pub hide_titles: bool,
    pub created_by: Author,
}

/// What an audio stream carries; drives default track routing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioRole {
    Mix,
    Mic,
    Game,
    Music,
    Other,
    Unused,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TrackKind {
    Video,
    Audio,
    Overlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MarkerKind {
    Note,
    Chapter,
    /// A frame to consider for the video thumbnail.
    Thumbnail,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CutStatus {
    Pending,
    Accepted,
    Rejected,
    /// Kept as the game's voice-over: the footage stays, and its range is
    /// boosted on the Game track (and the mic ducked under it) like the
    /// voice-over found by transcribing the game. Not proposed again.
    #[serde(rename = "voice_over")]
    VoiceOver,
}

/// How the video proxy of a recording is encoded. The proxy only
/// has to make scrubbing smooth; the render always uses the original.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProxyCodec {
    /// 960x540 H.264, keyframe every 15 frames, no B-frames, constant
    /// quality (`video.mp4`). About a fifth of the size of MJPEG or less.
    #[default]
    H264,
    /// 960x540 MJPEG, all-intra (`video.mov`): the original format, large.
    Mjpeg,
}

impl ProxyCodec {
    pub fn name(self) -> &'static str {
        match self {
            ProxyCodec::H264 => "h264",
            ProxyCodec::Mjpeg => "mjpeg",
        }
    }
}

impl std::str::FromStr for ProxyCodec {
    type Err = String;
    fn from_str(s: &str) -> Result<ProxyCodec, String> {
        match s.to_ascii_lowercase().as_str() {
            "h264" => Ok(ProxyCodec::H264),
            "mjpeg" => Ok(ProxyCodec::Mjpeg),
            other => Err(format!("unknown proxy codec {other:?} (h264 or mjpeg)")),
        }
    }
}

/// Project-wide output settings. Defaults to the first recording's values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectSettings {
    pub fps: FrameRate,
    pub width: u32,
    pub height: u32,
    pub sample_rate: u32,
    /// Whether the user chose fps/size (`vodsmith new --fps/--size`, the
    /// `settings` command). While `false` and the timeline is empty, adding
    /// the first recording takes its fps and size (decision Q9). Added in
    /// schema 4; older projects migrate to `true` so they never change.
    #[serde(default)]
    pub explicit: bool,
    /// Codec of the video proxies built from now on. Older projects
    /// read as `h264`; their existing MJPEG proxies keep playing.
    #[serde(default)]
    pub proxy_codec: ProxyCodec,
    /// The font of this project's titles, captions and new text,
    /// a family name; `None` uses the app's default font.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font: Option<String>,
}

impl ProjectSettings {
    /// Settings with the 48 kHz audio rate used throughout. Not `explicit`:
    /// the first recording added may replace the fps and size.
    pub fn new(fps: FrameRate, width: u32, height: u32) -> ProjectSettings {
        ProjectSettings {
            fps,
            width,
            height,
            sample_rate: 48_000,
            explicit: false,
            proxy_codec: ProxyCodec::default(),
            font: None,
        }
    }

    /// The same settings, marked as chosen by the user.
    pub fn explicit(mut self) -> ProjectSettings {
        self.explicit = true;
        self
    }
}

/// The transition between an intro or outro and the footage next to it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BookendTransition {
    pub kind: TransitionKind,
    /// Whole frames; clamped to the available handles when placed.
    pub duration: Ns,
}

/// The clips that are the series intro and outro of this episode.
/// They are ordinary clips; this only remembers which,
/// so "Update intro/outro" and the per-episode toggle can find them. Ids of
/// clips that were deleted since are ignored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Bookends {
    #[serde(default)]
    pub intro: Vec<ClipId>,
    #[serde(default)]
    pub outro: Vec<ClipId>,
    /// Added at the cut next to footage placed later (recordings added after
    /// the episode was created).
    #[serde(default)]
    pub transition: Option<BookendTransition>,
}

/// YouTube draft metadata.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoMetadata {
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    /// Series id (a key into the user's `series.json`). Added in schema 5.
    #[serde(default)]
    pub series: Option<String>,
    /// Episode number within the series. Added in schema 5.
    #[serde(default)]
    pub episode: Option<u32>,
    /// Episode subtitle, used by the title pattern. Added in schema 5.
    #[serde(default)]
    pub subtitle: Option<String>,
    /// When the video goes out, `YYYY-MM-DD` or `YYYY-MM-DD HH:MM`;
    /// the Nox card's due date follows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    /// A short summary of the video, written by the agent from the
    /// transcript; it goes on the Nox card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Title ideas the agent wrote from the transcript: for an
    /// episode of a series its episode title (the subtitle), else the whole
    /// title. The Episode panel offers them; picking one uses it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub title_options: Vec<String>,
    /// Which of the series' logos this episode uses, from 1
    /// ([`crate::series::Series::with_series_logo`]); `None` is logo 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_logo: Option<u32>,
    /// Link to the written guide for this video (a page on the creator's site); the
    /// description gets a "Written guide:" line with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guide_url: Option<String>,
    /// The YouTube channel (its id in VODsmith's channel list) this video
    /// uploads to, instead of its series' channel or the default one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub youtube_channel: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoStreamInfo {
    pub width: u32,
    pub height: u32,
    pub fps: FrameRate,
    pub codec: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioStreamInfo {
    /// Index among the asset's audio streams (what `Clip::stream_index` uses).
    pub index: u32,
    pub title: Option<String>,
    pub channels: u32,
    pub sample_rate: u32,
    pub role: AudioRole,
}

/// A source media file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Asset {
    pub id: AssetId,
    /// Absolute in memory. On disk it is relative to the project directory
    /// when inside it (see `io`).
    pub path: PathBuf,
    /// Cache key (decision Q15): size + mtime + blake3 of head/middle/tail.
    pub cache_key: String,
    pub duration: Ns,
    pub video: Option<VideoStreamInfo>,
    pub audio: Vec<AudioStreamInfo>,
    /// RFC 3339, local time.
    pub recorded_at: Option<String>,
    /// Durable identity: size + blake3 of head, middle and tail
    /// (the Q15 key without the mtime). Taken when the asset is added and
    /// never recomputed from a file afterwards, so it survives a move or a
    /// copy that resets the mtime. `None` for an old project whose file was
    /// missing when it was filled in.
    #[serde(default)]
    pub content_key: Option<String>,
    /// File size in bytes, stored with `content_key`. The relink
    /// search uses it to find a renamed recording without hashing every file.
    /// `None` for projects from before it was stored.
    #[serde(default)]
    pub size: Option<u64>,
    /// When the recording started, stored at add time (a copy resets the
    /// mtime the estimate relies on). `None`: estimate from the file.
    #[serde(default)]
    pub recorded_start: Option<RecordedStart>,
}

/// Which source a [`RecordedStart`] was estimated from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordedSource {
    ObsFilename,
    CreationTime,
    MtimeMinusDuration,
}

/// Local wall-clock recording start: seconds since 1970-01-01 of the local
/// calendar time (the same pseudo-epoch as game log times), plus its source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedStart {
    pub local_secs: i64,
    pub source: RecordedSource,
}

/// A timeline track. Clips refer to it by id; [`Project::tracks`] keeps the
/// user's top-to-bottom order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: TrackId,
    /// Video (gameplay), overlay or audio.
    pub kind: TrackKind,
    /// Shown in the track header, e.g. "A1 Mic".
    pub name: String,
    /// What an audio track carries (mic, game, ...); drives default routing
    /// of new audio streams. `None` for video tracks and unassigned audio.
    pub role: Option<AudioRole>,
    /// Left out of preview and render.
    pub muted: bool,
    /// While any audio track is soloed, only soloed audio tracks play
    /// (ignored for video).
    pub solo: bool,
    /// Linear gain (1.0 = unity).
    pub gain: f64,
}

/// Where a title sits on the frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitlePreset {
    /// Bottom left, above the safe margin.
    #[default]
    LowerThird,
    Center,
    Top,
    /// Centred low in the frame, where a short's captions sit.
    Caption,
}

/// How a title looks. `size` is the font size in pixels at 1080p; the engine
/// scales it with the output height.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TitleStyle {
    pub preset: TitlePreset,
    pub size: u32,
    /// Placed by hand on the preview, instead of where the preset puts it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<TitlePlace>,
}

impl Default for TitleStyle {
    fn default() -> TitleStyle {
        TitleStyle {
            preset: TitlePreset::LowerThird,
            size: 64,
            place: None,
        }
    }
}

/// Where a title placed by hand sits, in ten-thousandths: `x` 0 is flush
/// with the frame's left edge, [`TitlePlace::MAX`] with its right edge and
/// half of it centred (`y` likewise from top to bottom), which is how
/// `textoverlay` reads `x-absolute` and `y-absolute`: the text never leaves
/// the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TitlePlace {
    pub x: u16,
    pub y: u16,
}

impl TitlePlace {
    pub const MAX: u16 = 10_000;

    /// From fractions `0 ..= 1`.
    pub fn from_fractions(x: f64, y: f64) -> TitlePlace {
        let q = |v: f64| (v.clamp(0.0, 1.0) * f64::from(Self::MAX)).round() as u16;
        TitlePlace { x: q(x), y: q(y) }
    }

    /// As fractions `0 ..= 1`.
    pub fn fractions(self) -> (f64, f64) {
        let f = |v: u16| f64::from(v.min(Self::MAX)) / f64::from(Self::MAX);
        (f(self.x), f(self.y))
    }
}

/// Where an image overlay sits, as fractions of the frame.
/// `x` and `y` are the image's top-left corner and `w` its width
/// as a fraction of the frame width; the height follows from the image's own
/// aspect ratio, so the picture is never distorted.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct OverlayPlace {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    /// `0 ..= 1`, multiplied with the clip's fades.
    pub opacity: f64,
}

/// One position key of an image overlay: from this time on (relative to the
/// clip's start) the image is at `x`, `y` with width `w`. Linear between keys,
/// held before the first and after the last. Opacity is not keyed; fades
/// cover it.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct OverlayKey {
    pub at: Ns,
    pub x: f64,
    pub y: f64,
    pub w: f64,
}

impl OverlayPlace {
    /// The place at clip time `t`: the static place, or the keys' value.
    pub fn at(&self, keys: &[OverlayKey], t: Ns) -> OverlayPlace {
        let (Some(first), Some(last)) = (keys.first(), keys.last()) else {
            return *self;
        };
        let pick = |x: f64, y: f64, w: f64| OverlayPlace {
            x,
            y,
            w,
            opacity: self.opacity,
        };
        if t <= first.at {
            return pick(first.x, first.y, first.w);
        }
        if t >= last.at {
            return pick(last.x, last.y, last.w);
        }
        let i = keys.partition_point(|k| k.at <= t);
        let (a, b) = (keys[i - 1], keys[i]);
        let f = (t - a.at).0 as f64 / (b.at - a.at).0 as f64;
        let lerp = |p: f64, q: f64| p + (q - p) * f;
        pick(lerp(a.x, b.x), lerp(a.y, b.y), lerp(a.w, b.w))
    }
}

/// What a clip shows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClipContent {
    /// A span of an asset (`Clip::asset`, `source_in`).
    #[default]
    Media,
    /// Generated text on an overlay track. Such a clip has no asset
    /// (`Clip::asset` is [`AssetId::NONE`]), no stream and `source_in` 0.
    Title { text: String, style: TitleStyle },
    /// A still image on an overlay track: a watermark, a corner
    /// card, a subscribe card. Like a title it has no asset, stream or
    /// source time. `image` is the path of the picture (copied from a series
    /// image asset when placed); `keys` animate the position.
    ///
    /// A styled text overlay is an image whose picture is drawn
    /// from `text`: `image` is then the PNG rendered from it (cached by
    /// content hash under `.vodsmith/text/`), redrawn when it is missing.
    Image {
        image: String,
        place: OverlayPlace,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keys: Vec<OverlayKey>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text: Option<crate::textblock::TextBlock>,
        /// A credit roll: `image` is then the numbered sequence
        /// `…/%05d.png` of its pre-rendered frames (decision 0006).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        roll: Option<crate::textblock::Roll>,
    },
}

impl ClipContent {
    /// True for generated content, which has no asset: a title or an image
    /// overlay. (Every machinery guard that says "title" means this.)
    pub fn is_title(&self) -> bool {
        matches!(self, ClipContent::Title { .. } | ClipContent::Image { .. })
    }

    /// True for an image overlay.
    pub fn is_image(&self) -> bool {
        matches!(self, ClipContent::Image { .. })
    }
}

impl AssetId {
    /// The placeholder asset of clips that have none (titles). Real asset ids
    /// start at 1 because the id counter does.
    pub const NONE: AssetId = AssetId(0);
}

/// A piece of an asset placed on a track. `duration` is timeline time; at
/// [`speed`](Clip::speed) the clip plays `duration * speed` of source, so the
/// source span is `source_in .. source_in + duration * speed` (just
/// `source_in + duration` at normal speed).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    pub id: ClipId,
    pub track: TrackId,
    pub asset: AssetId,
    /// Audio stream within the asset; `None` for video/overlay clips.
    pub stream_index: Option<u32>,
    pub source_in: Ns,
    pub duration: Ns,
    pub timeline_start: Ns,
    /// Linear gain (1.0 = unity).
    pub gain: f64,
    pub fade_in: Ns,
    pub fade_out: Ns,
    /// Clips with the same group move, split and delete together.
    pub link_group: Option<LinkId>,
    pub label: Option<String>,
    /// Media (default) or a generated title. Added in schema 3.
    #[serde(default)]
    pub content: ClipContent,
    /// Constant playback speed; 1/1 normally.
    /// The clip plays `duration * speed` of source from `source_in`. Always
    /// map between the two clocks with [`Clip::source_to_timeline`] and
    /// [`Clip::timeline_to_source`].
    #[serde(default, skip_serializing_if = "Speed::is_normal")]
    pub speed: Speed,
    /// Whether a sped-up clip keeps its audio (pitch-corrected) or is
    /// silent. Meaningful for audio clips only.
    #[serde(default, skip_serializing_if = "SpeedAudio::is_default")]
    pub speed_audio: SpeedAudio,
    /// J/L cut offsets of a linked audio clip. Zero for nearly
    /// every clip. See [`AudioOffsets`].
    #[serde(default, skip_serializing_if = "AudioOffsets::is_zero")]
    pub jl: AudioOffsets,
}

/// How far a linked audio clip's real edges lie from the group's shared
/// range, which is what its video partner covers.
///
/// The clip's own `timeline_start`, `duration` and `source_in` are always the
/// real range: that is what plays, so preview, render, overlap checks and
/// handles need no special case. A link group's members agree on the core
/// range `timeline_start + lead .. end - tail`, not on the real one.
///
/// Both values are in timeline time and may be negative: a positive `lead`
/// starts the audio before the group (a J cut), a positive `tail` ends it
/// after the group (an L cut); a negative one is the audio being shorter,
/// which is what the neighbouring audio gets when a cut is covered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioOffsets {
    #[serde(default)]
    pub lead: Ns,
    #[serde(default)]
    pub tail: Ns,
}

impl AudioOffsets {
    pub fn is_zero(&self) -> bool {
        self.lead == Ns::ZERO && self.tail == Ns::ZERO
    }
}

/// What a sped-up audio clip does with its sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeedAudio {
    /// Silent when the clip's speed is above 2x, audible (pitch-corrected)
    /// up to 2x; the default.
    #[default]
    Auto,
    /// Pitch-corrected (GStreamer `pitch`, tempo 0.1 to 10: above
    /// [`SpeedAudio::MAX_KEPT`] the clip is silent anyway).
    Keep,
    /// Always silent when the speed is not 1x.
    Mute,
}

impl SpeedAudio {
    /// The fastest speed whose audio can be kept: the pitch-correcting
    /// element stops at 10x.
    pub const MAX_KEPT: Speed = Speed { num: 10, den: 1 };

    pub fn is_default(&self) -> bool {
        *self == SpeedAudio::Auto
    }

    /// True if audio at `speed` is silent.
    pub fn muted_at(self, speed: Speed) -> bool {
        if speed.is_normal() {
            return false;
        }
        match self {
            SpeedAudio::Auto => i128::from(speed.num) > 2 * i128::from(speed.den),
            SpeedAudio::Keep => {
                i128::from(speed.num) > i128::from(Self::MAX_KEPT.num) * i128::from(speed.den)
            }
            SpeedAudio::Mute => true,
        }
    }
}

/// A linear gain as dB with two decimals ("-6.02 dB"); zero is "-inf dB".
pub fn format_gain(gain: f64) -> String {
    if gain <= 0.0 {
        "-inf dB".to_string()
    } else {
        format!("{:.2} dB", 20.0 * gain.log10() + 0.0)
    }
}

impl Clip {
    /// Generated content without an asset: a title or an image overlay.
    pub fn is_title(&self) -> bool {
        self.content.is_title()
    }

    pub fn is_image(&self) -> bool {
        self.content.is_image()
    }

    pub fn timeline_end(&self) -> Ns {
        self.timeline_start + self.duration
    }

    /// Where the clip's link group starts: the start, plus a J cut's lead.
    pub fn core_start(&self) -> Ns {
        self.timeline_start + self.jl.lead
    }

    /// Where the clip's link group ends: the end, less an L cut's tail.
    pub fn core_end(&self) -> Ns {
        self.timeline_end() - self.jl.tail
    }

    /// The length of the link group's shared range.
    pub fn core_duration(&self) -> Ns {
        self.duration - self.jl.lead - self.jl.tail
    }

    /// The timeline end computed in frames:
    /// `frame_to_ns(frame(start) + frames(duration))`. Frame-to-ns rounding is
    /// not additive, so `start + duration` can sit 1 ns off the grid; this is
    /// the end the next clip is placed at. A clip that is genuinely off-grid
    /// (the frame end differs from the raw end by more than rounding noise)
    /// keeps its raw end.
    pub fn timeline_end_on(&self, fps: FrameRate) -> Ns {
        let raw = self.timeline_end();
        let frames =
            fps.ns_to_frame_round(self.timeline_start) + fps.ns_to_frame_round(self.duration);
        let grid = fps.frame_to_ns(frames);
        if (grid - raw).0.abs() <= 1 { grid } else { raw }
    }

    /// [`timeline_range`](Self::timeline_range) with the frame-computed end.
    pub fn timeline_range_on(&self, fps: FrameRate) -> Range {
        Range::new(self.timeline_start, self.timeline_end_on(fps))
    }

    pub fn timeline_range(&self) -> Range {
        Range::new(self.timeline_start, self.timeline_end())
    }

    /// How much source this clip plays: `duration * speed`.
    pub fn source_len(&self) -> Ns {
        self.speed.to_source(self.duration)
    }

    /// The source time at the end of the clip.
    pub fn source_end(&self) -> Ns {
        self.source_in + self.source_len()
    }

    /// Where source time `src` plays on the timeline. Not clamped to the
    /// clip. The one place (with [`timeline_to_source`](Self::timeline_to_source))
    /// that turns a source position into a timeline one.
    pub fn source_to_timeline(&self, src: Ns) -> Ns {
        self.timeline_start + self.speed.to_timeline(src - self.source_in)
    }

    /// The source time shown at timeline time `t`. Not clamped to the clip.
    pub fn timeline_to_source(&self, t: Ns) -> Ns {
        self.source_in + self.speed.to_source(t - self.timeline_start)
    }

    /// [`source_to_timeline`](Self::source_to_timeline) snapped to the frame
    /// grid.
    pub fn source_to_timeline_on(&self, src: Ns, fps: FrameRate) -> Ns {
        fps.snap(self.source_to_timeline(src))
    }

    /// The part of the timeline that shows source range `r` (not clamped).
    pub fn source_span_to_timeline(&self, r: Range) -> Range {
        Range::new(
            self.source_to_timeline(r.start),
            self.source_to_timeline(r.end),
        )
    }

    /// The part of the asset this clip plays.
    pub fn source_range(&self) -> SourceRange {
        SourceRange {
            asset: self.asset,
            range: Range::new(self.source_in, self.source_end()),
        }
    }
}

/// A span of an asset's own time (decision Q10): suggestions, transcript
/// lines and game events are anchored here, not on the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceRange {
    pub asset: AssetId,
    pub range: Range,
}

/// A timeline-anchored marker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub id: MarkerId,
    pub at: Ns,
    pub name: String,
    pub kind: MarkerKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SuggestedCut {
    pub id: CutId,
    pub source: SourceRange,
    pub reason: String,
    pub confidence: f32,
    pub author: Author,
    pub status: CutStatus,
}

/// What a detector proposes (`ProposeCuts`); the id, author and `Pending`
/// status are added when it becomes a [`SuggestedCut`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewSuggestedCut {
    pub source: SourceRange,
    pub reason: String,
    /// 0.0 to 1.0.
    pub confidence: f32,
}

/// A game log attached to one or more assets (decision Q16).
///
/// Log timestamps are local wall-clock time. An asset's recording start (also
/// local wall-clock, estimated from its file name, container creation time or
/// file mtime) anchors it, so an event at log time `t` sits at
/// `t + offset - start` in the asset's own time. `offset` is therefore a clock
/// skew correction between the game clock and the recording clock: zero when
/// they agree, adjusted by the user when the events land early or late. One
/// offset serves every asset in `applies_to`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogAttachment {
    pub id: LogId,
    pub path: PathBuf,
    /// Which parser reads it (`LogParser::id`), e.g. `eq`.
    pub parser_id: String,
    pub character: Option<String>,
    /// Recording time = log time + `offset_ns` (see above). May be negative.
    pub offset_ns: Ns,
    /// Sorted, no duplicates.
    pub applies_to: Vec<AssetId>,
}

/// The whole editable project; the JSON file is its serialization.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub schema_version: u32,
    /// Bumped by the executor on every applied command, including undo/redo (Q12).
    pub revision: u64,
    pub settings: ProjectSettings,
    /// Sorted by id.
    pub assets: Vec<Asset>,
    /// Ordered top to bottom (the user's order, not sorted).
    pub tracks: Vec<Track>,
    /// Sorted by (track id, timeline_start, id).
    pub clips: Vec<Clip>,
    /// Sorted by (at, id).
    pub markers: Vec<Marker>,
    /// Sorted by id.
    pub suggested_cuts: Vec<SuggestedCut>,
    /// Attached game logs, sorted by id. Added in schema 2.
    #[serde(default)]
    pub logs: Vec<LogAttachment>,
    /// Transitions at cuts, sorted by id. Added in schema 7.
    #[serde(default)]
    pub transitions: Vec<Transition>,
    /// Shorts cut from the timeline, sorted by id. Added in schema 8.
    #[serde(default)]
    pub shorts: Vec<Short>,
    /// Effects on clips and tracks (schema 9). The order is the
    /// order they are applied in, per owner; not sorted by id.
    #[serde(default)]
    pub effects: Vec<Effect>,
    /// The mic's speech per recording, in source time: derived analysis that
    /// `Duck` effects read (see `ducking`). Sorted by (asset,
    /// stream).
    #[serde(default)]
    pub speech: Vec<crate::ducking::SpeechSpans>,
    /// The game's voice-over per recording (spans of the Game stream where
    /// the game speaks and the mic is quiet), in source time: derived
    /// analysis that `Boost` effects read (see `ducking`). Sorted by (asset,
    /// stream).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voice_over: Vec<crate::ducking::SpeechSpans>,
    /// Which clips are the series intro and outro.
    #[serde(default)]
    pub bookends: Bookends,
    pub metadata: VideoMetadata,
    /// High-water mark of the shared id counter. Never decreases, so an id is
    /// never reused and a redo restores the very same ids.
    pub next_id: u64,
}

impl Project {
    /// A new project with the default tracks:
    /// V1 Gameplay, O1 Overlay, A1 Mic, A2 Game.
    pub fn new(settings: ProjectSettings) -> Project {
        let mut p = Project {
            schema_version: CURRENT_SCHEMA_VERSION,
            revision: 0,
            settings,
            assets: Vec::new(),
            tracks: Vec::new(),
            clips: Vec::new(),
            markers: Vec::new(),
            suggested_cuts: Vec::new(),
            logs: Vec::new(),
            transitions: Vec::new(),
            shorts: Vec::new(),
            effects: Vec::new(),
            speech: Vec::new(),
            voice_over: Vec::new(),
            bookends: Bookends::default(),
            metadata: VideoMetadata::default(),
            next_id: 1,
        };
        for (kind, name, role) in [
            (TrackKind::Video, "V1 Gameplay", None),
            (TrackKind::Overlay, "O1 Overlay", None),
            (TrackKind::Audio, "A1 Mic", Some(AudioRole::Mic)),
            (TrackKind::Audio, "A2 Game", Some(AudioRole::Game)),
        ] {
            let id = TrackId(p.alloc_id());
            p.tracks.push(Track {
                id,
                kind,
                name: name.to_string(),
                role,
                muted: false,
                solo: false,
                gain: 1.0,
            });
        }
        p
    }

    /// Takes the next unused id number. Commands that create things call this;
    /// `next_id` only ever grows.
    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Marks `id` as used, so [`alloc_id`](Self::alloc_id) never hands it
    /// out: for commands that (re)insert things with ids they already carry
    /// (undo of a delete, redo of a create, imports).
    pub fn reserve_id(&mut self, id: u64) {
        self.next_id = self.next_id.max(id.saturating_add(1));
    }

    pub fn asset(&self, id: AssetId) -> Option<&Asset> {
        self.assets.iter().find(|a| a.id == id)
    }

    pub fn track(&self, id: TrackId) -> Option<&Track> {
        self.tracks.iter().find(|t| t.id == id)
    }

    pub fn clip(&self, id: ClipId) -> Option<&Clip> {
        self.clips.iter().find(|c| c.id == id)
    }

    pub fn transition(&self, id: TransitionId) -> Option<&Transition> {
        self.transitions.iter().find(|t| t.id == id)
    }

    pub fn short(&self, id: ShortId) -> Option<&Short> {
        self.shorts.iter().find(|s| s.id == id)
    }

    pub fn effect(&self, id: EffectId) -> Option<&Effect> {
        self.effects.iter().find(|e| e.id == id)
    }

    /// The effects of one owner, in the order they are applied.
    pub fn effects_of(&self, owner: EffectOwner) -> Vec<&Effect> {
        self.effects.iter().filter(|e| e.owner == owner).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> ProjectSettings {
        ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080)
    }

    #[test]
    fn id_display_and_parse() {
        assert_eq!(ClipId(42).to_string(), "c42");
        assert_eq!(TrackId(3).to_string(), "t3");
        assert_eq!(AssetId(1).to_string(), "a1");
        assert_eq!(MarkerId(7).to_string(), "m7");
        assert_eq!(CutId(9).to_string(), "s9");
        assert_eq!(LinkId(2).to_string(), "l2");
        assert_eq!("c42".parse(), Ok(ClipId(42)));
        assert_eq!("42".parse(), Ok(ClipId(42)));
        assert_eq!("l2".parse(), Ok(LinkId(2)));
    }

    #[test]
    fn id_parse_rejects_garbage() {
        for bad in [
            "",
            "c",
            "t42",
            "c-1",
            "c+1",
            "c4x",
            " 42",
            "c18446744073709551616",
        ] {
            assert!(bad.parse::<ClipId>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn new_project_has_default_tracks() {
        let p = Project::new(settings());
        let names: Vec<_> = p.tracks.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["V1 Gameplay", "O1 Overlay", "A1 Mic", "A2 Game"]);
        assert_eq!(p.tracks[2].role, Some(AudioRole::Mic));
        assert_eq!(p.next_id, 5);
        assert_eq!(p.revision, 0);
    }

    #[test]
    fn reserve_id_only_moves_next_id_forward() {
        let mut p = Project::new(settings());
        p.reserve_id(2);
        assert_eq!(p.next_id, 5);
        p.reserve_id(9);
        assert_eq!(p.next_id, 10);
        assert_eq!(p.alloc_id(), 10);
        p.reserve_id(u64::MAX);
        assert_eq!(p.next_id, u64::MAX);
    }

    #[test]
    fn alloc_id_is_monotonic() {
        let mut p = Project::new(settings());
        assert_eq!(p.alloc_id(), 5);
        assert_eq!(p.alloc_id(), 6);
    }

    /// A project that uses every type.
    fn full_project() -> Project {
        let mut p = Project::new(settings());
        p.revision = 12;
        p.assets.push(Asset {
            id: AssetId(5),
            path: PathBuf::from("/media/a.mkv"),
            cache_key: "k".into(),
            duration: Ns(10_000_000_000),
            video: Some(VideoStreamInfo {
                width: 2560,
                height: 1440,
                fps: FrameRate::new(60000, 1001),
                codec: "hevc".into(),
            }),
            audio: vec![AudioStreamInfo {
                index: 0,
                title: Some("Mic".into()),
                channels: 2,
                sample_rate: 48000,
                role: AudioRole::Mic,
            }],
            recorded_at: Some("2026-10-21T20:00:00-05:00".into()),
            content_key: Some("ck".into()),
            size: Some(1234),
            recorded_start: Some(RecordedStart {
                local_secs: 1_700_000_000,
                source: RecordedSource::ObsFilename,
            }),
        });
        p.clips.push(Clip {
            id: ClipId(6),
            track: TrackId(3),
            asset: AssetId(5),
            stream_index: Some(0),
            source_in: Ns(1),
            duration: Ns(2),
            timeline_start: Ns(3),
            gain: 0.5,
            fade_in: Ns(1),
            fade_out: Ns(1),
            link_group: Some(LinkId(7)),
            label: Some("intro".into()),
            content: ClipContent::Media,
            speed: Default::default(),
            speed_audio: Default::default(),
            jl: Default::default(),
        });
        p.clips.push(Clip {
            id: ClipId(11),
            track: TrackId(2),
            asset: AssetId::NONE,
            stream_index: None,
            source_in: Ns(0),
            duration: Ns(2),
            timeline_start: Ns(10),
            gain: 1.0,
            fade_in: Ns(0),
            fade_out: Ns(0),
            link_group: None,
            label: None,
            content: ClipContent::Title {
                text: "Hello".into(),
                style: TitleStyle {
                    preset: TitlePreset::Center,
                    size: 80,
                    place: None,
                },
            },
            speed: Default::default(),
            speed_audio: Default::default(),
            jl: Default::default(),
        });
        p.transitions.push(Transition {
            id: TransitionId(12),
            track: TrackId(1),
            left: ClipId(6),
            right: ClipId(11),
            kind: TransitionKind::DipToBlack,
            duration: Ns(4),
        });
        p.shorts.push(Short {
            id: ShortId(13),
            name: "Boss kill".into(),
            range: Range::new(Ns(10), Ns(50)),
            crop: vec![CropKey { at: Ns(5), x: 0.25 }],
            captions: Some(CaptionStyle::default()),
            hide_titles: true,
            created_by: Author::Agent,
        });
        p.markers.push(Marker {
            id: MarkerId(8),
            at: Ns(100),
            name: "Boss".into(),
            kind: MarkerKind::Chapter,
        });
        p.suggested_cuts.push(SuggestedCut {
            id: CutId(9),
            source: SourceRange {
                asset: AssetId(5),
                range: Range::new(Ns(10), Ns(20)),
            },
            reason: "silence".into(),
            confidence: 0.75,
            author: Author::Agent,
            status: CutStatus::Pending,
        });
        p.logs.push(LogAttachment {
            id: LogId(10),
            path: PathBuf::from("/logs/eqlog_Bob_server.txt"),
            parser_id: "eq".into(),
            character: Some("Bob".into()),
            offset_ns: Ns(-2_000_000_000),
            applies_to: vec![AssetId(5)],
        });
        p.metadata = VideoMetadata {
            title: "T".into(),
            description: "D".into(),
            tags: vec!["eq".into()],
            series: Some("testchars_journey".into()),
            episode: Some(3),
            subtitle: Some("The Hunt".into()),
            release_date: Some("2026-11-01 18:00".into()),
            summary: Some("We hunt.".into()),
            title_options: vec!["Ogre".into()],
            series_logo: Some(2),
            guide_url: Some("https://example.com/guide".into()),
            youtube_channel: Some("second".into()),
        };
        p.next_id = 14;
        p
    }

    #[test]
    fn asset_without_size_loads_and_saves_with_it_unset() {
        let mut v = serde_json::to_value(full_project()).unwrap();
        let a = &mut v["assets"][0];
        assert_eq!(a["size"], 1234);
        a.as_object_mut().unwrap().remove("size");
        let p: Project = serde_json::from_value(v).unwrap();
        assert_eq!(p.assets[0].size, None);
        let back = serde_json::to_value(&p).unwrap();
        assert!(back["assets"][0]["size"].is_null());
    }

    #[test]
    fn serde_round_trip_every_type() {
        let p = full_project();
        let json = serde_json::to_string_pretty(&p).unwrap();
        assert_eq!(serde_json::from_str::<Project>(&json).unwrap(), p);
        // Enums are lowercase strings, fields snake_case.
        assert!(json.contains("\"kind\": \"chapter\""));
        assert!(json.contains("\"status\": \"pending\""));
        assert!(json.contains("\"author\": \"agent\""));
        assert!(json.contains("\"role\": \"mic\""));
        assert!(json.contains("\"link_group\": 7"));
        assert!(json.contains("\"kind\": \"dip_to_black\""));
        assert!(json.contains("\"shorts\""));
        assert!(json.contains("\"max_lines\": 2"));
    }

    #[test]
    fn new_project_json_snapshot() {
        let json = serde_json::to_string_pretty(&Project::new(settings())).unwrap();
        assert_eq!(json, include_str!("../tests/new_project.json").trim_end());
    }

    #[cfg(test)]
    mod id_error_tests {
        use super::*;

        #[test]
        fn overflow_is_reported_as_too_large() {
            let e = "t99999999999999999999".parse::<TrackId>().unwrap_err();
            assert!(e.to_string().contains("too large"), "{e}");
            let e = "tx".parse::<TrackId>().unwrap_err();
            assert!(e.to_string().contains("expected 't<number>'"), "{e}");
        }
    }
}
