//! Silence detection: per-stream RMS curve in 50 ms windows (dBFS)
//! plus hysteresis-based silent ranges, cached under kind `silence`.
//!
//! The Mic stream is analysed with [`SilenceParams::mic`] (silence), the Game
//! stream with [`SilenceParams::game`] (the same algorithm reported as "low
//! activity"). Ranges are in source time (Q10).
//!
//! Cache blob layout (little-endian):
//!
//! ```text
//! u32 version (1) | u32 window_ns | u32 ranges | u32 windows
//! then `ranges` x (i64 start_ns, i64 end_ns), then `windows` x f32 dBFS
//! ```

use std::path::{Path, PathBuf};

use vodsmith_core::io::ProjectPaths;
use vodsmith_core::time::{Ns, Range};

use crate::cache::{Artifact, ArtifactKind, ArtifactStatus, CacheDb, params_hash};
use crate::error::{MediaError, Result};
use crate::jobs::{AssetKey, Job, JobCtx, JobError, JobKind, Resource};
use crate::proxy::{audio_path, proxy_dir};
use crate::wav;

const VERSION: u32 = 1;
const HEADER: usize = 16;
/// dBFS reported for digital silence (and the clamp for anything quieter).
pub const FLOOR_DB: f32 = -100.0;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SilenceParams {
    /// RMS window length.
    pub window_ms: u32,
    /// A silent range starts at the first window below this level.
    pub enter_db: f32,
    /// ... and ends at the first window above this level (hysteresis).
    pub leave_db: f32,
    /// Shorter silent ranges are dropped.
    pub min_silence: Ns,
}

impl SilenceParams {
    /// Mic stream: -45 / -40 dBFS, 1.5 s.
    pub fn mic() -> SilenceParams {
        SilenceParams {
            window_ms: 50,
            enter_db: -45.0,
            leave_db: -40.0,
            min_silence: Ns(1_500_000_000),
        }
    }

    /// Game stream "low activity": game audio is rarely truly silent, so the
    /// thresholds are higher and the minimum duration longer.
    pub fn game() -> SilenceParams {
        SilenceParams {
            window_ms: 50,
            enter_db: -40.0,
            leave_db: -34.0,
            min_silence: Ns(3_000_000_000),
        }
    }

