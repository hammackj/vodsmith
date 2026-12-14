//! Streaming windowed-sinc resampler to the 16 kHz mono f32 whisper wants.
//! Pure Rust, no GStreamer: proxies are already decoded WAVs.

use std::path::Path;

use crate::error::{MediaError, Result};
use crate::wav;

/// Sample rate whisper models expect.
pub const WHISPER_RATE: u32 = 16_000;

/// Zero crossings of the sinc kept on each side (at the cutoff frequency).
const LOBES: f64 = 10.0;
/// Kernel table entries per input sample (linear interpolation between them).
const STEPS: usize = 512;

/// Band-limited resampler from `in_rate` to `out_rate`, fed in blocks.
pub struct Resampler {
    /// Input samples per output sample.
    ratio: f64,
    /// Kernel half-width in input samples.
    half: usize,
    table: Vec<f32>,
    /// Constant taps when the ratio is an integer (the common 48k -> 16k).
    fixed: Option<Vec<f32>>,
    /// `buf[0]` is input sample index `base` (negative = leading zero pad).
    buf: Vec<f32>,
    base: i64,
    next_out: u64,
    total_in: u64,
}

fn kernel(x: f64, fc: f64, half: f64) -> f64 {
    if x.abs() >= half {
        return 0.0;
    }
    let a = std::f64::consts::PI * fc * x;
    let sinc = if a.abs() < 1e-9 { 1.0 } else { a.sin() / a };
    let w = std::f64::consts::PI * x / half; // Blackman window over [-half, half]
    let win = 0.42 + 0.5 * w.cos() + 0.08 * (2.0 * w).cos();
    fc * sinc * win
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Resampler {
        let ratio = in_rate as f64 / out_rate as f64;
        // Cutoff relative to the input Nyquist; a hair under the output Nyquist
        // when downsampling.
        let fc = if ratio > 1.0 { 0.95 / ratio } else { 1.0 };
        let half = (LOBES / fc).ceil() as usize;
        let n = half * STEPS + 2;
        let table: Vec<f32> = (0..n)
            .map(|i| kernel(i as f64 / STEPS as f64, fc, half as f64) as f32)
            .collect();
        let mut r = Resampler {
            ratio,
            half,
            table,
            fixed: None,
            buf: vec![0.0; half],
            base: -(half as i64),
            next_out: 0,
            total_in: 0,
        };
        if ratio.fract() == 0.0 {
            let mut t = vec![0.0; 2 * half];
            r.taps(0.0, &mut t);
            r.fixed = Some(t);
        }
        r
    }

    /// Taps for input samples `i0 - half + 1 ..= i0 + half` around the output
    /// position `i0 + frac`, normalised to unit DC gain.
    fn taps(&self, frac: f64, out: &mut [f32]) {
        let mut sum = 0.0;
        for (k, o) in out.iter_mut().enumerate() {
            let x = (k as f64 - (self.half as f64 - 1.0) - frac).abs();
            let pos = x * STEPS as f64;
            let i = pos as usize;
            let f = (pos - i as f64) as f32;
            let a = self.table.get(i).copied().unwrap_or(0.0);
            let b = self.table.get(i + 1).copied().unwrap_or(0.0);
            *o = a + (b - a) * f;
            sum += *o;
        }
        if sum.abs() > 1e-9 {
            for o in out.iter_mut() {
                *o /= sum;
            }
        }
    }

    fn run(&mut self, out: &mut Vec<f32>, limit: Option<u64>) {
        let mut tmp = vec![0.0f32; 2 * self.half];
        loop {
            let t = self.next_out as f64 * self.ratio;
            if limit.is_some_and(|n| t >= n as f64) {
                break;
            }
            let i0 = t.floor() as i64;
            let end = i0 + self.half as i64; // last input index needed
            if end >= self.base + self.buf.len() as i64 {
                break;
            }
            let start = (i0 - self.half as i64 + 1 - self.base) as usize;
            let window = &self.buf[start..start + 2 * self.half];
            let taps: &[f32] = match &self.fixed {
                Some(f) => f,
                None => {
                    self.taps(t - i0 as f64, &mut tmp);
                    &tmp
                }
            };
            out.push(window.iter().zip(taps).map(|(a, b)| a * b).sum());
            self.next_out += 1;
        }
        // Drop input no later output will touch.
        let t = self.next_out as f64 * self.ratio;
        let keep_from = t.floor() as i64 - self.half as i64 + 1;
        let drop = (keep_from - self.base).clamp(0, self.buf.len() as i64) as usize;
        if drop > 0 {
            self.buf.drain(..drop);
            self.base += drop as i64;
        }
    }

    /// Feeds input samples; appends the output samples that are now complete.
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend_from_slice(input);
        self.total_in += input.len() as u64;
        self.run(out, None);
    }

    /// Flushes the tail (the kernel's look-ahead sees zeros).
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        self.buf.resize(self.buf.len() + self.half + 1, 0.0);
        self.run(out, Some(self.total_in));
    }
}

