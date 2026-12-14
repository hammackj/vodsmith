//! Timeline waveforms: mirrored peaks inside audio clips.
//!
//! Peaks come from the analysis cache and are loaded lazily on a
//! worker thread, once per (asset, stream). After loading, the level pyramid
//! is extended with coarser levels (x4 each) so that a zoomed-out view of a
//! long recording still reads only a few bins per pixel column; this is the
//! per-zoom-level reduction, done once and never per frame. A column then
//! folds the few bins it covers into one min/max pair, and all columns of a
//! clip go into one mesh.

use std::collections::HashMap;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use std::hash::{DefaultHasher, Hash, Hasher};

use egui::epaint::Mesh;
use egui::{Color32, Painter, Rect, Shape, Stroke, pos2};
use vodsmith_core::model::{AssetId, Clip, ClipId, Project};
use vodsmith_core::time::{Ns, Range};
use vodsmith_media::cache::CacheDb;
use vodsmith_media::waveform::{Level, Waveform};

use super::geometry::TimelineView;

/// How long to wait before asking the cache again for peaks that were not
/// there yet (the waveform job may still be running).
const RETRY: Duration = Duration::from_secs(2);
/// Coarser levels are added until one has at most this many bins.
const PYRAMID_TOP_BINS: usize = 256;
/// Cached meshes beyond which the cache is flushed.
const MESH_CACHE_LIMIT: usize = 1024;

enum Slot {
    Ready(Arc<Waveform>),
    Loading,
    /// Not in the cache (yet); asked at this time.
    Absent(Instant),
}

type Loaded = (AssetId, u32, Option<Waveform>);

/// Lazily loaded waveforms, cached in memory per (asset, stream).
pub struct WaveStore {
    db: Option<CacheDb>,
    ctx: Option<egui::Context>,
    map: HashMap<(AssetId, u32), Slot>,
    tx: mpsc::Sender<Loaded>,
    rx: mpsc::Receiver<Loaded>,
    /// Something drawn this frame is still waiting for peaks.
    waiting: bool,
    /// Built meshes per clip, valid while the view, clip and peaks are unchanged
    /// (playback moves only the playhead, so most frames reuse them).
    meshes: HashMap<ClipId, (u64, Arc<Mesh>)>,
    /// Mesh builds in the last frame, for tests and diagnostics.
    pub builds: usize,
}

impl Default for WaveStore {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        WaveStore {
            db: None,
            ctx: None,
            map: HashMap::new(),
            tx,
            rx,
            waiting: false,
            meshes: HashMap::new(),
            builds: 0,
        }
    }
}

impl WaveStore {
    /// Where peaks are read from; `ctx` is repainted when some arrive.
    pub fn attach(&mut self, db: CacheDb, ctx: egui::Context) {
        self.db = Some(db);
        self.ctx = Some(ctx);
    }

    pub fn begin_frame(&mut self) {
        self.waiting = false;
        self.builds = 0;
        if self.meshes.len() > MESH_CACHE_LIMIT {
            self.meshes.clear();
        }
        while let Ok((asset, stream, wave)) = self.rx.try_recv() {
            let slot = match wave {
                Some(w) => Slot::Ready(Arc::new(w)),
                None => Slot::Absent(Instant::now()),
            };
            self.map.insert((asset, stream), slot);
        }
    }

    /// Schedules a repaint to retry peaks that were not ready.
    pub fn end_frame(&self, painter: &Painter) {
        if self.waiting {
            painter.ctx().request_repaint_after(RETRY);
        }
    }

    /// The peaks of `stream` of `asset`, or `None` while they load or are
    /// missing (the caller shows "analyzing").
    pub fn get(&mut self, project: &Project, asset: AssetId, stream: u32) -> Option<Arc<Waveform>> {
        let key = (asset, stream);
        let start = match self.map.get(&key) {
            Some(Slot::Ready(w)) => return Some(Arc::clone(w)),
            Some(Slot::Loading) => false,
            Some(Slot::Absent(at)) => at.elapsed() >= RETRY,
            None => true,
        };
        if self.db.is_some() {
            self.waiting = true;
        }
        if start
            && let Some(db) = self.db.clone()
            && let Some(a) = project.asset(asset)
        {
            self.map.insert(key, Slot::Loading);
            let (cache_key, tx, ctx) = (a.cache_key.clone(), self.tx.clone(), self.ctx.clone());
            std::thread::spawn(move || {
                let wave = match Waveform::load(&db, &cache_key, stream) {
                    Ok(Some(mut w)) => {
                        extend_pyramid(&mut w);
                        Some(w)
                    }
                    Ok(None) => None,
                    Err(e) => {
                        tracing::warn!("waveform load: {e}");
                        None
                    }
                };
                let _ = tx.send((asset, stream, wave));
                if let Some(ctx) = ctx {
                    ctx.request_repaint();
                }
            });
        }
        None
    }
}

