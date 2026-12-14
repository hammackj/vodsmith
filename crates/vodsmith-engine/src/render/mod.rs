//! Final render and remux, ported from the engine spike (decision 0003).
//!
//! Two steps, both on a thread of their own, independent of the preview
//! player:
//!
//! 1. A GES pipeline in `RENDER` mode builds the timeline from the originals
//!    (video) and the proxy WAVs (audio) and writes **H.264 or HEVC plus raw
//!    PCM S24LE into a `.mov`**. The encoder is selected by name through the
//!    encoding profile's `preset_name`: NVENC when the plugin and a GPU are
//!    there, otherwise x264/x265 (see [`EncoderPolicy`]). A constant-quality
//!    H.264 render ([`VideoCodec::H264Crf`]) always uses x264.
//! 2. `ffmpeg -c:v copy -c:a aac -movflags +faststart` turns that into the
//!    final MP4. GStreamer's AAC encoders and `qtmux` do not write the AAC
//!    priming edit list, which leaves audio 18 to 43 ms late (decision 0003,
//!    bug 3); ffmpeg does. Loudness normalisation hooks in here: pass 1
//!    measures the PCM with `ebur128`, pass 2 adds `-af volume=<gain>dB` to
//!    the AAC step, followed by an `alimiter` only when the gain would push
//!    the true peak over [`MAX_TRUE_PEAK_DB`]. The output is measured again.
//!
//! The project is first turned into an export snapshot ([`export_project`]):
//! clips on muted video/overlay tracks are dropped (a muted video track must
//! not appear in the render) and an optional range is cropped out.
//!
//! Decision 0003 workarounds kept: the track caps pin `format=I420` (bug 2,
//! in `timeline::build_sized`), the preview sinks are `fakesink`s that accept
//! anything, and the output has exactly the timeline's frame count (bug 5,
//! fixed in the remux step).
//!
//! The steps live in `encode` (step 1), `remux` (step 2) and `loudness`
//! (the measuring passes and the gain plan).
//!
//! # Threads
//!
//! Building the timeline loads assets with `UriClipAsset::request_sync`,
//! which needs the global default `MainContext` and must not run under a
//! pushed thread-default context (crate docs). The render thread therefore
//! uses the default context like the player does, and never pushes its own.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::Instant;

use ges::prelude::*;
use vodsmith_core::effect::{EffectOwner, EffectParams};
use vodsmith_core::model::Project;
use vodsmith_core::model::TrackKind;
use vodsmith_core::time::{Ns, Range};

use crate::error::{EngineError, Result};
use crate::reframe::{Reframe, SHORT_SIZE};
use crate::timeline::{MediaResolver, MediaStream};

mod encode;
mod loudness;
mod remux;

use encode::encode;
pub use loudness::parse_ebur128_summary;
use remux::remux;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    H264 {
        bitrate_kbps: u32,
    },
    Hevc {
        bitrate_kbps: u32,
    },
    /// H.264 at a constant quality instead of a bitrate: x264's CRF
    /// (`pass=qual`, 0 best .. 50) at the `medium` speed preset. NVENC has no
    /// equivalent, so this is CPU only. A common Kdenlive YouTube export
    /// (x264 medium, CRF 15) measured as good as twice the bits at a faster
    /// preset on 4K60 gameplay footage, and 4K60 renders are decode-bound, so
    /// `medium` costs little.
    H264Crf {
        crf: u8,
    },
    /// HEVC on NVENC at a constant quality: VBR with a CQ target (0 best ..
    /// 51), capped at `max_kbps`, with NVENC's best settings (P7, the
    /// high-quality tune, full two-pass, spatial and temporal AQ,
    /// look-ahead, B-frames). The GPU's counterpart of [`H264Crf`](Self::H264Crf):
    /// several times faster, NVENC only.
    HevcCq {
        cq: u8,
        max_kbps: u32,
    },
}

/// Highest CQ nvh265enc's `const-quality` accepts.
pub const MAX_CQ: u8 = 51;

/// Highest CRF x264enc's `quantizer` accepts.
pub const MAX_CRF: u8 = 50;

