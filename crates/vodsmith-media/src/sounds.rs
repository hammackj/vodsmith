//! Sound cues: a short sound learned from one recording (the level-up
//! "ding" in the game audio) and found again in every recording by
//! normalised cross-correlation.
//!
//! - The cues are the user's (`~/.config/vodsmith/sounds.json`, or
//!   `$VODSMITH_CONFIG_DIR/...`); each cue's clip is a 16 kHz mono WAV in
//!   `sounds/<id>.wav` beside it. [`learn`] cuts the clip out of a
//!   recording's audio proxy.
//! - [`SoundsJob`] scans one audio stream of a recording for every cue of
//!   that stream's role and caches the hits (kind `sounds`, keyed by the
//!   stream, the cues' clips and thresholds).
//! - A hit's score is the correlation of the clip with the audio at that
//!   moment, divided by both energies (1.0 is the clip itself). Hits closer
//!   than [`min_gap`] keep the best.
//!
//! The editor shows hits on the Keywords lane under the cue's label, and the
//! rough cut keeps [`SoundCue::keep_before`] .. [`SoundCue::keep_after`]
//! around each one out of its dead-air cuts.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Asset, AudioRole, Project};
use vodsmith_core::time::{Ns, Range};
use vodsmith_core::trimends::AssetSpans;

use crate::cache::{Artifact, ArtifactKind, ArtifactStatus, CacheDb, params_hash};
use crate::error::{MediaError, Result};
use crate::jobs::{AssetKey, Job, JobCtx, JobError, JobKind, Resource};
use crate::proxy::{audio_path, proxy_dir};
use crate::resample::{Resampler, WHISPER_RATE};
use crate::wav;

/// Sample rate of the clips and of the scan.
pub const RATE: u32 = WHISPER_RATE;
/// The longest clip.
pub const MAX_CLIP: Ns = Ns(5_000_000_000);
/// The shortest clip.
pub const MIN_CLIP: Ns = Ns(200_000_000);
/// FFT size of the scan.
const FFT: usize = 1 << 18;
/// Windows quieter than this (RMS, full scale 1) never match.
const FLOOR_RMS: f64 = 1e-4;

/// One learned sound.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundCue {
    /// `ding`: letters, digits, `-` and `_`; also the clip's file name.
    pub id: String,
    /// Shown on the timeline: `Ding!`.
    pub label: String,
    /// The audio it is listened for in.
    pub role: AudioRole,
    /// The lowest score that counts (0..1).
    pub threshold: f32,
    /// Seconds before a hit the rough cut leaves in.
    pub keep_before: f64,
    /// Seconds after a hit's start the rough cut leaves in.
    pub keep_after: f64,
    /// Hash of the clip, so a relearned clip scans again.
    pub clip_hash: String,
    /// Where it was learned from, for people.
    pub learned_from: String,
}

impl Default for SoundCue {
    fn default() -> Self {
        SoundCue {
            id: String::new(),
            label: String::new(),
            role: AudioRole::Game,
            threshold: 0.6,
            keep_before: 3.0,
            keep_after: 3.0,
            clip_hash: String::new(),
            learned_from: String::new(),
        }
    }
}

impl SoundCue {
    /// The source range a hit at `at` keeps in a recording `duration` long.
    pub fn keep(&self, at: Ns, duration: Ns) -> (Ns, Ns) {
        let before = Ns::from_secs_f64(self.keep_before.max(0.0));
        let after = Ns::from_secs_f64(self.keep_after.max(0.0));
        (
            Ns((at.0 - before.0).max(0)),
            Ns((at.0 + after.0).min(duration.0)),
        )
    }
}

/// Why `id` cannot name a cue, or `None`.
pub fn check_id(id: &str) -> Option<&'static str> {
    if id.is_empty() || id.len() > 40 {
        Some("a sound's id is 1 to 40 characters")
    } else if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Some("a sound's id may only use letters, digits, '-' and '_'")
    } else {
        None
    }
}

/// A cue with its clip's samples (16 kHz mono).
pub type Clip = (SoundCue, Vec<f32>);

/// The cue list and where its clips are.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sounds {
    pub cues: Vec<SoundCue>,
    /// `sounds.json`; `None` in memory.
    path: Option<PathBuf>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct File {
    cues: Vec<SoundCue>,
}

