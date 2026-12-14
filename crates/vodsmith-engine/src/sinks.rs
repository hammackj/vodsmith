//! Preview sinks, ported from the engine spike (decision 0003).
//!
//! Video: `videoconvert ! appsink(RGBA, sync=true, qos=true,
//! max-lateness=40ms)`; frames land in a [`FrameSlot`] queue. Audio:
//! `audioconvert ! pulsesink`, or a clock-synced `fakesink` for tests.
//!
//! # Tuning knobs (environment variables, for experiments and benches)
//! - `VODSMITH_FRAME_QUEUE`: how many decoded frames wait between the
//!   streaming thread and the UI (default [`DEFAULT_QUEUE`], at least 1).
//! - `VODSMITH_MAX_LATENESS_MS`: how late (ms) a frame may reach the video
//!   sink before QoS drops it (default [`DEFAULT_MAX_LATENESS_MS`]).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gst::prelude::*;
use gst_video::prelude::*;
use vodsmith_core::time::Ns;

use crate::error::{EngineError, Result};
use crate::player::AudioOutput;

/// A decoded RGBA preview frame.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    /// Increments for every frame stored; 0 means no frame yet.
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    /// Timeline position of the frame (stream time).
    pub position: Ns,
    /// Tightly packed RGBA, `width * height * 4` bytes.
    pub data: Vec<u8>,
}

pub type RepaintFn = Arc<dyn Fn() + Send + Sync>;

/// Frames kept between the streaming thread and the UI (override with
/// `VODSMITH_FRAME_QUEUE`).
pub const DEFAULT_QUEUE: usize = 3;
/// A frame later than this at the sink is dropped by QoS (ms; override
/// with `VODSMITH_MAX_LATENESS_MS`).
pub const DEFAULT_MAX_LATENESS_MS: i64 = 40;
/// Upper edges (ms) of the lateness histogram buckets; the last is open.
pub const LATE_EDGES_MS: [f64; 6] = [1.0, 2.0, 5.0, 10.0, 20.0, 40.0];

/// Counters for the debug overlay and the playback bench.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameStats {
    /// Frames delivered by the sink.
    pub stored: u64,
    /// Frames the UI took from the queue.
    pub shown: u64,
    /// Evicted because the queue was full (the UI was not polling).
    pub overflow_dropped: u64,
    /// Skipped by the UI to catch up after a stall (backlog over the limit).
    pub catchup_dropped: u64,
    /// Discarded because a flushing seek made them stale.
    pub flushed: u64,
    /// Sink lateness: <1, <2, <5, <10, <20, <40 ms, and 40 ms or more.
    pub late_hist: [u64; LATE_EDGES_MS.len() + 1],
}

impl FrameStats {
    /// Frames lost on the way to the screen (not counting seek flushes).
    pub fn dropped(&self) -> u64 {
        self.overflow_dropped + self.catchup_dropped
    }
}

fn late_bucket(ms: f64) -> usize {
    LATE_EDGES_MS
        .iter()
        .position(|e| ms < *e)
        .unwrap_or(LATE_EDGES_MS.len())
}

/// Identity of a segment: frames from before a flushing seek have another.
#[derive(Clone, Copy, PartialEq)]
struct SegKey(u64, u64, u64, u64);

struct Inner {
    queue: VecDeque<Frame>,
    /// The frame the UI took last (kept so "latest" is never empty).
    shown: Frame,
    spare: Vec<Vec<u8>>,
    seg: Option<SegKey>,
    stats: FrameStats,
}

/// Frame hand-off from the streaming thread to the UI: a short queue (3
/// frames by default). The sink releases each frame at its presentation
/// time, so the UI normally finds one frame per repaint; after a stall it
/// still shows the frames in order instead of only the newest, and skips
/// ahead only when the backlog grows past two frames. The repaint callback is
/// how the engine wakes the UI (no egui dependency here).
///
/// Dev knobs: `VODSMITH_FRAME_QUEUE` (1 gives the old latest-frame-only
/// behaviour) and `VODSMITH_MAX_LATENESS_MS`.
pub struct FrameSlot {
    inner: Mutex<Inner>,
    seq: AtomicU64,
    depth: usize,
    repaint: Option<RepaintFn>,
}