impl VideoCodec {
    /// GStreamer factory name of the NVENC encoder.
    pub fn encoder(self) -> &'static str {
        match self {
            VideoCodec::H264 { .. } => "nvh264enc",
            VideoCodec::Hevc { .. } | VideoCodec::HevcCq { .. } => "nvh265enc",
            VideoCodec::H264Crf { .. } => "x264enc",
        }
    }

    /// GStreamer factory name of the CPU encoder.
    pub fn software_encoder(self) -> &'static str {
        match self {
            VideoCodec::H264 { .. } | VideoCodec::H264Crf { .. } => "x264enc",
            VideoCodec::Hevc { .. } | VideoCodec::HevcCq { .. } => "x265enc",
        }
    }

    /// The encoder to use under `policy`, or why there is none.
    pub fn pick_encoder(self, policy: EncoderPolicy) -> Result<&'static str> {
        let have = |n: &str| gst::ElementFactory::find(n).is_some();
        if let VideoCodec::H264Crf { .. } = self {
            return match policy {
                EncoderPolicy::NvencOnly => Err(EngineError::Render(
                    "a constant-quality (CRF) render needs x264; NVENC cannot do it".into(),
                )),
                _ if have("x264enc") => Ok("x264enc"),
                _ => Err(EngineError::Render(
                    "a constant-quality (CRF) render needs x264enc (gst-plugins-ugly)".into(),
                )),
            };
        }
        if let VideoCodec::HevcCq { .. } = self {
            return match policy {
                EncoderPolicy::SoftwareOnly => Err(EngineError::Render(
                    "a constant-quality HEVC render runs on NVENC only".into(),
                )),
                _ if have("nvh265enc") => Ok("nvh265enc"),
                _ => Err(EngineError::Render(
                    "a constant-quality HEVC render needs NVENC (nvh265enc: gst-plugins-bad's \
                     nvcodec and the NVIDIA driver); use the CRF preset on the CPU instead"
                        .into(),
                )),
            };
        }
        let (hw, sw) = (self.encoder(), self.software_encoder());
        match policy {
            EncoderPolicy::Auto if have(hw) => Ok(hw),
            EncoderPolicy::Auto if have(sw) => {
                tracing::warn!(
                    nvenc = hw,
                    fallback = sw,
                    "NVENC missing, using the CPU encoder"
                );
                Ok(sw)
            }
            EncoderPolicy::NvencOnly if have(hw) => Ok(hw),
            EncoderPolicy::SoftwareOnly if have(sw) => Ok(sw),
            _ => Err(EngineError::Render(format!(
                "no usable video encoder (policy {policy:?}; wanted `{hw}`, or `{sw}` as the CPU \
                 fallback; NVENC needs gst-plugins-bad's nvcodec plugin and the NVIDIA driver, \
                 x264/x265 need gst-plugins-ugly/-bad)"
            ))),
        }
    }
}

/// Which encoder family a render may use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EncoderPolicy {
    /// NVENC if present, else x264/x265.
    #[default]
    Auto,
    /// NVENC or an error.
    NvencOnly,
    /// x264/x265 only (no GPU needed; slower).
    SoftwareOnly,
}

/// Loudness normalisation target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loudness {
    /// Integrated loudness to reach, in LUFS.
    pub target_lufs: f64,
}

impl Loudness {
    /// YouTube's reference level.
    pub const YOUTUBE: Loudness = Loudness { target_lufs: -14.0 };
}

/// The true peak must stay at or below this after the gain (dBTP).
pub const MAX_TRUE_PEAK_DB: f64 = -1.0;

/// The master gain never exceeds this (dB): near-silent material must not be
/// boosted into noise. When it applies the output stays below the target.
pub const MAX_LOUDNESS_GAIN_DB: f64 = 20.0;

/// What the loudness pass found and did.
#[derive(Clone, Debug, PartialEq)]
pub struct LoudnessReport {
    pub target_lufs: f64,
    /// Integrated loudness of the mix before the gain.
    pub measured_lufs: f64,
    /// True peak of the mix before the gain, dBTP.
    pub measured_true_peak_db: f64,
    /// The master gain applied (before the limiter).
    pub gain_db: f64,
    /// The gain needed was above [`MAX_LOUDNESS_GAIN_DB`] and was capped, so
    /// the output is quieter than the target.
    pub gain_capped: bool,
    /// The gain alone would exceed [`MAX_TRUE_PEAK_DB`], so a true-peak
    /// limiter (`alimiter`) follows it in the AAC step.
    pub limiter_used: bool,
    /// Loudness expected after the gain (the target; the limiter costs a
    /// little, see `output_lufs`).
    pub expected_lufs: f64,
    /// Measured on the final file (AAC), when the measurement worked.
    pub output_lufs: Option<f64>,
    /// True peak of the final file, dBTP.
    pub output_true_peak_db: Option<f64>,
}

/// What [`render`] produces and how: output file, size, codecs, range,
/// loudness target and the files it must not overwrite.
#[derive(Clone, Debug)]
pub struct RenderSettings {
    /// Final file, an MP4. Written atomically (temp file, then rename).
    pub out: PathBuf,
    /// Output width; the timeline is scaled to it.
    pub width: u32,
    /// Output height.
    pub height: u32,
    /// Video codec and rate control.
    pub video: VideoCodec,
    /// AAC bitrate of the final file.
    pub audio_bitrate_kbps: u32,
    /// The `ffmpeg` binary for the AAC step (and loudness passes). [`render`]
    /// checks that it runs before starting.
    pub ffmpeg: PathBuf,
    /// Hardware or software encoder choice.
    pub encoder_policy: EncoderPolicy,
    /// Render only this part of the timeline (project time, rounded to
    /// frames); `None` = all of it. The output starts at its first frame.
    pub range: Option<Range>,
    /// One master gain so the mix hits the target; `None` = leave as is.
    pub loudness: Option<Loudness>,
    /// Make a vertical short: the timeline is cropped to 9:16 with
    /// the keyed window and scaled to [`crate::reframe::SHORT_SIZE`], with
    /// optional burned-in captions (see [`crate::reframe`]). The output has
    /// that size and `width` x `height` are ignored.
    pub reframe: Option<Reframe>,
    /// Files and folders the output (and its temp files) must not be or be
    /// inside, besides the project's recordings: the project file and its
    /// `.vodsmith` folder. See [`check_output`].
    pub protect: Vec<PathBuf>,
}

