//! Waveform peaks: cached, multi-level min/max per bin.
//!
//! Each `audio_<n>.wav` proxy is reduced to mono (average of channels) and
//! min/max pairs of `i16` at 64, 256, 1024 and 4096 samples per bin. Each
//! level is one `artifacts` BLOB (kind `waveform`, params hash = stream
//! index + level) with a 16-byte little-endian header:
//!
//! ```text
//! u32 version (1) | u32 samples_per_bin | u32 sample_rate | u32 bins
//! then `bins` x (i16 min, i16 max), little-endian
//! ```
//!
//! Finer-than-64-sample detail is a follow-up if P3 needs it.

use std::path::{Path, PathBuf};

use vodsmith_core::io::ProjectPaths;
use vodsmith_core::time::{Ns, Range};

use crate::cache::{Artifact, ArtifactKind, CacheDb, params_hash};
use crate::error::{MediaError, Result};
use crate::jobs::{AssetKey, Job, JobCtx, JobError, JobKind, Resource};
use crate::proxy::{audio_path, proxy_dir};
use crate::wav;

pub const LEVELS: [u32; 4] = [64, 256, 1024, 4096];
const VERSION: u32 = 1;
const HEADER: usize = 16;

pub fn waveform_params_hash(stream: u32, samples_per_bin: u32) -> String {
    params_hash(&[
        "waveform-v1",
        &stream.to_string(),
        &samples_per_bin.to_string(),
    ])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Level {
    pub samples_per_bin: u32,
    pub sample_rate: u32,
    pub bins: Vec<(i16, i16)>,
}

impl Level {
    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(HEADER + self.bins.len() * 4);
        for x in [
            VERSION,
            self.samples_per_bin,
            self.sample_rate,
            self.bins.len() as u32,
        ] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        for (lo, hi) in &self.bins {
            v.extend_from_slice(&lo.to_le_bytes());
            v.extend_from_slice(&hi.to_le_bytes());
        }
        v
    }

    pub fn decode(b: &[u8]) -> Result<Level> {
        let bad = |m: &str| MediaError::Invalid(format!("waveform blob: {m}"));
        if b.len() < HEADER {
            return Err(bad("too short"));
        }
        let u = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        if u(0) != VERSION {
            return Err(bad("unknown version"));
        }
        let n = u(12) as usize;
        if b.len() != HEADER + n * 4 {
            return Err(bad("length mismatch"));
        }
        let bins = b[HEADER..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                (
                    i16::from_le_bytes([c[0], c[1]]),
                    i16::from_le_bytes([c[2], c[3]]),
                )
            })
            .collect();
        Ok(Level {
            samples_per_bin: u(4),
            sample_rate: u(8),
            bins,
        })
    }
}

/// Merge `factor` consecutive bins (the last group may be short).
fn coarsen(l: &Level, factor: usize) -> Level {
    Level {
        samples_per_bin: l.samples_per_bin * factor as u32,
        sample_rate: l.sample_rate,
        bins: l
            .bins
            .chunks(factor)
            .map(|c| {
                c.iter().fold((i16::MAX, i16::MIN), |(lo, hi), &(l, h)| {
                    (lo.min(l), hi.max(h))
                })
            })
            .collect(),
    }
}