impl FrameSlot {
    pub fn new(repaint: Option<RepaintFn>) -> Arc<FrameSlot> {
        let depth = std::env::var("VODSMITH_FRAME_QUEUE")
            .ok()
            .and_then(|v| v.parse().ok())
            .map_or(DEFAULT_QUEUE, |d: usize| d.max(1));
        Arc::new(FrameSlot {
            inner: Mutex::new(Inner {
                queue: VecDeque::new(),
                shown: Frame::default(),
                spare: Vec::new(),
                seg: None,
                stats: FrameStats::default(),
            }),
            seq: AtomicU64::new(0),
            depth,
            repaint,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sequence number of the newest frame stored (cheap change check).
    pub fn seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    /// Frames waiting for the UI.
    pub fn pending(&self) -> usize {
        self.lock().queue.len()
    }

    pub fn stats(&self) -> FrameStats {
        self.lock().stats
    }

    /// Runs `f` on the newest frame (queued, else the last one shown)
    /// without copying it.
    pub fn with_latest<R>(&self, f: impl FnOnce(&Frame) -> R) -> R {
        let g = self.lock();
        f(g.queue.back().unwrap_or(&g.shown))
    }

    /// Copy of the newest frame.
    pub fn snapshot(&self) -> Frame {
        self.with_latest(Frame::clone)
    }

    /// For the UI: takes the next frame to present and runs `f` on it, or
    /// returns `None` if nothing new arrived. Frames come out in order; if
    /// more than two are waiting (the UI stalled) the oldest are skipped and
    /// counted as dropped.
    pub fn take_next<R>(&self, f: impl FnOnce(&Frame) -> R) -> Option<R> {
        let mut g = self.lock();
        let keep = self.depth.min(2);
        while g.queue.len() > keep {
            if let Some(old) = g.queue.pop_front() {
                g.spare.push(old.data);
                g.stats.catchup_dropped += 1;
            }
        }
        let next = g.queue.pop_front()?;
        let old = std::mem::replace(&mut g.shown, next);
        if old.data.capacity() > 0 {
            g.spare.push(old.data);
        }
        g.stats.shown += 1;
        Some(f(&g.shown))
    }

    #[allow(clippy::too_many_arguments)]
    fn store(
        &self,
        width: u32,
        height: u32,
        position: Ns,
        seg: SegKey,
        late_ms: Option<f64>,
        rows: impl Iterator<Item = impl AsRef<[u8]>>,
    ) {
        {
            let mut g = self.lock();
            if g.seg != Some(seg) {
                g.seg = Some(seg);
                while let Some(old) = g.queue.pop_front() {
                    g.spare.push(old.data);
                    g.stats.flushed += 1;
                }
            }
            while g.queue.len() >= self.depth {
                if let Some(old) = g.queue.pop_front() {
                    g.spare.push(old.data);
                    g.stats.overflow_dropped += 1;
                }
            }
            let mut data = g.spare.pop().unwrap_or_default();
            data.clear();
            for row in rows {
                data.extend_from_slice(row.as_ref());
            }
            let seq = self.seq.load(Ordering::Relaxed) + 1;
            g.queue.push_back(Frame {
                seq,
                width,
                height,
                position,
                data,
            });
            g.stats.stored += 1;
            if let Some(ms) = late_ms {
                g.stats.late_hist[late_bucket(ms)] += 1;
            }
            self.seq.store(seq, Ordering::Release);
        }
        if let Some(r) = &self.repaint {
            r();
        }
    }
}

fn on_sample(slot: &FrameSlot, sink: &gst_app::AppSink, sample: &gst::Sample) {
    let (Some(buffer), Some(caps)) = (sample.buffer(), sample.caps()) else {
        return;
    };
    let Ok(info) = gst_video::VideoInfo::from_caps(caps) else {
        return;
    };
    let Ok(frame) = gst_video::VideoFrameRef::from_buffer_ref_readable(buffer, &info) else {
        return;
    };
    let (w, h) = (info.width() as usize, info.height() as usize);
    let stride = frame.plane_stride()[0] as usize;
    let Ok(data) = frame.plane_data(0) else {
        return;
    };
    let pts = buffer.pts().unwrap_or(gst::ClockTime::ZERO);
    let segment = sample
        .segment()
        .and_then(|s| s.downcast_ref::<gst::ClockTime>());
    let position = segment.and_then(|s| s.to_stream_time(pts)).unwrap_or(pts);
    let key = segment.map_or(SegKey(0, 0, 0, 0), |s| {
        SegKey(
            s.start().map_or(u64::MAX, |t| t.nseconds()),
            s.time().map_or(u64::MAX, |t| t.nseconds()),
            s.base().map_or(u64::MAX, |t| t.nseconds()),
            s.rate().to_bits(),
        )
    });
    // How late the sink delivered the frame against the pipeline clock. Only
    // meaningful while the pipeline plays (a paused seek has no schedule).
    let playing = sink.current_state() == gst::State::Playing;
    let late_ms = segment
        .filter(|_| playing)
        .and_then(|s| s.to_running_time(pts))
        .zip(sink.clock().map(|c| c.time()))
        .zip(sink.base_time())
        .map(|((run, now), base)| {
            (now.nseconds() as f64 - base.nseconds() as f64 - run.nseconds() as f64) / 1e6
        });
    slot.store(
        w as u32,
        h as u32,
        Ns(position.nseconds() as i64),
        key,
        late_ms,
        (0..h).map(|y| &data[y * stride..y * stride + w * 4]),
    );
}

pub fn video_sink(slot: Arc<FrameSlot>) -> Result<gst::Element> {
    let gst_err = |e: gst::glib::BoolError| EngineError::Gst(e.to_string());
    let bin = gst::Bin::new();
    let convert = gst::ElementFactory::make("videoconvert")
        .build()
        .map_err(gst_err)?;
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "RGBA")
        .build();
    let sink = gst_app::AppSink::builder().caps(&caps).sync(true).build();
    // Behave like a real video sink: QoS upstream, drop frames that are too
    // late. 40 ms (about two frames) keeps a slightly late frame on screen
    // rather than dropping it.
    let max_late_ms = std::env::var("VODSMITH_MAX_LATENESS_MS")
        .ok()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(DEFAULT_MAX_LATENESS_MS);
    sink.set_property("qos", true);
    sink.set_property("max-lateness", max_late_ms.saturating_mul(1_000_000));
    let (s1, s2) = (slot.clone(), slot);
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                on_sample(&s1, sink, &sample);
                Ok(gst::FlowSuccess::Ok)
            })
            .new_preroll(move |sink| {
                let sample = sink.pull_preroll().map_err(|_| gst::FlowError::Eos)?;
                on_sample(&s2, sink, &sample);
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    bin.add_many([&convert, sink.upcast_ref()])
        .map_err(gst_err)?;
    convert.link(&sink).map_err(gst_err)?;
    let pad = convert.static_pad("sink").expect("videoconvert sink pad");
    let ghost = gst::GhostPad::with_target(&pad).map_err(gst_err)?;
    bin.add_pad(&ghost).map_err(gst_err)?;
    Ok(bin.upcast())
}

/// `level` restarts its count only on a DISCONT buffer, and the first one
/// after a flushing seek from GES's audio mixer is not marked: its levels
/// would carry on from the old position (and outside the new segment, with
/// no stream time). Marks that buffer.
fn restart_level_after_flush(level: &gst::Element) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let flushed = AtomicBool::new(false);
    let pad = level.static_pad("sink").expect("level sink pad");
    pad.add_probe(
        gst::PadProbeType::EVENT_FLUSH | gst::PadProbeType::BUFFER,
        move |_, info| {
            match &mut info.data {
                Some(gst::PadProbeData::Event(e)) if e.type_() == gst::EventType::FlushStop => {
                    flushed.store(true, Ordering::Relaxed);
                }
                Some(gst::PadProbeData::Buffer(b)) if flushed.swap(false, Ordering::Relaxed) => {
                    b.make_mut().set_flags(gst::BufferFlags::DISCONT);
                }
                _ => {}
            }
            gst::PadProbeReturn::Ok
        },
    );
}

/// `audioconvert ! level ! <output>`: the `level` element posts the master
/// mix's peak and RMS every [`crate::meter::INTERVAL`] for the editor's
/// meters.
pub fn audio_sink(output: &AudioOutput) -> Result<gst::Element> {
    let gst_err = |e: gst::glib::BoolError| EngineError::Gst(e.to_string());
    let bin = gst::Bin::new();
    let convert = gst::ElementFactory::make("audioconvert")
        .build()
        .map_err(gst_err)?;
    let level = gst::ElementFactory::make("level")
        .property("interval", crate::meter::INTERVAL.0 as u64)
        .property("post-messages", true)
        .build()
        .map_err(gst_err)?;
    let sink = match output {
        AudioOutput::Pulse { device } => {
            let s = gst::ElementFactory::make("pulsesink")
                .build()
                .map_err(gst_err)?;
            if let Some(d) = device {
                s.set_property("device", d.as_str());
            }
            s
        }
        // Clock-synced, so the pipeline clock behaves like a real sink.
        AudioOutput::Fake => gst::ElementFactory::make("fakesink")
            .property("sync", true)
            .build()
            .map_err(gst_err)?,
    };
    restart_level_after_flush(&level);
    bin.add_many([&convert, &level, &sink]).map_err(gst_err)?;
    gst::Element::link_many([&convert, &level, &sink]).map_err(gst_err)?;
    let pad = convert.static_pad("sink").expect("audioconvert sink pad");
    let ghost = gst::GhostPad::with_target(&pad).map_err(gst_err)?;
    bin.add_pad(&ghost).map_err(gst_err)?;
    Ok(bin.upcast())
}