impl RenderSettings {
    /// H.264 at `bitrate_kbps`, AAC 256 kbit/s, `ffmpeg` from `PATH`.
    pub fn h264(out: PathBuf, width: u32, height: u32, bitrate_kbps: u32) -> RenderSettings {
        RenderSettings {
            out,
            width,
            height,
            video: VideoCodec::H264 { bitrate_kbps },
            audio_bitrate_kbps: 256,
            ffmpeg: PathBuf::from("ffmpeg"),
            encoder_policy: EncoderPolicy::Auto,
            range: None,
            loudness: None,
            reframe: None,
            protect: Vec::new(),
        }
    }
}

/// The step a render is in. Stored in an atomic as its `u8` value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RenderStage {
    /// Building the timeline and loading assets.
    Preparing = 0,
    /// Waiting for a free NVENC session (see `vodsmith_core::gpu`).
    WaitingForGpu = 4,
    /// The GES pipeline is encoding.
    Encoding = 1,
    /// ffmpeg is writing the final MP4.
    Remuxing = 2,
    /// The output is in place.
    Done = 3,
}

impl RenderStage {
    fn from_u8(v: u8) -> RenderStage {
        [
            RenderStage::Preparing,
            RenderStage::WaitingForGpu,
            RenderStage::Encoding,
            RenderStage::Remuxing,
        ]
        .into_iter()
        .find(|s| *s as u8 == v)
        .unwrap_or(RenderStage::Done)
    }
}

impl Shared {
    fn set_stage(&self, stage: RenderStage) {
        self.stage.store(stage as u8, Ordering::Relaxed);
    }
}

/// Where a render is. During `Encoding` and `Remuxing` the position runs from
/// zero to `duration` each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderProgress {
    /// The current step.
    pub stage: RenderStage,
    /// How far the current step is, in output time.
    pub position: Ns,
    /// The length of the output.
    pub duration: Ns,
}

