//! Visual activity and loading-screen detection.
//!
//! The proxy video is decoded at a reduced rate (every 6th frame of a 60 fps
//! source, 10 fps) and scaled to 160x90 gray. Per sample we keep the mean
//! absolute difference to the previous sample (0..1), the luma variance and
//! the mean luma (0..1 scale). From those curves we derive:
//!
//! - low-activity ranges: difference below a threshold for a minimum time,
//! - static/loading-like ranges: near-uniform, near-black or near-white frames
//!   (low variance / extreme mean) for a minimum time, and
//! - scene changes: difference spikes.
//!
//! Cache blob layout (little-endian):
//!
//! ```text
//! u32 version (1) | u32 samples | u32 low | u32 static | u32 scenes
//! samples x (i64 pts_ns, f32 diff, f32 variance, f32 mean)
//! low x (i64 start, i64 end) | static x (i64 start, i64 end)
//! scenes x (i64 pts_ns, f32 diff)
//! ```

use std::path::{Path, PathBuf};

use gst::prelude::*;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::time::{Ns, Range};

use crate::cache::{Artifact, ArtifactKind, ArtifactStatus, CacheDb, params_hash};
use crate::error::{MediaError, Result};
use crate::jobs::{AssetKey, Job, JobCtx, JobError, JobKind, Resource};
use crate::proxy::{proxy_dir, video_path};

const VERSION: u32 = 1;
const HEADER: usize = 20;
pub const WIDTH: usize = 160;
pub const HEIGHT: usize = 90;
pub const SAMPLE_FPS: i32 = 10;
const SAMPLE_INTERVAL_NS: i64 = 1_000_000_000 / SAMPLE_FPS as i64;
/// Frame timestamps jitter by up to a frame; accept a frame this early so a
/// 60 fps source samples every 6th frame rather than every 7th.
const SAMPLE_SLACK_NS: i64 = 8_000_000;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ActivityParams {
    /// Difference below this is "low activity".
    pub low_diff: f32,
    pub low_min: Ns,
    /// Luma variance below this is "near-uniform".
    pub static_var: f32,
    /// Mean luma below / above these is "near-black" / "near-white".
    pub dark_mean: f32,
    pub bright_mean: f32,
    pub static_min: Ns,
    /// Difference above this (and a local maximum within +-0.5 s) is a scene
    /// change. 0.06 is tuned on dark WoW footage, where a teleport/cut peaks
    /// near 0.1 and camera pans stay below 0.04.
    pub scene_diff: f32,
}

impl Default for ActivityParams {
    fn default() -> Self {
        ActivityParams {
            low_diff: 0.004,
            low_min: Ns(3_000_000_000),
            static_var: 0.0005,
            dark_mean: 0.04,
            bright_mean: 0.96,
            static_min: Ns(2_000_000_000),
            scene_diff: 0.06,
        }
    }
}