impl Sounds {
    /// `~/.config/vodsmith/sounds.json`, or `$VODSMITH_CONFIG_DIR/...`.
    pub fn default_path() -> Option<PathBuf> {
        crate::dirs::config_dir().map(|d| d.join("sounds.json"))
    }

    /// The user's cues; none when the file is missing or unreadable (with a
    /// warning in the log for the latter).
    pub fn load_default() -> Sounds {
        let Some(path) = Self::default_path() else {
            return Sounds::default();
        };
        Self::load(&path).unwrap_or_else(|e| {
            tracing::warn!("ignoring {}: {e}", path.display());
            Sounds {
                cues: Vec::new(),
                path: Some(path),
            }
        })
    }

    pub fn load(path: &Path) -> Result<Sounds> {
        let cues = match std::fs::read(path) {
            Ok(b) => {
                serde_json::from_slice::<File>(&b)
                    .map_err(|e| MediaError::Invalid(format!("{}: {e}", path.display())))?
                    .cues
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(MediaError::io(path, e)),
        };
        Ok(Sounds {
            cues,
            path: Some(path.to_path_buf()),
        })
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(&File {
            cues: self.cues.clone(),
        })
        .map_err(|e| MediaError::Invalid(e.to_string()))?;
        crate::library::write_atomic(path, &bytes)
    }

    pub fn get(&self, id: &str) -> Option<&SoundCue> {
        self.cues.iter().find(|c| c.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut SoundCue> {
        self.cues.iter_mut().find(|c| c.id == id)
    }

    /// The clip of cue `id`: `sounds/<id>.wav` beside the list.
    pub fn clip_path(&self, id: &str) -> Option<PathBuf> {
        Some(
            self.path
                .as_ref()?
                .parent()?
                .join("sounds")
                .join(format!("{id}.wav")),
        )
    }

    /// Removes cue `id` and its clip. False when there is none.
    pub fn remove(&mut self, id: &str) -> Result<bool> {
        let Some(i) = self.cues.iter().position(|c| c.id == id) else {
            return Ok(false);
        };
        self.cues.remove(i);
        if let Some(p) = self.clip_path(id) {
            let _ = std::fs::remove_file(p);
        }
        self.save()?;
        Ok(true)
    }

    /// The cues listened for in `role` audio, with their clips. Cues whose
    /// clip cannot be read are left out (with a warning in the log).
    pub fn clips_for(&self, role: AudioRole) -> Vec<Clip> {
        self.cues
            .iter()
            .filter(|c| c.role == role)
            .filter_map(|c| {
                let p = self.clip_path(&c.id)?;
                match wav::read_channel_f32(&p, 0) {
                    Ok((_, s)) => Some((c.clone(), s)),
                    Err(e) => {
                        tracing::warn!("sound {}: {e}", c.id);
                        None
                    }
                }
            })
            .collect()
    }
}

/// Hash of a clip's samples.
fn clip_hash(samples: &[f32]) -> String {
    let mut h = blake3::Hasher::new();
    for s in samples {
        h.update(&s.to_le_bytes());
    }
    h.finalize().to_hex()[..16].to_string()
}

/// `len` of the WAV at `path` from `start`, as 16 kHz mono.
pub fn read_range(path: &Path, start: Ns, len: Ns) -> Result<Vec<f32>> {
    let info = wav::read_info(path)?;
    let rate = info.sample_rate as i64;
    let from = (start.0 as i128 * rate as i128 / 1_000_000_000) as u64;
    let to = from + (len.0 as i128 * rate as i128 / 1_000_000_000) as u64;
    if to > info.frames() {
        return Err(MediaError::Invalid(
            "the sound runs past the end of the recording".into(),
        ));
    }
    let mut raw = Vec::with_capacity((to - from) as usize);
    let mut at = 0u64;
    wav::for_each_mono_block(path, &info, |block| {
        let end = at + block.len() as u64;
        if end > from {
            let a = from.saturating_sub(at) as usize;
            let b = (to.min(end) - at) as usize;
            raw.extend(block[a..b].iter().map(|&s| s as f32 / 32768.0));
        }
        at = end;
        at < to
    })?;
    if info.sample_rate == RATE {
        return Ok(raw);
    }
    let mut rs = Resampler::new(info.sample_rate, RATE);
    let mut out = Vec::new();
    rs.push(&raw, &mut out);
    rs.finish(&mut out);
    Ok(out)
}

/// Where a sound near `around` (source time in the WAV) starts: the
/// sharpest rise in loudness from 0.75 s before to 1 s after it, so a
/// right-click a little off still learns the sound from its start. `around`
/// when nothing rises clearly (10 dB over the moment before).
pub fn find_onset(wav_path: &Path, around: Ns) -> Result<Ns> {
    const STEP: usize = (RATE / 100) as usize; // 10 ms
    const BEFORE: usize = 5;
    let from = Ns((around.0 - 750_000_000).max(0));
    let total = wav::read_info(wav_path)?;
    let dur =
        Ns((total.frames() as i128 * 1_000_000_000 / total.sample_rate.max(1) as i128) as i64);
    let len = Ns((around.0 + 1_000_000_000).min(dur.0) - from.0);
    if len.0 <= 0 {
        return Ok(around);
    }
    let s = read_range(wav_path, from, len)?;
    let rms: Vec<f64> = s
        .chunks(STEP)
        .map(|c| (c.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / c.len() as f64).sqrt())
        .collect();
    let mut best: Option<(usize, f64)> = None;
    for i in BEFORE..rms.len() {
        let prev = rms[i - BEFORE..i].iter().sum::<f64>() / BEFORE as f64;
        if rms[i] < FLOOR_RMS * 30.0 {
            continue;
        }
        let rise = rms[i] / (prev + FLOOR_RMS);
        if rise > best.map_or(0.0, |b| b.1) {
            best = Some((i, rise));
        }
    }
    let Some((i, _)) = best.filter(|b| b.1 >= 3.16) else {
        return Ok(around);
    };
    // The sharpest jump is often inside the attack: step back while it is
    // still clearly above the quiet before it (at most 200 ms).
    let mut quiet: Vec<f64> = rms[i.saturating_sub(60)..i.saturating_sub(10).max(1)].to_vec();
    quiet.sort_by(f64::total_cmp);
    let floor = quiet.get(quiet.len() / 2).copied().unwrap_or(0.0);
    let mut j = i;
    while j > 0 && i - j < 20 && rms[j - 1] > floor * 2.0 + FLOOR_RMS {
        j -= 1;
    }
    // A little before it, so the whole attack is in the clip.
    let at = j.saturating_sub(3) * STEP;
    Ok(Ns(from.0 + at as i64 * 1_000_000_000 / RATE as i64))
}

/// What to learn: cue `id` from `len` of `wav` (an audio proxy) starting
/// at source time `start`.
pub struct Learn<'a> {
    pub id: &'a str,
    /// The label for a new cue, or a new label for an existing one.
    pub label: Option<&'a str>,
    pub role: AudioRole,
    pub wav: &'a Path,
    pub start: Ns,
    pub len: Ns,
    /// Where it came from, for people.
    pub learned_from: String,
}

/// Learns a cue: saves the clip and adds the cue, or replaces the clip of
/// an existing one (its label only when one is given; its threshold and
/// keep times stay).
pub fn learn(sounds: &mut Sounds, what: Learn<'_>) -> Result<SoundCue> {
    let Learn {
        id,
        label,
        role,
        wav: wav_path,
        start,
        len,
        learned_from,
    } = what;
    if let Some(m) = check_id(id) {
        return Err(MediaError::Invalid(m.into()));
    }
    if len < MIN_CLIP || len > MAX_CLIP {
        return Err(MediaError::Invalid(format!(
            "a sound is {:.1} to {:.1} s long",
            MIN_CLIP.as_secs_f64(),
            MAX_CLIP.as_secs_f64()
        )));
    }
    let clip = read_range(wav_path, start, len)?;
    let rms =
        (clip.iter().map(|s| (*s as f64).powi(2)).sum::<f64>() / clip.len().max(1) as f64).sqrt();
    if rms < FLOOR_RMS * 10.0 {
        return Err(MediaError::Invalid(
            "that part of the audio is silent; nothing to learn".into(),
        ));
    }
    let path = sounds
        .clip_path(id)
        .ok_or_else(|| MediaError::Invalid("no config folder for sounds".into()))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| MediaError::io(dir, e))?;
    }
    wav::write_pcm(&path, 1, RATE, 16, clip.len() as u64, |i| {
        (clip[i as usize].clamp(-1.0, 1.0) * 32767.0) as i32
    })?;
    // What was written, so the hash matches what a scan reads back.
    let (_, saved) = wav::read_channel_f32(&path, 0)?;
    let hash = clip_hash(&saved);
    let cue = match sounds.get_mut(id) {
        Some(c) => {
            if let Some(l) = label {
                c.label = l.to_string();
            }
            c.role = role;
            c.clip_hash = hash;
            c.learned_from = learned_from;
            c.clone()
        }
        None => {
            let c = SoundCue {
                id: id.to_string(),
                label: label.map_or_else(|| id.to_string(), str::to_string),
                role,
                clip_hash: hash,
                learned_from,
                ..SoundCue::default()
            };
            sounds.cues.push(c.clone());
            c
        }
    };
    sounds.save()?;
    Ok(cue)
}