/// Merges groups of four bins into a coarser level.
fn coarsen4(l: &Level) -> Level {
    Level {
        samples_per_bin: l.samples_per_bin * 4,
        sample_rate: l.sample_rate,
        bins: l
            .bins
            .chunks(4)
            .map(|c| {
                c.iter().fold((i16::MAX, i16::MIN), |(lo, hi), &(l, h)| {
                    (lo.min(l), hi.max(h))
                })
            })
            .collect(),
    }
}

/// Adds levels coarser than the stored ones until a whole recording is a few
/// hundred bins.
fn extend_pyramid(w: &mut Waveform) {
    while let Some(last) = w.levels.last()
        && last.bins.len() > PYRAMID_TOP_BINS
    {
        let next = coarsen4(last);
        w.levels.push(next);
    }
}

/// Fraction of full level for a clip at `pos` into its `duration`, given the
/// fade lengths (linear fades).
pub fn fade_factor(pos: Ns, duration: Ns, fade_in: Ns, fade_out: Ns) -> f32 {
    let mut f = 1.0f64;
    if fade_in.0 > 0 {
        f = f.min(pos.0 as f64 / fade_in.0 as f64);
    }
    if fade_out.0 > 0 {
        f = f.min((duration.0 - pos.0) as f64 / fade_out.0 as f64);
    }
    f.clamp(0.0, 1.0) as f32
}

/// The bins `[lo, hi)` of a level slice that cover the source time span
/// `[t0, t1)`: bin `i` of the slice starts at sample `(first_bin + i) *
/// samples_per_bin`. Never empty for a span inside the slice (a span shorter
/// than a bin takes the bin it falls in); clamped to `len`.
pub fn bin_span(
    t0: f64,
    t1: f64,
    rate: f64,
    samples_per_bin: u32,
    first_bin: usize,
    len: usize,
) -> (usize, usize) {
    let per_ns = rate / 1e9 / f64::from(samples_per_bin);
    let lo = (t0 * per_ns).floor() - first_bin as f64;
    let hi = (t1 * per_ns).ceil() - first_bin as f64;
    let lo = lo.clamp(0.0, len as f64) as usize;
    let hi = (hi.max(lo as f64 + 1.0)).clamp(0.0, len as f64) as usize;
    (lo.min(hi), hi)
}

/// What to draw for one clip.
pub struct ClipWave<'a> {
    pub clip: &'a Clip,
    pub fade_in: Ns,
    pub fade_out: Ns,
    /// The clip rectangle in screen coordinates (full, not clipped).
    pub rect: Rect,
    /// Screen x of canvas x = 0.
    pub origin_x: f32,
    pub color: Color32,
}