impl ActivityParams {
    pub fn hash(&self) -> String {
        params_hash(&[
            "activity-v1",
            &SAMPLE_FPS.to_string(),
            &self.low_diff.to_string(),
            &self.low_min.0.to_string(),
            &self.static_var.to_string(),
            &self.dark_mean.to_string(),
            &self.bright_mean.to_string(),
            &self.static_min.0.to_string(),
            &self.scene_diff.to_string(),
        ])
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub pts: Ns,
    /// Mean absolute difference to the previous sample, 0..1 (0 for the first).
    pub diff: f32,
    /// Luma variance on the 0..1 scale.
    pub variance: f32,
    /// Mean luma, 0..1.
    pub mean: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SceneChange {
    pub pts: Ns,
    pub diff: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActivityResult {
    pub samples: Vec<Sample>,
    pub low_activity: Vec<Range>,
    pub static_like: Vec<Range>,
    pub scenes: Vec<SceneChange>,
}

/// Mean absolute difference of two equal-length gray frames, 0..1.
pub fn mean_abs_diff(a: &[u8], b: &[u8]) -> f32 {
    debug_assert_eq!(a.len(), b.len());
    if a.is_empty() {
        return 0.0;
    }
    let sum: u64 = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y) as u64).sum();
    sum as f32 / (a.len() as f32 * 255.0)
}

/// `(mean, variance)` of a gray frame on the 0..1 scale.
pub fn luma_stats(f: &[u8]) -> (f32, f32) {
    if f.is_empty() {
        return (0.0, 0.0);
    }
    let n = f.len() as f64;
    let (mut s, mut s2) = (0u64, 0u64);
    for &v in f {
        s += v as u64;
        s2 += v as u64 * v as u64;
    }
    let mean = s as f64 / n;
    let var = (s2 as f64 / n - mean * mean).max(0.0);
    ((mean / 255.0) as f32, (var / (255.0 * 255.0)) as f32)
}

/// Runs of consecutive samples where `pred` holds that last at least `min`.
/// A run spans from its first sample to the first sample after it (or the end
/// of the last sample's interval when it runs to the end).
fn runs(samples: &[Sample], interval: Ns, min: Ns, pred: impl Fn(&Sample) -> bool) -> Vec<Range> {
    let mut out = vec![];
    let mut start: Option<usize> = None;
    let close = |s: usize, end: Ns, out: &mut Vec<Range>| {
        let r = Range::new(samples[s].pts, end);
        if r.len() >= min {
            out.push(r);
        }
    };
    for (i, s) in samples.iter().enumerate() {
        match (start, pred(s)) {
            (None, true) => start = Some(i),
            (Some(st), false) => {
                close(st, s.pts, &mut out);
                start = None;
            }
            _ => {}
        }
    }
    if let (Some(st), Some(last)) = (start, samples.last()) {
        close(st, Ns(last.pts.0 + interval.0), &mut out);
    }
    out
}

/// Derives ranges and scene changes from the per-sample curves.
pub fn derive(samples: Vec<Sample>, p: &ActivityParams) -> ActivityResult {
    let interval = Ns(1_000_000_000 / SAMPLE_FPS as i64);
    // The first sample has no predecessor, so its diff is meaningless: skip it
    // for low-activity (it may merge into the run that follows).
    let low_activity = runs(&samples, interval, p.low_min, |s| s.diff < p.low_diff);
    let static_like = runs(&samples, interval, p.static_min, |s| {
        s.variance < p.static_var || s.mean < p.dark_mean || s.mean > p.bright_mean
    });
    let scenes = samples
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(i, s)| {
            s.diff > p.scene_diff && {
                let (lo, hi) = (i.saturating_sub(5).max(1), (i + 6).min(samples.len()));
                samples[lo..hi].iter().all(|o| o.diff <= s.diff)
            }
        })
        .map(|(_, s)| SceneChange {
            pts: s.pts,
            diff: s.diff,
        })
        .collect();
    ActivityResult {
        samples,
        low_activity,
        static_like,
        scenes,
    }
}

impl ActivityResult {
    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(HEADER + self.samples.len() * 20);
        for x in [
            VERSION,
            self.samples.len() as u32,
            self.low_activity.len() as u32,
            self.static_like.len() as u32,
            self.scenes.len() as u32,
        ] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        for s in &self.samples {
            v.extend_from_slice(&s.pts.0.to_le_bytes());
            for f in [s.diff, s.variance, s.mean] {
                v.extend_from_slice(&f.to_le_bytes());
            }
        }
        for r in self.low_activity.iter().chain(&self.static_like) {
            v.extend_from_slice(&r.start.0.to_le_bytes());
            v.extend_from_slice(&r.end.0.to_le_bytes());
        }
        for s in &self.scenes {
            v.extend_from_slice(&s.pts.0.to_le_bytes());
            v.extend_from_slice(&s.diff.to_le_bytes());
        }
        v
    }

    pub fn decode(b: &[u8]) -> Result<ActivityResult> {
        let bad = |m: &str| MediaError::Invalid(format!("activity blob: {m}"));
        if b.len() < HEADER {
            return Err(bad("too short"));
        }
        let u = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        if u(0) != VERSION {
            return Err(bad("unknown version"));
        }
        let (ns, nl, nt, nc) = (u(4) as usize, u(8) as usize, u(12) as usize, u(16) as usize);
        if b.len() != HEADER + ns * 20 + (nl + nt) * 16 + nc * 12 {
            return Err(bad("length mismatch"));
        }
        let i = |o: usize| i64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let f = |o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let mut o = HEADER;
        let samples = (0..ns)
            .map(|k| {
                let p = o + k * 20;
                Sample {
                    pts: Ns(i(p)),
                    diff: f(p + 8),
                    variance: f(p + 12),
                    mean: f(p + 16),
                }
            })
            .collect();
        o += ns * 20;
        let range = |k: usize| Range::new(Ns(i(o + k * 16)), Ns(i(o + k * 16 + 8)));
        let low_activity = (0..nl).map(range).collect();
        let static_like = (nl..nl + nt).map(range).collect();
        o += (nl + nt) * 16;
        let scenes = (0..nc)
            .map(|k| SceneChange {
                pts: Ns(i(o + k * 12)),
                diff: f(o + k * 12 + 8),
            })
            .collect();
        Ok(ActivityResult {
            samples,
            low_activity,
            static_like,
            scenes,
        })
    }

    pub fn load(
        db: &CacheDb,
        key: &str,
        params: &ActivityParams,
    ) -> Result<Option<ActivityResult>> {
        match db.get_artifact(key, ArtifactKind::Activity, &params.hash())? {
            Some(Artifact {
                data: Some(d),
                status: ArtifactStatus::Ready,
                ..
            }) => Ok(Some(ActivityResult::decode(&d)?)),
            _ => Ok(None),
        }
    }
}