impl RenderProgress {
    /// 0.0 to 1.0 over both steps (encoding counts for 90%, the remux for 10%).
    pub fn fraction(&self) -> f64 {
        let part = if self.duration.0 > 0 {
            (self.position.0 as f64 / self.duration.0 as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        match self.stage {
            RenderStage::Preparing | RenderStage::WaitingForGpu => 0.0,
            RenderStage::Encoding => 0.9 * part,
            RenderStage::Remuxing => 0.9 + 0.1 * part,
            RenderStage::Done => 1.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RenderResult {
    pub output: PathBuf,
    /// The video encoder element that actually ran (e.g. `nvh264enc`).
    pub encoder: String,
    pub width: u32,
    pub height: u32,
    pub duration: Ns,
    /// Frames in the output.
    pub total_frames: i64,
    /// Time in the GES pipeline (timeline build included).
    pub ges_seconds: f64,
    /// Time in ffmpeg.
    pub remux_seconds: f64,
    /// Both steps.
    pub wall_seconds: f64,
    /// Media seconds per wall second.
    pub realtime_factor: f64,
    /// Set when normalisation was asked for.
    pub loudness: Option<LoudnessReport>,
    /// Why normalisation did nothing, when it was asked for but not applied.
    pub loudness_note: Option<String>,
}

struct Shared {
    stage: AtomicU8,
    position: AtomicI64,
    duration: i64,
    cancel: AtomicBool,
}

/// A running render. Dropping it cancels the render and waits for the thread.
pub struct RenderJob {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<Result<RenderResult>>>,
}

impl RenderJob {
    /// The current stage and position; cheap, reads two atomics.
    pub fn progress(&self) -> RenderProgress {
        RenderProgress {
            stage: RenderStage::from_u8(self.shared.stage.load(Ordering::Relaxed)),
            position: Ns(self.shared.position.load(Ordering::Relaxed)),
            duration: Ns(self.shared.duration),
        }
    }

    /// Asks the render to stop; `wait` then returns [`EngineError::Cancelled`]
    /// and the partial files are removed.
    pub fn cancel(&self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
    }

    /// Whether the render thread has ended (successfully or not), so
    /// [`wait`](Self::wait) will not block.
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Blocks until the render is over.
    pub fn wait(mut self) -> Result<RenderResult> {
        match self.thread.take().expect("joined once").join() {
            Ok(r) => r,
            Err(_) => Err(EngineError::Render("the render thread panicked".into())),
        }
    }
}

impl Drop for RenderJob {
    fn drop(&mut self) {
        if let Some(t) = self.thread.take() {
            self.shared.cancel.store(true, Ordering::Relaxed);
            let _ = t.join();
        }
    }
}

/// Starts rendering `project`. Video comes from the originals and audio from
/// the proxy WAVs, as `resolver` says (the app builds it; see
/// `vodsmith-app`'s `render` command). Never from video proxies: a resolver
/// that hands one out is rejected (`NoMedia`).
///
/// Fails at once if the output is not allowed, `settings.ffmpeg` cannot run
/// (the final step needs it, so this is checked before encoding anything),
/// no encoder is available, the range is bad or the timeline (after dropping
/// muted video tracks and cropping) is empty; every other problem (missing
/// media, a pipeline error, ffmpeg failing) comes out of [`RenderJob::wait`].
pub fn render(
    project: Arc<Project>,
    resolver: MediaResolver,
    settings: RenderSettings,
) -> Result<RenderJob> {
    check_output(&project, &settings)?;
    check_ffmpeg(&settings.ffmpeg)?;
    crate::init()?;
    let encoder = settings.video.pick_encoder(settings.encoder_policy)?;
    let project = Arc::new(export_project(&project, settings.range)?);
    let duration = project.timeline_duration();
    if duration <= Ns::ZERO {
        return Err(EngineError::Invalid("the timeline is empty".into()));
    }
    if settings.width == 0 || settings.height == 0 {
        return Err(EngineError::Invalid("render size".into()));
    }
    let resolver = originals_only(resolver);
    let shared = Arc::new(Shared {
        stage: AtomicU8::new(RenderStage::Preparing as u8),
        position: AtomicI64::new(0),
        duration: duration.0,
        cancel: AtomicBool::new(false),
    });
    let thread_shared = shared.clone();
    let thread = std::thread::Builder::new()
        .name("render".into())
        .spawn(move || run(&project, resolver, &settings, encoder, &thread_shared))
        .map_err(|e| EngineError::Render(format!("spawning the render thread: {e}")))?;
    Ok(RenderJob {
        shared,
        thread: Some(thread),
    })
}

/// Checks that `ffmpeg -version` runs and succeeds, so a render does not
/// encode for an hour and then fail at the ffmpeg step. The error says how to
/// install it.
pub fn check_ffmpeg(ffmpeg: &Path) -> Result<()> {
    const HINT: &str = "VODsmith needs ffmpeg to finish a render. Install it \
         (Arch: `sudo pacman -S ffmpeg`, Debian/Ubuntu: `sudo apt install ffmpeg`, \
         Fedora: `sudo dnf install ffmpeg`) and make sure it is on PATH";
    let status = Command::new(ffmpeg)
        .args(["-hide_banner", "-version"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(st) if st.success() => Ok(()),
        Ok(st) => Err(EngineError::Render(format!(
            "`{} -version` failed ({st}). {HINT}.",
            ffmpeg.display()
        ))),
        Err(e) => Err(EngineError::Render(format!(
            "cannot run `{}`: {e}. {HINT}.",
            ffmpeg.display()
        ))),
    }
}

/// Wraps `inner` so that video can only come from an original recording: a
/// path in the proxy layout (`<cache_key>/video.mp4` or the legacy `video.mov`) is refused.
fn originals_only(inner: MediaResolver) -> MediaResolver {
    Arc::new(move |asset, stream| {
        let uri = inner(asset, stream)?;
        if stream == MediaStream::Video
            && vodsmith_core::io::is_video_proxy_path(&uri, &asset.cache_key)
        {
            tracing::error!(%uri, "a render must use the original, not the proxy");
            return None;
        }
        Some(uri)
    })
}

/// The snapshot a render works from: clips on muted video and overlay tracks
/// are dropped (a muted video track does not appear in the render), then
/// `range` (rounded to frames, clamped to the timeline) is cropped out and
/// moved to time zero. Audio mute/solo/gain is applied later by the timeline
/// builder, as in the preview.
///
/// A clip cut at the start loses its fade-in, one cut at the end its
/// fade-out. The result is a copy for rendering only, never saved.
pub fn export_project(project: &Project, range: Option<Range>) -> Result<Project> {
    let mut p = project.clone();
    let hidden: Vec<_> = p
        .tracks
        .iter()
        .filter(|t| t.muted && t.kind != TrackKind::Audio)
        .map(|t| t.id)
        .collect();
    p.clips.retain(|c| !hidden.contains(&c.track));
    let Some(range) = range else {
        drop_orphan_transitions(&mut p);
        drop_orphan_effects(&mut p);
        return Ok(p);
    };
    let fps = p.settings.fps;
    if !fps.is_valid() {
        return Err(EngineError::Invalid("frame rate".into()));
    }
    let end_all = project.timeline_duration();
    let from = fps.frame_to_ns(fps.ns_to_frame_round(range.start.max(Ns::ZERO)));
    let to = fps.frame_to_ns(fps.ns_to_frame_round(range.end.min(end_all)));
    if to <= from {
        return Err(EngineError::Range(format!(
            "the export range {} - {} is shorter than one frame at {}/{} fps",
            range.start.to_clock(),
            range.end.to_clock(),
            fps.num,
            fps.den
        )));
    }
    let clips = std::mem::take(&mut p.clips);
    // Effects follow the crop: a track's keys are timeline times,
    // so they move with the range; a clip's keys with the clip's cut start.
    let mut effects = std::mem::take(&mut p.effects);
    for e in &mut effects {
        if matches!(e.owner, EffectOwner::Track(_)) {
            *e = e.windowed(from, to - from);
        }
    }
    for mut c in clips {
        let (s, e) = (c.timeline_start, c.timeline_end());
        if e <= from || s >= to {
            continue;
        }
        let new_start = s.max(from);
        let new_end = e.min(to);
        for fx in &mut effects {
            if fx.owner == EffectOwner::Clip(c.id) {
                *fx = fx.windowed(new_start - s, new_end - new_start);
            }
        }
        if new_start > s {
            if !c.is_title() {
                c.source_in += c.speed.to_source(new_start - s);
            }
            c.fade_in = Ns::ZERO;
        }
        if new_end < e {
            c.fade_out = Ns::ZERO;
        }
        c.timeline_start = new_start - from;
        c.duration = new_end - new_start;
        p.clips.push(c);
    }
    p.markers.clear();
    // A censor whose range is outside the exported range has nothing to show.
    effects.retain(|e| !matches!(&e.params, EffectParams::Censor(c) if c.end <= c.start));
    p.effects = effects;
    drop_orphan_transitions(&mut p);
    drop_orphan_effects(&mut p);
    Ok(p)
}

/// Effects of clips that were hidden or cropped away (their tracks stay).
fn drop_orphan_effects(p: &mut Project) {
    let clips: std::collections::HashSet<_> = p.clips.iter().map(|c| c.id).collect();
    p.effects.retain(|e| match e.owner {
        EffectOwner::Clip(c) => clips.contains(&c),
        EffectOwner::Track(_) => true,
    });
}

/// Transitions whose clips were hidden or cropped away cannot be built. (One
/// whose clips survive but are cut short is skipped by the timeline builder,
/// see `transitions::effective`.)
fn drop_orphan_transitions(p: &mut Project) {
    let ids: std::collections::HashSet<_> = p.clips.iter().map(|c| c.id).collect();
    p.transitions
        .retain(|t| ids.contains(&t.left) && ids.contains(&t.right));
}

/// `path` as the file system resolves it: symlinks and `..` followed, also
/// for a file that does not exist yet (through its folder).
fn resolved(path: &Path) -> PathBuf {
    if let Ok(p) = std::fs::canonicalize(path) {
        return p;
    }
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) if !dir.as_os_str().is_empty() => resolved(dir).join(name),
        _ => std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()),
    }
}

/// Refuses an output that would overwrite what the render reads or the
/// project itself, before anything is written: the output must not
/// resolve (through symlinks and other spellings) to a
/// recording, game log or image of the project, nor be or lie inside one of
/// `settings.protect`; and the output must not be a folder.
pub fn check_output(project: &Project, settings: &RenderSettings) -> Result<()> {
    let out = &settings.out;
    if out.file_name().is_none() || out.is_dir() {
        return Err(EngineError::Invalid(format!(
            "the output {} is not a file name",
            out.display()
        )));
    }
    // The intermediate files go into a new folder of the render's own
    // ([`Staging`]), so only the output itself can land on something.
    let writes = [resolved(out)];
    let images = project.clips.iter().filter_map(|c| match &c.content {
        vodsmith_core::model::ClipContent::Image { image, .. } => Some(PathBuf::from(image)),
        _ => None,
    });
    let inputs: Vec<PathBuf> = project
        .assets
        .iter()
        .map(|a| a.path.clone())
        .chain(project.logs.iter().map(|l| l.path.clone()))
        .chain(images)
        .map(|p| resolved(&p))
        .collect();
    for w in &writes {
        if let Some(i) = inputs.iter().find(|i| *i == w) {
            return Err(EngineError::Invalid(format!(
                "the output {} would overwrite {}, which the project uses",
                out.display(),
                i.display()
            )));
        }
        for p in &settings.protect {
            let p = resolved(p);
            if w == &p || w.starts_with(&p) {
                return Err(EngineError::Invalid(format!(
                    "the output {} would overwrite the project's own files ({})",
                    out.display(),
                    p.display()
                )));
            }
        }
    }
    Ok(())
}

/// A render's own folder for its intermediate files, beside `out` so the
/// final rename stays on one filesystem: `.<out name>.<pid>-<n>.render/`,
/// created exclusively, so it never holds anyone else's files and two
/// renders to the same output never share one. Dropping it removes the two
/// files a render writes there and the folder (success and failure alike);
/// nothing outside it is touched.
pub(crate) struct Staging {
    dir: PathBuf,
}

/// Name of the encoder's file in a [`Staging`] folder (`render_status` in
/// vodsmith-media looks for it to show the bytes written so far).
const STAGED_ENCODE: &str = "render.mov";
const STAGED_REMUX: &str = "out.part";

impl Staging {
    pub(crate) fn new(out: &Path) -> Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let parent = match out.parent() {
            Some(d) if !d.as_os_str().is_empty() => d,
            _ => Path::new("."),
        };
        let name = out.file_name().unwrap_or_default().to_string_lossy();
        let pid = std::process::id();
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = parent.join(format!(".{name}.{pid}-{n}.render"));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Self { dir }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(EngineError::Render(format!(
                        "creating {}: {e}",
                        dir.display()
                    )));
                }
            }
        }
    }

    pub(crate) fn encode(&self) -> PathBuf {
        self.dir.join(STAGED_ENCODE)
    }

    pub(crate) fn remux(&self) -> PathBuf {
        self.dir.join(STAGED_REMUX)
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.encode());
        let _ = std::fs::remove_file(self.remux());
        // Fails (and leaves it) only if something else was put inside.
        let _ = std::fs::remove_dir(&self.dir);
    }
}

