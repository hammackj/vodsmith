//! Loudness normalisation: pass 1 measures the PCM mix with `ebur128`, the
//! master gain is planned (with a limiter only when it would clip), and the
//! output is measured again.

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::time::Duration;

use vodsmith_core::time::Ns;

use super::{
    Loudness, LoudnessReport, MAX_LOUDNESS_GAIN_DB, MAX_TRUE_PEAK_DB, RenderSettings, Shared,
};
use crate::error::{EngineError, Result};

/// What normalisation does for one render: the report, why nothing was
/// applied (when asked for but not done), and the `(gain dB, limiter)` for
/// the remux.
#[derive(Default)]
pub(super) struct GainPlan {
    pub(super) report: Option<LoudnessReport>,
    pub(super) note: Option<String>,
    pub(super) gain: Option<(f64, bool)>,
}

/// Pass 1 and the gain plan for the render's `.mov` (`settings.loudness`;
/// nothing without a target). A limited gain is topped up by a few cheap
/// audio-only passes, since the limiter takes some loudness back.
pub(super) fn plan(
    settings: &RenderSettings,
    shared: &Shared,
    mov: &Path,
    duration: Ns,
) -> Result<GainPlan> {
    Ok(match settings.loudness {
        Some(target) => match measure_loudness(settings, shared, mov, duration, None)? {
            Some((lufs, peak)) => {
                let mut r = plan_gain(target, lufs, peak);
                if r.limiter_used {
                    // The limiter takes some loudness back: add the shortfall
                    // to the gain (a few cheap audio-only passes).
                    for _ in 0..3 {
                        let f = gain_filter(r.gain_db, true);
                        let Some((l, _)) =
                            measure_loudness(settings, shared, mov, duration, Some(&f))?
                        else {
                            break;
                        };
                        let short = target.target_lufs - l;
                        if short.abs() <= 0.1 {
                            break;
                        }
                        if r.gain_db + short > MAX_LOUDNESS_GAIN_DB {
                            r.gain_db = MAX_LOUDNESS_GAIN_DB;
                            r.gain_capped = true;
                            r.expected_lufs = r.measured_lufs + r.gain_db;
                            break;
                        }
                        r.gain_db += short;
                    }
                }
                tracing::info!(?r, "loudness");
                let note = r.gain_capped.then(|| {
                    format!(
                        "loudness boost capped at +{MAX_LOUDNESS_GAIN_DB:.0} dB; the mix measures {:.1} LUFS, below the {:.0} target — the source is very quiet",
                        r.expected_lufs, r.target_lufs
                    )
                });
                GainPlan {
                    gain: Some((r.gain_db, r.limiter_used)),
                    report: Some(r),
                    note,
                }
            }
            None => GainPlan {
                report: None,
                note: Some("the audio is silent; no gain applied".to_string()),
                gain: None,
            },
        },
        None => GainPlan::default(),
    })
}

/// `alimiter` works on sample peaks and the AAC encode adds overshoot, so the
/// limiter aims this far below [`MAX_TRUE_PEAK_DB`].
const LIMITER_MARGIN_DB: f64 = 0.5;

/// The audio filter chain for the master gain. The limiter is added only when
/// the gain alone would clip, so the exact path stays exact. `level=0` turns
/// off alimiter's auto-leveling (it would renormalise the signal); `limit` is
/// linear amplitude.
pub(super) fn gain_filter(gain_db: f64, limiter: bool) -> String {
    let mut af = format!("volume={gain_db:.3}dB");
    if limiter {
        let ceil = 10f64.powf((MAX_TRUE_PEAK_DB - LIMITER_MARGIN_DB) / 20.0);
        af.push_str(&format!(",alimiter=limit={ceil:.5}:level=0"));
    }
    af
}

/// Master gain for `target`. When it would push the true peak over the
/// ceiling, the gain is still applied and a limiter catches the peaks.
pub(super) fn plan_gain(target: Loudness, measured_lufs: f64, true_peak_db: f64) -> LoudnessReport {
    let wanted = target.target_lufs - measured_lufs;
    let gain_capped = wanted > MAX_LOUDNESS_GAIN_DB;
    let gain_db = wanted.min(MAX_LOUDNESS_GAIN_DB);
    LoudnessReport {
        target_lufs: target.target_lufs,
        measured_lufs,
        measured_true_peak_db: true_peak_db,
        gain_db,
        gain_capped,
        limiter_used: true_peak_db + gain_db > MAX_TRUE_PEAK_DB,
        expected_lufs: if gain_capped {
            measured_lufs + gain_db
        } else {
            target.target_lufs
        },
        output_lufs: None,
        output_true_peak_db: None,
    }
}