impl WaveStore {
    /// Draws the mirrored waveform of `w.clip` into `w.rect`, only for the
    /// part inside the visible content area. One mesh quad per pixel column;
    /// the mesh is reused until the view, the clip or the peaks change.
    pub fn draw_clip(
        &mut self,
        body: &Painter,
        view: &TimelineView,
        wave: &Arc<Waveform>,
        w: &ClipWave<'_>,
    ) {
        let left = (w.origin_x + view.header_w)
            .max(w.rect.min.x)
            .max(body.clip_rect().min.x);
        let right = (w.origin_x + view.width)
            .min(w.rect.max.x)
            .min(body.clip_rect().max.x);
        if right - left < 1.0 {
            return;
        }
        let ppp = body.ctx().pixels_per_point();
        let col_w = 1.0 / ppp;
        let first_x = (left * ppp).floor() / ppp;
        let ncols = (((right - first_x) / col_w).ceil() as usize).max(1);

        let mut h = DefaultHasher::new();
        (
            Arc::as_ptr(wave) as usize,
            view.ns_per_px.to_bits(),
            view.scroll_ns,
            [
                first_x,
                w.rect.min.x,
                w.rect.min.y,
                w.rect.max.x,
                w.rect.max.y,
            ]
            .map(f32::to_bits),
            (
                w.origin_x.to_bits(),
                view.header_w.to_bits(),
                ncols,
                ppp.to_bits(),
            ),
            (
                w.clip.timeline_start,
                w.clip.source_in,
                w.clip.duration,
                w.clip.speed,
            ),
            (w.clip.gain.to_bits(), w.fade_in, w.fade_out, w.color),
        )
            .hash(&mut h);
        let key = h.finish();
        let mesh = match self.meshes.get(&w.clip.id) {
            Some((k, m)) if *k == key => Arc::clone(m),
            _ => {
                self.builds += 1;
                let m = Arc::new(build_mesh(view, wave, w, first_x, ncols, col_w));
                self.meshes.insert(w.clip.id, (key, Arc::clone(&m)));
                m
            }
        };
        body.add(Shape::mesh(mesh));
    }
}

fn build_mesh(
    view: &TimelineView,
    wave: &Waveform,
    w: &ClipWave<'_>,
    first_x: f32,
    ncols: usize,
    col_w: f32,
) -> Mesh {
    let clip = w.clip;
    // A sped-up clip plays `speed` source seconds per timeline second, so a
    // column of timeline covers that much more of the recording's waveform.
    let speed = clip.speed.as_f64();
    let step = f64::from(col_w) * view.ns_per_px * speed;
    let t_at = |sx: f32| -> f64 {
        let t =
            view.scroll_ns.0 as f64 + f64::from(sx - w.origin_x - view.header_w) * view.ns_per_px;
        (t - clip.timeline_start.0 as f64) * speed + clip.source_in.0 as f64
    };
    let src0 = t_at(first_x);
    let span = Range::new(
        Ns(src0.max(0.0) as i64),
        Ns((src0 + step * ncols as f64).max(0.0) as i64),
    );
    let view_bins = wave.bins_for(span, ncols);
    let mut mesh = Mesh::default();
    if view_bins.bins.is_empty() {
        return mesh;
    }
    let rate = f64::from(view_bins.sample_rate);
    let mid = w.rect.center().y;
    let half = (w.rect.height() * 0.5 - 3.0).max(1.0);
    let gain = clip.gain as f32 * display_boost(wave);
    mesh.reserve_triangles(ncols * 2);
    mesh.reserve_vertices(ncols * 4);
    for i in 0..ncols {
        let x = first_x + i as f32 * col_w;
        let t0 = src0 + step * i as f64;
        let (lo, hi) = bin_span(
            t0.max(0.0),
            (t0 + step).max(0.0),
            rate,
            view_bins.samples_per_bin,
            view_bins.first_bin,
            view_bins.bins.len(),
        );
        if lo >= hi {
            continue;
        }
        let mut peak = 0i32;
        for &(mn, mx) in &view_bins.bins[lo..hi] {
            peak = peak.max(i32::from(mx)).max(-i32::from(mn));
        }
        let pos = Ns(((t0 - clip.source_in.0 as f64) / speed) as i64);
        let fade = fade_factor(pos, clip.duration, w.fade_in, w.fade_out);
        let amp = (peak as f32 / 32768.0 * gain * fade).min(1.0);
        let a = (amp * half).max(0.5);
        mesh.add_colored_rect(
            Rect::from_min_max(pos2(x, mid - a), pos2(x + col_w, mid + a)),
            w.color,
        );
    }
    mesh
}

/// Loudest level a lane is stretched to (fraction of full scale).
const TARGET_PEAK: f32 = 0.7;
/// The most a quiet stream is stretched on screen (about 22 dB).
const MAX_BOOST: f32 = 12.0;