fn run(
    project: &Project,
    resolver: MediaResolver,
    settings: &RenderSettings,
    enc: &'static str,
    shared: &Shared,
) -> Result<RenderResult> {
    let t0 = Instant::now();
    let duration = Ns(shared.duration);
    let fps = project.settings.fps;
    let total_frames = fps.ns_to_frame_round(duration);
    if let Some(dir) = settings.out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .map_err(|e| EngineError::Render(format!("creating {}: {e}", dir.display())))?;
    }
    let staging = Staging::new(&settings.out)?;
    let (mov, part) = (staging.encode(), staging.remux());

    let encoder = encode(project, resolver, settings, enc, shared, &mov)?;
    let ges_seconds = t0.elapsed().as_secs_f64();

    shared.set_stage(RenderStage::Remuxing);
    shared.position.store(0, Ordering::Relaxed);
    let t1 = Instant::now();
    let loudness::GainPlan {
        report: mut loudness,
        note: loudness_note,
        gain,
    } = loudness::plan(settings, shared, &mov, duration)?;
    remux(settings, shared, &mov, &part, total_frames, duration, gain)?;
    if let Some(r) = loudness.as_mut() {
        // Measure the real output again (AAC included) to confirm.
        if let Some((l, tp)) = loudness::measure_loudness(settings, shared, &part, duration, None)?
        {
            r.output_lufs = Some(l);
            r.output_true_peak_db = Some(tp);
            tracing::info!(lufs = l, true_peak = tp, "loudness of the output");
        }
    }
    std::fs::rename(&part, &settings.out).map_err(|e| {
        EngineError::Render(format!(
            "moving the result to {}: {e}",
            settings.out.display()
        ))
    })?;
    let remux_seconds = t1.elapsed().as_secs_f64();
    shared.set_stage(RenderStage::Done);
    shared.position.store(duration.0, Ordering::Relaxed);

    let wall = t0.elapsed().as_secs_f64();
    let media = duration.0 as f64 / 1e9;
    tracing::info!(
        encoder = %encoder,
        ges_seconds,
        remux_seconds,
        realtime = media / wall,
        "render finished"
    );
    Ok(RenderResult {
        output: settings.out.clone(),
        encoder,
        width: settings
            .reframe
            .as_ref()
            .map_or(settings.width, |_| SHORT_SIZE.0),
        height: settings
            .reframe
            .as_ref()
            .map_or(settings.height, |_| SHORT_SIZE.1),
        duration,
        total_frames,
        ges_seconds,
        remux_seconds,
        wall_seconds: wall,
        realtime_factor: media / wall,
        loudness,
        loudness_note,
    })
}

