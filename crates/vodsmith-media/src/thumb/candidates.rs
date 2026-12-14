//! Thumbnail candidates: full-resolution PNG frames from the
//! original recordings.
//!
//! Candidates are the frames at markers named like "thumb" (or of kind
//! `Thumbnail`), the first and last frame of the footage (the
//! intro and outro left out, stepping inward past a black or blurry one),
//! then the strongest activity peaks that are on the timeline, at
//! least [`MIN_GAP`] apart in source time. Near-black and blurry
//! frames (variance of the Laplacian on a downscaled gray image) are skipped.
//! Frames are extracted with a GStreamer seek and `pngenc`.

use std::path::{Path, PathBuf};

use gst::prelude::*;

use vodsmith_core::model::{AssetId, MarkerKind, Project};
use vodsmith_core::time::Ns;

use crate::activity::{ActivityParams, ActivityResult};
use crate::cache::CacheDb;
use crate::error::{MediaError, Result};
use crate::library::write_atomic;

/// Default number of candidates.
pub const MAX_CANDIDATES: usize = 12;
/// Peaks must be at least this far apart in source time.
pub const MIN_GAP: Ns = Ns(60_000_000_000);
/// Mean luma (0..255) below which a frame counts as black.
pub const MIN_MEAN: f64 = 18.0;
/// Variance of the Laplacian (320 px wide gray, 0..255) below which a frame
/// counts as blurry.
pub const MIN_SHARPNESS: f64 = 60.0;
/// Frames tried before giving up.
const MAX_ATTEMPTS: usize = 80;
const GRAY_WIDTH: i32 = 320;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateKind {
    /// A marker the user placed: always taken.
    Marker,
    /// An activity peak (scene change or large frame difference).
    Peak,
    /// The first or last frame of the footage; `label` says which.
    Edge,
}

/// How far inward an edge frame may move to find a usable frame.
const EDGE_TRIES: i64 = 10;
const EDGE_STEP: Ns = Ns(1_000_000_000);

/// The first and last frame of the footage (the series intro and outro left
/// out), each with the frames to try after it, stepping inward a second at a
/// time, in source time.
pub fn edge_candidates(project: &Project) -> Vec<Vec<Candidate>> {
    let bookends: Vec<_> = project
        .bookends
        .intro
        .iter()
        .chain(&project.bookends.outro)
        .copied()
        .collect();
    let video = |t: vodsmith_core::model::TrackId| {
        project
            .tracks
            .iter()
            .any(|tr| tr.id == t && tr.kind == vodsmith_core::model::TrackKind::Video)
    };
    let footage: Vec<_> = project
        .clips
        .iter()
        .filter(|c| video(c.track) && !c.is_title() && !bookends.contains(&c.id))
        .collect();
    let (Some(start), Some(end)) = (
        footage.iter().map(|c| c.timeline_start).min(),
        footage.iter().map(|c| c.timeline_end()).max(),
    ) else {
        return Vec::new();
    };
    let frame = project.settings.fps.frame_to_ns(1);
    let last = Ns(end.0 - frame.0);
    let tries = |from: Ns, dir: i64, label: &str| -> Vec<Candidate> {
        (0..EDGE_TRIES)
            .map(|k| Ns(from.0 + dir * k * EDGE_STEP.0))
            .filter(|t| *t >= start && *t <= last)
            .filter_map(|t| project.timeline_to_source(t))
            .map(|(asset, at)| Candidate {
                asset,
                at,
                kind: CandidateKind::Edge,
                score: f32::MAX,
                label: label.to_string(),
            })
            .collect()
    };
    vec![tries(start, 1, "first"), tries(last, -1, "last")]
}

/// A frame to extract, in source time of `asset`.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub asset: AssetId,
    pub at: Ns,
    pub kind: CandidateKind,
    /// Ranking among peaks (higher is better).
    pub score: f32,
    pub label: String,
}

/// Frames at "thumb" markers (name contains `thumb`, any case, or kind
/// `Thumbnail`) that show a recording, as source times.
pub fn marker_candidates(project: &Project) -> Vec<Candidate> {
    project
        .markers
        .iter()
        .filter(|m| {
            m.kind == MarkerKind::Thumbnail || m.name.to_ascii_lowercase().contains("thumb")
        })
        .filter_map(|m| {
            let (asset, at) = project.timeline_to_source(m.at)?;
            Some(Candidate {
                asset,
                at,
                kind: CandidateKind::Marker,
                score: f32::MAX,
                label: m.name.clone(),
            })
        })
        .collect()
}