/// Reads a proxy WAV (any channel count, 16/24/32-bit) as 16 kHz mono f32.
/// `cancel` is polled per block; `progress` gets 0..1.
pub fn read_16k_mono(
    path: &Path,
    cancel: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<Vec<f32>> {
    let info = wav::read_info(path)?;
    let total = info.frames().max(1) as f32;
    let mut rs =
        (info.sample_rate != WHISPER_RATE).then(|| Resampler::new(info.sample_rate, WHISPER_RATE));
    let mut out = Vec::with_capacity(
        (info.frames() as f64 * WHISPER_RATE as f64 / info.sample_rate as f64) as usize + 16,
    );
    let mut done = 0u64;
    let mut cancelled = false;
    let mut f32s = Vec::new();
    wav::for_each_mono_block(path, &info, |block| {
        if cancel() {
            cancelled = true;
            return false;
        }
        f32s.clear();
        f32s.extend(block.iter().map(|&s| s as f32 / 32768.0));
        match rs.as_mut() {
            Some(r) => r.push(&f32s, &mut out),
            None => out.extend_from_slice(&f32s),
        }
        done += block.len() as u64;
        progress(done as f32 / total);
        true
    })?;
    if cancelled {
        return Err(MediaError::Cancelled);
    }
    if let Some(r) = rs.as_mut() {
        r.finish(&mut out);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, hz: f64, n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f64::consts::PI * hz * i as f64 / rate as f64).sin() as f32 * 0.5)
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    fn run(rin: u32, rout: u32, x: &[f32], block: usize) -> Vec<f32> {
        let mut r = Resampler::new(rin, rout);
        let mut out = Vec::new();
        for c in x.chunks(block) {
            r.push(c, &mut out);
        }
        r.finish(&mut out);
        out
    }

    #[test]
    fn length_is_exact_for_integer_and_fractional_ratios() {
        let x = sine(48_000, 440.0, 48_000);
        assert_eq!(run(48_000, 16_000, &x, 4096).len(), 16_000);
        let y = sine(44_100, 440.0, 44_100);
        assert_eq!(run(44_100, 16_000, &y, 1000).len(), 16_000);
    }

    #[test]
    fn passband_kept_and_alias_rejected() {
        let pass = run(48_000, 16_000, &sine(48_000, 1000.0, 48_000), 4096);
        // 0.5 amplitude sine -> rms 0.3536; ignore the edges.
        let r = rms(&pass[200..pass.len() - 200]);
        assert!((r - 0.3536).abs() < 0.01, "passband rms {r}");
        // 12 kHz would alias to 4 kHz without the low-pass.
        let alias = run(48_000, 16_000, &sine(48_000, 12_000.0, 48_000), 4096);
        assert!(rms(&alias[200..alias.len() - 200]) < 0.005);
    }

    #[test]
    fn block_size_does_not_change_the_result() {
        let x = sine(44_100, 700.0, 20_000);
        let a = run(44_100, 16_000, &x, 20_000);
        let b = run(44_100, 16_000, &x, 333);
        assert_eq!(a.len(), b.len());
        assert!(a.iter().zip(&b).all(|(p, q)| (p - q).abs() < 1e-5));
    }

    #[test]
    fn reads_proxy_style_wav() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("a.wav");
        // 2 s of 1 kHz, 48 kHz stereo S24LE.
        wav::write_pcm(&p, 2, 48_000, 24, 96_000, |n| {
            ((2.0 * std::f64::consts::PI * 1000.0 * n as f64 / 48_000.0).sin() * 0.5 * 8_388_607.0)
                as i32
        })
        .unwrap();
        let x = read_16k_mono(&p, &|| false, &|_| {}).unwrap();
        assert_eq!(x.len(), 32_000);
        assert!((rms(&x[500..x.len() - 500]) - 0.3536).abs() < 0.01);
        assert!(matches!(
            read_16k_mono(&p, &|| true, &|_| {}),
            Err(MediaError::Cancelled)
        ));
    }
}