/// One place a cue sounds, in source time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SoundHit {
    pub cue: String,
    /// Where the clip starts.
    pub at: Ns,
    pub score: f32,
}

/// Hits of the same cue closer than this keep the best: the clip's length,
/// at least 3 s.
pub fn min_gap(clip_len: usize) -> usize {
    clip_len.max(3 * RATE as usize)
}

/// One clip's state in a scan.
struct Probe {
    cue: String,
    threshold: f32,
    len: usize,
    norm: f64,
    /// The clip's spectrum, conjugated.
    spectrum: Vec<Complex<f32>>,
    gap: usize,
    /// The window being looked at: (best position, best score, ends at).
    open: Option<(u64, f32, u64)>,
    /// No new window before this position.
    quiet_until: u64,
    hits: Vec<SoundHit>,
}

impl Probe {
    fn see(&mut self, pos: u64, score: f32) {
        if let Some((best, s, end)) = self.open {
            if pos < end {
                if score > s {
                    self.open = Some((pos, score, end));
                }
                return;
            }
            self.emit(best, s);
        }
        if score >= self.threshold && pos >= self.quiet_until {
            self.open = Some((pos, score, pos + self.gap as u64));
        }
    }

    fn emit(&mut self, best: u64, score: f32) {
        self.open = None;
        self.quiet_until = best + self.gap as u64;
        self.hits.push(SoundHit {
            cue: self.cue.clone(),
            at: Ns((best as i128 * 1_000_000_000 / RATE as i128) as i64),
            score,
        });
    }