/// Local maxima of the frame difference (within +-1 s) of `act`, strongest
/// first, restricted to source that is on the timeline.
pub fn peak_candidates(project: &Project, asset: AssetId, act: &ActivityResult) -> Vec<Candidate> {
    const HALF_WINDOW: usize = 10; // samples at 10 fps = 1 s
    let s = &act.samples;
    let scene = |pts: Ns| act.scenes.iter().any(|c| c.pts == pts);
    let mut out: Vec<Candidate> = Vec::new();
    for (i, x) in s.iter().enumerate() {
        if x.diff <= 0.0 {
            continue;
        }
        let lo = i.saturating_sub(HALF_WINDOW);
        let hi = (i + HALF_WINDOW + 1).min(s.len());
        if s[lo..hi].iter().any(|y| y.diff > x.diff) {
            continue;
        }
        if project.source_to_timeline(asset, x.pts).is_empty() {
            continue;
        }
        out.push(Candidate {
            asset,
            at: x.pts,
            kind: CandidateKind::Peak,
            score: x.diff,
            label: if scene(x.pts) { "scene" } else { "peak" }.into(),
        });
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.at.cmp(&b.at)));
    out
}

/// Picks up to `max` candidates. Markers come first and are always taken.
/// Peaks follow in order, skipping those closer than `min_gap` to a chosen
/// frame of the same asset; `accept` (frame extraction and quality check)
/// decides whether a peak is usable. At most `max_attempts` calls to `accept`.
pub fn select(
    cands: &[Candidate],
    max: usize,
    min_gap: Ns,
    max_attempts: usize,
    accept: &mut dyn FnMut(&Candidate) -> bool,
) -> Vec<Candidate> {
    let mut chosen: Vec<Candidate> = cands
        .iter()
        .filter(|c| c.kind == CandidateKind::Marker)
        .take(max)
        .cloned()
        .collect();
    let mut attempts = 0;
    for c in cands.iter().filter(|c| c.kind == CandidateKind::Peak) {
        if chosen.len() >= max || attempts >= max_attempts {
            break;
        }
        let near = chosen
            .iter()
            .any(|x| x.asset == c.asset && (x.at.0 - c.at.0).abs() < min_gap.0);
        if near {
            continue;
        }
        attempts += 1;
        if accept(c) {
            chosen.push(c.clone());
        }
    }
    chosen
}

/// `(mean luma, variance of the Laplacian)` of an 8-bit gray image.
pub fn frame_quality(gray: &[u8], width: usize, height: usize) -> (f64, f64) {
    if width < 3 || height < 3 || gray.len() < width * height {
        return (0.0, 0.0);
    }
    let mean = gray.iter().map(|&v| f64::from(v)).sum::<f64>() / gray.len() as f64;
    let at = |x: usize, y: usize| f64::from(gray[y * width + x]);
    let (mut sum, mut sum2, mut n) = (0.0, 0.0, 0.0);
    for y in 1..height - 1 {
        for x in 1..width - 1 {
            let l = at(x - 1, y) + at(x + 1, y) + at(x, y - 1) + at(x, y + 1) - 4.0 * at(x, y);
            sum += l;
            sum2 += l * l;
            n += 1.0;
        }
    }
    let m = sum / n;
    (mean, sum2 / n - m * m)
}

/// True when a frame is bright enough and sharp enough to be a candidate.
pub fn is_usable(mean: f64, sharpness: f64) -> bool {
    mean >= MIN_MEAN && sharpness >= MIN_SHARPNESS
}

/// One decoded frame: the PNG and the quality figures.
pub struct Frame {
    pub png: Vec<u8>,
    pub mean: f64,
    pub sharpness: f64,
}

/// Seeks one video file repeatedly and returns PNG frames.
pub struct FrameGrabber {
    pipeline: gst::Pipeline,
    png: gst_app::AppSink,
    gray: gst_app::AppSink,
}