/// Integrated loudness (LUFS) and true peak (dBTP) from the end-of-run summary
/// of ffmpeg's `ebur128=peak=true`:
///
/// ```text
/// [Parsed_ebur128_0 @ ...] Summary:
///
///   Integrated loudness:
///     I:         -21.8 LUFS
///   ...
///   True peak:
///     Peak:      -21.1 dBFS
/// ```
///
/// Only text after `Summary:` is read (the per-frame log lines also contain
/// `I:`). `None` when there is no summary or the audio is silent (ffmpeg then
/// reports -70 LUFS and `-inf`).
pub fn parse_ebur128_summary(log: &str) -> Option<(f64, f64)> {
    let summary = &log[log.rfind("Summary:")?..];
    let value = |header: &str, key: &str| -> Option<f64> {
        let rest = &summary[summary.find(header)?..];
        let line = rest.lines().find(|l| l.trim_start().starts_with(key))?;
        line.trim_start()
            .strip_prefix(key)?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let lufs = value("Integrated loudness:", "I:")?;
    let peak = value("True peak:", "Peak:")?;
    // -inf parses to a non-finite value; -70 is ffmpeg's floor for "nothing".
    if !lufs.is_finite() || !peak.is_finite() || lufs <= -69.9 {
        return None;
    }
    Some((lufs, peak))
}

/// Pass 1 of loudness normalisation: measures the PCM mix in the `.mov` (cut to `duration`,
/// like the final audio). `Ok(None)` for silence.
pub(super) fn measure_loudness(
    settings: &RenderSettings,
    shared: &Shared,
    mov: &Path,
    duration: Ns,
    pre_filter: Option<&str>,
) -> Result<Option<(f64, f64)>> {
    let af = match pre_filter {
        Some(f) => format!("{f},ebur128=peak=true:framelog=quiet"),
        None => "ebur128=peak=true:framelog=quiet".to_string(),
    };
    let mut child = Command::new(&settings.ffmpeg)
        .args(["-nostdin", "-nostats", "-v", "info", "-i"])
        .arg(mov)
        .args(["-t", &format!("{:.9}", duration.0 as f64 / 1e9)])
        .args(["-map", "0:a", "-af", &af])
        .args(["-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .spawn()
        .map_err(|e| {
            EngineError::Render(format!(
                "cannot run `{}` (needed for loudness): {e}",
                settings.ffmpeg.display()
            ))
        })?;
    let mut stderr = child.stderr.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut stderr, &mut s);
        s
    });
    let status = loop {
        let stop = if shared.cancel.load(Ordering::Relaxed) {
            Some(EngineError::Cancelled)
        } else {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    std::thread::sleep(Duration::from_millis(30));
                    None
                }
                Err(e) => Some(EngineError::Render(format!("waiting for ffmpeg: {e}"))),
            }
        };
        if let Some(err) = stop {
            // Kill and reap ffmpeg; its stderr then closes, so the reader
            // thread ends and can be joined.
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(err);
        }
    };
    let log = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(EngineError::Render(format!(
            "ffmpeg loudness pass failed ({status}): {}",
            log.trim()
        )));
    }
    Ok(parse_ebur128_summary(&log))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUMMARY: &str = "\
[Parsed_ebur128_0 @ 0x1] t: 4.9  TARGET:-23 LUFS    M: -21.8 S: -21.8     I: -99.0 LUFS       LRA:   0.0 LU
[Parsed_ebur128_0 @ 0x1] Summary:

  Integrated loudness:
    I:         -21.8 LUFS
    Threshold: -31.8 LUFS

  Loudness range:
    LRA:         0.0 LU
    Threshold: -41.8 LUFS
    LRA low:   -21.8 LUFS
    LRA high:  -21.8 LUFS

  True peak:
    Peak:      -21.1 dBFS
[out#0/null @ 0x5] video:0KiB
";

    #[test]
    fn parses_the_summary_not_the_frame_lines() {
        assert_eq!(parse_ebur128_summary(SUMMARY), Some((-21.8, -21.1)));
    }

    #[test]
    fn silence_and_garbage_have_no_measurement() {
        let silent = SUMMARY
            .replace(
                "-21.8 LUFS\n    Threshold: -31.8",
                "-70.0 LUFS\n    Threshold: 0.0",
            )
            .replace("-21.1 dBFS", "-inf dBFS");
        assert_eq!(parse_ebur128_summary(&silent), None);
        assert_eq!(parse_ebur128_summary("nothing here"), None);
        assert_eq!(parse_ebur128_summary(""), None);
    }

    #[test]
    fn gain_reaches_the_target_with_a_limiter_only_when_needed() {
        let t = Loudness::YOUTUBE;
        let r = plan_gain(t, -23.0, -12.0);
        assert!((r.gain_db - 9.0).abs() < 1e-9 && !r.limiter_used);
        assert!((r.expected_lufs + 14.0).abs() < 1e-9);
        // Peak at -6 dBTP: 9 dB of gain would reach +3, so the limiter runs.
        let r = plan_gain(t, -23.0, -6.0);
        assert!(r.limiter_used);
        assert!((r.gain_db - 9.0).abs() < 1e-9);
        // Too loud: turned down, no limiter.
        let r = plan_gain(t, -8.0, -0.5);
        assert!((r.gain_db + 6.0).abs() < 1e-9 && !r.limiter_used);
    }

    #[test]
    fn gain_is_capped_for_very_quiet_material() {
        let r = plan_gain(Loudness::YOUTUBE, -50.0, -40.0);
        assert!(r.gain_capped && (r.gain_db - 20.0).abs() < 1e-9);
        assert!((r.expected_lufs + 30.0).abs() < 1e-9);
        let r = plan_gain(Loudness::YOUTUBE, -34.0, -20.0);
        assert!(!r.gain_capped && (r.gain_db - 20.0).abs() < 1e-9);
    }
}