    fn finish(&mut self) {
        if let Some((best, s, _)) = self.open {
            self.emit(best, s);
        }
    }
}

/// Finds clips in a stream of 16 kHz mono samples, fed in any block sizes.
pub struct Scanner {
    probes: Vec<Probe>,
    fft: Arc<dyn RealToComplex<f32>>,
    ifft: Arc<dyn ComplexToReal<f32>>,
    /// Samples not yet scanned past; `buf[0]` is at `start`.
    buf: Vec<f32>,
    start: u64,
    /// Positions one FFT frame scores.
    hop: usize,
}

impl Scanner {
    /// Clips are (cue, samples). Clips longer than [`MAX_CLIP`] are cut.
    pub fn new(clips: &[Clip]) -> Scanner {
        let mut planner = RealFftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(FFT);
        let ifft = planner.plan_fft_inverse(FFT);
        let max = (MAX_CLIP.0 as i128 * RATE as i128 / 1_000_000_000) as usize;
        let mut longest = 1;
        let probes = clips
            .iter()
            .filter(|(_, s)| !s.is_empty())
            .map(|(cue, s)| {
                let s = &s[..s.len().min(max)];
                let mean = s.iter().map(|v| *v as f64).sum::<f64>() / s.len() as f64;
                let mut padded = vec![0f32; FFT];
                for (d, v) in padded.iter_mut().zip(s) {
                    *d = (*v as f64 - mean) as f32;
                }
                let norm = padded
                    .iter()
                    .map(|v| (*v as f64).powi(2))
                    .sum::<f64>()
                    .sqrt();
                let mut spectrum = fft.make_output_vec();
                fft.process(&mut padded, &mut spectrum)
                    .expect("fft sizes match");
                for c in &mut spectrum {
                    *c = c.conj();
                }
                longest = longest.max(s.len());
                Probe {
                    cue: cue.id.clone(),
                    threshold: cue.threshold,
                    len: s.len(),
                    norm: norm.max(1e-12),
                    spectrum,
                    gap: min_gap(s.len()),
                    open: None,
                    quiet_until: 0,
                    hits: Vec::new(),
                }
            })
            .collect();
        Scanner {
            probes,
            fft,
            ifft,
            buf: Vec::with_capacity(FFT * 2),
            start: 0,
            hop: FFT - longest + 1,
        }
    }