impl Drop for FrameGrabber {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn gst_err(what: &str) -> MediaError {
    MediaError::Gst(what.to_string())
}

impl FrameGrabber {
    pub fn open(video: &Path) -> Result<FrameGrabber> {
        crate::init()?;
        let location = video
            .to_str()
            .ok_or_else(|| MediaError::Invalid(format!("non-UTF-8 path {}", video.display())))?;
        let desc = format!(
            "filesrc name=src ! decodebin ! tee name=t \
             t. ! queue ! videoconvert ! pngenc ! appsink name=png sync=false max-buffers=1 \
             t. ! queue ! videoconvertscale ! video/x-raw,format=GRAY8,width={GRAY_WIDTH} ! \
             appsink name=gray sync=false max-buffers=1"
        );
        let pipeline = gst::parse::launch(&desc)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| gst_err("thumbnail pipeline is not a pipeline"))?;
        let get = |name: &str| {
            pipeline
                .by_name(name)
                .ok_or_else(|| gst_err("element missing"))
        };
        get("src")?.set_property("location", location);
        let sink = |name: &str| {
            get(name)?
                .downcast::<gst_app::AppSink>()
                .map_err(|_| gst_err("sink is not an appsink"))
        };
        let (png, gray) = (sink("png")?, sink("gray")?);
        let g = FrameGrabber {
            pipeline,
            png,
            gray,
        };
        g.pipeline.set_state(gst::State::Paused)?;
        g.wait_async_done(30)?;
        Ok(g)
    }

    fn wait_async_done(&self, secs: u64) -> Result<()> {
        let bus = self
            .pipeline
            .bus()
            .ok_or_else(|| gst_err("pipeline has no bus"))?;
        let msg = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(secs),
            &[gst::MessageType::AsyncDone, gst::MessageType::Error],
        );
        match msg.as_ref().map(|m| m.view()) {
            Some(gst::MessageView::AsyncDone(_)) => Ok(()),
            Some(gst::MessageView::Error(e)) => Err(MediaError::Gst(e.error().to_string())),
            _ => Err(gst_err("timed out decoding a frame")),
        }
    }

    /// The frame at (or just after) `at` of the video.
    pub fn grab(&self, at: Ns) -> Result<Frame> {
        let pos = gst::ClockTime::from_nseconds(at.0.max(0) as u64);
        self.pipeline
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, pos)
            .map_err(|_| gst_err("seek failed"))?;
        self.wait_async_done(30)?;
        let wait = gst::ClockTime::from_seconds(5);
        let png = self
            .png
            .try_pull_preroll(wait)
            .ok_or_else(|| gst_err("no PNG frame"))?;
        let gray = self
            .gray
            .try_pull_preroll(wait)
            .ok_or_else(|| gst_err("no gray frame"))?;
        let png_bytes = png
            .buffer()
            .ok_or_else(|| gst_err("PNG sample has no buffer"))?
            .map_readable()
            .map_err(|e| MediaError::Gst(e.to_string()))?
            .as_slice()
            .to_vec();
        let gbuf = gray
            .buffer()
            .ok_or_else(|| gst_err("gray sample has no buffer"))?;
        let gmap = gbuf
            .map_readable()
            .map_err(|e| MediaError::Gst(e.to_string()))?;
        let caps = gray
            .caps()
            .ok_or_else(|| gst_err("gray sample has no caps"))?;
        let st = caps.structure(0).ok_or_else(|| gst_err("empty caps"))?;
        let (w, h) = (
            st.get::<i32>("width")
                .map_err(|e| MediaError::Gst(e.to_string()))? as usize,
            st.get::<i32>("height")
                .map_err(|e| MediaError::Gst(e.to_string()))? as usize,
        );
        // GRAY8 rows are padded to 4 bytes; repack when needed.
        let stride = gmap.len() / h.max(1);
        let packed: Vec<u8> = if stride == w {
            gmap.as_slice().to_vec()
        } else {
            gmap.as_slice()
                .chunks(stride)
                .take(h)
                .flat_map(|r| r[..w].iter().copied())
                .collect()
        };
        let (mean, sharpness) = frame_quality(&packed, w, h);
        Ok(Frame {
            png: png_bytes,
            mean,
            sharpness,
        })
    }
}

/// A written candidate.
#[derive(Clone, Debug)]
pub struct ThumbOut {
    pub path: PathBuf,
    pub asset: AssetId,
    pub at: Ns,
    pub kind: CandidateKind,
    pub label: String,
    pub mean: f64,
    pub sharpness: f64,
}

fn file_name(n: usize, c: &Candidate) -> String {
    let s = c.at.0.max(0) / 1_000_000_000;
    let kind = match c.kind {
        CandidateKind::Marker => "marker".to_string(),
        CandidateKind::Peak | CandidateKind::Edge => c.label.clone(),
    };
    format!(
        "{n:02}-{kind}-{:02}h{:02}m{:02}s.png",
        s / 3600,
        (s / 60) % 60,
        s % 60
    )
}