/// Decodes `video` (the video proxy, H.264 `video.mp4` or legacy MJPEG
/// `video.mov`) at 10 fps / 160x90 gray and returns the per-sample curves. `cancelled` is polled per frame.
pub fn sample_video(
    video: &Path,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<Vec<Sample>> {
    crate::init()?;
    let location = video
        .to_str()
        .ok_or_else(|| MediaError::Invalid(format!("non-UTF-8 path {}", video.display())))?;
    // The legacy proxy is intra-only MJPEG, so frames that are not sampled can
    // be dropped *before* the decoder (the expensive step): a probe on `thin`
    // passes one buffer per sample interval and drops the rest. An H.264 proxy
    // has inter frames: every frame is decoded (by `nvh264dec`, cheap at
    // 960x540) and the probe thins the decoded frames instead.
    let decode = if crate::proxy::is_mjpeg_proxy(video) {
        "identity name=thin ! jpegdec"
    } else {
        "decodebin ! identity name=thin"
    };
    let desc = format!(
        "filesrc name=src ! qtdemux name=d d.video_0 ! {decode} ! \
         videoconvertscale ! video/x-raw,format=GRAY8,width={WIDTH},height={HEIGHT} ! \
         appsink name=sink sync=false"
    );
    let pipeline = gst::parse::launch(&desc)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| MediaError::Gst("activity pipeline is not a pipeline".into()))?;
    let missing = || MediaError::Gst("activity pipeline element missing".into());
    pipeline
        .by_name("src")
        .ok_or_else(missing)?
        .set_property("location", location);
    let sink = pipeline
        .by_name("sink")
        .ok_or_else(missing)?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| missing())?;
    let thin = pipeline
        .by_name("thin")
        .ok_or_else(missing)?
        .static_pad("sink")
        .ok_or_else(missing)?;
    let next = std::sync::Mutex::new(i64::MIN);
    thin.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let Some(gst::PadProbeData::Buffer(buf)) = &info.data else {
            return gst::PadProbeReturn::Ok;
        };
        let Some(pts) = buf.pts() else {
            return gst::PadProbeReturn::Ok;
        };
        let pts = pts.nseconds() as i64;
        let mut next = next.lock().unwrap();
        if pts >= *next {
            *next = pts + SAMPLE_INTERVAL_NS - SAMPLE_SLACK_NS;
            gst::PadProbeReturn::Ok
        } else {
            gst::PadProbeReturn::Drop
        }
    });
    let result = pull_samples(&pipeline, &sink, cancelled, progress);
    let _ = pipeline.set_state(gst::State::Null);
    result
}

