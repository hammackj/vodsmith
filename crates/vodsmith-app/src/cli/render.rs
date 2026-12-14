//! `vodsmith render`: export the timeline to an MP4.
//!
//! Video comes from the original recordings, audio from the proxy WAVs (the
//! engine's `render_resolver`). Presets, range and loudness are shared with
//! the editor's Export dialog (`crate::export`).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Args, ValueEnum};
use indicatif::{ProgressBar, ProgressDrawTarget, ProgressStyle};
use vodsmith_engine::{EncoderPolicy, Loudness, RenderJob, RenderStage};

use super::output::{LoudnessOut, RateOut, RenderOut};
use super::{Common, parse_range, print_json, project};
use crate::export::{self, ExportRequest};

/// Highest `--bitrate` accepted (kbit/s); encoders reject far less than this.
const MAX_BITRATE_KBPS: u32 = 1_000_000;

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum EncoderArg {
    /// NVENC if available, else x264/x265.
    Auto,
    /// NVENC or fail.
    Nvenc,
    /// x264/x265 on the CPU.
    Software,
}

#[derive(Args)]
pub struct RenderArgs {
    /// Output file; default `.vodsmith/exports/<project>/<project>.mp4`.
    #[arg(short, long)]
    pub out: Option<PathBuf>,
    /// Preset name: `1080p60-h264`, `1440p60-hevc`, `1440p60-h264`,
    /// `2160p60-h264-crf15` (x264 constant quality, CPU), `2160p60-hevc-cq`
    /// (NVENC constant quality, GPU) or one from
    /// `~/.config/vodsmith/presets.json`. The timeline is scaled to the
    /// preset's size; the frame rate is the project's. Default: the one
    /// chosen with `vodsmith settings --preset` (else `1080p60-h264`).
    #[arg(long)]
    pub preset: Option<String>,
    /// Video bitrate in kbit/s (default: the preset's).
    #[arg(long)]
    pub bitrate: Option<u32>,
    /// Start of the range to export (timecode, e.g. 00:01:30:00 or 90s).
    #[arg(long)]
    pub from: Option<String>,
    /// End of the range to export.
    #[arg(long)]
    pub to: Option<String>,
    /// Normalize the loudness with one master gain (the default; `--lufs`
    /// sets the target, default -14). Kept for old scripts.
    #[arg(long, conflicts_with = "no_normalize")]
    pub normalize: bool,
    /// Keep the mix's own loudness: no normalizing.
    #[arg(long)]
    pub no_normalize: bool,
    /// Loudness target in LUFS (default -14).
    #[arg(long, allow_negative_numbers = true, conflicts_with = "no_normalize")]
    pub lufs: Option<f64>,
    /// Also write `<out>.srt` captions from the transcripts, mapped to the
    /// edited timeline.
    #[arg(long)]
    pub srt: bool,
    /// Which video encoder may be used.
    #[arg(long, value_enum, default_value = "auto")]
    pub encoder: EncoderArg,
}