/// Peaks of a WAV at all [`LEVELS`]. `progress(fraction)` is called per block;
/// `cancelled` is polled per block (about every 0.7 s of audio at most).
pub fn compute_peaks(
    path: &Path,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<Vec<Level>> {
    let info = wav::read_info(path)?;
    let total = info.frames().max(1);
    let base = LEVELS[0] as usize;
    let mut bins: Vec<(i16, i16)> = Vec::with_capacity(total as usize / base + 1);
    let (mut lo, mut hi, mut count) = (i16::MAX, i16::MIN, 0usize);
    let mut done = 0u64;
    let mut was_cancelled = false;
    wav::for_each_mono_block(path, &info, |block| {
        for &s in block {
            lo = lo.min(s);
            hi = hi.max(s);
            count += 1;
            if count == base {
                bins.push((lo, hi));
                (lo, hi, count) = (i16::MAX, i16::MIN, 0);
            }
        }
        done += block.len() as u64;
        progress(done as f32 / total as f32);
        was_cancelled = cancelled();
        !was_cancelled
    })?;
    if was_cancelled {
        return Err(MediaError::Cancelled);
    }
    if count > 0 {
        bins.push((lo, hi));
    }
    let mut levels = vec![Level {
        samples_per_bin: LEVELS[0],
        sample_rate: info.sample_rate,
        bins,
    }];
    for w in LEVELS.windows(2) {
        let prev = levels.last().unwrap();
        let next = coarsen(prev, (w[1] / w[0]) as usize);
        levels.push(next);
    }
    Ok(levels)
}

/// Stores all levels; the finest level is written last, so its presence
/// implies the rest (the job queue's skip check uses it).
pub fn store_waveform(db: &CacheDb, key: &str, stream: u32, levels: &[Level]) -> Result<()> {
    for l in levels.iter().rev() {
        db.put_artifact(&Artifact::ready(
            key,
            ArtifactKind::Waveform,
            &waveform_params_hash(stream, l.samples_per_bin),
            None,
            Some(l.encode()),
        ))?;
    }
    Ok(())
}

/// Whether the stored peaks of `stream` stop short of `wav` as it is now:
/// peaks read while the WAV was still being written (two processes building
/// one proxy, before the build lock) cover only part of it, and the timeline
/// draws silence past their end. Reads only the finest level's header.
/// `false` when no peaks are stored or the WAV cannot be read.
pub fn is_short(db: &CacheDb, key: &str, stream: u32, wav: &Path) -> bool {
    let hash = waveform_params_hash(stream, LEVELS[0]);
    let Ok(Some(head)) = db.artifact_head(key, ArtifactKind::Waveform, &hash, HEADER) else {
        return false;
    };
    if head.len() < HEADER {
        return false;
    }
    let u = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap()) as u64;
    let Ok(info) = wav::read_info(wav) else {
        return false;
    };
    u(12) * u(4) < info.frames()
}

/// A slice of one level covering a time range.
#[derive(Clone, Copy, Debug)]
pub struct WaveView<'a> {
    pub samples_per_bin: u32,
    pub sample_rate: u32,
    /// Index of `bins[0]` within the level; bin `i` starts at sample
    /// `(first_bin + i) * samples_per_bin`.
    pub first_bin: usize,
    pub bins: &'a [(i16, i16)],
}

#[derive(Clone, Debug)]
pub struct Waveform {
    /// Finest first.
    pub levels: Vec<Level>,
}

impl Waveform {
    /// `None` when peaks for this stream have not been computed.
    pub fn load(db: &CacheDb, key: &str, stream: u32) -> Result<Option<Waveform>> {
        let mut levels = vec![];
        for spp in LEVELS {
            let hash = waveform_params_hash(stream, spp);
            match db.get_artifact(key, ArtifactKind::Waveform, &hash)? {
                Some(Artifact {
                    data: Some(d),
                    status: crate::cache::ArtifactStatus::Ready,
                    ..
                }) => levels.push(Level::decode(&d)?),
                _ => return Ok(None),
            }
        }
        Ok(Some(Waveform { levels }))
    }