/// Whether `name` looks like one of our `NN-<kind>-HHhMMmSSs.png` files, or
/// its layout version (`.jpg`).
fn is_candidate_name(name: &str) -> bool {
    let b = name.as_bytes();
    (name.ends_with(".png") || name.ends_with(".jpg"))
        && b.len() > 3
        && b[0].is_ascii_digit()
        && b[1].is_ascii_digit()
        && b[2] == b'-'
}

/// Deletes the candidates an earlier run left in `out_dir`, so the folder holds
/// exactly this run's set.
fn remove_old_candidates(out_dir: &Path) -> Result<()> {
    let entries = std::fs::read_dir(out_dir).map_err(|e| MediaError::io(out_dir, e))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let is_file = entry.file_type().is_ok_and(|t| t.is_file());
        if is_file && entry.file_name().to_str().is_some_and(is_candidate_name) {
            std::fs::remove_file(&path).map_err(|e| MediaError::io(&path, e))?;
        }
    }
    Ok(())
}

/// Writes up to `max` candidates into `out_dir` from the original
/// recordings. `progress(done, wanted)` is called after each file. Assets
/// without a cached activity analysis contribute no peaks (markers still
/// work); a missing original is skipped with a warning.
pub fn generate(
    project: &Project,
    db: &CacheDb,
    out_dir: &Path,
    max: usize,
    progress: &dyn Fn(usize, usize),
) -> Result<Vec<ThumbOut>> {
    let mut warnings = Vec::new();
    let out = generate_with_warnings(project, db, out_dir, max, progress, &mut warnings);
    for w in &warnings {
        tracing::warn!("{w}");
    }
    out
}