/// The export request `args` ask for on project `p`, checked (preset,
/// bitrate, range, loudness, output path), and the warnings so far. Shared
/// with `vodsmith queue add`.
pub(super) fn request_for(
    args: &RenderArgs,
    p: &vodsmith_core::model::Project,
    paths: &vodsmith_core::io::ProjectPaths,
) -> Result<(ExportRequest, Vec<String>)> {
    if p.clips.is_empty() {
        return Err(super::bad_request(
            "the timeline is empty; add recordings with `vodsmith add` first",
        ));
    }

    let mut warnings: Vec<String> = Vec::new();
    let (custom, problems) = export::config_path()
        .map(|p| export::load_custom_report(&p))
        .unwrap_or_default();
    for w in &problems {
        eprintln!("warning: {w}");
    }
    warnings.extend(problems);
    let presets = export::all(&custom);
    let wanted = match &args.preset {
        Some(name) => name.clone(),
        None => export::default_preset().name,
    };
    let mut preset = presets
        .iter()
        .find(|x| x.name == wanted)
        .cloned()
        .ok_or_else(|| {
            let names: Vec<_> = presets.iter().map(|x| x.name.as_str()).collect();
            let mut msg = format!(
                "unknown preset `{}`; available: {}",
                wanted,
                names.join(", ")
            );
            let needle = format!("`{}`", wanted);
            if let Some(w) = warnings.iter().find(|w| w.contains(&needle)) {
                msg.push_str(&format!(" ({w})"));
            }
            super::bad_request(msg)
        })?;
    if let Some(b) = args.bitrate {
        if !(1..=MAX_BITRATE_KBPS).contains(&b) {
            return Err(super::bad_request(format!(
                "--bitrate must be between 1 and {MAX_BITRATE_KBPS} kbit/s (got {b})"
            )));
        }
        preset.bitrate_kbps = b;
        // An explicit bitrate turns a CRF or CQ preset into a bitrate render.
        preset.crf = None;
        preset.cq = None;
    }
    let fps = p.settings.fps;
    let range = parse_range(p, args.from.as_deref(), args.to.as_deref())?;
    if let Some(r) = range {
        let to = r.end.min(p.timeline_duration());
        if fps.ns_to_frame_round(to) <= fps.ns_to_frame_round(r.start) {
            let mut flags = String::new();
            for (flag, v) in [("--from", &args.from), ("--to", &args.to)] {
                if let Some(v) = v {
                    flags.push_str(&format!(" {flag} {v}"));
                }
            }
            return Err(super::CodedError::new(
                "bad_request",
                format!(
                    "the range{flags} is shorter than one frame ({}/{} fps)",
                    fps.num, fps.den
                ),
            )
            .into());
        }
    }
    let normalize = !args.no_normalize;
    let lufs = args.lufs.unwrap_or(crate::render_queue::DEFAULT_LUFS);
    if normalize && !(-70.0..=0.0).contains(&lufs) {
        return Err(super::bad_request("--lufs must be between -70 and 0"));
    }
    let out = match args.out.clone() {
        // The engine needs an absolute path (it builds a file URI from it).
        Some(o) => std::path::absolute(&o)
            .with_context(|| format!("cannot resolve the output path {}", o.display()))?,
        None => export::default_output(paths, &p.metadata),
    };
    if out.is_dir() {
        return Err(super::bad_request(format!(
            "the output path {} is a directory; give a file name ending in .mp4",
            out.display()
        )));
    }
    if !out
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("mp4"))
    {
        return Err(super::bad_request(format!(
            "the output file {} must end in .mp4 (MP4 is the only format written)",
            out.display()
        )));
    }
    check_writable(&out)?;
    let req = ExportRequest {
        preset: preset.clone(),
        out: out.clone(),
        range,
        loudness: normalize.then_some(Loudness { target_lufs: lufs }),
        captions: args.srt,
        policy: match args.encoder {
            EncoderArg::Auto => EncoderPolicy::Auto,
            EncoderArg::Nvenc => EncoderPolicy::NvencOnly,
            EncoderArg::Software => EncoderPolicy::SoftwareOnly,
        },
    };
    Ok((req, warnings))
}

pub fn run(args: RenderArgs, common: &Common) -> Result<()> {
    let session = project::open_read(common.project.as_deref())?;
    let p = session.snapshot();
    let paths = session.paths().clone();
    let (req, mut warnings) = request_for(&args, &p, &paths)?;
    let (out, preset, fps) = (req.out.clone(), req.preset.clone(), p.settings.fps);
    let begun = crate::export_steps::begin(p.clone(), &paths, &req)?;
    for w in &begun.warnings {
        eprintln!("warning: {w}");
    }
    let label = begun
        .out
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    watch_with(&begun.job, common.json, &mut || {
        vodsmith_media::render_status::publish(vec![begun.status("export", None, label.clone())]);
    });
    vodsmith_media::render_status::publish(Vec::new());
    let mut finished = begun.finish();
    let outro = match finished.wait_outro() {
        Some(Ok(current)) => Some(current.display().to_string()),
        Some(Err(e)) => {
            warnings.push(format!("outro not updated: {e}"));
            None
        }
        None => None,
    };
    for w in &finished.warnings {
        if !warnings.contains(w) {
            warnings.push(w.clone());
        }
    }
    let captions = finished.captions;
    let text = finished.text;
    let result = finished
        .result
        .with_context(|| format!("render to {} failed", out.display()))?;
    // The ones from after the render (captions, chapters) were not printed yet.
    for w in warnings
        .iter()
        .filter(|w| w.starts_with("chapters") || w.starts_with("captions not saved"))
    {
        eprintln!("warning: {w}");
    }

    let bytes = std::fs::metadata(&result.output)
        .map(|m| m.len())
        .unwrap_or(0);
    let loudness = result.loudness.as_ref().map(|l| LoudnessOut {
        target_lufs: l.target_lufs,
        measured_lufs: l.measured_lufs,
        measured_true_peak_db: l.measured_true_peak_db,
        gain_db: l.gain_db,
        gain_capped: l.gain_capped,
        expected_lufs: l.expected_lufs,
        limiter_used: l.limiter_used,
        output_lufs: l.output_lufs,
        output_true_peak_db: l.output_true_peak_db,
    });
    let o = RenderOut {
        output: result.output.display().to_string(),
        preset: preset.name.clone(),
        encoder: result.encoder.clone(),
        width: result.width,
        height: result.height,
        fps: RateOut::from(fps),
        bitrate_kbps: preset.bitrate_kbps,
        crf: preset.crf,
        cq: preset.cq,
        duration_ns: result.duration.0,
        duration: result.duration.to_timecode(fps),
        total_frames: result.total_frames,
        wall_seconds: result.wall_seconds,
        encode_seconds: result.ges_seconds,
        remux_seconds: result.remux_seconds,
        realtime_factor: result.realtime_factor,
        file_bytes: bytes,
        loudness,
        loudness_note: result.loudness_note.clone(),
        captions: captions.as_ref().map(|c| c.path.display().to_string()),
        outro,
        warnings,
    };
    if common.json {
        return print_json(&o);
    }
    let rate = match (o.crf, o.cq) {
        (Some(crf), _) => format!("CRF {crf}"),
        (None, Some(cq)) => format!("CQ {cq}"),
        (None, None) => format!("{} kbit/s", o.bitrate_kbps),
    };
    println!(
        "rendered {} ({}x{}, {}, {rate})",
        o.output, o.width, o.height, o.encoder
    );
    println!(
        "  {} ({} {}) in {:.1} s = {:.2}x real time (encode {:.1} s, AAC remux {:.1} s), {:.1} MB",
        o.duration,
        o.total_frames,
        if o.total_frames == 1 {
            "frame"
        } else {
            "frames"
        },
        o.wall_seconds,
        o.realtime_factor,
        o.encode_seconds,
        o.remux_seconds,
        bytes as f64 / 1e6
    );
    if let Some(l) = &o.loudness {
        println!(
            "  loudness {:.1} LUFS (peak {:.1} dBTP) -> gain {:+.1} dB{}, target {:.1} LUFS",
            l.measured_lufs,
            l.measured_true_peak_db,
            l.gain_db,
            if l.limiter_used {
                ", true-peak limiter on"
            } else {
                ""
            },
            l.target_lufs
        );
        if let (Some(lufs), Some(tp)) = (l.output_lufs, l.output_true_peak_db) {
            println!("  output measures {lufs:.1} LUFS, true peak {tp:.1} dBTP");
        }
    }
    if let Some(current) = &o.outro {
        println!("  {current} is now this outro's current render");
    }
    if let Some(n) = &o.loudness_note {
        println!("  loudness: {n}");
    }
    if let Some(c) = &captions {
        println!("  captions: {} ({} lines)", c.path.display(), c.count);
    }
    if let Some(t) = &text {
        println!("  {}", t.summary());
    }
    Ok(())
}