    pub fn push(&mut self, samples: &[f32]) {
        if self.probes.is_empty() {
            return;
        }
        self.buf.extend_from_slice(samples);
        while self.buf.len() >= FFT {
            self.frame(self.hop);
            self.buf.drain(..self.hop);
            self.start += self.hop as u64;
        }
    }

    /// Scores the rest and returns the hits, in time order.
    pub fn finish(mut self) -> Vec<SoundHit> {
        if !self.probes.is_empty() && !self.buf.is_empty() {
            let real = self.buf.len();
            self.buf.resize(FFT, 0.0);
            // Only positions whose whole window is real audio.
            self.frame(real.min(self.hop));
        }
        let mut hits: Vec<SoundHit> = self
            .probes
            .iter_mut()
            .flat_map(|p| {
                p.finish();
                std::mem::take(&mut p.hits)
            })
            .collect();
        hits.sort_by_key(|h| h.at);
        hits
    }

    /// Scores positions `0..count` of the frame in `buf[..FFT]`.
    fn frame(&mut self, count: usize) {
        let frame = &self.buf[..FFT];
        let mut energy = Vec::with_capacity(FFT + 1);
        energy.push(0f64);
        let mut acc = 0f64;
        for v in frame {
            acc += (*v as f64).powi(2);
            energy.push(acc);
        }
        let mut input = frame.to_vec();
        let mut spec = self.fft.make_output_vec();
        self.fft
            .process(&mut input, &mut spec)
            .expect("fft sizes match");
        let mut prod = self.ifft.make_input_vec();
        let mut corr = self.ifft.make_output_vec();
        let real = self.buf.len().min(FFT);
        for p in &mut self.probes {
            for ((o, a), b) in prod.iter_mut().zip(&spec).zip(&p.spectrum) {
                *o = a * b;
            }
            self.ifft
                .process(&mut prod, &mut corr)
                .expect("fft sizes match");
            let n = count.min((real + 1).saturating_sub(p.len));
            for (i, c) in corr.iter().enumerate().take(n) {
                let e = energy[i + p.len] - energy[i];
                let score = if e < FLOOR_RMS * FLOOR_RMS * p.len as f64 {
                    0.0
                } else {
                    (*c as f64 / FFT as f64 / (p.norm * e.sqrt())) as f32
                };
                p.see(self.start + i as u64, score);
            }
        }
    }
}

/// Scans the 16 kHz audio of a WAV (any rate) for `clips`.
pub fn scan_wav(
    path: &Path,
    clips: &[Clip],
    cancelled: &dyn Fn() -> bool,
    progress: &dyn Fn(f32),
) -> Result<Vec<SoundHit>> {
    let info = wav::read_info(path)?;
    let total = info.frames().max(1) as f32;
    let mut rs = (info.sample_rate != RATE).then(|| Resampler::new(info.sample_rate, RATE));
    let mut scanner = Scanner::new(clips);
    let (mut f32s, mut out) = (Vec::new(), Vec::new());
    let mut done = 0u64;
    let mut stopped = false;
    wav::for_each_mono_block(path, &info, |block| {
        if cancelled() {
            stopped = true;
            return false;
        }
        f32s.clear();
        f32s.extend(block.iter().map(|&s| s as f32 / 32768.0));
        out.clear();
        match rs.as_mut() {
            Some(r) => r.push(&f32s, &mut out),
            None => out.extend_from_slice(&f32s),
        }
        scanner.push(&out);
        done += block.len() as u64;
        progress(done as f32 / total);
        true
    })?;
    if stopped {
        return Err(MediaError::Cancelled);
    }
    if let Some(r) = rs.as_mut() {
        out.clear();
        r.finish(&mut out);
        scanner.push(&out);
    }
    Ok(scanner.finish())
}

/// The cache key of a scan of `stream` for `clips`.
pub fn scan_hash(stream: u32, clips: &[Clip]) -> String {
    let mut parts = vec!["sounds-v1".to_string(), stream.to_string()];
    for (c, _) in clips {
        parts.push(c.id.clone());
        parts.push(c.clip_hash.clone());
        parts.push(c.threshold.to_string());
    }
    let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
    params_hash(&refs)
}

