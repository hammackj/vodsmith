//! Step 2 of the render: `ffmpeg` copies the video into the MP4, encodes
//! the AAC (with its priming edit list) and applies the loudness gain.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use vodsmith_core::time::Ns;

use super::loudness::gain_filter;
use super::{RenderSettings, Shared, VideoCodec};
use crate::error::{EngineError, Result};

/// Step 2: `ffmpeg` writes the MP4 with AAC and its priming edit list, cutting
/// the video to `total_frames` and the audio to the timeline duration.
pub(super) fn remux(
    settings: &RenderSettings,
    shared: &Shared,
    mov: &Path,
    out: &Path,
    total_frames: i64,
    duration: Ns,
    gain: Option<(f64, bool)>,
) -> Result<()> {
    let mut cmd = Command::new(&settings.ffmpeg);
    cmd.args(["-v", "error", "-nostdin", "-y", "-i"])
        .arg(mov)
        .args(["-c:v", "copy"]);
    // Bug 5 of decision 0003: the GES render writes one frame past the
    // timeline end (361 for 360, verified on the fixtures). Cutting at the
    // frame count in the remux fixes it; `-frames:v` works with `-c:v copy`
    // because the extra frame is the last packet.
    cmd.args(["-frames:v", &total_frames.to_string()]);
    if matches!(
        settings.video,
        VideoCodec::Hevc { .. } | VideoCodec::HevcCq { .. }
    ) {
        // QuickTime and browsers need the hvc1 tag.
        cmd.args(["-tag:v", "hvc1"]);
    }
    if let Some((g, limit)) = gain {
        // The one master loudness gain; the mic/game balance is untouched.
        cmd.args(["-af", &gain_filter(g, limit)]);
    }
    cmd.args(["-c:a", "aac", "-b:a"])
        .arg(format!("{}k", settings.audio_bitrate_kbps))
        // The audio ends with the video, not after it.
        .args(["-t", &format!("{:.9}", duration.0 as f64 / 1e9)])
        .args([
            "-movflags",
            "+faststart",
            "-f",
            "mp4",
            "-progress",
            "pipe:1",
        ])
        .arg(out)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| {
        EngineError::Render(format!(
            "cannot run `{}` (needed for the AAC step): {e}",
            settings.ffmpeg.display()
        ))
    })?;
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let child = std::sync::Mutex::new(child);
    let done = AtomicBool::new(false);
    let cancelled = AtomicBool::new(false);
    let (status, err) = std::thread::scope(|scope| {
        // Drain stderr on its own thread so ffmpeg never blocks on a full pipe.
        let err_thread = scope.spawn(move || {
            let mut s = String::new();
            let _ = std::io::Read::read_to_string(&mut BufReader::new(stderr), &mut s);
            s
        });
        // `-progress` lines arrive about twice a second and reading blocks in
        // between, so cancel is watched from a thread of its own.
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                if shared.cancel.load(Ordering::Relaxed) {
                    cancelled.store(true, Ordering::Relaxed);
                    let _ = child.lock().unwrap_or_else(|e| e.into_inner()).kill();
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        for line in BufReader::new(stdout).lines().map_while(|l| l.ok()) {
            if let Some(us) = line.strip_prefix("out_time_us=")
                && let Ok(us) = us.trim().parse::<i64>()
            {
                shared
                    .position
                    .store((us * 1000).clamp(0, duration.0), Ordering::Relaxed);
            }
        }
        let status = child.lock().unwrap_or_else(|e| e.into_inner()).wait();
        done.store(true, Ordering::Relaxed);
        (status, err_thread.join().unwrap_or_default())
    });
    let status = status.map_err(|e| EngineError::Render(format!("waiting for ffmpeg: {e}")))?;
    if cancelled.load(Ordering::Relaxed) {
        return Err(EngineError::Cancelled);
    }
    if !status.success() {
        return Err(EngineError::Render(format!(
            "ffmpeg failed ({status}): {}",
            err.trim()
        )));
    }
    Ok(())
}
