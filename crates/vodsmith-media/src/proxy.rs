//! Proxy generation, ported from the engine spike (decision 0003).
//!
//! Output in `<proxies>/<asset_key>/`: the video proxy and `audio_<n>.wav`
//! (S24LE, original rate and channels) for every audio stream. The video proxy
//! is `video.mp4` (H.264, at most 960x540, original fps, keyframe every 15
//! frames, no B-frames, constant quality; `nvh264enc`, else `x264enc`; moov
//! up front) or, for projects that ask for it and for proxies made by older
//! versions, the legacy `video.mov` (MJPEG q85, all-intra, qtmux). Where the
//! video proxy is lives in [`video_path`] (and `vodsmith_core::io::
//! find_video_proxy`) only. The WAVs serve both preview and render; the
//! original file is used only for render video (decision 0003).
//!
//! The two halves are independent jobs: [`AudioProxyJob`] (demux + decode the
//! audio only, writes the WAVs; seconds) and [`ProxyJob`] (the MJPEG video;
//! minutes). Waveforms, silence and transcripts need only the audio half. Each
//! half builds in its own `<dir>.<part>.partial` directory and moves finished
//! files into `<dir>`, so a directory may hold the WAVs without `video.mov`
//! (audio first, or a failed video job) and the layout of complete proxies
//! made by the old single pass is unchanged.
//!
//! Pipeline: `filesrc ! decodebin`; the half not wanted is kept encoded
//! (`autoplug-continue`) and dropped into a `fakesink`. On pad-added
//!   video: queue ! videoconvertscale ! <size> ! jpegenc ! qtmux ! filesink
//!          queue ! videoconvertscale ! <size> ! nvh264enc ! h264parse ! mp4mux ! filesink
//!   audio: queue ! audioconvert ! S24LE ! wavenc ! filesink
//! The video queue is bounded by time only (1 s): decoded 1440p frames are
//! ~7 MB each, so the default 10 MB byte cap would stall the demuxer with
//! interleaved streams. The audio queues keep the spike's defaults.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use gst::prelude::*;
use vodsmith_core::io::{ProjectPaths, VIDEO_PROXY_FILES, find_video_proxy};
use vodsmith_core::model::ProxyCodec;

use crate::cache::{Artifact, ArtifactKind, CacheDb, params_hash};
use crate::error::{MediaError, Result};
use crate::jobs::{AssetKey, Job, JobCtx, JobError, JobKind, Resource};

/// Which half of a proxy a pipeline builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// `audio_<n>.wav` for every audio stream.
    Audio,
    /// `video.mp4` (or the legacy `video.mov`).
    Video,
}

impl Part {
    fn name(self) -> &'static str {
        match self {
            Part::Audio => "audio",
            Part::Video => "video",
        }
    }
    /// Media type prefix of the half that is not built.
    fn unwanted(self) -> &'static str {
        match self {
            Part::Audio => "video/",
            Part::Video => "audio/",
        }
    }
}

/// The largest proxy video size; smaller sources keep their own size.
pub const PROXY_WIDTH: i32 = 960;
pub const PROXY_HEIGHT: i32 = 540;
pub const JPEG_QUALITY: i32 = 85;
/// H.264 proxy keyframe interval in frames (0.25 s at 60 fps): scrubbing
/// decodes at most 14 frames after a seek.
pub const H264_GOP: i32 = 15;
/// `nvh264enc` constant quality (VBR mode, `const-quality`); about 4.5 Mbit/s
/// on 960x540 gameplay. See decision 0003.
pub const NVENC_CONST_QUALITY: f64 = 28.0;
/// `x264enc` constant quality (crf) with a similar look to the NVENC setting.
pub const X264_CRF: u32 = 22;

/// Environment variable that forces the `x264enc` fallback for H.264
/// proxies built by [`ProxyJob`] (`x264`); anything else means automatic.
pub const ENCODER_ENV: &str = "VODSMITH_PROXY_ENCODER";

/// How a video proxy is made: size, codec, and whether the H.264 fallback
/// encoder is used even when NVENC exists (tests, `VODSMITH_PROXY_ENCODER`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoFormat {
    pub size: (i32, i32),
    pub codec: ProxyCodec,
    pub force_x264: bool,
}

impl VideoFormat {
    pub fn new(size: (i32, i32), codec: ProxyCodec) -> VideoFormat {
        VideoFormat {
            size,
            codec,
            force_x264: false,
        }
    }
}

/// `video.mp4` for H.264, `video.mov` for MJPEG: the file a build of `codec`
/// writes (not where an existing proxy is: that is [`video_path`]).
pub fn video_output_name(codec: ProxyCodec) -> &'static str {
    match codec {
        ProxyCodec::H264 => VIDEO_PROXY_FILES[0],
        ProxyCodec::Mjpeg => VIDEO_PROXY_FILES[1],
    }
}

fn env_force_x264() -> bool {
    std::env::var(ENCODER_ENV).is_ok_and(|v| v.eq_ignore_ascii_case("x264"))
}

/// Proxy video size for a `width` x `height` source: the source size fitted
/// into 960x540 (never enlarged), aspect ratio kept, both sides even.
pub fn proxy_size(width: u32, height: u32) -> (i32, i32) {
    let (w, h) = (i64::from(width.max(2)), i64::from(height.max(2)));
    let (mw, mh) = (i64::from(PROXY_WIDTH), i64::from(PROXY_HEIGHT));
    let (pw, ph) = if w <= mw && h <= mh {
        (w, h)
    } else if w * mh >= h * mw {
        // Width is the limit.
        (mw, (h * mw + w / 2) / w)
    } else {
        ((w * mh + h / 2) / h, mh)
    };
    (((pw & !1).max(2)) as i32, ((ph & !1).max(2)) as i32)
}

/// Parameters hash for the cache of a `codec` proxy of the full 960x540 size.
/// Bump the version when the output format changes.
pub fn proxy_params_hash(codec: ProxyCodec) -> String {
    proxy_params_hash_for(codec, PROXY_WIDTH, PROXY_HEIGHT)
}

/// Parameters hash of a `codec` proxy of `size` (see [`proxy_size`]). The
/// MJPEG hashes are what they always were, so existing proxies stay valid;
/// the codec is part of the hash, so the cache tells the two apart.
pub fn proxy_params_hash_for(codec: ProxyCodec, width: i32, height: i32) -> String {
    let size = format!("{width}x{height}");
    match codec {
        ProxyCodec::Mjpeg => params_hash(&["proxy-v1", "mjpeg", &size, "q85", "s24le"]),
        ProxyCodec::H264 => params_hash(&["proxy-v2", "h264", &size, "gop15", "cq", "s24le"]),
    }
}

/// Parameters hash of the `codec` proxy of a `width` x `height` source.
pub fn proxy_params_hash_for_source(codec: ProxyCodec, width: u32, height: u32) -> String {
    let (w, h) = proxy_size(width, height);
    proxy_params_hash_for(codec, w, h)
}

/// Parameters hash of the audio half (the WAVs). Recorded as a
/// `ArtifactKind::Proxy` artifact next to the video one (whose hash is
/// [`proxy_params_hash_for`], unchanged), so the cache schema stays as it is.
pub fn audio_params_hash() -> String {
    params_hash(&["proxy-audio-v1", "s24le"])
}