/// The cached hits of a scan of `stream` of recording `key` for `clips`;
/// `None` when it has not run.
pub fn load_hits(
    db: &CacheDb,
    key: &str,
    stream: u32,
    clips: &[Clip],
) -> Result<Option<Vec<SoundHit>>> {
    match db.get_artifact(key, ArtifactKind::Sounds, &scan_hash(stream, clips))? {
        Some(Artifact {
            data: Some(d),
            status: ArtifactStatus::Ready,
            ..
        }) => serde_json::from_slice(&d)
            .map(Some)
            .map_err(|e| MediaError::Invalid(format!("sounds blob: {e}"))),
        _ => Ok(None),
    }
}

/// The cues to listen for in each of `asset`'s streams: (role, stream,
/// clips), for the roles that have cues.
pub fn asset_clips(sounds: &Sounds, asset: &Asset) -> Vec<(AudioRole, u32, Vec<Clip>)> {
    let mut roles: Vec<AudioRole> = Vec::new();
    for c in &sounds.cues {
        if !roles.contains(&c.role) {
            roles.push(c.role);
        }
    }
    roles
        .into_iter()
        .filter_map(|role| {
            let stream = asset.audio.iter().find(|a| a.role == role)?.index;
            let clips = sounds.clips_for(role);
            (!clips.is_empty()).then_some((role, stream, clips))
        })
        .collect()
}

/// The cached sound hits of `asset` (source time) with their cues. Streams
/// not scanned yet give none.
pub fn asset_hits(db: &CacheDb, sounds: &Sounds, asset: &Asset) -> Vec<(SoundCue, SoundHit)> {
    let mut out = Vec::new();
    for (_, stream, clips) in asset_clips(sounds, asset) {
        let Ok(Some(hits)) = load_hits(db, &asset.cache_key, stream, &clips) else {
            continue;
        };
        for h in hits {
            if let Some(c) = sounds.get(&h.cue) {
                out.push((c.clone(), h));
            }
        }
    }
    out.sort_by_key(|(_, h)| h.at);
    out
}

/// What the cached hits keep of every recording on the timeline (source
/// time, [`SoundCue::keep`] around each hit), for "Trim dead ends": a ding
/// in the quiet before the first word or after the last one stays.
pub fn timeline_keeps(db: &CacheDb, sounds: &Sounds, project: &Project) -> Vec<AssetSpans> {
    if sounds.cues.is_empty() {
        return Vec::new();
    }
    project
        .assets
        .iter()
        .filter(|a| {
            project
                .clips
                .iter()
                .any(|c| !c.is_title() && c.asset == a.id)
        })
        .filter_map(|a| {
            let spans: Vec<Range> = asset_hits(db, sounds, a)
                .iter()
                .map(|(c, h)| {
                    let (s, e) = c.keep(h.at, a.duration);
                    Range::new(s, e)
                })
                .filter(|r| !r.is_empty())
                .collect();
            (!spans.is_empty()).then_some(AssetSpans { asset: a.id, spans })
        })
        .collect()
}

/// What a saved sounds job keeps: the stream. The clips are read again
/// when it resumes.
#[derive(Serialize, Deserialize)]
pub struct SoundsSpec {
    pub stream: u32,
    pub role: AudioRole,
}

/// Queue job: every cue of `role` in one audio stream of a proxied
/// recording.
pub struct SoundsJob {
    pub key: AssetKey,
    pub stream: u32,
    pub role: AudioRole,
    pub clips: Vec<Clip>,
    pub wav: PathBuf,
    pub db: CacheDb,
}

impl SoundsJob {
    pub fn new(
        paths: &ProjectPaths,
        db: CacheDb,
        key: &str,
        stream: u32,
        role: AudioRole,
        clips: Vec<Clip>,
    ) -> SoundsJob {
        SoundsJob {
            key: key.to_string(),
            stream,
            role,
            clips,
            wav: audio_path(&proxy_dir(paths, key), stream),
            db,
        }
    }
}

impl Job for SoundsJob {
    fn kind(&self) -> JobKind {
        JobKind::Sounds
    }
    fn asset(&self) -> AssetKey {
        self.key.clone()
    }
    fn resource(&self) -> Resource {
        Resource::Cpu
    }
    fn artifact(&self) -> Option<(ArtifactKind, String)> {
        Some((ArtifactKind::Sounds, scan_hash(self.stream, &self.clips)))
    }
    fn params(&self) -> Option<serde_json::Value> {
        serde_json::to_value(SoundsSpec {
            stream: self.stream,
            role: self.role,
        })
        .ok()
    }
    fn run(&mut self, ctx: &JobCtx) -> std::result::Result<(), JobError> {
        let hits = scan_wav(&self.wav, &self.clips, &|| ctx.is_cancelled(), &|f| {
            ctx.progress(f, "sounds")
        })?;
        let data = serde_json::to_vec(&hits).map_err(|e| MediaError::Invalid(e.to_string()))?;
        self.db.put_artifact(&Artifact::ready(
            &self.key,
            ArtifactKind::Sounds,
            &scan_hash(self.stream, &self.clips),
            None,
            Some(data),
        ))?;
        Ok(())
    }
}