fn bus_error(msg: &gst::Message, e: &gst::message::Error) -> EngineError {
    EngineError::Render(format!(
        "{}: {} ({:?})",
        msg.src().map(|s| s.path_string()).unwrap_or_default(),
        e.error(),
        e.debug()
    ))
}

/// Factory names of every element in `bin`, sorted and deduplicated.
fn factories(bin: &gst::Bin) -> Vec<String> {
    let mut v: Vec<String> = bin
        .iterate_recurse()
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.factory().map(|f| f.name().to_string()))
        .collect();
    v.sort();
    v.dedup();
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::{A1, O1, V1, clip, frames, project_with_assets, secs};

    /// A missing ffmpeg fails `render` at once, with an install hint, instead
    /// of after the whole encode.
    #[test]
    fn render_without_ffmpeg_fails_before_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = project_with_assets();
        p.clips.push(clip(20, V1, secs(0), secs(2)));
        let mut settings = RenderSettings::h264(dir.path().join("out.mp4"), 640, 360, 2_000);
        settings.ffmpeg = dir.path().join("no-such-ffmpeg");
        let resolver: MediaResolver = Arc::new(|_, _| None);
        let Err(e) = render(Arc::new(p), resolver, settings) else {
            panic!("render started without ffmpeg");
        };
        let msg = e.to_string();
        assert!(matches!(e, EngineError::Render(_)), "{msg}");
        assert!(msg.contains("no-such-ffmpeg"), "{msg}");
        assert!(msg.contains("Install it"), "{msg}");
        assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    #[test]
    fn an_ffmpeg_that_fails_is_reported() {
        let fails = Path::new("/bin/false");
        if !fails.exists() {
            return;
        }
        let e = check_ffmpeg(fails).unwrap_err().to_string();
        assert!(e.contains("-version` failed"), "{e}");
        assert!(e.contains("Install it"), "{e}");
    }

    #[test]
    fn render_stages_round_trip_through_u8() {
        for s in [
            RenderStage::Preparing,
            RenderStage::WaitingForGpu,
            RenderStage::Encoding,
            RenderStage::Remuxing,
            RenderStage::Done,
        ] {
            assert_eq!(RenderStage::from_u8(s as u8), s);
        }
    }

    fn project() -> Project {
        let mut p = project_with_assets();
        p.clips.clear();
        let mut c1 = clip(100, V1, secs(0), secs(4));
        c1.fade_in = frames(3);
        c1.fade_out = frames(3);
        c1.source_in = secs(10);
        let c2 = clip(101, O1, secs(1), secs(1));
        p.clips = vec![c1, c2];
        p
    }

    #[test]
    fn muted_video_and_overlay_tracks_are_dropped() {
        let mut p = project();
        assert_eq!(export_project(&p, None).unwrap().clips.len(), 2);
        p.tracks.iter_mut().find(|t| t.id == O1).unwrap().muted = true;
        let e = export_project(&p, None).unwrap();
        assert_eq!(e.clips.len(), 1);
        assert_eq!(e.clips[0].track, V1);
        // A muted audio track stays: the mix handles it.
        p.tracks.iter_mut().find(|t| t.id == A1).unwrap().muted = true;
        p.clips.push(clip(102, A1, secs(0), secs(1)));
        assert_eq!(export_project(&p, None).unwrap().clips.len(), 2);
    }

    #[test]
    fn range_crops_and_shifts() {
        let p = project();
        let r = Range::new(secs(1), secs(3));
        let e = export_project(&p, Some(r)).unwrap();
        assert_eq!(e.timeline_duration(), secs(2));
        let v = e.clips.iter().find(|c| c.track == V1).unwrap();
        assert_eq!(v.timeline_start, Ns::ZERO);
        assert_eq!(v.duration, secs(2));
        assert_eq!(v.source_in, secs(11));
        assert_eq!((v.fade_in, v.fade_out), (Ns::ZERO, Ns::ZERO));
        let o = e.clips.iter().find(|c| c.track == O1).unwrap();
        assert_eq!((o.timeline_start, o.duration), (Ns::ZERO, secs(1)));
        // Untouched ends keep their fades; a range past the end is clamped.
        let e = export_project(&p, Some(Range::new(Ns::ZERO, secs(99)))).unwrap();
        let v = e.clips.iter().find(|c| c.track == V1).unwrap();
        assert_eq!((v.fade_in, v.fade_out), (frames(3), frames(3)));
        assert_eq!(e.timeline_duration(), secs(4));
        // Empty ranges fail.
        assert!(export_project(&p, Some(Range::new(secs(3), secs(3)))).is_err());
        assert!(export_project(&p, Some(Range::new(secs(9), secs(12)))).is_err());
    }

    #[test]
    fn transitions_lose_their_clips_with_the_muted_track_or_the_range() {
        use vodsmith_core::model::{ClipId, Transition, TransitionId, TransitionKind};
        let mut p = project();
        p.clips.push(clip(103, V1, secs(4), secs(1)));
        p.transitions.push(Transition {
            id: TransitionId(200),
            track: V1,
            left: ClipId(100),
            right: ClipId(103),
            kind: TransitionKind::DipToBlack,
            duration: frames(4),
        });
        assert_eq!(export_project(&p, None).unwrap().transitions.len(), 1);
        // A range that crops the right clip away takes the transition along.
        let e = export_project(&p, Some(Range::new(secs(0), secs(2)))).unwrap();
        assert!(e.transitions.is_empty());
        let e = export_project(&p, Some(Range::new(secs(0), secs(5)))).unwrap();
        assert_eq!(e.transitions.len(), 1);
        // A muted track drops its clips and so the transition.
        p.tracks.iter_mut().find(|t| t.id == V1).unwrap().muted = true;
        assert!(export_project(&p, None).unwrap().transitions.is_empty());
    }

    #[test]
    fn video_proxies_are_refused() {
        use vodsmith_core::model::{Asset, AssetId};
        for name in ["video.mov", "video.mp4"] {
            let inner: MediaResolver = Arc::new(move |asset: &Asset, s| {
                Some(match s {
                    MediaStream::Video => format!("file:///p/proxies/{}/{name}", asset.cache_key),
                    MediaStream::Audio(n) => {
                        format!("file:///p/proxies/{}/audio_{n}.wav", asset.cache_key)
                    }
                })
            });
            let r = originals_only(inner);
            let mut a = project_with_assets().assets[0].clone();
            a.id = AssetId(1);
            a.cache_key = "k".into();
            assert!(r(&a, MediaStream::Video).is_none(), "{name}");
            assert!(r(&a, MediaStream::Audio(0)).is_some());
        }
    }
}