/// Display-only normalisation: quiet streams (music, a distant Discord
/// channel) are scaled so their loudest peak reaches `TARGET_PEAK` of the
/// lane, capped at `MAX_BOOST` so a noise floor is not drawn as signal. Loud
/// streams are never shrunk. The clip gain is applied on top, so the drawn
/// shape still follows gain and fades; audio is untouched.
pub fn display_boost(wave: &Waveform) -> f32 {
    let peak = wave.levels.last().map_or(0, |l| {
        l.bins.iter().fold(0i32, |m, &(lo, hi)| {
            m.max(i32::from(hi)).max(-i32::from(lo))
        })
    }) as f32
        / 32768.0;
    if peak <= 0.0 {
        return 1.0;
    }
    (TARGET_PEAK / peak).clamp(1.0, MAX_BOOST)
}

/// A flat line while peaks are missing.
pub fn draw_flat(body: &Painter, view: &TimelineView, rect: Rect, origin_x: f32, color: Color32) {
    let left = (origin_x + view.header_w).max(rect.min.x);
    let right = (origin_x + view.width).min(rect.max.x);
    if right > left {
        body.hline(left..=right, rect.center().y, Stroke::new(1.0, color));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_seconds_map_to_the_right_bins() {
        // 48 kHz, 64 samples per bin: 750 bins per second.
        let r = 48_000.0;
        let t = |s: f64| s * 1e9;
        let (lo, hi) = bin_span(t(1.0), t(1.0) + 1e6, r, 64, 0, 10_000);
        assert_eq!(lo, 750);
        assert_eq!(hi, 751); // 1 ms = 48 samples, inside one bin
        // A slice that starts at bin 700 shifts the index.
        let (lo, _) = bin_span(t(1.0), t(1.1), r, 64, 700, 10_000);
        assert_eq!(lo, 50);
        // Several bins per column.
        let (lo, hi) = bin_span(t(2.0), t(2.0) + 1e7, r, 64, 0, 10_000);
        assert_eq!((lo, hi), (1500, 1508));
    }

    #[test]
    fn bin_span_clamps_to_the_slice() {
        let (lo, hi) = bin_span(0.0, 1e9, 48_000.0, 64, 0, 100);
        assert_eq!((lo, hi), (0, 100));
        let (lo, hi) = bin_span(9e9, 9.5e9, 48_000.0, 64, 0, 100);
        assert!(lo >= hi || hi <= 100);
        assert_eq!(lo.min(hi), lo);
    }

    #[test]
    fn pyramid_reaches_a_few_hundred_bins() {
        let base = Level {
            samples_per_bin: 4096,
            sample_rate: 48_000,
            bins: (0..42_000)
                .map(|i| (-(i as i16 % 100), i as i16 % 100))
                .collect(),
        };
        let mut w = Waveform { levels: vec![base] };
        extend_pyramid(&mut w);
        let last = w.levels.last().unwrap();
        assert!(last.bins.len() <= PYRAMID_TOP_BINS);
        assert_eq!(
            last.samples_per_bin,
            4096 * 4u32.pow(w.levels.len() as u32 - 1)
        );
        // Peaks survive coarsening.
        assert_eq!(last.bins.iter().map(|b| b.1).max(), Some(99));
    }

    #[test]
    fn quiet_streams_are_boosted_for_display_only() {
        let lvl = |m: i16| Waveform {
            levels: vec![Level {
                samples_per_bin: 64,
                sample_rate: 48_000,
                bins: vec![(-m, m)],
            }],
        };
        assert_eq!(display_boost(&lvl(30_000)), 1.0);
        assert_eq!(display_boost(&lvl(0)), 1.0);
        let b = display_boost(&lvl(3_277)); // 10% of full scale
        assert!((b - 7.0).abs() < 0.05, "{b}");
        assert_eq!(display_boost(&lvl(100)), MAX_BOOST);
    }

    #[test]
    fn fades_are_linear() {
        let (d, fi, fo) = (Ns(10_000), Ns(1_000), Ns(2_000));
        assert_eq!(fade_factor(Ns(0), d, fi, fo), 0.0);
        assert!((fade_factor(Ns(500), d, fi, fo) - 0.5).abs() < 1e-6);
        assert_eq!(fade_factor(Ns(5_000), d, fi, fo), 1.0);
        assert!((fade_factor(Ns(9_000), d, fi, fo) - 0.5).abs() < 1e-6);
        assert_eq!(fade_factor(Ns(5_000), d, Ns(0), Ns(0)), 1.0);
    }
}
