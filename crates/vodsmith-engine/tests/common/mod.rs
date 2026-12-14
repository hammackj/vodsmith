//! Shared helpers for the engine fixture tests.

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

use std::time::{Duration, Instant};
use vodsmith_core::model::ProxyCodec;
use vodsmith_core::model::{
    Asset, AssetId, AudioRole, AudioStreamInfo, Clip, ClipId, Project, ProjectSettings, TrackId,
    VideoStreamInfo,
};
use vodsmith_core::testutil::{A1, A2, V1, secs};
use vodsmith_core::time::{FrameRate, Ns};
use vodsmith_engine::{
    AudioOutput, Cmd, EngineConfig, EngineHandle, Event, SeekMode, proxy_resolver, spawn,
};
use vodsmith_media::proxy::generate_proxy_as;
use vodsmith_media::testsupport::read_code;

pub const FPS: FrameRate = FrameRate::new(60, 1);
pub const A_BASE: u32 = 100_000;
pub const B_BASE: u32 = 300_000;

pub static SERIAL: Mutex<()> = Mutex::new(());

pub fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Proxies for `a.mov` and `b.mov` (keys "a" and "b"), generated once and
/// cached under the target dir's tmp (keyed by the fixtures' size and mtime).
///
/// Not a `TempDir` in a static: statics are never dropped, so that leaked
/// about 40 MB of proxies into `/tmp` on every test binary run.
pub fn proxies(fixtures: &std::path::Path) -> PathBuf {
    proxies_as(fixtures, ProxyCodec::H264)
}

/// Like [`proxies`] with the codec given: the default H.264 `video.mp4`
/// proxies, or the legacy MJPEG `video.mov` ones.
pub fn proxies_as(fixtures: &std::path::Path, codec: ProxyCodec) -> PathBuf {
    static H264: OnceLock<PathBuf> = OnceLock::new();
    static MJPEG: OnceLock<PathBuf> = OnceLock::new();
    let cell = match codec {
        ProxyCodec::H264 => &H264,
        ProxyCodec::Mjpeg => &MJPEG,
    };
    cell.get_or_init(|| {
        let stamp = ["a", "b"]
            .iter()
            .map(|k| {
                let m = std::fs::metadata(fixtures.join(format!("{k}.mov"))).expect("fixture");
                let mtime = m
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                format!("{}-{mtime}", m.len())
            })
            .collect::<Vec<_>>()
            .join("-")
            + "-"
            + codec.name();
        let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
        let root = base.join(format!("engine-proxies-{stamp}"));
        if root.is_dir() {
            return root;
        }
        // Generate next to the final place and rename, so test binaries
        // running at the same time never see a half-written cache.
        std::fs::create_dir_all(&base).unwrap();
        let tmp = tempfile::tempdir_in(&base).unwrap();
        for key in ["a", "b"] {
            generate_proxy_as(
                &fixtures.join(format!("{key}.mov")),
                &tmp.path().join(key),
                codec,
                false,
                &|| false,
                &|_| {},
            )
            .unwrap_or_else(|e| panic!("proxy {key}: {e}"));
        }
        // Losing the race to another process is fine: its copy is identical.
        if std::fs::rename(tmp.path(), &root).is_ok() {
            let _ = tmp.keep();
        }
        root
    })
    .clone()
}

/// Ends the test process if a player test makes no progress for
/// `VODSMITH_TEST_WATCHDOG_SECS` (default 60) seconds. Every wait in the tests
/// has its own timeout, so the only way to stall that long is the engine
/// thread blocking forever: the test then panics, and dropping the
/// `EngineHandle` joins the stuck thread, which used to hang `check.sh`.
pub struct Watchdog {
    last: std::sync::Arc<std::sync::atomic::AtomicU64>,
    t0: Instant,
    _stop: std::sync::mpsc::Sender<()>,
}