#[cfg(test)]
mod output_guard_tests {
    use super::*;
    use vodsmith_core::testutil;

    /// A project whose GAME recording is `src`.
    fn project_reading(src: &Path) -> Project {
        let mut p = testutil::project_with_assets();
        p.assets[0].path = src.to_path_buf();
        p
    }

    fn refused(p: &Project, out: PathBuf, protect: Vec<PathBuf>) -> String {
        let mut s = RenderSettings::h264(out, 64, 64, 1000);
        s.protect = protect;
        let resolver: MediaResolver = Arc::new(|_, _| None);
        match render(Arc::new(p.clone()), resolver, s) {
            Err(EngineError::Invalid(m)) => m,
            Err(e) => panic!("refused for the wrong reason: {e}"),
            Ok(_) => panic!("the render started"),
        }
    }

    #[test]
    fn an_output_over_a_recording_or_the_project_is_refused_before_writing() {
        let t = tempfile::tempdir().unwrap();
        let rec = t.path().join("rec");
        std::fs::create_dir(&rec).unwrap();
        let src = rec.join("game.mp4");
        std::fs::write(&src, b"original bytes").unwrap();
        let alias = t.path().join("alias");
        std::os::unix::fs::symlink(&rec, &alias).unwrap();
        let project_dir = t.path().join("ep");
        std::fs::create_dir_all(project_dir.join(".vodsmith")).unwrap();
        let protect = vec![
            project_dir.join("project.vodsmith.json"),
            project_dir.join(".vodsmith"),
        ];
        let p = project_reading(&src);

        // The recording itself, through a symlinked folder and via `..`.
        for out in [
            src.clone(),
            alias.join("game.mp4"),
            rec.join("../rec/./game.mp4"),
        ] {
            let m = refused(&p, out.clone(), protect.clone());
            assert!(m.contains("would overwrite"), "{out:?}: {m}");
        }
        // A recording named like an old fixed temp path (`x.mp4.part`) is
        // not in the way any more: intermediates go to a folder of their own.
        let part_victim = rec.join("x.mp4.part");
        std::fs::write(&part_victim, b"keep").unwrap();
        let mut p2 = p.clone();
        p2.assets[1].path = part_victim.clone();
        check_output(&p2, &RenderSettings::h264(rec.join("x.mp4"), 64, 64, 1000)).unwrap();
        // The project file, its .vodsmith folder and a folder as output.
        refused(
            &p,
            project_dir.join("project.vodsmith.json"),
            protect.clone(),
        );
        refused(&p, project_dir.join(".vodsmith/cache.db"), protect.clone());
        refused(&p, rec.clone(), protect.clone());

        assert_eq!(std::fs::read(&src).unwrap(), b"original bytes");
        assert_eq!(std::fs::read(&part_victim).unwrap(), b"keep");
        let left: Vec<_> = std::fs::read_dir(&rec)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            left.len(),
            2,
            "nothing written next to the recording: {left:?}"
        );