fn pull_samples(
    pipeline: &gst::Pipeline,
    sink: &gst_app::AppSink,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<Vec<Sample>> {
    pipeline.set_state(gst::State::Playing)?;
    let mut samples: Vec<Sample> = vec![];
    let mut prev: Vec<u8> = vec![];
    let mut duration: Option<u64> = None;
    loop {
        if cancelled() {
            return Err(MediaError::Cancelled);
        }
        let Some(sample) = sink.try_pull_sample(gst::ClockTime::from_mseconds(100)) else {
            if sink.is_eos() {
                break;
            }
            // Surface pipeline errors instead of spinning.
            if let Some(bus) = pipeline.bus()
                && let Some(m) = bus.pop_filtered(&[gst::MessageType::Error])
                && let gst::MessageView::Error(e) = m.view()
            {
                return Err(MediaError::Gst(format!("{} ({:?})", e.error(), e.debug())));
            }
            continue;
        };
        let Some(buf) = sample.buffer() else { continue };
        let map = buf
            .map_readable()
            .map_err(|e| MediaError::Gst(e.to_string()))?;
        let data = map.as_slice();
        if data.len() != WIDTH * HEIGHT {
            return Err(MediaError::Invalid(format!(
                "activity frame is {} bytes, expected {}",
                data.len(),
                WIDTH * HEIGHT
            )));
        }
        let pts = buf.pts().map(|t| t.nseconds() as i64).unwrap_or_else(|| {
            samples
                .last()
                .map(|s| s.pts.0 + 1_000_000_000 / SAMPLE_FPS as i64)
                .unwrap_or(0)
        });
        let (mean, variance) = luma_stats(data);
        let diff = if prev.is_empty() {
            0.0
        } else {
            mean_abs_diff(&prev, data)
        };
        samples.push(Sample {
            pts: Ns(pts),
            diff,
            variance,
            mean,
        });
        prev.clear();
        prev.extend_from_slice(data);
        if samples.len().is_multiple_of(64) {
            if duration.is_none() {
                duration = pipeline
                    .query_duration::<gst::ClockTime>()
                    .map(|d| d.nseconds().max(1));
            }
            if let Some(d) = duration {
                progress((pts as f64 / d as f64).min(1.0) as f32);
            }
        }
    }
    // An error may have ended the stream rather than EOS.
    if let Some(bus) = pipeline.bus()
        && let Some(m) = bus.pop_filtered(&[gst::MessageType::Error])
        && let gst::MessageView::Error(e) = m.view()
    {
        return Err(MediaError::Gst(format!("{} ({:?})", e.error(), e.debug())));
    }
    progress(1.0);
    Ok(samples)
}

/// Full analysis of a proxy video.
pub fn analyze(
    video: &Path,
    p: &ActivityParams,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<ActivityResult> {
    Ok(derive(sample_video(video, cancelled, progress)?, p))
}

/// Queue job: activity curves for an already-proxied asset.
pub struct ActivityJob {
    pub key: AssetKey,
    pub params: ActivityParams,
    pub video: PathBuf,
    pub db: CacheDb,
}

impl ActivityJob {
    pub fn new(
        paths: &ProjectPaths,
        db: CacheDb,
        key: &str,
        params: ActivityParams,
    ) -> ActivityJob {
        ActivityJob {
            key: key.to_string(),
            params,
            video: video_path(&proxy_dir(paths, key)),
            db,
        }
    }
}

impl Job for ActivityJob {
    fn kind(&self) -> JobKind {
        JobKind::Activity
    }
    fn asset(&self) -> AssetKey {
        self.key.clone()
    }
    /// MJPEG decode is CPU work.
    fn resource(&self) -> Resource {
        Resource::Cpu
    }
    fn artifact(&self) -> Option<(ArtifactKind, String)> {
        Some((ArtifactKind::Activity, self.params.hash()))
    }
    fn params(&self) -> Option<serde_json::Value> {
        serde_json::to_value(self.params).ok()
    }
    fn run(&mut self, ctx: &JobCtx) -> std::result::Result<(), JobError> {
        let r = analyze(&self.video, &self.params, &|| ctx.is_cancelled(), &|f| {
            ctx.progress(f, "activity")
        })?;
        self.db.put_artifact(&Artifact::ready(
            &self.key,
            ArtifactKind::Activity,
            &self.params.hash(),
            None,
            Some(r.encode()),
        ))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::require_fixtures;
    use std::time::Instant;

    fn s(i: i64, diff: f32, variance: f32, mean: f32) -> Sample {
        Sample {
            pts: Ns(i * 100_000_000),
            diff,
            variance,
            mean,
        }
    }

    #[test]
    fn diff_and_stats() {
        assert_eq!(mean_abs_diff(&[0, 0], &[0, 0]), 0.0);
        assert_eq!(mean_abs_diff(&[0, 255], &[255, 0]), 1.0);
        assert!((mean_abs_diff(&[0, 0], &[51, 0]) - 0.1).abs() < 1e-6);
        let (m, v) = luma_stats(&[100; 16]);
        assert!((m - 100.0 / 255.0).abs() < 1e-6 && v < 1e-9);
        let (m, v) = luma_stats(&[0, 255]);
        assert!((m - 0.5).abs() < 1e-6 && (v - 0.25).abs() < 1e-6);
    }

    #[test]
    fn derives_ranges_and_scenes() {
        let p = ActivityParams::default();
        let mut v = vec![];
        // 0-1 s moving, 1-5 s still textured (low activity), cut at 5 s,
        // 5-6 s moving, 6-9 s black (static), then moving.
        for i in 0..100 {
            let (d, var, mean) = match i {
                0..=9 => (0.05, 0.05, 0.5),
                10..=49 => (0.0005, 0.05, 0.5),
                50 => (0.6, 0.05, 0.4),
                51..=59 => (0.05, 0.05, 0.4),
                60..=89 => (0.0, 0.0, 0.01),
                _ => (0.05, 0.05, 0.5),
            };
            v.push(s(i, d, var, mean));
        }
        let r = derive(v, &p);
        assert_eq!(
            r.low_activity,
            vec![
                Range::new(Ns(1_000_000_000), Ns(5_000_000_000)),
                Range::new(Ns(6_000_000_000), Ns(9_000_000_000)),
            ]
        );
        assert_eq!(
            r.static_like,
            vec![Range::new(Ns(6_000_000_000), Ns(9_000_000_000))]
        );
        assert_eq!(r.scenes.len(), 1);
        assert_eq!(r.scenes[0].pts, Ns(5_000_000_000));
        assert_eq!(ActivityResult::decode(&r.encode()).unwrap(), r);
    }

    #[test]
    fn short_runs_are_dropped() {
        let v: Vec<Sample> = (0..40)
            .map(|i| {
                if (10..30).contains(&i) {
                    s(i, 0.0, 0.0, 0.0) // 2 s: static yes (>= 2 s), low no (< 3 s)
                } else {
                    s(i, 0.1, 0.05, 0.5)
                }
            })
            .collect();
        let r = derive(v, &ActivityParams::default());
        assert!(r.low_activity.is_empty());
        assert_eq!(r.static_like.len(), 1);
    }

    #[test]
    fn fixture_has_motion() {
        use vodsmith_core::model::ProxyCodec;
        let dir = require_fixtures!();
        // The legacy MJPEG proxy and the H.264 one both work.
        for codec in [ProxyCodec::Mjpeg, ProxyCodec::H264] {
            let tmp = tempfile::tempdir().unwrap();
            let proxy = tmp.path().join("p");
            crate::proxy::generate_proxy_as(
                &dir.join("a.mov"),
                &proxy,
                codec,
                false,
                &|| false,
                &|_| {},
            )
            .unwrap();
            let r = analyze(
                &video_path(&proxy),
                &ActivityParams::default(),
                &|| false,
                &|_| {},
            )
            .unwrap();
            // 6 s at 10 fps.
            assert!(
                (55..=62).contains(&r.samples.len()),
                "{codec:?}: {}",
                r.samples.len()
            );
            let mean_diff: f32 = r.samples.iter().skip(1).map(|s| s.diff).sum::<f32>()
                / (r.samples.len() - 1) as f32;
            assert!(mean_diff > 0.0, "synthetic clip must show motion");
            assert!(r.samples.windows(2).all(|w| w[1].pts > w[0].pts));
            // 10 fps: samples are ~100 ms apart.
            let dt = (r.samples[1].pts.0 - r.samples[0].pts.0) as f64 / 1e9;
            assert!((dt - 0.1).abs() < 0.01, "{codec:?}: {dt}");
        }
    }

    /// A real recording's video proxy (`$VODSMITH_REAL_PROXY_VIDEO`, e.g.
    /// `<project>/.vodsmith/proxies/<recording>/video.mov`). Writes a CSV of
    /// the curves to `$VODSMITH_ACTIVITY_CSV` if set.
    #[test]
    #[ignore = "needs a real recording proxy: set VODSMITH_REAL_PROXY_VIDEO"]
    fn real_recording() {
        let v = &crate::real_test_file("VODSMITH_REAL_PROXY_VIDEO");
        let t = Instant::now();
        let r = analyze(v, &ActivityParams::default(), &|| false, &|_| {}).unwrap();
        let el = t.elapsed().as_secs_f64();
        let media = r.samples.last().unwrap().pts.as_secs_f64();
        eprintln!(
            "activity: {media:.0}s video in {el:.1}s ({:.1}x realtime); {} samples, {} low, {} static, {} scenes",
            media / el,
            r.samples.len(),
            r.low_activity.len(),
            r.static_like.len(),
            r.scenes.len()
        );
        for g in &r.static_like {
            eprintln!("  static {} - {}", g.start.to_clock(), g.end.to_clock());
        }
        for g in &r.low_activity {
            eprintln!("  low    {} - {}", g.start.to_clock(), g.end.to_clock());
        }
        if let Some(p) = std::env::var_os("VODSMITH_ACTIVITY_CSV") {
            let mut out = String::from("t,diff,var,mean\n");
            for s in &r.samples {
                out += &format!(
                    "{:.1},{:.5},{:.5},{:.4}\n",
                    s.pts.as_secs_f64(),
                    s.diff,
                    s.variance,
                    s.mean
                );
            }
            std::fs::write(p, out).unwrap();
        }
    }
}