    /// Bins covering `range` for a display `px` pixels wide: the coarsest
    /// level that still has at least one bin per pixel, else the finest.
    pub fn bins_for(&self, range: Range, px: usize) -> WaveView<'_> {
        let rate = self.levels[0].sample_rate as f64;
        let start = (range.start.0.max(0) as f64 * rate / 1e9).floor() as u64;
        let end = (range.end.0.max(0) as f64 * rate / 1e9).ceil() as u64;
        let span = end.saturating_sub(start);
        let level = self
            .levels
            .iter()
            .rev()
            .find(|l| span / l.samples_per_bin as u64 >= px as u64)
            .unwrap_or(&self.levels[0]);
        let spp = level.samples_per_bin as u64;
        let first = ((start / spp) as usize).min(level.bins.len());
        let last = (end.div_ceil(spp) as usize).clamp(first, level.bins.len());
        WaveView {
            samples_per_bin: level.samples_per_bin,
            sample_rate: level.sample_rate,
            first_bin: first,
            bins: &level.bins[first..last],
        }
    }

    pub fn duration(&self) -> Ns {
        let l = &self.levels[0];
        let samples = l.bins.len() as u64 * l.samples_per_bin as u64;
        Ns((samples as f64 * 1e9 / l.sample_rate as f64) as i64)
    }
}

/// Queue job: peaks for one audio stream of an already-proxied asset.
pub struct WaveformJob {
    pub key: AssetKey,
    pub stream: u32,
    pub wav: PathBuf,
    pub db: CacheDb,
}

impl WaveformJob {
    pub fn new(paths: &ProjectPaths, db: CacheDb, key: &str, stream: u32) -> WaveformJob {
        WaveformJob {
            key: key.to_string(),
            stream,
            wav: audio_path(&proxy_dir(paths, key), stream),
            db,
        }
    }
}