        // An ordinary output passes the check.
        let s = RenderSettings::h264(project_dir.join("exports/ep.mp4"), 64, 64, 1000);
        check_output(&p, &RenderSettings { protect, ..s }).unwrap();
    }
}

#[cfg(test)]
mod staging_tests {
    use super::*;

    #[test]
    fn staging_never_touches_files_named_after_the_output() {
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("movie.mp4");
        let part = t.path().join("movie.mp4.part");
        let mov = t.path().join("movie.mp4.render.mov");
        std::fs::write(&part, b"part bytes").unwrap();
        std::fs::write(&mov, b"mov bytes").unwrap();
        {
            let a = Staging::new(&out).unwrap();
            let b = Staging::new(&out).unwrap();
            // Two renders to the same output share nothing.
            assert_ne!(a.encode(), b.encode());
            assert_ne!(a.remux(), b.remux());
            for p in [a.encode(), a.remux(), b.encode()] {
                std::fs::write(&p, b"intermediate").unwrap();
            }
            assert_ne!(a.encode(), mov);
            assert_ne!(a.remux(), part);
        }
        // Dropped: their folders are gone, the look-alikes untouched.
        assert_eq!(std::fs::read(&part).unwrap(), b"part bytes");
        assert_eq!(std::fs::read(&mov).unwrap(), b"mov bytes");
        let mut left: Vec<_> = std::fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["movie.mp4.part", "movie.mp4.render.mov"]);
    }
}