/// Shows a progress bar on stderr until the render thread finishes.
pub(super) fn watch(job: &RenderJob, json: bool) {
    watch_with(job, json, &mut || {});
}

/// [`watch`], calling `tick` about once a second (to publish the status
/// for the agent).
pub(super) fn watch_with(job: &RenderJob, json: bool, tick: &mut dyn FnMut()) {
    let mut n = 0u32;
    let bar = ProgressBar::new(1000);
    bar.set_style(
        ProgressStyle::with_template("{prefix:<10} {bar:30} {percent:>3}%  {msg}")
            .expect("valid template")
            .progress_chars("=> "),
    );
    if json {
        bar.set_draw_target(ProgressDrawTarget::hidden());
    }
    while !job.is_finished() {
        let pr = job.progress();
        bar.set_position((pr.fraction() * 1000.0) as u64);
        let (prefix, msg) = match pr.stage {
            RenderStage::Preparing => ("render", "loading media".to_string()),
            RenderStage::WaitingForGpu => ("render", "Waiting for the GPU encoder".to_string()),
            RenderStage::Encoding => ("render", format!("encoding {}", pr.position.to_clock())),
            RenderStage::Remuxing => ("render", "writing MP4 (AAC)".to_string()),
            RenderStage::Done => ("render", "done".to_string()),
        };
        bar.set_prefix(prefix);
        bar.set_message(msg);
        if n.is_multiple_of(10) {
            tick();
        }
        n = n.wrapping_add(1);
        std::thread::sleep(Duration::from_millis(100));
    }
    bar.finish_and_clear();
}

/// Fails early, with the reason, when the output directory cannot be written
/// to (the encoder would only report a state-change error much later).
fn check_writable(out: &std::path::Path) -> Result<()> {
    let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) else {
        return Ok(());
    };
    let fail = |e: std::io::Error| {
        anyhow::Error::new(super::CodedError::new(
            "io",
            format!("cannot write to {}: {e}", dir.display()),
        ))
    };
    // A file in the way (`out/afile/x.mp4`) would give a bare EEXIST.
    if let Some(blocker) = dir.ancestors().find(|a| a.exists()).filter(|a| !a.is_dir()) {
        return Err(anyhow::Error::new(super::CodedError::new(
            "io",
            format!(
                "cannot write to {}: it exists and is not a directory",
                blocker.display()
            ),
        )));
    }
    std::fs::create_dir_all(dir).map_err(fail)?;
    let probe = dir.join(format!(".vodsmith-write-test-{}", std::process::id()));
    std::fs::File::create(&probe).map_err(fail)?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}