impl Job for WaveformJob {
    fn kind(&self) -> JobKind {
        JobKind::Waveform
    }
    fn asset(&self) -> AssetKey {
        self.key.clone()
    }
    fn resource(&self) -> Resource {
        Resource::Cpu
    }
    fn artifact(&self) -> Option<(ArtifactKind, String)> {
        Some((
            ArtifactKind::Waveform,
            waveform_params_hash(self.stream, LEVELS[0]),
        ))
    }
    fn cached_is_stale(&self) -> bool {
        is_short(&self.db, &self.key, self.stream, &self.wav)
    }
    fn params(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({ "stream": self.stream }))
    }
    fn run(&mut self, ctx: &JobCtx) -> std::result::Result<(), JobError> {
        let levels = compute_peaks(&self.wav, &|| ctx.is_cancelled(), &|f| {
            ctx.progress(f, "waveform")
        })?;
        // A WAV that grew while it was read was still being written: peaks
        // of the part read so far would draw silence past it.
        let covered = levels[0].bins.len() as u64 * levels[0].samples_per_bin as u64;
        let now = wav::read_info(&self.wav)?.frames();
        if covered < now {
            return Err(JobError::Failed(format!(
                "{} was still being written; build the waveform again once its proxy is done",
                self.wav.display()
            )));
        }
        store_waveform(&self.db, &self.key, self.stream, &levels)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::require_fixtures;
    use std::time::Instant;

    fn naive(samples: &[i16], spp: usize) -> Vec<(i16, i16)> {
        samples
            .chunks(spp)
            .map(|c| (*c.iter().min().unwrap(), *c.iter().max().unwrap()))
            .collect()
    }

    #[test]
    fn sine_levels_match_naive_reference() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.wav");
        // 3.37 s stereo 16-bit with identical channels (mono mix == the sine).
        let frames = 48_000 * 337 / 100;
        let f = |n: u64| {
            let t = n as f64 / 48_000.0;
            (12_000.0 * (2.0 * std::f64::consts::PI * 440.0 * t).sin()) as i32
        };
        wav::write_pcm(&p, 2, 48_000, 16, frames, f).unwrap();
        let reference: Vec<i16> = (0..frames).map(|n| f(n) as i16).collect();

        let levels = compute_peaks(&p, &|| false, &|_| {}).unwrap();
        assert_eq!(levels.len(), 4);
        for l in &levels {
            assert_eq!(
                l.bins,
                naive(&reference, l.samples_per_bin as usize),
                "spp {}",
                l.samples_per_bin
            );
            assert_eq!(Level::decode(&l.encode()).unwrap(), *l);
        }
        // Peaks of a 12000-amplitude sine.
        let (lo, hi) = levels[3].bins[0];
        assert!(hi >= 11_990 && lo <= -11_990, "{lo} {hi}");
    }

    #[test]
    fn mono_mix_averages_channels() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("m.wav");
        // L = +8000, R = -8000 -> 0 ; 24-bit input.
        let info_frames = 1000;
        {
            use std::io::Write;
            // Hand-built stereo 24-bit with differing channels.
            let mut data = vec![];
            for _ in 0..info_frames {
                let l = 8000i32 << 8;
                let r = -(2000i32 << 8);
                data.extend_from_slice(&l.to_le_bytes()[..3]);
                data.extend_from_slice(&r.to_le_bytes()[..3]);
            }
            let mut f = std::fs::File::create(&p).unwrap();
            f.write_all(b"RIFF").unwrap();
            f.write_all(&(36 + data.len() as u32).to_le_bytes())
                .unwrap();
            f.write_all(b"WAVEfmt ").unwrap();
            f.write_all(&16u32.to_le_bytes()).unwrap();
            f.write_all(&[1, 0, 2, 0]).unwrap();
            f.write_all(&48_000u32.to_le_bytes()).unwrap();
            f.write_all(&(48_000u32 * 6).to_le_bytes()).unwrap();
            f.write_all(&[6, 0, 24, 0]).unwrap();
            f.write_all(b"data").unwrap();
            f.write_all(&(data.len() as u32).to_le_bytes()).unwrap();
            f.write_all(&data).unwrap();
        }
        let levels = compute_peaks(&p, &|| false, &|_| {}).unwrap();
        assert_eq!(levels[0].bins[0], (3000, 3000));
    }

    #[test]
    fn store_load_and_bins_for() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.wav");
        let frames = 48_000 * 10;
        wav::write_pcm(&p, 1, 48_000, 16, frames, |n| ((n % 1000) as i32) - 500).unwrap();
        let levels = compute_peaks(&p, &|| false, &|_| {}).unwrap();
        let db = CacheDb::open_in_memory().unwrap();
        assert!(Waveform::load(&db, "k", 0).unwrap().is_none());
        store_waveform(&db, "k", 0, &levels).unwrap();
        let w = Waveform::load(&db, "k", 0).unwrap().unwrap();
        assert!(Waveform::load(&db, "k", 1).unwrap().is_none());
        assert_eq!(w.levels, levels);
        assert_eq!(w.duration(), Ns(10_000_000_000));

        let r = |a: f64, b: f64| Range::new(Ns::from_secs_f64(a), Ns::from_secs_f64(b));
        // 10 s over 1000 px = 480 samples/px -> coarsest with >= 1 bin/px is 256.
        let v = w.bins_for(r(0.0, 10.0), 1000);
        assert_eq!(v.samples_per_bin, 256);
        assert!(v.bins.len() >= 1000);
        // 10 s over 100 px -> 4800 samples/px -> 4096.
        assert_eq!(w.bins_for(r(0.0, 10.0), 100).samples_per_bin, 4096);
        // Zoomed in further than the finest level: finest level, whatever fits.
        let v = w.bins_for(r(1.0, 1.01), 4000);
        assert_eq!(v.samples_per_bin, 64);
        assert_eq!(v.first_bin, 48_000 / 64);
        assert_eq!(v.bins.len(), 8); // 480 samples = 7.5 bins
        // Out of range: empty, no panic.
        assert!(w.bins_for(r(20.0, 21.0), 10).bins.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peaks_that_stop_short_of_the_wav_are_built_again() {
        use crate::jobs::{JobQueue, JobState};
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path());
        let db = CacheDb::open(&paths).unwrap();
        let q = JobQueue::new(tokio::runtime::Handle::current(), Some(db.clone()));
        let job = || WaveformJob::new(&paths, db.clone(), "k", 3);
        let wav_path = job().wav;
        std::fs::create_dir_all(wav_path.parent().unwrap()).unwrap();
        let tone = |n: u64| ((n % 1000) as i32) - 500;

        // Peaks of the first 4 s of what becomes a 10 s WAV: what a waveform
        // read while the proxy was still being written looks like.
        wav::write_pcm(&wav_path, 2, 48_000, 16, 48_000 * 4, tone).unwrap();
        let id = q.submit(job());
        assert_eq!(q.wait(id).await.unwrap().state, JobState::Done);
        assert!(!is_short(&db, "k", 3, &wav_path));
        wav::write_pcm(&wav_path, 2, 48_000, 16, 48_000 * 10, tone).unwrap();
        assert!(is_short(&db, "k", 3, &wav_path));
        assert!(
            !is_short(&db, "k", 2, &wav_path),
            "nothing stored: not short"
        );

        // Cached but short: the queue builds it again instead of skipping it.
        let id = q.submit(job());
        assert_eq!(q.wait(id).await.unwrap().state, JobState::Done);
        assert!(!is_short(&db, "k", 3, &wav_path));
        let w = Waveform::load(&db, "k", 3).unwrap().unwrap();
        assert_eq!(w.duration(), Ns(10_000_000_000));
        let id = q.submit(job());
        assert_eq!(q.wait(id).await.unwrap().state, JobState::Skipped);
    }

    #[test]
    fn a_mov_voice_beeps_at_whole_seconds() {
        let dir = require_fixtures!();
        let tmp = tempfile::tempdir().unwrap();
        let proxy = tmp.path().join("p");
        crate::proxy::generate_proxy(&dir.join("a.mov"), &proxy, &|| false, &|_| {}).unwrap();
        let levels = compute_peaks(&audio_path(&proxy, 2), &|| false, &|_| {}).unwrap();
        let l = &levels[0]; // 64 samples/bin
        let thresh = (0.04 * 32768.0) as i16;
        // Rising edges of "bin is loud" give the beep onsets; 48000/64 = 750 bins/s.
        let mut onsets = vec![];
        let mut prev = false;
        for (i, (lo, hi)) in l.bins.iter().enumerate() {
            let loud = *hi > thresh || *lo < -thresh;
            if loud && !prev {
                onsets.push(i as f64 * 64.0 / 48_000.0);
            }
            prev = loud;
        }
        assert_eq!(onsets.len(), 6, "{onsets:?}");
        for (k, t) in onsets.iter().enumerate() {
            assert!((t - k as f64).abs() < 64.0 / 48_000.0, "beep {k} at {t}");
        }
    }

    #[test]
    fn cancel_stops_compute() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.wav");
        wav::write_pcm(&p, 1, 48_000, 16, 48_000 * 10, |_| 0).unwrap();
        assert!(matches!(
            compute_peaks(&p, &|| true, &|_| {}),
            Err(MediaError::Cancelled)
        ));
    }

    /// Run with `cargo test --release -p vodsmith-media perf_90_minutes -- --ignored --nocapture`.
    #[test]
    #[ignore = "writes ~1.5 GB; manual benchmark"]
    fn perf_90_minutes() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("long.wav");
        let frames = 48_000u64 * 60 * 90;
        wav::write_pcm(&p, 2, 48_000, 24, frames, |n| {
            ((n as f64 * 0.05).sin() * 4_000_000.0) as i32
        })
        .unwrap();
        let t = Instant::now();
        let levels = compute_peaks(&p, &|| false, &|_| {}).unwrap();
        eprintln!(
            "90 min stereo 24-bit: {:?}, {} base bins",
            t.elapsed(),
            levels[0].bins.len()
        );
    }
}