/// The audio half is ready: its artifact is recorded (after the WAVs were
/// moved into place), or the proxy was made whole by the old single pass
/// (video artifact ready and the first WAV on disk).
pub fn audio_ready(
    db: &CacheDb,
    paths: &ProjectPaths,
    key: &str,
    source_size: Option<(u32, u32)>,
) -> bool {
    db.has_ready(key, ArtifactKind::Proxy, &audio_params_hash())
        || (audio_path(&proxy_dir(paths, key), 0).is_file()
            && video_ready(db, paths, key, source_size))
}

/// The video half is ready: a video proxy file exists and an artifact of
/// either codec is recorded (an old MJPEG `video.mov` stays valid).
pub fn video_ready(
    db: &CacheDb,
    paths: &ProjectPaths,
    key: &str,
    source_size: Option<(u32, u32)>,
) -> bool {
    video_path(&proxy_dir(paths, key)).is_file()
        && [ProxyCodec::H264, ProxyCodec::Mjpeg].iter().any(|c| {
            db.has_ready(
                key,
                ArtifactKind::Proxy,
                &video_params_hash(*c, source_size),
            )
        })
}

/// Video artifact hash of a `codec` proxy for a source of `size` (full size
/// when unknown).
pub fn video_params_hash(codec: ProxyCodec, source_size: Option<(u32, u32)>) -> String {
    match source_size {
        Some((w, h)) => proxy_params_hash_for_source(codec, w, h),
        None => proxy_params_hash(codec),
    }
}

/// The proxy size for `src`, from probing it; the full size when it has no
/// video or cannot be probed.
fn proxy_size_of(src: &Path) -> (i32, i32) {
    match crate::probe::probe(src).ok().and_then(|p| p.video) {
        Some(v) => proxy_size(v.width, v.height),
        None => (PROXY_WIDTH, PROXY_HEIGHT),
    }
}

pub fn proxy_dir(paths: &ProjectPaths, key: &str) -> PathBuf {
    paths.proxies_dir().join(key)
}

/// The one answer to "where is the video proxy in `dir`": the existing
/// `video.mp4`, else the legacy `video.mov`, else the `video.mp4` a build
/// would write (which does not exist, so `.is_file()` says no).
pub fn video_path(dir: &Path) -> PathBuf {
    find_video_proxy(dir).unwrap_or_else(|| dir.join(VIDEO_PROXY_FILES[0]))
}

/// Whether the video proxy file `path` is the legacy all-intra MJPEG one
/// (`video.mov`) rather than H.264 (`video.mp4`).
pub fn is_mjpeg_proxy(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()) == Some(video_output_name(ProxyCodec::Mjpeg))
}