impl Watchdog {
    pub fn new() -> Watchdog {
        use std::sync::atomic::Ordering;
        let limit = std::env::var("VODSMITH_TEST_WATCHDOG_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60u64);
        let test = std::thread::current()
            .name()
            .unwrap_or("<unnamed>")
            .to_string();
        let last = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (stop, rx) = std::sync::mpsc::channel::<()>();
        let t0 = Instant::now();
        let seen = last.clone();
        std::thread::Builder::new()
            .name("watchdog".into())
            .spawn(move || {
                while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                    rx.recv_timeout(Duration::from_secs(1))
                {
                    let idle = t0.elapsed().as_secs() - seen.load(Ordering::Relaxed);
                    if idle < limit {
                        continue;
                    }
                    let log = match std::env::var("GST_DEBUG_FILE") {
                        Ok(f) => format!("GStreamer debug log: {f}"),
                        Err(_) => "rerun with GST_DEBUG=nlecomposition:6,GST_PADS:4 \
                                   GST_DEBUG_FILE=<path> for a GStreamer log"
                            .to_string(),
                    };
                    // Straight to stderr: `eprintln!` here would go to the
                    // test's captured output, which is lost on exit.
                    use std::io::Write;
                    let _ = writeln!(
                        std::io::stderr(),
                        "\nWATCHDOG: test `{test}` made no progress for {idle} s; the engine \
                         thread is probably deadlocked. Exiting instead of hanging. {log}\n"
                    );
                    std::process::exit(101);
                }
            })
            .expect("watchdog thread");
        Watchdog {
            last,
            t0,
            _stop: stop,
        }
    }

    /// Records progress.
    pub fn pet(&self) {
        self.last.store(
            self.t0.elapsed().as_secs(),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
}

pub fn asset(id: u64, key: &str) -> Asset {
    Asset {
        id: AssetId(id),
        path: format!("/fixtures/{key}.mov").into(),
        cache_key: key.into(),
        duration: secs(6),
        video: Some(VideoStreamInfo {
            width: 640,
            height: 360,
            fps: FPS,
            codec: "dnxhd".into(),
        }),
        audio: (0..3)
            .map(|index| AudioStreamInfo {
                index,
                title: None,
                channels: 2,
                sample_rate: 48_000,
                role: AudioRole::Other,
            })
            .collect(),
        recorded_at: None,
        content_key: None,
        size: None,
        recorded_start: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn clip(
    id: u64,
    track: TrackId,
    asset: u64,
    stream: Option<u32>,
    start: i64,
    inp: i64,
    dur: i64,
) -> Clip {
    Clip {
        id: ClipId(id),
        track,
        asset: AssetId(asset),
        stream_index: stream,
        source_in: secs(inp),
        duration: secs(dur),
        timeline_start: secs(start),
        gain: 1.0,
        fade_in: Ns::ZERO,
        fade_out: Ns::ZERO,
        link_group: None,
        label: None,
        content: vodsmith_core::model::ClipContent::Media,
        speed: Default::default(),
        speed_audio: Default::default(),
        jl: Default::default(),
    }
}

/// Two clips (A then B) with voice on A1 and game on A2.
pub fn project(a: (i64, i64), b: (i64, i64), a_len: i64, b_len: i64) -> Project {
    let mut p = Project::new(ProjectSettings::new(FPS, 640, 360));
    p.assets.push(asset(10, "a"));
    p.assets.push(asset(11, "b"));
    let b_start = a_len;
    p.clips = vec![
        clip(20, V1, 10, None, a.0, a.1, a_len),
        clip(21, V1, 11, None, b_start, b.1, b_len),
        clip(22, A1, 10, Some(2), a.0, a.1, a_len),
        clip(23, A1, 11, Some(2), b_start, b.1, b_len),
        clip(24, A2, 10, Some(1), a.0, a.1, a_len),
        clip(25, A2, 11, Some(1), b_start, b.1, b_len),
    ];
    p.next_id = 30;
    p
}

// ---- player ----

pub struct Rig {
    pub h: EngineHandle,
    pub project: Project,
    /// Declared last so it is dropped after `h` (whose drop joins the engine
    /// thread) and so still guards that join.
    pub watchdog: Watchdog,
}

pub fn rig(fixtures: &std::path::Path, project: Project) -> Rig {
    rig_with(proxy_resolver(proxies(fixtures)), project)
}

pub fn rig_with(resolver: vodsmith_engine::MediaResolver, project: Project) -> Rig {
    let watchdog = Watchdog::new();
    let h = spawn(EngineConfig {
        resolver,
        audio: AudioOutput::Fake,
        repaint: None,
    })
    .expect("spawn");
    h.send(Cmd::Load {
        project: std::sync::Arc::new(project.clone()),
        position: Ns::ZERO,
    });
    let r = Rig {
        h,
        project,
        watchdog,
    };
    r.wait_event(Duration::from_secs(30), |e| *e == Event::Loaded);
    r
}

impl Rig {
    pub fn wait_event(&self, timeout: Duration, pred: impl Fn(&Event) -> bool) -> Event {
        self.watchdog.pet();
        let t0 = Instant::now();
        loop {
            let left = timeout.saturating_sub(t0.elapsed());
            match self.h.events().recv_timeout(left) {
                Ok(Event::Error(e)) => panic!("engine error: {e}"),
                Ok(e) if pred(&e) => return e,
                Ok(_) => {}
                Err(_) => panic!("timed out waiting for event"),
            }
        }
    }

    pub fn code(&self) -> u32 {
        self.h.frame().with_latest(|f| {
            if f.seq == 0 {
                0
            } else {
                read_code(&f.data, f.width as usize, f.width as usize * 4)
            }
        })
    }

    /// Expected frame code at timeline frame `n` (project is A then B).
    pub fn expected(&self, frame: i64) -> u32 {
        expected_code(&self.project, frame)
    }

    /// Waits for a new frame carrying `code`; returns the elapsed time.
    pub fn wait_code(&self, code: u32, seq0: u64, timeout: Duration) -> Duration {
        self.watchdog.pet();
        let t0 = Instant::now();
        loop {
            if self.h.frame().seq() > seq0 && self.code() == code {
                return t0.elapsed();
            }
            assert!(
                t0.elapsed() < timeout,
                "timed out waiting for code {code}, have {}",
                self.code()
            );
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    pub fn seek_to_frame(&self, frame: i64, mode: SeekMode) -> Duration {
        let seq0 = self.h.frame().seq();
        let mid = Ns(FPS.frame_to_ns(frame).0 + 8_000_000);
        self.h.send(Cmd::Seek { to: mid, mode });
        self.wait_code(self.expected(frame), seq0, Duration::from_secs(3))
    }
}

pub fn two_clips_project() -> Project {
    project((0, 0), (0, 0), 3, 3)
}

// ---- random edits, audio capture ----

/// xorshift64*, deterministic.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
}

/// Plays the whole timeline through `ges::Pipeline` into an appsink as fast
/// as possible and analyses channel 0 (see `AudioAnalyzer`).
pub fn capture_audio(
    gt: &vodsmith_engine::GesTimeline,
) -> vodsmith_media::testsupport::AudioAnalyzer {
    use ges::prelude::*;
    use std::sync::{Arc, Mutex};
    use vodsmith_media::testsupport::AudioAnalyzer;

    let pipeline = ges::Pipeline::new();
    pipeline.set_timeline(&gt.timeline).expect("set_timeline");
    let fake = gst::ElementFactory::make("fakesink")
        .property("sync", false)
        .build()
        .unwrap();
    pipeline.preview_set_video_sink(Some(&fake));
    let bin = gst::parse::bin_from_description(
        "audioconvert ! audioresample ! \
         audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved ! \
         appsink name=cap sync=false",
        true,
    )
    .expect("audio sink bin");
    let sink = bin
        .by_name("cap")
        .unwrap()
        .downcast::<gst_app::AppSink>()
        .unwrap();
    let analyzer = Arc::new(Mutex::new(AudioAnalyzer::new()));
    let a2 = analyzer.clone();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let sample = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let buf = sample.buffer().unwrap();
                let map = buf.map_readable().unwrap();
                let data: Vec<f32> = map
                    .as_slice()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect();
                a2.lock()
                    .unwrap()
                    .push(buf.pts().map_or(0, |p| p.nseconds()), 2, &data, false);
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    pipeline.preview_set_audio_sink(Some(&bin));
    pipeline.set_mode(ges::PipelineFlags::FULL_PREVIEW).unwrap();
    pipeline.set_state(gst::State::Playing).expect("play");
    let bus = pipeline.bus().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "audio capture timed out");
        let Some(msg) = bus.timed_pop(gst::ClockTime::from_nseconds(left.as_nanos() as u64)) else {
            panic!("audio capture timed out");
        };
        match msg.view() {
            gst::MessageView::Eos(_) => break,
            gst::MessageView::Error(e) => panic!("capture error: {} ({:?})", e.error(), e.debug()),
            _ => {}
        }
    }
    pipeline.set_state(gst::State::Null).unwrap();
    drop(sink);
    let mut guard = analyzer.lock().unwrap();
    std::mem::take(&mut *guard)
}

/// The frame code the timeline shows at `frame` (V1 clip mapping; half a
/// frame in, like `Rig::seek_to_frame`, since exact boundaries are ambiguous
/// under ns rounding once an in-point is not whole seconds).
pub fn expected_code(project: &Project, frame: i64) -> u32 {
    let t = FPS.frame_to_ns(frame);
    let c = project
        .clips
        .iter()
        .find(|c| c.track == V1 && c.timeline_start <= t && t < c.timeline_end())
        .expect("a V1 clip at that frame");
    let base = if c.asset == AssetId(10) {
        A_BASE
    } else {
        B_BASE
    };
    // The slack is added in source time, after the speed mapping.
    base + FPS.ns_to_frame_floor(c.timeline_to_source(t) + Ns(8_000_000)) as u32
}

// ---- blends ----

/// A's frame code at timeline frame `f` in the linked two-clip project of
/// `tests/transitions.rs` (A: source 1 s at 0 s), also inside an overlap.
pub fn a_code(f: i64) -> u32 {
    (i64::from(A_BASE) + 60 + f) as u32
}

/// B's frame code at timeline frame `f` (B: source 2 s at 3 s).
pub fn b_code(f: i64) -> u32 {
    (i64::from(B_BASE) + 120 + f - 180) as u32
}

/// Luma (0..255) of each of the 20 code cells of an RGBA frame. A white cell
/// is 255 and a black one 0, so blends read in between.
pub fn cell_lumas(rgba: &[u8], width: usize) -> [f64; 20] {
    let cell = width as f64 / 40.0;
    let y = (cell / 2.0) as usize;
    let mut out = [0.0; 20];
    for (i, o) in out.iter_mut().enumerate() {
        let x = ((i as f64 + 0.5) * cell) as usize;
        let p = (y * width + x) * 4;
        *o = (f64::from(rgba[p]) + f64::from(rgba[p + 1]) + f64::from(rgba[p + 2])) / 3.0;
    }
    out
}

/// What the strip reads when frame code `a` shows with weight `wa` and `b`
/// with weight `wb` (the rest is black).
pub fn expect(a: u32, wa: f64, b: u32, wb: f64) -> [f64; 20] {
    let mut out = [0.0; 20];
    for (i, o) in out.iter_mut().enumerate() {
        let bit = |c: u32| f64::from((c >> i) & 1) * 255.0;
        *o = wa * bit(a) + wb * bit(b);
    }
    out
}

/// Largest cell deviation from `want`.
pub fn deviation(got: &[f64; 20], want: &[f64; 20]) -> f64 {
    got.iter()
        .zip(want)
        .map(|(g, w)| (g - w).abs())
        .fold(0.0, f64::max)
}