    pub fn hash(&self, stream: u32) -> String {
        params_hash(&[
            "silence-v1",
            &stream.to_string(),
            &self.window_ms.to_string(),
            &self.enter_db.to_string(),
            &self.leave_db.to_string(),
            &self.min_silence.0.to_string(),
        ])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SilenceResult {
    /// Duration of one curve window.
    pub window: Ns,
    /// Silent ranges, source time, ascending.
    pub ranges: Vec<Range>,
    /// RMS per window in dBFS (window `i` starts at `i * window`).
    pub rms_db: Vec<f32>,
}

impl SilenceResult {
    pub fn encode(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(HEADER + self.ranges.len() * 16 + self.rms_db.len() * 4);
        for x in [
            VERSION,
            self.window.0 as u32,
            self.ranges.len() as u32,
            self.rms_db.len() as u32,
        ] {
            v.extend_from_slice(&x.to_le_bytes());
        }
        for r in &self.ranges {
            v.extend_from_slice(&r.start.0.to_le_bytes());
            v.extend_from_slice(&r.end.0.to_le_bytes());
        }
        for d in &self.rms_db {
            v.extend_from_slice(&d.to_le_bytes());
        }
        v
    }

    pub fn decode(b: &[u8]) -> Result<SilenceResult> {
        let bad = |m: &str| MediaError::Invalid(format!("silence blob: {m}"));
        if b.len() < HEADER {
            return Err(bad("too short"));
        }
        let u = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
        if u(0) != VERSION {
            return Err(bad("unknown version"));
        }
        let (nr, nw) = (u(8) as usize, u(12) as usize);
        if b.len() != HEADER + nr * 16 + nw * 4 {
            return Err(bad("length mismatch"));
        }
        let i64_at = |i: usize| i64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        let ranges = (0..nr)
            .map(|k| {
                let o = HEADER + k * 16;
                Range::new(Ns(i64_at(o)), Ns(i64_at(o + 8)))
            })
            .collect();
        let off = HEADER + nr * 16;
        let rms_db = b[off..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        Ok(SilenceResult {
            window: Ns(u(4) as i64),
            ranges,
            rms_db,
        })
    }

    /// Cached result for `(key, stream, params)`, if computed.
    pub fn load(
        db: &CacheDb,
        key: &str,
        stream: u32,
        params: &SilenceParams,
    ) -> Result<Option<SilenceResult>> {
        match db.get_artifact(key, ArtifactKind::Silence, &params.hash(stream))? {
            Some(Artifact {
                data: Some(d),
                status: ArtifactStatus::Ready,
                ..
            }) => Ok(Some(SilenceResult::decode(&d)?)),
            _ => Ok(None),
        }
    }
}

/// dBFS of a sum of squares over `n` samples of full scale 32768.
fn to_db(sum_sq: f64, n: usize) -> f32 {
    if n == 0 || sum_sq <= 0.0 {
        return FLOOR_DB;
    }
    let rms = (sum_sq / n as f64).sqrt() / 32768.0;
    ((20.0 * rms.log10()) as f32).max(FLOOR_DB)
}

/// RMS (dBFS, mono mix) per window of `window_ms`. Returns the curve and the
/// exact window duration. `cancelled` is polled per block.
pub fn rms_curve(
    path: &Path,
    window_ms: u32,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<(Vec<f32>, Ns)> {
    let info = wav::read_info(path)?;
    let win = ((info.sample_rate as u64 * window_ms as u64) / 1000).max(1) as usize;
    let window = Ns((win as u64 * 1_000_000_000 / info.sample_rate as u64) as i64);
    let total = info.frames().max(1);
    let mut out = Vec::with_capacity(info.frames() as usize / win + 1);
    let (mut sum, mut count, mut done) = (0f64, 0usize, 0u64);
    let mut was_cancelled = false;
    wav::for_each_mono_block(path, &info, |block| {
        for &s in block {
            sum += (s as f64) * (s as f64);
            count += 1;
            if count == win {
                out.push(to_db(sum, count));
                (sum, count) = (0.0, 0);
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
    // A trailing partial window shorter than half a window is dropped: its
    // RMS is too noisy to act on.
    if count * 2 >= win {
        out.push(to_db(sum, count));
    }
    Ok((out, window))
}

/// Hysteresis detector over an RMS curve. A range opens at the first window
/// below `enter_db`, closes at the first window above `leave_db` (windows in
/// between keep the current state) and is kept if at least `min_silence` long.
/// A range still open at the end of the curve closes at the curve's end.
pub fn detect_ranges(curve: &[f32], window: Ns, p: &SilenceParams) -> Vec<Range> {
    let mut ranges = vec![];
    let mut open: Option<usize> = None;
    let close = |from: usize, to: usize, ranges: &mut Vec<Range>| {
        let r = Range::new(Ns(from as i64 * window.0), Ns(to as i64 * window.0));
        if r.len() >= p.min_silence {
            ranges.push(r);
        }
    };
    for (i, &db) in curve.iter().enumerate() {
        match open {
            None if db < p.enter_db => open = Some(i),
            Some(s) if db > p.leave_db => {
                close(s, i, &mut ranges);
                open = None;
            }
            _ => {}
        }
    }
    if let Some(s) = open {
        close(s, curve.len(), &mut ranges);
    }
    ranges
}

/// Full analysis of one proxy audio WAV.
pub fn analyze(
    path: &Path,
    p: &SilenceParams,
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<SilenceResult> {
    let (rms_db, window) = rms_curve(path, p.window_ms, cancelled, progress)?;
    let ranges = detect_ranges(&rms_db, window, p);
    Ok(SilenceResult {
        window,
        ranges,
        rms_db,
    })
}

/// What a saved silence job keeps.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct SilenceSpec {
    pub stream: u32,
    pub params: SilenceParams,
}

/// Queue job: silence (or game "low activity") for one audio stream of an
/// already-proxied asset.
pub struct SilenceJob {
    pub key: AssetKey,
    pub stream: u32,
    pub params: SilenceParams,
    pub wav: PathBuf,
    pub db: CacheDb,
}

impl SilenceJob {
    pub fn new(
        paths: &ProjectPaths,
        db: CacheDb,
        key: &str,
        stream: u32,
        params: SilenceParams,
    ) -> SilenceJob {
        SilenceJob {
            key: key.to_string(),
            stream,
            params,
            wav: audio_path(&proxy_dir(paths, key), stream),
            db,
        }
    }
}

impl Job for SilenceJob {
    fn kind(&self) -> JobKind {
        JobKind::Silence
    }
    fn asset(&self) -> AssetKey {
        self.key.clone()
    }
    fn resource(&self) -> Resource {
        Resource::Cpu
    }
    fn artifact(&self) -> Option<(ArtifactKind, String)> {
        Some((ArtifactKind::Silence, self.params.hash(self.stream)))
    }
    fn params(&self) -> Option<serde_json::Value> {
        serde_json::to_value(SilenceSpec {
            stream: self.stream,
            params: self.params,
        })
        .ok()
    }
    fn run(&mut self, ctx: &JobCtx) -> std::result::Result<(), JobError> {
        let r = analyze(&self.wav, &self.params, &|| ctx.is_cancelled(), &|f| {
            ctx.progress(f, "silence")
        })?;
        self.db.put_artifact(&Artifact::ready(
            &self.key,
            ArtifactKind::Silence,
            &self.params.hash(self.stream),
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

    const W: Ns = Ns(50_000_000);

    #[test]
    fn hysteresis_and_min_duration() {
        let p = SilenceParams::mic();
        // 20 windows/s. Loud, then 2 s quiet with a bump to -42 (between the
        // thresholds: stays silent), then loud.
        let mut c = vec![-20.0f32; 10];
        c.extend(vec![-60.0; 15]);
        c.push(-42.0);
        c.extend(vec![-60.0; 24]);
        c.extend(vec![-20.0; 10]);
        let r = detect_ranges(&c, W, &p);
        assert_eq!(r, vec![Range::new(Ns(500_000_000), Ns(2_500_000_000))]);

        // A bump above leave_db splits it; neither half reaches 1.5 s.
        c[20] = -30.0;
        assert!(detect_ranges(&c, W, &p).is_empty());

        // Too short: 1.0 s.
        let c: Vec<f32> = [vec![-20.0; 5], vec![-60.0; 20], vec![-20.0; 5]].concat();
        assert!(detect_ranges(&c, W, &p).is_empty());
    }

    #[test]
    fn open_range_closes_at_end() {
        let c: Vec<f32> = [vec![-20.0; 4], vec![-70.0; 40]].concat();
        let r = detect_ranges(&c, W, &SilenceParams::mic());
        assert_eq!(r, vec![Range::new(Ns(200_000_000), Ns(2_200_000_000))]);
    }

    #[test]
    fn rms_levels_are_calibrated() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.wav");
        // Square wave at +-16384 = -6.02 dBFS, 1 s; then 1 s of zeros.
        wav::write_pcm(&p, 2, 48_000, 16, 96_000, |n| {
            if n < 48_000 {
                if n % 2 == 0 { 16384 } else { -16384 }
            } else {
                0
            }
        })
        .unwrap();
        let (c, w) = rms_curve(&p, 50, &|| false, &|_| {}).unwrap();
        assert_eq!(w, W);
        assert_eq!(c.len(), 40);
        assert!((c[0] + 6.02).abs() < 0.05, "{}", c[0]);
        assert_eq!(c[30], FLOOR_DB);
    }

    #[test]
    fn three_second_gap_is_found_within_50ms() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("gap.wav");
        // 24-bit stereo 440 Hz tone at ~-20 dBFS, gap from 2.0 s to 5.0 s.
        let rate = 48_000u64;
        wav::write_pcm(&p, 2, rate as u32, 24, rate * 8, |n| {
            let t = n as f64 / rate as f64;
            if (2.0..5.0).contains(&t) {
                0
            } else {
                ((2.0 * std::f64::consts::PI * 440.0 * t).sin() * 0.14 * 8_388_607.0) as i32
            }
        })
        .unwrap();
        let r = analyze(&p, &SilenceParams::mic(), &|| false, &|_| {}).unwrap();
        assert_eq!(r.ranges.len(), 1, "{:?}", r.ranges);
        let g = r.ranges[0];
        assert!((g.start.0 - 2_000_000_000).abs() <= 50_000_000, "{g:?}");
        assert!((g.end.0 - 5_000_000_000).abs() <= 50_000_000, "{g:?}");
        assert_eq!(SilenceResult::decode(&r.encode()).unwrap(), r);
    }

    #[test]
    fn fixture_voice_beeps_are_not_silence() {
        let dir = require_fixtures!();
        let tmp = tempfile::tempdir().unwrap();
        let proxy = tmp.path().join("p");
        crate::proxy::generate_proxy(&dir.join("a.mov"), &proxy, &|| false, &|_| {}).unwrap();
        // Stream 2 = Voice: a 50 ms beep every second, quiet in between. With a
        // 1.5 s minimum no gap qualifies; with a 0.5 s minimum the gaps do.
        let wavp = audio_path(&proxy, 2);
        let r = analyze(&wavp, &SilenceParams::mic(), &|| false, &|_| {}).unwrap();
        assert!(r.ranges.is_empty(), "{:?}", r.ranges);
        let short = SilenceParams {
            min_silence: Ns(500_000_000),
            ..SilenceParams::mic()
        };
        let r = analyze(&wavp, &short, &|| false, &|_| {}).unwrap();
        assert!(r.ranges.len() >= 4, "{:?}", r.ranges);
    }

    #[test]
    fn job_stores_and_loads() {
        let d = tempfile::tempdir().unwrap();
        let wavp = d.path().join("a.wav");
        wav::write_pcm(&wavp, 1, 48_000, 16, 48_000 * 4, |_| 0).unwrap();
        let db = CacheDb::open_in_memory().unwrap();
        let job = SilenceJob {
            key: "k".into(),
            stream: 1,
            params: SilenceParams::mic(),
            wav: wavp,
            db: db.clone(),
        };
        assert!(
            SilenceResult::load(&db, "k", 1, &job.params)
                .unwrap()
                .is_none()
        );
        let (kind, hash) = job.artifact().unwrap();
        assert_eq!(kind, ArtifactKind::Silence);
        let _ = hash;
        // Run directly through analyze+store (JobCtx is queue-internal).
        let r = analyze(&job.wav, &job.params, &|| false, &|_| {}).unwrap();
        job.db
            .put_artifact(&Artifact::ready(
                "k",
                ArtifactKind::Silence,
                &job.params.hash(1),
                None,
                Some(r.encode()),
            ))
            .unwrap();
        let back = SilenceResult::load(&db, "k", 1, &job.params)
            .unwrap()
            .unwrap();
        assert_eq!(back.ranges, vec![Range::new(Ns(0), Ns(4_000_000_000))]);
        assert!(
            SilenceResult::load(&db, "k", 1, &SilenceParams::game())
                .unwrap()
                .is_none()
        );
    }

    /// A real recording's mic proxy (`$VODSMITH_REAL_MIC_WAV`, e.g.
    /// `<project>/.vodsmith/proxies/<recording>/audio_3.wav`) and, when
    /// `$VODSMITH_REAL_GAME_WAV` is set, its game stream.
    /// `VODSMITH_REAL_MIC_WAV=... cargo test --release -p vodsmith-media real_mic -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a real recording proxy: set VODSMITH_REAL_MIC_WAV"]
    fn real_mic_stream() {
        let wavp = &crate::real_test_file("VODSMITH_REAL_MIC_WAV");
        let t = Instant::now();
        let r = analyze(wavp, &SilenceParams::mic(), &|| false, &|_| {}).unwrap();
        let secs = r.rms_db.len() as f64 * 0.05;
        let el = t.elapsed().as_secs_f64();
        eprintln!(
            "mic: {secs:.0}s audio in {el:.2}s ({:.0}x realtime), {} silent ranges",
            secs / el,
            r.ranges.len()
        );
        for g in r.ranges.iter().take(40) {
            eprintln!("  {} - {}", g.start.to_clock(), g.end.to_clock());
        }
        if std::env::var_os("VODSMITH_REAL_GAME_WAV").is_some() {
            let game = crate::real_test_file("VODSMITH_REAL_GAME_WAV");
            let g = analyze(&game, &SilenceParams::game(), &|| false, &|_| {}).unwrap();
            eprintln!("game low-activity ranges: {}", g.ranges.len());
        }
        assert!(secs > 0.0);
    }
}