/// Removes the video proxy files in `dir` other than the one a build of
/// `written` makes, once that new file is in place and non-empty (the legacy
/// MJPEG `video.mov` after an upgrade to H.264, or the reverse). Only ever
/// touches [`VIDEO_PROXY_FILES`] names inside `dir`. Returns the bytes freed;
/// does nothing (0) while the new file is missing or empty, so the old proxy
/// is never the casualty of a failed build.
pub fn retire_replaced_video(dir: &Path, written: ProxyCodec) -> Result<u64> {
    let new = dir.join(video_output_name(written));
    if !std::fs::metadata(&new).is_ok_and(|m| m.is_file() && m.len() > 0) {
        return Ok(0);
    }
    let mut freed = 0;
    for name in VIDEO_PROXY_FILES {
        let old = dir.join(name);
        if old == new {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&old) else {
            continue;
        };
        match std::fs::remove_file(&old) {
            Ok(()) => freed += meta.len(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(MediaError::io(&old, e)),
        }
    }
    Ok(freed)
}

pub fn audio_path(dir: &Path, stream: u32) -> PathBuf {
    dir.join(format!("audio_{stream}.wav"))
}

#[derive(Debug, Clone)]
pub struct ProxyReport {
    pub dir: PathBuf,
    pub seconds: f64,
    pub media_seconds: f64,
    pub audio_streams: usize,
    /// Decoder elements that ran (e.g. `nvh265dec`, `avdec_dnxhd`), and for an
    /// H.264 video proxy the encoder (`nvh264enc` or `x264enc`).
    pub decoders: Vec<String>,
}

impl ProxyReport {
    /// Media seconds produced per wall-clock second.
    pub fn speed(&self) -> f64 {
        self.media_seconds / self.seconds.max(1e-9)
    }
}

fn make(name: &str) -> Result<gst::Element> {
    gst::ElementFactory::make(name)
        .build()
        .map_err(|_| MediaError::Gst(format!("missing GStreamer element {name}")))
}

fn make_with(name: &str, props: &[(&str, gst::glib::Value)]) -> Result<gst::Element> {
    let mut b = gst::ElementFactory::make(name);
    for (k, v) in props {
        b = b.property(k, v.clone());
    }
    b.build()
        .map_err(|_| MediaError::Gst(format!("missing GStreamer element {name}")))
}

fn path_str(p: &Path) -> Result<&str> {
    p.to_str()
        .ok_or_else(|| MediaError::Invalid(format!("non-UTF-8 path {}", p.display())))
}

/// Generates both halves of the proxy for `src` into `final_dir`, audio first
/// (see [`generate_part`]). `cancelled` is polled about every 100 ms;
/// `progress(fraction)` is called with position/duration of the current half
/// scaled into 0..1 over both.
pub fn generate_proxy(
    src: &Path,
    final_dir: &Path,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<ProxyReport> {
    generate_proxy_as(
        src,
        final_dir,
        ProxyCodec::default(),
        false,
        cancelled,
        progress,
    )
}

/// Like [`generate_proxy`] with the codec given; `force_x264` uses the
/// `x264enc` fallback for H.264 even where NVENC exists.
pub fn generate_proxy_as(
    src: &Path,
    final_dir: &Path,
    codec: ProxyCodec,
    force_x264: bool,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<ProxyReport> {
    crate::init()?;
    let format = VideoFormat {
        size: proxy_size_of(src),
        codec,
        force_x264,
    };
    generate_proxy_sized(src, final_dir, format, cancelled, progress)
}

/// Like [`generate_proxy`] with the video format given (see [`proxy_size`]).
pub fn generate_proxy_sized(
    src: &Path,
    final_dir: &Path,
    format: VideoFormat,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<ProxyReport> {
    let existed = final_dir.exists();
    let both = || {
        let audio = generate_part(src, final_dir, Part::Audio, format, cancelled, &|f| {
            progress(f * 0.1)
        })?;
        let mut video = generate_part(src, final_dir, Part::Video, format, cancelled, &|f| {
            progress(0.1 + f * 0.9)
        })?;
        video.seconds += audio.seconds;
        video.audio_streams = audio.audio_streams;
        video.decoders.extend(audio.decoders);
        video.decoders.sort();
        video.decoders.dedup();
        Ok(video)
    };
    let mut r = both();
    if r.is_ok() {
        // Built whole, and just now: the other codec's file is stale.
        if let Err(e) = retire_replaced_video(final_dir, format.codec) {
            r = Err(e);
        }
    }
    if r.is_err() && !existed {
        // A half-made proxy of a new directory is not worth keeping.
        let _ = std::fs::remove_dir_all(final_dir);
    }
    r
}

/// Builds one half of the proxy of `src` in `<final_dir>.<part>.partial` and,
/// on success, moves the finished files into `final_dir` (created if needed;
/// other files there are left alone, stale files of this half are replaced).
/// On failure or cancellation nothing is left behind.
pub fn generate_part(
    src: &Path,
    final_dir: &Path,
    part: Part,
    format: VideoFormat,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<ProxyReport> {
    let _lock = lock_part(final_dir, part, cancelled)?;
    build_part(src, final_dir, part, format, cancelled, progress)
}

/// The build lock of one half of a proxy, held until dropped: an exclusive
/// file lock on `<proxies>/.locks/<key>.<part>.lock`. It is what keeps two
/// processes (the editor's queue preparing an episode and a `vodsmith
/// transcribe` building the same audio, say) from building one half at once:
/// both would use the same `.partial` directory and the second would delete
/// the first one's files under it. The lock files stay; removing one would
/// let a waiter and a newcomer lock different files.
pub struct PartLock {
    _file: std::fs::File,
}

/// Waits for the build lock of `part` of the proxy in `final_dir` (checking
/// `cancelled` while it waits).
pub fn lock_part(final_dir: &Path, part: Part, cancelled: &dyn Fn() -> bool) -> Result<PartLock> {
    let (Some(parent), Some(key)) = (final_dir.parent(), final_dir.file_name()) else {
        return Err(MediaError::io(
            final_dir,
            std::io::Error::other("a proxy directory needs a parent"),
        ));
    };
    let locks = parent.join(".locks");
    std::fs::create_dir_all(&locks).map_err(|e| MediaError::io(&locks, e))?;
    let mut name = key.to_owned();
    name.push(format!(".{}.lock", part.name()));
    let path = locks.join(name);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| MediaError::io(&path, e))?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(PartLock { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                if cancelled() {
                    return Err(MediaError::Cancelled);
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(MediaError::io(&path, e)),
        }
    }
}

/// [`generate_part`] for a caller that holds the [`PartLock`] already.
fn build_part(
    src: &Path,
    final_dir: &Path,
    part: Part,
    format: VideoFormat,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<ProxyReport> {
    crate::init()?;
    let partial = {
        let mut n = final_dir.as_os_str().to_owned();
        n.push(format!(".{}.partial", part.name()));
        PathBuf::from(n)
    };
    if partial.exists() {
        std::fs::remove_dir_all(&partial).map_err(|e| MediaError::io(&partial, e))?;
    }
    std::fs::create_dir_all(&partial).map_err(|e| MediaError::io(&partial, e))?;

    let mut result = run_pipeline(src, &partial, part, format, cancelled, progress);
    // NVENC can exist and still fail (no free session, a driver that is too
    // old): build the proxy again with x264 instead of giving up.
    let nvenc_tried = uses_nvenc(part, format);
    if nvenc_tried && matches!(result, Err(MediaError::Gst(_))) {
        tracing::warn!("NVENC proxy failed ({:?}); retrying with x264enc", result);
        let _ = std::fs::remove_dir_all(&partial);
        std::fs::create_dir_all(&partial).map_err(|e| MediaError::io(&partial, e))?;
        let fallback = VideoFormat {
            force_x264: true,
            ..format
        };
        result = run_pipeline(src, &partial, part, fallback, cancelled, progress);
    }
    let result = result.and_then(|mut report| {
        install(&partial, final_dir, part)?;
        report.dir = final_dir.to_owned();
        Ok(report)
    });
    let _ = std::fs::remove_dir_all(&partial);
    result
}

/// `audio_<n>.wav` files in `dir`, any number.
fn audio_files(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with("audio_") && name.ends_with(".wav") {
            v.push(p);
        }
    }
    // `audio_0.wav` first: `audio_ready` trusts its presence, so it must be
    // the first file removed and the last one installed.
    v.sort_by_key(|p| audio_index(p));
    Ok(v)
}

fn audio_index(p: &Path) -> u32 {
    p.file_stem()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("audio_"))
        .and_then(|n| n.parse().ok())
        .unwrap_or(u32::MAX)
}

/// Moves the files of `part` from `partial` into `final_dir`. Each move is an
/// atomic rename; the old files of the half are removed first, so a re-run
/// never mixes WAVs of two builds.
fn install(partial: &Path, final_dir: &Path, part: Part) -> Result<()> {
    std::fs::create_dir_all(final_dir).map_err(|e| MediaError::io(final_dir, e))?;
    let new_files = match part {
        Part::Audio => audio_files(partial).map_err(|e| MediaError::io(partial, e))?,
        Part::Video => find_video_proxy(partial).into_iter().collect(),
    };
    let old_files = match part {
        Part::Audio => audio_files(final_dir).map_err(|e| MediaError::io(final_dir, e))?,
        // The new file replaces one of its own name atomically (rename). A
        // proxy of the other codec stays until the caller has checked the new
        // one (`retire_replaced_video`): preview keeps playing it meanwhile.
        Part::Video => Vec::new(),
    };
    for f in old_files {
        match std::fs::remove_file(&f) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(MediaError::io(&f, e)),
        }
    }
    // Highest stream first, so a crash part-way never leaves `audio_0.wav`
    // (the marker `audio_ready` looks for) next to missing siblings.
    for f in new_files.into_iter().rev() {
        let to = final_dir.join(f.file_name().expect("file name"));
        std::fs::rename(&f, &to).map_err(|e| MediaError::io(&to, e))?;
    }
    Ok(())
}

fn run_pipeline(
    src: &Path,
    out_dir: &Path,
    part: Part,
    format: VideoFormat,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<ProxyReport> {
    // Declared before the pipeline so it is released after the pipeline (and
    // with it the encoder session) is gone, on every return path.
    let _nvenc = if uses_nvenc(part, format) {
        Some(
            vodsmith_core::gpu::nvenc()
                .acquire(vodsmith_core::gpu::Holder::Proxy, cancelled)
                .map_err(|_| MediaError::Cancelled)?,
        )
    } else {
        None
    };
    let pipeline = gst::Pipeline::new();
    let filesrc = make_with("filesrc", &[("location", path_str(src)?.to_value())])?;
    let decodebin = make("decodebin")?;
    pipeline.add_many([&filesrc, &decodebin])?;
    filesrc.link(&decodebin)?;
    let (audio_count, pad_err) = link_outputs(&pipeline, &decodebin, out_dir, part, format);

    let start = Instant::now();
    pipeline.set_state(gst::State::Playing)?;
    let (result, media_seconds) = play_to_end(&pipeline, &pad_err, cancelled, progress);
    let seconds = start.elapsed().as_secs_f64();
    let decoders = decoders_in(&pipeline);
    pipeline.set_state(gst::State::Null)?;
    result?;
    if let Some(e) = pad_err.lock().unwrap().take() {
        return Err(e);
    }
    let audio_streams = *audio_count.lock().unwrap();
    progress(1.0);
    tracing::info!(
        "proxy {} ({}): {media_seconds:.1}s media in {seconds:.1}s ({:.1}x), decoders {decoders:?}",
        src.display(),
        part.name(),
        media_seconds / seconds.max(1e-9)
    );
    Ok(ProxyReport {
        dir: out_dir.to_owned(),
        seconds,
        media_seconds,
        audio_streams,
        decoders,
    })
}

/// The first error a `pad-added` handler ran into, for the bus loop.
type PadError = Arc<Mutex<Option<MediaError>>>;

/// Hooks `decodebin` up to the outputs of `part`: the wanted half is
/// decoded and linked to the video proxy or one WAV per audio stream (in
/// `out_dir`), the other half stays encoded and goes to a fakesink. Returns
/// the count of audio streams linked so far and the first linking error.
fn link_outputs(
    pipeline: &gst::Pipeline,
    decodebin: &gst::Element,
    out_dir: &Path,
    part: Part,
    format: VideoFormat,
) -> (Arc<Mutex<usize>>, PadError) {
    // The half that is not built stays encoded: decodebin hands its pad over
    // without decoding it, and it is thrown away into a fakesink.
    decodebin.connect("autoplug-continue", false, move |args| {
        // Containers are typefound as `video/x-matroska` & co: only elementary
        // streams (what a demuxer outputs) are ever dropped. Taking an
        // elementary stream for a container only costs decoding it.
        let caps = args[2].get::<gst::Caps>().expect("caps");
        let unwanted = caps
            .structure(0)
            .is_some_and(|s| s.name().starts_with(part.unwanted()) && !is_container(s));
        Some((!unwanted).to_value())
    });

    let audio_count = Arc::new(Mutex::new(0usize));
    let pad_err: PadError = Arc::default();
    {
        let out_dir = out_dir.to_owned();
        let weak = pipeline.downgrade();
        let audio_count = audio_count.clone();
        let pad_err = pad_err.clone();
        decodebin.connect_pad_added(move |_db, pad| {
            let Some(pipeline) = weak.upgrade() else {
                return;
            };
            let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
            let name = caps
                .structure(0)
                .map(|s| s.name().to_string())
                .unwrap_or_default();
            let res = if name.starts_with(part.unwanted()) {
                link_discard(&pipeline, pad)
            } else if name.starts_with("video/") {
                link_video(
                    &pipeline,
                    pad,
                    &out_dir.join(video_output_name(format.codec)),
                    format,
                )
            } else if name.starts_with("audio/") {
                let mut n = audio_count.lock().unwrap();
                let path = audio_path(&out_dir, *n as u32);
                *n += 1;
                link_audio(&pipeline, pad, &path)
            } else {
                Ok(())
            };
            if let Err(e) = res {
                *pad_err.lock().unwrap() = Some(e);
            }
        });
    }
    (audio_count, pad_err)
}

/// Runs the playing `pipeline` until EOS, an error (its own or a pad
/// handler's) or cancel, reporting progress. Returns how it ended and the
/// media duration in seconds (NaN when never known).
fn play_to_end(
    pipeline: &gst::Pipeline,
    pad_err: &PadError,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> (Result<()>, f64) {
    let bus = pipeline.bus().expect("pipeline has a bus");
    let mut result: Result<()> = Ok(());
    let mut media_seconds = f64::NAN;
    loop {
        if cancelled() {
            result = Err(MediaError::Cancelled);
            break;
        }
        if let Some(e) = pad_err.lock().unwrap().take() {
            result = Err(e);
            break;
        }
        let msg = bus.timed_pop_filtered(
            gst::ClockTime::from_mseconds(100),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        if let Some(d) = pipeline.query_duration::<gst::ClockTime>() {
            media_seconds = d.nseconds() as f64 / 1e9;
            if let Some(p) = pipeline.query_position::<gst::ClockTime>() {
                progress((p.nseconds() as f64 / d.nseconds().max(1) as f64) as f32);
            }
        }
        match msg.as_ref().map(|m| m.view()) {
            Some(gst::MessageView::Eos(_)) => break,
            Some(gst::MessageView::Error(e)) => {
                result = Err(MediaError::Gst(format!("{} ({:?})", e.error(), e.debug())));
                break;
            }
            _ => {}
        }
    }
    (result, media_seconds)
}

/// The decoders (and H.264 encoders) that ran in `pipeline`, for the log.
fn decoders_in(pipeline: &gst::Pipeline) -> Vec<String> {
    let mut decoders: Vec<String> = pipeline
        .iterate_recurse()
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.factory().map(|f| f.name().to_string()))
        .filter(|n| {
            (n.contains("dec") && !n.starts_with("decodebin") && !n.contains("parse"))
                || n.ends_with("264enc")
        })
        .collect();
    decoders.sort();
    decoders.dedup();
    decoders
}

fn add_chain(pipeline: &gst::Pipeline, pad: &gst::Pad, elems: &[gst::Element]) -> Result<()> {
    pipeline.add_many(elems)?;
    gst::Element::link_many(elems)?;
    for e in elems {
        e.sync_state_with_parent()?;
    }
    pad.link(&elems[0].static_pad("sink").expect("sink pad"))?;
    Ok(())
}

/// Caps that describe a container or system stream rather than one codec.
fn is_container(s: &gst::StructureRef) -> bool {
    const CONTAINERS: &[&str] = &[
        "matroska",
        "webm",
        "quicktime",
        "mp4",
        "m4a",
        "msvideo",
        "flv",
        "mpegts",
        "asf",
        "ogg",
        "wav",
        "avi",
    ];
    s.get::<bool>("systemstream").unwrap_or(false)
        || CONTAINERS.iter().any(|c| s.name().contains(c))
}

fn link_discard(pipeline: &gst::Pipeline, pad: &gst::Pad) -> Result<()> {
    let sink = make_with(
        "fakesink",
        &[("sync", false.to_value()), ("async", false.to_value())],
    )?;
    add_chain(pipeline, pad, &[sink])
}

/// Whether the pipeline for `part` in `format` encodes with `nvh264enc`
/// (the same choice [`h264_chain`] makes).
fn uses_nvenc(part: Part, format: VideoFormat) -> bool {
    part == Part::Video && format.codec == ProxyCodec::H264 && !format.force_x264 && have_nvenc()
}

/// Whether the NVENC H.264 encoder is registered (it is only when a usable
/// NVIDIA device and driver are there).
pub fn have_nvenc() -> bool {
    gst::ElementFactory::find("nvh264enc").is_some()
}

/// Makes an element and sets properties from their string (enum nick) form.
fn make_str(name: &str, props: &[(&str, &str)]) -> Result<gst::Element> {
    let e = make(name)?;
    for (k, v) in props {
        e.set_property_from_str(k, v);
    }
    Ok(e)
}

/// The H.264 encode half of the chain, `<encoder> ! h264parse ! mp4mux`:
/// - `nvh264enc`: `gop-size=15` (a keyframe, IDR, every 15 frames), `bframes=0`,
///   `rc-mode=vbr` with `const-quality=28` (constant quality), `preset=p4`,
///   `tune=high-quality`.
/// - fallback `x264enc`: `key-int-max=15`, `bframes=0`, `pass=qual` with
///   `quantizer=22` (crf), `speed-preset=veryfast`, `tune=fastdecode`.
///
/// `mp4mux faststart=true` writes the moov atom up front when the file is
/// finished (it is installed by rename only then), so qtdemux indexes it at
/// once and seeks work without scanning.
fn h264_chain(force_x264: bool) -> Result<Vec<gst::Element>> {
    let enc = if !force_x264 && have_nvenc() {
        let e = make_str(
            "nvh264enc",
            &[
                ("rc-mode", "vbr"),
                ("preset", "p4"),
                ("tune", "high-quality"),
            ],
        )?;
        e.set_property("gop-size", H264_GOP);
        e.set_property("bframes", 0u32);
        e.set_property("const-quality", NVENC_CONST_QUALITY);
        e
    } else {
        let e = make_str(
            "x264enc",
            &[
                ("pass", "qual"),
                ("speed-preset", "veryfast"),
                ("tune", "fastdecode"),
            ],
        )?;
        e.set_property("key-int-max", H264_GOP as u32);
        e.set_property("bframes", 0u32);
        e.set_property("quantizer", X264_CRF);
        // `x264enc` also applies `bitrate` (default 2048 kbit/s) as a VBV cap
        // in constant quality mode, which flattens every crf to about 2
        // Mbit/s. Raise it far above what the crf produces.
        e.set_property("bitrate", 50_000u32);
        e
    };
    // The profile is chosen by the caps after the encoder.
    let profile = gst::Caps::builder("video/x-h264")
        .field("profile", "high")
        .build();
    let mux = make("mp4mux")?;
    mux.set_property("faststart", true);
    Ok(vec![
        enc,
        make_with("capsfilter", &[("caps", profile.to_value())])?,
        make("h264parse")?,
        mux,
    ])
}

fn link_video(
    pipeline: &gst::Pipeline,
    pad: &gst::Pad,
    out: &Path,
    format: VideoFormat,
) -> Result<()> {
    let size = format.size;
    let queue = make_with(
        "queue",
        &[
            ("max-size-buffers", 0u32.to_value()),
            ("max-size-bytes", 0u32.to_value()),
            ("max-size-time", 1_000_000_000u64.to_value()),
        ],
    )?;
    let mut caps = gst::Caps::builder("video/x-raw")
        .field("width", size.0)
        .field("height", size.1)
        .field("pixel-aspect-ratio", gst::Fraction::new(1, 1));
    if format.codec == ProxyCodec::H264 {
        // 4:2:0 whatever the source is: 4:2:2 and 4:4:4 would make the
        // encoder pick High 4:2:2/4:4:4, which NVDEC cannot decode.
        caps = caps.field("format", "NV12");
    }
    let caps = caps.build();
    let mut chain = vec![
        queue,
        make("videoconvertscale")?,
        make_with("capsfilter", &[("caps", caps.to_value())])?,
    ];
    match format.codec {
        ProxyCodec::Mjpeg => {
            chain.push(make_with(
                "jpegenc",
                &[("quality", JPEG_QUALITY.to_value())],
            )?);
            chain.push(make("qtmux")?);
        }
        ProxyCodec::H264 => chain.extend(h264_chain(format.force_x264)?),
    }
    chain.push(make_with(
        "filesink",
        &[("location", path_str(out)?.to_value())],
    )?);
    add_chain(pipeline, pad, &chain)
}

fn link_audio(pipeline: &gst::Pipeline, pad: &gst::Pad, out: &Path) -> Result<()> {
    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "S24LE")
        .build();
    let chain = vec![
        make("queue")?,
        make("audioconvert")?,
        make_with("capsfilter", &[("caps", caps.to_value())])?,
        make("wavenc")?,
        make_with("filesink", &[("location", path_str(out)?.to_value())])?,
    ];
    add_chain(pipeline, pad, &chain)
}

/// Queue job for the audio half: demuxes and decodes only the audio, writes
/// `audio_<n>.wav` for every stream and records the audio artifact. Seconds,
/// not minutes; waveforms, silence and transcripts wait for this and nothing
/// else.
pub struct AudioProxyJob {
    pub src: PathBuf,
    pub key: AssetKey,
    pub paths: ProjectPaths,
    pub db: CacheDb,
    /// The source's video size when known, only to recognize a proxy made
    /// whole by the old single pass (see [`audio_ready`]).
    pub source_size: Option<(u32, u32)>,
}

impl Job for AudioProxyJob {
    fn kind(&self) -> JobKind {
        JobKind::Audio
    }
    fn asset(&self) -> AssetKey {
        self.key.clone()
    }
    /// Audio decode is cheap CPU work; it must not queue behind the video job
    /// for the GPU slot.
    fn resource(&self) -> Resource {
        Resource::Cpu
    }
    fn artifact(&self) -> Option<(ArtifactKind, String)> {
        Some((ArtifactKind::Proxy, audio_params_hash()))
    }
    fn params(&self) -> Option<serde_json::Value> {
        Some(serde_json::Value::Null)
    }
    fn run(&mut self, ctx: &JobCtx) -> std::result::Result<(), JobError> {
        let dir = proxy_dir(&self.paths, &self.key);
        let record = |dir: PathBuf| {
            self.db.put_artifact(&Artifact::ready(
                &self.key,
                ArtifactKind::Proxy,
                &audio_params_hash(),
                Some(dir),
                None,
            ))
        };
        // One build per recording at a time, across processes too (the add
        // flow, the editor preparing the episode and a transcription request
        // may all ask); the ones that waited find it done.
        let _lock = lock_part(&dir, Part::Audio, &|| ctx.is_cancelled())?;
        // Built already, or whole by the old single pass: only the record
        // may be missing.
        if audio_ready(&self.db, &self.paths, &self.key, self.source_size) {
            record(dir)?;
            return Ok(());
        }
        let report = build_part(
            &self.src,
            &dir,
            Part::Audio,
            VideoFormat::new((PROXY_WIDTH, PROXY_HEIGHT), ProxyCodec::default()),
            &|| ctx.is_cancelled(),
            &|f| ctx.progress(f, "audio"),
        )?;
        record(report.dir)?;
        Ok(())
    }
}

/// Queue job for the video half: `video.mp4` (H.264) or the legacy MJPEG
/// `video.mov`, recorded under the artifact whose hash includes the codec.
pub struct ProxyJob {
    pub src: PathBuf,
    pub key: AssetKey,
    pub paths: ProjectPaths,
    pub db: CacheDb,
    /// The source's video size when known; probed when `None`.
    pub source_size: Option<(u32, u32)>,
    /// The project's `proxy_codec` setting.
    pub codec: ProxyCodec,
    /// Build again in `codec` even when a proxy exists (`vodsmith proxies
    /// --rebuild`). Without it an existing proxy of the other codec is kept:
    /// old MJPEG proxies are not rebuilt automatically.
    pub rebuild: bool,
}

impl ProxyJob {
    fn size(&self) -> (i32, i32) {
        match self.source_size {
            Some((w, h)) => proxy_size(w, h),
            None => proxy_size_of(&self.src),
        }
    }

    /// The codec whose artifact this job stands for: `codec`, except that an
    /// existing legacy MJPEG proxy counts as done for the (default) H.264
    /// setting unless a rebuild is asked for.
    fn effective_codec(&self) -> ProxyCodec {
        let dir = proxy_dir(&self.paths, &self.key);
        let legacy = find_video_proxy(&dir).is_some_and(|p| is_mjpeg_proxy(&p));
        if !self.rebuild
            && self.codec == ProxyCodec::H264
            && legacy
            && self.db.has_ready(
                &self.key,
                ArtifactKind::Proxy,
                &video_params_hash(ProxyCodec::Mjpeg, self.source_size),
            )
        {
            ProxyCodec::Mjpeg
        } else {
            self.codec
        }
    }

    fn hash(&self, codec: ProxyCodec) -> String {
        let (w, h) = self.size();
        proxy_params_hash_for(codec, w, h)
    }
}

impl Job for ProxyJob {
    fn kind(&self) -> JobKind {
        JobKind::Proxy
    }
    fn asset(&self) -> AssetKey {
        self.key.clone()
    }
    /// Decode and encode are both heavy but the nvdec path is GPU; the queue
    /// treats video proxying as the single GPU job (Q18).
    fn resource(&self) -> Resource {
        Resource::Gpu
    }
    /// `None` (never skipped) when a rebuild is asked for or the file the
    /// record stands for is gone (a record of a codec replaced since).
    fn artifact(&self) -> Option<(ArtifactKind, String)> {
        if self.rebuild {
            return None;
        }
        let codec = self.effective_codec();
        let file = proxy_dir(&self.paths, &self.key).join(video_output_name(codec));
        file.is_file()
            .then(|| (ArtifactKind::Proxy, self.hash(codec)))
    }
    fn params(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "codec": self.codec.name(), "rebuild": self.rebuild }))
    }
    fn run(&mut self, ctx: &JobCtx) -> std::result::Result<(), JobError> {
        let dir = proxy_dir(&self.paths, &self.key);
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).map_err(|e| JobError::Failed(e.to_string()))?;
        }
        let _lock = lock_part(&dir, Part::Video, &|| ctx.is_cancelled())?;
        // Another process built it while this one waited for the lock.
        let built = self.hash(self.codec);
        if !self.rebuild
            && dir.join(video_output_name(self.codec)).is_file()
            && self.db.has_ready(&self.key, ArtifactKind::Proxy, &built)
        {
            return Ok(());
        }
        let format = VideoFormat {
            size: self.size(),
            codec: self.codec,
            force_x264: env_force_x264(),
        };
        let report = build_part(
            &self.src,
            &dir,
            Part::Video,
            format,
            &|| ctx.is_cancelled(),
            &|f| ctx.progress(f, "video proxy"),
        )?;
        self.db.put_artifact(&Artifact::ready(
            &self.key,
            ArtifactKind::Proxy,
            &self.hash(self.codec),
            Some(report.dir),
            None,
        ))?;
        // The new proxy is in place and recorded: now the old one can go. A
        // failure here only leaves the (shadowed) old file behind.
        match retire_replaced_video(&dir, self.codec) {
            Ok(freed) if freed > 0 => tracing::info!("removed the old proxy ({freed} bytes)"),
            Ok(_) => {}
            Err(e) => tracing::warn!("could not remove the old proxy: {e}"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::require_fixtures;
    use crate::testsupport::read_code;
    use crate::wav;
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_half_held_by_another_build_waits_and_the_other_half_does_not() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("proxies").join("k1");
        let held = lock_part(&dir, Part::Audio, &|| false).unwrap();
        // A second build of the same half waits (here: is cancelled while
        // waiting); the video half has its own lock.
        assert!(matches!(
            lock_part(&dir, Part::Audio, &|| true),
            Err(MediaError::Cancelled)
        ));
        drop(lock_part(&dir, Part::Video, &|| true).unwrap());
        let waiter = {
            let dir = dir.clone();
            std::thread::spawn(move || lock_part(&dir, Part::Audio, &|| false).map(|_| ()))
        };
        std::thread::sleep(std::time::Duration::from_millis(250));
        assert!(!waiter.is_finished(), "waits while the lock is held");
        drop(held);
        waiter.join().unwrap().unwrap();
        // The locks live beside the proxy directories, not in them.
        assert!(!dir.exists());
        assert!(d.path().join("proxies/.locks/k1.audio.lock").is_file());
    }

    #[test]
    fn audio_files_come_in_stream_order_with_stream_zero_first() {
        let d = tempfile::tempdir().unwrap();
        for n in [10, 2, 0, 1] {
            std::fs::write(audio_path(d.path(), n), b"x").unwrap();
        }
        std::fs::write(d.path().join("video.mov"), b"x").unwrap();
        let names: Vec<_> = audio_files(d.path())
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        // `audio_ready` trusts audio_0.wav: removed first, installed last.
        assert_eq!(
            names,
            ["audio_0.wav", "audio_1.wav", "audio_2.wav", "audio_10.wav"]
        );
    }

    #[test]
    fn proxy_size_never_enlarges_and_keeps_aspect() {
        assert_eq!(proxy_size(640, 360), (640, 360));
        assert_eq!(proxy_size(1920, 1080), (960, 540));
        assert_eq!(proxy_size(3840, 2160), (960, 540));
        assert_eq!(proxy_size(2560, 1440), (960, 540));
        assert_eq!(proxy_size(1920, 800), (960, 400));
        assert_eq!(proxy_size(1080, 1920), (304, 540));
        assert_eq!(proxy_size(641, 361), (640, 360));
        // Big sources keep the hash proxies were built with before.
        assert_eq!(
            proxy_params_hash_for_source(ProxyCodec::Mjpeg, 1920, 1080),
            proxy_params_hash(ProxyCodec::Mjpeg)
        );
        assert_ne!(
            proxy_params_hash_for_source(ProxyCodec::Mjpeg, 640, 360),
            proxy_params_hash(ProxyCodec::Mjpeg)
        );
    }

    #[test]
    fn params_hash_differs_by_codec() {
        assert_ne!(
            proxy_params_hash(ProxyCodec::H264),
            proxy_params_hash(ProxyCodec::Mjpeg)
        );
        assert_ne!(
            proxy_params_hash_for_source(ProxyCodec::H264, 640, 360),
            proxy_params_hash_for_source(ProxyCodec::H264, 1920, 1080)
        );
        // The MJPEG hash is the one proxies were cached under in older versions.
        assert_eq!(
            proxy_params_hash(ProxyCodec::Mjpeg),
            params_hash(&["proxy-v1", "mjpeg", "960x540", "q85", "s24le"])
        );
    }

    #[test]
    fn video_path_finds_mp4_and_legacy_mov() {
        let d = tempfile::tempdir().unwrap();
        assert_eq!(video_path(d.path()), d.path().join("video.mp4"));
        assert!(!video_path(d.path()).is_file());
        std::fs::write(d.path().join("video.mov"), b"x").unwrap();
        assert_eq!(video_path(d.path()), d.path().join("video.mov"));
        std::fs::write(d.path().join("video.mp4"), b"x").unwrap();
        assert_eq!(video_path(d.path()), d.path().join("video.mp4"));
    }

    /// Frame `n` of `path` as RGBA, or `None` if the file has no such frame.
    fn frame_rgba(path: &Path, n: u32, w: usize, h: usize) -> Option<Vec<u8>> {
        let out = Command::new("ffmpeg")
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(["-vf", &format!("select=eq(n\\,{n})"), "-frames:v", "1"])
            .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .output()
            .expect("run ffmpeg");
        assert!(out.status.success(), "ffmpeg failed");
        if out.stdout.is_empty() {
            return None;
        }
        assert_eq!(out.stdout.len(), w * h * 4);
        Some(out.stdout)
    }

    #[test]
    fn a_mov_proxy_frames_and_beeps() {
        // The default: H.264 (NVENC where there is one).
        check_a_mov(ProxyCodec::H264, false, "video.mp4");
    }

    #[test]
    fn a_mov_x264_fallback_frames_and_beeps() {
        // The fallback path, forced (NVENC may well be there).
        check_a_mov(ProxyCodec::H264, true, "video.mp4");
    }

    #[test]
    fn a_mov_mjpeg_proxy_frames_and_beeps() {
        check_a_mov(ProxyCodec::Mjpeg, false, "video.mov");
    }

    fn check_a_mov(codec: ProxyCodec, force_x264: bool, file: &str) {
        let fx = require_fixtures!();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("proxy");
        let report = generate_proxy_as(
            &fx.join("a.mov"),
            &dir,
            codec,
            force_x264,
            &|| false,
            &|_| {},
        )
        .unwrap();
        eprintln!(
            "a.mov proxy ({codec:?}, force_x264 {force_x264}): {:.2}s for {:.2}s media, elements {:?}",
            report.seconds, report.media_seconds, report.decoders
        );
        if codec == ProxyCodec::H264 {
            let want = if force_x264 || !have_nvenc() {
                "x264enc"
            } else {
                "nvh264enc"
            };
            assert!(
                report.decoders.iter().any(|d| d == want),
                "{want} not used: {:?}",
                report.decoders
            );
        }
        assert_eq!(video_path(&dir), dir.join(file));
        assert_eq!(report.audio_streams, 3);
        assert!(!tmp.path().join("proxy.partial").exists());

        let (w, h) = {
            let s = proxy_size(640, 360);
            (s.0 as usize, s.1 as usize)
        };
        let v = video_path(&dir);
        for n in [0u32, 59, 359] {
            let f = frame_rgba(&v, n, w, h).unwrap_or_else(|| panic!("no frame {n}"));
            assert_eq!(read_code(&f, w, w * 4), 100_000 + n, "frame {n}");
        }
        assert!(frame_rgba(&v, 360, w, h).is_none(), "extra frame");

        for i in 0..3 {
            let info = wav::read_info(&audio_path(&dir, i)).unwrap();
            assert_eq!(
                (info.channels, info.sample_rate, info.bits),
                (2, 48_000, 24)
            );
            assert_eq!(info.frames(), 6 * 48_000, "stream {i} length");
        }
        // Voice (stream 2): 50 ms 1 kHz beep at every whole second.
        let (_, x) = wav::read_channel_f32(&audio_path(&dir, 2), 0).unwrap();
        let mut onsets = vec![];
        let mut quiet = 48_000usize;
        for (i, s) in x.iter().enumerate() {
            if s.abs() > 0.04 {
                if quiet >= 9_600 {
                    onsets.push(i);
                }
                quiet = 0;
            } else {
                quiet += 1;
            }
        }
        assert_eq!(onsets.len(), 6, "{onsets:?}");
        for (k, &o) in onsets.iter().enumerate() {
            // The 1 kHz sine starts at 0, so the first loud sample is the 2nd.
            let d = o as i64 - (k * 48_000) as i64;
            assert!((0..=2).contains(&d), "beep {k} off by {d} samples");
        }
    }

    /// `(profile, pix_fmt)` of the first video stream, by ffprobe.
    fn video_profile(file: &Path) -> (String, String) {
        let out = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", "v:0"])
            .args(["-show_entries", "stream=profile,pix_fmt"])
            .args(["-of", "csv=p=0"])
            .arg(file)
            .output()
            .expect("run ffprobe");
        assert!(out.status.success(), "ffprobe failed");
        let line = String::from_utf8_lossy(&out.stdout);
        // ffprobe prints the fields in its own order: profile, pix_fmt.
        let mut f = line.trim().split(',');
        let profile = f.next().unwrap_or_default().to_string();
        let pix = f.next().unwrap_or_default().to_string();
        (profile, pix)
    }

    #[test]
    fn h264_proxies_from_a_422_source_are_high_420() {
        let fx = require_fixtures!();
        // a.mov is DNxHR LB, yuv422p.
        for force_x264 in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("proxy");
            generate_proxy_as(
                &fx.join("a.mov"),
                &dir,
                ProxyCodec::H264,
                force_x264,
                &|| false,
                &|_| {},
            )
            .unwrap();
            let (profile, pix) = video_profile(&video_path(&dir));
            eprintln!("422 source, force_x264 {force_x264}: profile {profile}, pix_fmt {pix}");
            assert_eq!(pix, "yuv420p", "force_x264 {force_x264}");
            assert_eq!(profile, "High", "force_x264 {force_x264}");
            // NVDEC takes it (4:4:4 would fail to negotiate).
            if gst::ElementFactory::find("nvh264dec").is_some() {
                let loc = format!("location={}", video_path(&dir).display());
                let out = Command::new("gst-launch-1.0")
                    .args(["-q", "filesrc", &loc, "!", "qtdemux", "!", "h264parse"])
                    .args(["!", "nvh264dec", "!", "fakesink"])
                    .output()
                    .expect("run gst-launch-1.0");
                assert!(out.status.success(), "nvh264dec: {:?}", out);
            }
        }
    }

    #[test]
    fn hevc_proxy() {
        let fx = require_fixtures!();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("p");
        let r = generate_proxy(&fx.join("hevc.mkv"), &dir, &|| false, &|_| {}).unwrap();
        eprintln!("hevc decoders: {:?}", r.decoders);
        let nv = gst::ElementFactory::find("nvh265dec").is_some();
        if nv && !r.decoders.iter().any(|d| d == "nvh265dec") {
            eprintln!("note: nvh265dec available but a CPU decoder was used");
        }
        assert_eq!(r.audio_streams, 2);
        assert!(video_path(&dir).exists());
        let info = wav::read_info(&audio_path(&dir, 1)).unwrap();
        assert_eq!((info.channels, info.sample_rate), (1, 48_000));
    }

    #[test]
    fn cancel_leaves_no_output() {
        let fx = require_fixtures!();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("p");
        let flag = AtomicBool::new(false);
        let polls = std::cell::Cell::new(0);
        let r = generate_proxy(
            &fx.join("a.mov"),
            &dir,
            &|| {
                polls.set(polls.get() + 1);
                if polls.get() > 1 {
                    flag.store(true, Ordering::Relaxed);
                }
                flag.load(Ordering::Relaxed)
            },
            &|_| {},
        );
        assert!(matches!(r, Err(MediaError::Cancelled)), "{r:?}");
        assert!(!dir.exists());
        assert!(!tmp.path().join("p.partial").exists());
    }

    #[test]
    fn missing_source_errors_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("p");
        assert!(generate_proxy(Path::new("/no/such.mkv"), &dir, &|| false, &|_| {}).is_err());
        assert!(!dir.exists() && !tmp.path().join("p.partial").exists());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn proxy_job_records_artifact_and_is_skipped_next_time() {
        let fx = require_fixtures!();
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path());
        let db = CacheDb::open(&paths).unwrap();
        let src = fx.join("b.mov");
        let key = crate::cache::asset_key(&src).unwrap();
        let q = crate::jobs::JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
        let mk = || ProxyJob {
            src: src.clone(),
            key: key.clone(),
            paths: paths.clone(),
            db: db.clone(),
            source_size: None,
            codec: ProxyCodec::H264,
            rebuild: false,
        };
        let id = q.submit(mk());
        assert_eq!(q.wait(id).await.unwrap().state, crate::jobs::JobState::Done);
        let v = crate::probe::probe(&src).unwrap().video.unwrap();
        let expected_hash = proxy_params_hash_for_source(ProxyCodec::H264, v.width, v.height);
        let a = db
            .get_artifact(&key, ArtifactKind::Proxy, &expected_hash)
            .unwrap()
            .unwrap();
        assert_eq!(a.path.as_deref(), Some(proxy_dir(&paths, &key).as_path()));
        assert!(video_path(&proxy_dir(&paths, &key)).exists());
        let id = q.submit(mk());
        assert_eq!(
            q.wait(id).await.unwrap().state,
            crate::jobs::JobState::Skipped
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn legacy_mjpeg_proxy_is_kept_until_rebuilt_and_codecs_switch() {
        use crate::jobs::JobState;
        let fx = require_fixtures!();
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path());
        let db = CacheDb::open(&paths).unwrap();
        let src = fx.join("b.mov");
        let key = crate::cache::asset_key(&src).unwrap();
        let dir = proxy_dir(&paths, &key);
        let q = crate::jobs::JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
        let size = Some((640u32, 360u32));
        let mk = |codec, rebuild| ProxyJob {
            src: src.clone(),
            key: key.clone(),
            paths: paths.clone(),
            db: db.clone(),
            source_size: size,
            codec,
            rebuild,
        };
        let run = |job: ProxyJob| {
            let q = q.clone();
            async move {
                let id = q.submit(job);
                q.wait(id).await.unwrap().state
            }
        };

        // A proxy made by an older version: video.mov and the MJPEG artifact.
        assert_eq!(run(mk(ProxyCodec::Mjpeg, false)).await, JobState::Done);
        assert!(dir.join("video.mov").is_file() && !dir.join("video.mp4").exists());
        assert!(video_ready(&db, &paths, &key, size));
        // The default (H.264) job leaves it alone: not rebuilt automatically.
        assert_eq!(run(mk(ProxyCodec::H264, false)).await, JobState::Skipped);
        assert_eq!(video_path(&dir), dir.join("video.mov"));
        // --rebuild converts it, replacing the file.
        assert_eq!(run(mk(ProxyCodec::H264, true)).await, JobState::Done);
        assert_eq!(video_path(&dir), dir.join("video.mp4"));
        assert!(!dir.join("video.mov").exists());
        assert!(video_ready(&db, &paths, &key, size));
        assert_eq!(run(mk(ProxyCodec::H264, false)).await, JobState::Skipped);
        // Choosing MJPEG again builds it even though its old record is there.
        assert_eq!(run(mk(ProxyCodec::Mjpeg, false)).await, JobState::Done);
        assert_eq!(video_path(&dir), dir.join("video.mov"));
        assert!(!dir.join("video.mp4").exists());
    }

    /// A project holding `src` as the one asset, for the upgrade helpers.
    fn project_of(src: &Path, key: &str, size: (u32, u32)) -> vodsmith_core::model::Project {
        let mut p = vodsmith_core::testutil::project_with_assets();
        p.assets.truncate(1);
        let a = &mut p.assets[0];
        a.path = src.to_owned();
        a.cache_key = key.into();
        let v = a.video.as_mut().unwrap();
        (v.width, v.height) = size;
        p
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn upgrade_rebuild_swaps_the_proxy_and_deletes_the_old_one_after() {
        use crate::jobs::JobState;
        let fx = require_fixtures!();
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path());
        let db = CacheDb::open(&paths).unwrap();
        let src = fx.join("b.mov");
        let key = crate::cache::asset_key(&src).unwrap();
        let dir = proxy_dir(&paths, &key);
        let q = crate::jobs::JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
        let v = crate::probe::probe(&src).unwrap().video.unwrap();
        let project = project_of(&src, &key, (v.width, v.height));
        // An old MJPEG proxy.
        let id = q.submit(ProxyJob {
            src: src.clone(),
            key: key.clone(),
            paths: paths.clone(),
            db: db.clone(),
            source_size: Some((v.width, v.height)),
            codec: ProxyCodec::Mjpeg,
            rebuild: false,
        });
        assert_eq!(q.wait(id).await.unwrap().state, JobState::Done);
        let scan = crate::upgrade::scan(&project, &paths);
        assert_eq!(scan.upgradable.len(), 1);
        let old_bytes = scan.old_bytes();
        assert!(old_bytes > 0);

        let ids = crate::upgrade::queue_rebuild(&q, &db, &paths, &project, &scan);
        assert_eq!(ids.len(), 1);
        // Queued again while the first is unfinished: not doubled.
        assert!(crate::upgrade::queue_rebuild(&q, &db, &paths, &project, &scan).is_empty());
        assert_eq!(q.wait(ids[0]).await.unwrap().state, JobState::Done);
        assert_eq!(video_path(&dir), dir.join("video.mp4"));
        assert!(!dir.join("video.mov").exists());
        assert_eq!(crate::upgrade::freed_since(&scan), old_bytes);
        assert!(crate::upgrade::scan(&project, &paths).is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_or_cancelled_rebuild_keeps_the_old_proxy() {
        use crate::jobs::JobState;
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path());
        let db = CacheDb::open(&paths).unwrap();
        let key = "deadbeef".to_string();
        let dir = proxy_dir(&paths, &key);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("video.mov"), b"old proxy").unwrap();
        let q = crate::jobs::JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
        let job = |src: &str| ProxyJob {
            src: src.into(),
            key: key.clone(),
            paths: paths.clone(),
            db: db.clone(),
            source_size: Some((640, 360)),
            codec: ProxyCodec::H264,
            rebuild: true,
        };
        // Fails: the source cannot be decoded.
        let id = q.submit(job("/no/such/original.mkv"));
        assert!(matches!(
            q.wait(id).await.unwrap().state,
            JobState::Failed(_)
        ));
        assert_eq!(std::fs::read(dir.join("video.mov")).unwrap(), b"old proxy");
        assert!(!dir.join("video.mp4").exists());
        // Cancelled before it starts.
        q.set_paused(true);
        let id = q.submit(job("/no/such/original.mkv"));
        q.cancel(id);
        q.set_paused(false);
        assert_eq!(q.wait(id).await.unwrap().state, JobState::Cancelled);
        assert_eq!(std::fs::read(dir.join("video.mov")).unwrap(), b"old proxy");
    }
}