/// Splits `cut` (source time) around the keep ranges, dropping pieces
/// shorter than `min_piece`. Keeps are any order and may overlap.
pub fn carve(cut: (Ns, Ns), keeps: &[(Ns, Ns)], min_piece: Ns) -> Vec<(Ns, Ns)> {
    let mut keeps: Vec<(Ns, Ns)> = keeps
        .iter()
        .copied()
        .filter(|(a, b)| *b > cut.0 && *a < cut.1)
        .collect();
    keeps.sort();
    let mut out = Vec::new();
    let mut from = cut.0;
    for (a, b) in keeps {
        if a > from {
            out.push((from, a.min(cut.1)));
        }
        from = from.max(b);
    }
    if from < cut.1 {
        out.push((from, cut.1));
    }
    out.retain(|(a, b)| b.0 - a.0 >= min_piece.0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000_000;

    /// A chirp-ish "ding": two decaying tones, `secs` long.
    fn ding(secs: f64) -> Vec<f32> {
        let n = (secs * RATE as f64) as usize;
        (0..n)
            .map(|i| {
                let t = i as f64 / RATE as f64;
                let env = (-t * 2.0).exp();
                (env * (0.3 * (2.0 * std::f64::consts::PI * 880.0 * t).sin()
                    + 0.2 * (2.0 * std::f64::consts::PI * 1320.0 * t * (1.0 + 0.1 * t)).sin()))
                    as f32
            })
            .collect()
    }

    /// Deterministic noise.
    fn noise(n: usize, amp: f32, seed: u64) -> Vec<f32> {
        let mut x = seed;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                ((x % 20_001) as f32 / 10_000.0 - 1.0) * amp
            })
            .collect()
    }

    fn cue(id: &str) -> SoundCue {
        SoundCue {
            id: id.into(),
            label: "Ding!".into(),
            ..SoundCue::default()
        }
    }

    #[test]
    fn a_clip_is_found_again_in_noise_and_nowhere_else() {
        let clip = ding(1.5);
        let r = RATE as usize;
        let mut audio = noise(40 * r, 0.05, 7);
        // The ding at 5.25 s (louder) and 31 s (quieter, under more noise).
        for (at, gain) in [(5.25, 1.0f32), (31.0, 0.5)] {
            let s = (at * r as f64) as usize;
            for (i, v) in clip.iter().enumerate() {
                audio[s + i] += v * gain;
            }
        }
        // A different tone that must not match.
        for i in 0..r {
            audio[18 * r + i] +=
                0.3 * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / r as f32).sin();
        }
        let mut sc = Scanner::new(&[(cue("ding"), clip)]);
        // Odd block sizes, so frames straddle blocks.
        for chunk in audio.chunks(12_345) {
            sc.push(chunk);
        }
        let hits = sc.finish();
        let at: Vec<f64> = hits.iter().map(|h| h.at.0 as f64 / S as f64).collect();
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert!((at[0] - 5.25).abs() < 0.01, "{at:?}");
        assert!((at[1] - 31.0).abs() < 0.01, "{at:?}");
        assert!(hits[0].score > 0.9, "{hits:?}");
        assert!(hits[1].score > 0.6, "{hits:?}");
    }

    #[test]
    fn a_ding_at_the_very_end_is_found() {
        let clip = ding(1.0);
        let r = RATE as usize;
        let mut audio = noise(5 * r, 0.01, 3);
        audio.extend_from_slice(&clip);
        let mut sc = Scanner::new(&[(cue("ding"), clip)]);
        sc.push(&audio);
        let hits = sc.finish();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!((hits[0].at.0 - 5 * S).abs() < S / 100, "{hits:?}");
    }

    #[test]
    fn the_onset_is_found_near_a_click() {
        let t = tempfile::tempdir().unwrap();
        let p = t.path().join("a.wav");
        let r = RATE as usize;
        let mut audio = noise(6 * r, 0.005, 5);
        let clip = ding(1.5);
        for (i, v) in clip.iter().enumerate() {
            audio[3 * r + i] += v;
        }
        wav::write_pcm(&p, 1, RATE, 16, audio.len() as u64, |i| {
            (audio[i as usize].clamp(-1.0, 1.0) * 32767.0) as i32
        })
        .unwrap();
        for click in [2.6, 3.0, 3.4] {
            let at = find_onset(&p, Ns::from_secs_f64(click)).unwrap();
            assert!((at.0 - 3 * S).abs() <= S / 25, "click {click}: {at:?}");
        }
        // Nothing rises there: the click itself.
        let at = find_onset(&p, Ns::from_secs_f64(1.0)).unwrap();
        assert_eq!(at, Ns::from_secs_f64(1.0));
    }

    #[test]
    fn silence_never_matches() {
        let mut sc = Scanner::new(&[(cue("ding"), ding(1.0))]);
        sc.push(&vec![0.0; 10 * RATE as usize]);
        assert!(sc.finish().is_empty());
    }

    #[test]
    fn cuts_are_carved_around_the_keeps() {
        let ns = |s: i64| Ns(s * S);
        let cut = (ns(10), ns(40));
        let keeps = [
            (ns(15), ns(21)),
            (ns(19), ns(25)),
            (ns(38), ns(44)),
            (ns(0), ns(2)),
        ];
        assert_eq!(
            carve(cut, &keeps, Ns(S / 2)),
            vec![(ns(10), ns(15)), (ns(25), ns(38))]
        );
        // A piece shorter than the minimum stays in.
        assert_eq!(carve(cut, &[(ns(10), ns(39))], ns(2)), vec![]);
        assert_eq!(carve(cut, &[], ns(1)), vec![cut]);
    }

    #[test]
    fn a_cue_is_learned_from_a_wav_and_scanned_for() {
        let t = tempfile::tempdir().unwrap();
        let wav_path = t.path().join("audio_2.wav");
        // 48 kHz stereo: noise with a ding at 4 s and 12 s.
        let r48 = 48_000usize;
        let clip16 = ding(1.5);
        let mut mono = noise(20 * r48, 0.02, 11);
        let up: Vec<f32> = (0..clip16.len() * 3).map(|i| clip16[i / 3]).collect();
        for at in [4usize, 12] {
            for (i, v) in up.iter().enumerate() {
                mono[at * r48 + i] += v;
            }
        }
        wav::write_pcm(&wav_path, 2, 48_000, 16, mono.len() as u64, |i| {
            (mono[i as usize].clamp(-1.0, 1.0) * 32767.0) as i32
        })
        .unwrap();
        let mut sounds = Sounds::load(&t.path().join("sounds.json")).unwrap();
        let c = learn(
            &mut sounds,
            Learn {
                id: "ding",
                label: Some("Ding!"),
                role: AudioRole::Game,
                wav: &wav_path,
                start: Ns(4 * S),
                len: Ns(3 * S / 2),
                learned_from: "test".into(),
            },
        )
        .unwrap();
        assert_eq!(c.label, "Ding!");
        assert!(t.path().join("sounds/ding.wav").is_file());
        let again = Sounds::load(&t.path().join("sounds.json")).unwrap();
        assert_eq!(again.cues, vec![c.clone()]);
        let clips = again.clips_for(AudioRole::Game);
        assert_eq!(clips.len(), 1);
        assert!(again.clips_for(AudioRole::Mic).is_empty());
        let hits = scan_wav(&wav_path, &clips, &|| false, &|_| {}).unwrap();
        let at: Vec<i64> = hits.iter().map(|h| (h.at.0 + S / 20) / S).collect();
        assert_eq!(at, vec![4, 12], "{hits:?}");
        // Silence is refused.
        let quiet = t.path().join("quiet.wav");
        wav::write_pcm(&quiet, 1, 16_000, 16, 32_000, |_| 0).unwrap();
        let mut s2 = Sounds::load(&t.path().join("s2.json")).unwrap();
        let e = learn(
            &mut s2,
            Learn {
                id: "x",
                label: None,
                role: AudioRole::Game,
                wav: &quiet,
                start: Ns(0),
                len: Ns(S),
                learned_from: String::new(),
            },
        );
        assert!(e.unwrap_err().to_string().contains("silent"));
        assert!(check_id("bad id").is_some());
    }
}