/// [`generate`], but the problems that do not fail the run (a recording
/// without activity analysis, one that cannot be opened, a frame that cannot
/// be grabbed) are appended to `warnings` instead of being logged.
pub fn generate_with_warnings(
    project: &Project,
    db: &CacheDb,
    out_dir: &Path,
    max: usize,
    progress: &dyn Fn(usize, usize),
    warnings: &mut Vec<String>,
) -> Result<Vec<ThumbOut>> {
    if out_dir.exists() && !out_dir.is_dir() {
        return Err(MediaError::Invalid(format!(
            "{} exists and is not a directory",
            out_dir.display()
        )));
    }
    std::fs::create_dir_all(out_dir).map_err(|e| MediaError::io(out_dir, e))?;
    let mut cands = marker_candidates(project);
    let params = ActivityParams::default();
    for a in &project.assets {
        match ActivityResult::load(db, &a.cache_key, &params)? {
            Some(act) => cands.extend(peak_candidates(project, a.id, &act)),
            None => warnings.push(format!(
                "{}: no activity analysis; no peak thumbnails",
                a.path.display()
            )),
        }
    }
    let mut grabbers: std::collections::HashMap<AssetId, Option<FrameGrabber>> =
        std::collections::HashMap::new();
    let mut results: Vec<(Candidate, Frame)> = Vec::new();
    let mut grab = |c: &Candidate| -> Option<Frame> {
        let g = grabbers.entry(c.asset).or_insert_with(|| {
            let asset = project.asset(c.asset)?;
            let path = asset.path.clone();
            if let Err(e) = crate::relink::require_originals([asset], "grab frames") {
                warnings.push(e.to_string());
                return None;
            }
            match FrameGrabber::open(&path) {
                Ok(g) => Some(g),
                Err(e) => {
                    warnings.push(format!("cannot open {}: {e}", path.display()));
                    None
                }
            }
        });
        match g.as_ref()?.grab(c.at) {
            Ok(f) => Some(f),
            Err(e) => {
                warnings.push(format!("frame at {} failed: {e}", c.at));
                None
            }
        }
    };
    // The footage's first and last frames, each the first usable one
    // stepping inward.
    let mut edges: Vec<(Candidate, Frame)> = Vec::new();
    for tries in edge_candidates(project) {
        if edges.len() >= max {
            break;
        }
        let mut fallback = None;
        for c in &tries {
            let Some(f) = grab(c) else { continue };
            if is_usable(f.mean, f.sharpness) {
                fallback = None;
                edges.push((c.clone(), f));
                break;
            }
            fallback.get_or_insert((c.clone(), f));
        }
        // None usable: the edge frame itself, as asked for.
        edges.extend(fallback);
    }
    let max = max.saturating_sub(edges.len());
    let chosen = select(&cands, max, MIN_GAP, MAX_ATTEMPTS, &mut |c| {
        if c.kind == CandidateKind::Marker {
            return true;
        }
        match grab(c) {
            Some(f) if is_usable(f.mean, f.sharpness) => {
                results.push((c.clone(), f));
                progress(results.len(), max);
                true
            }
            _ => false,
        }
    });
    // Markers are not passed through `accept`; extract them now.
    for c in chosen.iter().filter(|c| c.kind == CandidateKind::Marker) {
        if let Some(f) = grab(c) {
            results.push((c.clone(), f));
        }
    }
    results.sort_by(|a, b| {
        (a.0.kind != CandidateKind::Marker)
            .cmp(&(b.0.kind != CandidateKind::Marker))
            .then(b.0.score.total_cmp(&a.0.score))
    });
    // Markers, then the first and last frame, then the peaks.
    let markers = results
        .iter()
        .take_while(|r| r.0.kind == CandidateKind::Marker)
        .count();
    results.splice(markers..markers, edges);
    remove_old_candidates(out_dir)?;
    let mut out = Vec::new();
    for (i, (c, f)) in results.into_iter().enumerate() {
        let path = out_dir.join(file_name(i + 1, &c));
        write_atomic(&path, &f.png)?;
        out.push(ThumbOut {
            path,
            asset: c.asset,
            at: c.at,
            kind: c.kind,
            label: c.label,
            mean: f.mean,
            sharpness: f.sharpness,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Sample;

    fn peak(asset: u64, secs: i64, score: f32) -> Candidate {
        Candidate {
            asset: AssetId(asset),
            at: Ns(secs * 1_000_000_000),
            kind: CandidateKind::Peak,
            score,
            label: "peak".into(),
        }
    }

    /// The first and last frame of the footage, the outro left
    /// out, stepping inward a second at a time.
    #[test]
    fn edges_are_the_footage_first_and_last_frames() {
        use vodsmith_core::testutil::*;
        let mut p = project_with_assets();
        insert(
            &mut p,
            vec![
                clip(10, V1, secs(0), secs(20)),
                vodsmith_core::model::Clip {
                    source_in: secs(30),
                    ..clip(11, V1, secs(20), secs(10))
                },
                // The outro, after the footage.
                vodsmith_core::model::Clip {
                    source_in: secs(50),
                    ..clip(12, V1, secs(30), secs(5))
                },
            ],
        );
        p.bookends.outro = vec![vodsmith_core::model::ClipId(12)];
        let e = edge_candidates(&p);
        assert_eq!(e.len(), 2);
        assert_eq!(e[0][0].at, Ns::ZERO);
        assert_eq!(e[0][1].at, secs(1));
        assert_eq!(e[0][0].label, "first");
        // The last footage frame: source 30 + 10 s - 1 frame of clip 11.
        let frame = p.settings.fps.frame_to_ns(1);
        assert_eq!(e[1][0].at, Ns(secs(40).0 - frame.0));
        assert_eq!(e[1][1].at, Ns(secs(39).0 - frame.0));
        assert_eq!(e[1][0].kind, CandidateKind::Edge);
        assert!(e.iter().all(|t| t.len() == EDGE_TRIES as usize));
        assert_eq!(file_name(2, &e[1][0]), "02-last-00h00m39s.png");
        assert!(edge_candidates(&project_with_assets()).is_empty());
    }

    #[test]
    fn old_candidates_are_recognized_and_removed() {
        assert!(is_candidate_name("03-peak-00h01m02s.png"));
        assert!(is_candidate_name("01-marker-00h00m00s.png"));
        assert!(!is_candidate_name("cover.png"));
        assert!(!is_candidate_name("1-x.png"));
        assert!(is_candidate_name("01-x.jpg"), "a layout version");
        let dir = tempfile::tempdir().unwrap();
        for n in ["01-marker-00h00m00s.png", "keep.png", "notes.txt"] {
            std::fs::write(dir.path().join(n), b"x").unwrap();
        }
        remove_old_candidates(dir.path()).unwrap();
        assert!(!dir.path().join("01-marker-00h00m00s.png").exists());
        assert!(dir.path().join("keep.png").exists());
        assert!(dir.path().join("notes.txt").exists());
    }

    #[test]
    fn selection_spreads_peaks_and_takes_markers_first() {
        let marker = Candidate {
            kind: CandidateKind::Marker,
            label: "thumb".into(),
            score: f32::MAX,
            ..peak(1, 100, 0.0)
        };
        let cands = vec![
            marker,
            peak(1, 130, 0.9), // within 60 s of the marker: skipped
            peak(1, 10, 0.8),
            peak(1, 30, 0.7), // within 60 s of 10: skipped
            peak(2, 50, 0.6), // other asset: fine
            peak(1, 200, 0.5),
        ];
        let got = select(&cands, 12, MIN_GAP, 100, &mut |_| true);
        let at: Vec<(u64, i64)> = got
            .iter()
            .map(|c| (c.asset.0, c.at.0 / 1_000_000_000))
            .collect();
        assert_eq!(at, [(1, 100), (1, 10), (2, 50), (1, 200)]);
        // max and rejection.
        let got = select(&cands, 2, MIN_GAP, 100, &mut |_| true);
        assert_eq!(got.len(), 2);
        let got = select(&cands, 12, MIN_GAP, 100, &mut |c| c.at.0 != 10_000_000_000);
        assert!(!got.iter().any(|c| c.at.0 == 10_000_000_000));
        assert!(
            got.iter()
                .any(|c| c.at.0 == 30_000_000_000 && c.asset.0 == 1)
        );
        // attempts are bounded.
        let mut n = 0;
        select(&cands, 12, MIN_GAP, 2, &mut |_| {
            n += 1;
            false
        });
        assert_eq!(n, 2);
    }

    #[test]
    fn quality_tells_black_flat_and_detailed_apart() {
        let (w, h) = (32, 32);
        let black = vec![0u8; w * h];
        let flat = vec![128u8; w * h];
        let noisy: Vec<u8> = (0..w * h)
            .map(|i| if (i / w + i % w) % 2 == 0 { 40 } else { 220 })
            .collect();
        let (m, s) = frame_quality(&black, w, h);
        assert!(!is_usable(m, s));
        let (m, s) = frame_quality(&flat, w, h);
        assert!(m > MIN_MEAN && s < 1.0 && !is_usable(m, s));
        let (m, s) = frame_quality(&noisy, w, h);
        assert!(is_usable(m, s));
    }

    #[test]
    fn peaks_are_local_maxima_on_the_timeline() {
        use vodsmith_core::testutil::*;
        let mut p = project_with_assets();
        // Source 0..20 s on the timeline.
        insert(&mut p, vec![clip(10, V1, secs(0), secs(20))]);
        let sample = |t: i64, d: f32| Sample {
            pts: Ns(t * 100_000_000),
            diff: d,
            variance: 0.1,
            mean: 0.5,
        };
        // 0.0 at 0 s, a peak at 5 s (0.5), a bigger one at 30 s (off timeline).
        let mut samples: Vec<Sample> = (0..400).map(|t| sample(t, 0.01)).collect();
        samples[50] = sample(50, 0.5);
        samples[300] = sample(300, 0.9);
        let act = ActivityResult {
            samples,
            low_activity: vec![],
            static_like: vec![],
            scenes: vec![],
        };
        let c = peak_candidates(&p, GAME, &act);
        assert_eq!(c[0].at, secs(5));
        assert!(c.iter().all(|c| c.at < secs(20)));
    }

    #[test]
    fn marker_candidates_by_name_or_kind() {
        use vodsmith_core::model::{Marker, MarkerId};
        use vodsmith_core::testutil::*;
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(20))]);
        let m = |id, at, name: &str, kind| Marker {
            id: MarkerId(id),
            at: secs(at),
            name: name.into(),
            kind,
        };
        p.markers = vec![
            m(20, 3, "Great Thumb moment", MarkerKind::Note),
            m(21, 4, "boss", MarkerKind::Thumbnail),
            m(22, 5, "just a note", MarkerKind::Note),
            m(23, 40, "thumb off timeline", MarkerKind::Note),
        ];
        let c = marker_candidates(&p);
        assert_eq!(
            c.iter().map(|c| c.at).collect::<Vec<_>>(),
            [secs(3), secs(4)]
        );
    }

    #[test]
    fn file_names_sort_and_carry_the_time() {
        assert_eq!(file_name(3, &peak(1, 3725, 0.1)), "03-peak-01h02m05s.png");
    }
}
