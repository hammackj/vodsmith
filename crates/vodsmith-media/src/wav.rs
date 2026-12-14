//! Minimal streaming reader for the integer PCM WAVs the proxy step writes
//! (16/24/32-bit little-endian, as produced by `wavenc`).

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use crate::error::{MediaError, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WavInfo {
    pub channels: u16,
    pub sample_rate: u32,
    pub bits: u16,
    pub data_offset: u64,
    /// Bytes of sample data (clamped to the file length).
    pub data_len: u64,
}

impl WavInfo {
    pub fn frames(&self) -> u64 {
        self.data_len / (self.channels as u64 * (self.bits as u64 / 8))
    }
}

fn bad(path: &Path, msg: &str) -> MediaError {
    MediaError::Invalid(format!("{}: {msg}", path.display()))
}

pub fn read_info(path: &Path) -> Result<WavInfo> {
    let io = |e| MediaError::io(path, e);
    let mut f = File::open(path).map_err(io)?;
    let file_len = f.metadata().map_err(io)?.len();
    let mut hdr = [0u8; 12];
    f.read_exact(&mut hdr).map_err(io)?;
    if &hdr[0..4] != b"RIFF" || &hdr[8..12] != b"WAVE" {
        return Err(bad(path, "not a RIFF/WAVE file"));
    }
    let mut fmt: Option<(u16, u32, u16)> = None;
    loop {
        let mut ch = [0u8; 8];
        f.read_exact(&mut ch)
            .map_err(|_| bad(path, "no data chunk"))?;
        let size = u32::from_le_bytes(ch[4..8].try_into().unwrap()) as u64;
        let pos = f.stream_position().map_err(io)?;
        match &ch[0..4] {
            b"fmt " => {
                let mut b = [0u8; 16];
                f.read_exact(&mut b).map_err(io)?;
                let tag = u16::from_le_bytes([b[0], b[1]]);
                let channels = u16::from_le_bytes([b[2], b[3]]);
                let rate = u32::from_le_bytes(b[4..8].try_into().unwrap());
                let bits = u16::from_le_bytes([b[14], b[15]]);
                // 1 = PCM, 0xFFFE = extensible (integer in our files).
                if tag != 1 && tag != 0xFFFE {
                    return Err(bad(path, "not integer PCM"));
                }
                if !matches!(bits, 16 | 24 | 32) || channels == 0 {
                    return Err(bad(path, "unsupported sample format"));
                }
                fmt = Some((channels, rate, bits));
            }
            b"data" => {
                let (channels, sample_rate, bits) =
                    fmt.ok_or_else(|| bad(path, "data before fmt"))?;
                let avail = file_len.saturating_sub(pos);
                // A streamed WAV may carry a bogus size; never trust it past EOF.
                let data_len = if size == 0 || size > avail {
                    avail
                } else {
                    size
                };
                return Ok(WavInfo {
                    channels,
                    sample_rate,
                    bits,
                    data_offset: pos,
                    data_len,
                });
            }
            _ => {}
        }
        f.seek(SeekFrom::Start(pos + size + (size & 1)))
            .map_err(io)?;
    }
}

/// Calls `sink` with consecutive blocks of mono `i16` samples (the average of
/// all channels). `sink` returns false to stop early.
pub fn for_each_mono_block(
    path: &Path,
    info: &WavInfo,
    mut sink: impl FnMut(&[i16]) -> bool,
) -> Result<()> {
    let io = |e| MediaError::io(path, e);
    let mut f = BufReader::with_capacity(1 << 20, File::open(path).map_err(io)?);
    f.seek(SeekFrom::Start(info.data_offset)).map_err(io)?;
    let ch = info.channels as usize;
    let bps = info.bits as usize / 8;
    let frame_bytes = ch * bps;
    const FRAMES: usize = 1 << 15;
    let mut bytes = vec![0u8; FRAMES * frame_bytes];
    let mut out = vec![0i16; FRAMES];
    let mut left = info.frames();
    while left > 0 {
        let n = (left as usize).min(FRAMES);
        f.read_exact(&mut bytes[..n * frame_bytes]).map_err(io)?;
        for (i, frame) in bytes[..n * frame_bytes]
            .chunks_exact(frame_bytes)
            .enumerate()
        {
            let mut sum = 0i32;
            for s in frame.chunks_exact(bps) {
                // Top 16 bits of the little-endian sample.
                sum += i16::from_le_bytes([s[bps - 2], s[bps - 1]]) as i32;
            }
            out[i] = (sum / ch as i32) as i16;
        }
        left -= n as u64;
        if !sink(&out[..n]) {
            break;
        }
    }
    Ok(())
}

/// Reads one channel as `f32` in -1..1 (24/16/32-bit). For tests and small files.
pub fn read_channel_f32(path: &Path, channel: usize) -> Result<(WavInfo, Vec<f32>)> {
    let info = read_info(path)?;
    let io = |e| MediaError::io(path, e);
    let mut f = File::open(path).map_err(io)?;
    f.seek(SeekFrom::Start(info.data_offset)).map_err(io)?;
    let mut bytes =
        vec![0u8; info.frames() as usize * info.channels as usize * (info.bits as usize / 8)];
    f.read_exact(&mut bytes).map_err(io)?;
    let bps = info.bits as usize / 8;
    let fb = bps * info.channels as usize;
    let scale = (1u64 << (info.bits - 1)) as f32;
    let samples = bytes
        .chunks_exact(fb)
        .map(|fr| {
            let s = &fr[channel * bps..(channel + 1) * bps];
            let mut v = [0u8; 4];
            v[4 - bps..].copy_from_slice(s);
            (i32::from_le_bytes(v) >> (32 - info.bits)) as f32 / scale
        })
        .collect();
    Ok((info, samples))
}

/// Writes a PCM WAV (16/24-bit). Used by tests and the perf measurement.
pub fn write_pcm(
    path: &Path,
    channels: u16,
    rate: u32,
    bits: u16,
    frames: u64,
    mut gen_frame: impl FnMut(u64) -> i32,
) -> Result<()> {
    use std::io::{BufWriter, Write};
    let io = |e| MediaError::io(path, e);
    let mut w = BufWriter::new(File::create(path).map_err(io)?);
    let bps = bits as u32 / 8;
    let data_len = frames as u32 * channels as u32 * bps;
    w.write_all(b"RIFF").map_err(io)?;
    w.write_all(&(36 + data_len).to_le_bytes()).map_err(io)?;
    w.write_all(b"WAVEfmt ").map_err(io)?;
    w.write_all(&16u32.to_le_bytes()).map_err(io)?;
    w.write_all(&1u16.to_le_bytes()).map_err(io)?;
    w.write_all(&channels.to_le_bytes()).map_err(io)?;
    w.write_all(&rate.to_le_bytes()).map_err(io)?;
    w.write_all(&(rate * channels as u32 * bps).to_le_bytes())
        .map_err(io)?;
    w.write_all(&(channels * bps as u16).to_le_bytes())
        .map_err(io)?;
    w.write_all(&bits.to_le_bytes()).map_err(io)?;
    w.write_all(b"data").map_err(io)?;
    w.write_all(&data_len.to_le_bytes()).map_err(io)?;
    for n in 0..frames {
        // `gen_frame` returns a value in the sample's own integer range.
        let v = gen_frame(n);
        for _ in 0..channels {
            w.write_all(&v.to_le_bytes()[..bps as usize]).map_err(io)?;
        }
    }
    w.flush().map_err(io)
}
