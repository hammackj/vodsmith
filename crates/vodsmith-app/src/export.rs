//! Export presets and the render launcher shared by `vodsmith render` (CLI) and
//! the editor's Export dialog.
//!
//! Built-in presets plus the user's own in `~/.config/vodsmith/presets.json`.
//! The render itself is `vodsmith_engine::render`; this module adds the preset
//! catalogue, the pre-flight check of the media and the completion
//! notification.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Project, TrackKind, VideoMetadata};
use vodsmith_core::time::Range;
use vodsmith_engine::{
    EncoderPolicy, Loudness, MAX_CRF, RenderJob, RenderSettings, RenderStage, VideoCodec,
    export_project,
};
use vodsmith_media::cache::{ArtifactKind, CacheDb};
use vodsmith_media::library::write_atomic;
use vodsmith_media::proxy::{audio_path, audio_ready, proxy_dir};
use vodsmith_media::shorts::ShortRenderer;
use vodsmith_media::transcript::Transcript;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
        }
    }
}

/// One export preset. Bitrate presets are all NVENC-compatible on Turing (no
/// AV1); a preset with `crf` is H.264 at that constant quality, x264 only;
/// one with `cq` is HEVC at NVENC's constant quality, capped at
/// `bitrate_kbps`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub codec: Codec,
    /// Ignored (and may be 0) when `crf` is set.
    pub bitrate_kbps: u32,
    #[serde(default = "default_audio_kbps")]
    pub audio_kbps: u32,
    /// Constant quality (x264 CRF, 0 best .. 50) instead of a bitrate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crf: Option<u8>,
    /// NVENC constant quality (HEVC CQ, 0 best .. 51); `bitrate_kbps` is
    /// then the cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cq: Option<u8>,
}

fn default_audio_kbps() -> u32 {
    256
}

impl Preset {
    /// The render size for a `w` x `h` project: the preset's, turned on its
    /// side for a vertical project (a short's video), so
    /// "1080p" is 1080x1920 and 4K 2160x3840 and nothing is letterboxed.
    pub fn size_for(&self, w: u32, h: u32) -> (u32, u32) {
        if (h > w) != (self.height > self.width) {
            (self.height, self.width)
        } else {
            (self.width, self.height)
        }
    }

    pub fn video_codec(&self) -> VideoCodec {
        if let Some(crf) = self.crf {
            return VideoCodec::H264Crf { crf };
        }
        if let Some(cq) = self.cq {
            return VideoCodec::HevcCq {
                cq,
                max_kbps: self.bitrate_kbps,
            };
        }
        match self.codec {
            Codec::H264 => VideoCodec::H264 {
                bitrate_kbps: self.bitrate_kbps,
            },
            Codec::Hevc => VideoCodec::Hevc {
                bitrate_kbps: self.bitrate_kbps,
            },
        }
    }

    /// `"2560x1440 HEVC 24 Mbit/s"`, or `"3840x2160 H.264 CRF 15"`.
    pub fn summary(&self) -> String {
        if let Some(crf) = self.crf {
            return format!(
                "{}x{} {} CRF {crf}",
                self.width,
                self.height,
                self.codec.label()
            );
        }
        if let Some(cq) = self.cq {
            return format!(
                "{}x{} {} CQ {cq} (NVENC)",
                self.width,
                self.height,
                self.codec.label()
            );
        }
        format!(
            "{}x{} {} {} Mbit/s",
            self.width,
            self.height,
            self.codec.label(),
            f64::from(self.bitrate_kbps) / 1000.0
        )
    }

    fn check(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            bail!("a preset needs a name");
        }
        if self.width == 0
            || self.height == 0
            || !self.width.is_multiple_of(2)
            || !self.height.is_multiple_of(2)
        {
            bail!("preset `{}`: the size must be even and non-zero", self.name);
        }
        if (self.crf.is_none() && self.bitrate_kbps == 0) || self.audio_kbps == 0 {
            bail!("preset `{}`: bitrates must be above zero", self.name);
        }
        if let Some(crf) = self.crf {
            if self.codec != Codec::H264 {
                bail!("preset `{}`: a CRF preset must be H.264", self.name);
            }
            if crf > MAX_CRF {
                bail!("preset `{}`: the CRF must be 0 to {MAX_CRF}", self.name);
            }
        }
        if let Some(cq) = self.cq {
            if self.codec != Codec::Hevc || self.crf.is_some() {
                bail!(
                    "preset `{}`: a CQ preset must be HEVC (and not CRF)",
                    self.name
                );
            }
            if cq > vodsmith_engine::MAX_CQ {
                bail!(
                    "preset `{}`: the CQ must be 0 to {}",
                    self.name,
                    vodsmith_engine::MAX_CQ
                );
            }
        }
        Ok(())
    }
}

/// The presets that ship with VODsmith: YouTube bitrates, and a 4K YouTube
/// master matching a common Kdenlive export (x264 medium, CRF 15, a keyframe
/// every 30 frames at 60 fps, AAC 384 kbit/s) for the best quality YouTube
/// will re-encode from.
pub fn builtin() -> Vec<Preset> {
    let p = |name: &str, w, h, codec, kbps| Preset {
        name: name.to_string(),
        width: w,
        height: h,
        codec,
        bitrate_kbps: kbps,
        audio_kbps: 256,
        crf: None,
        cq: None,
    };
    vec![
        p("1080p60-h264", 1920, 1080, Codec::H264, 12_000),
        p("1440p60-hevc", 2560, 1440, Codec::Hevc, 24_000),
        p("1440p60-h264", 2560, 1440, Codec::H264, 24_000),
        Preset {
            audio_kbps: 384,
            crf: Some(15),
            ..p("2160p60-h264-crf15", 3840, 2160, Codec::H264, 0)
        },
        // The same 4K on the GPU: NVENC HEVC at constant quality with its
        // best settings, several times faster: the highest quality preset that
        // still renders quickly.
        Preset {
            audio_kbps: 384,
            cq: Some(CQ_4K),
            ..p("2160p60-hevc-cq", 3840, 2160, Codec::Hevc, 200_000)
        },
    ]
}

/// The 4K GPU preset's quality: about x264's CRF 15 on 4K gameplay, NVENC
/// HEVC being more efficient per bit.
pub const CQ_4K: u8 = 16;

/// `~/.config/vodsmith/presets.json` (`$XDG_CONFIG_HOME`; not
/// `$VODSMITH_CONFIG_DIR`).
pub fn config_path() -> Option<PathBuf> {
    vodsmith_media::dirs::platform_config_dir().map(|d| d.join("presets.json"))
}

/// The user's presets. A missing file is none; an unreadable one is none too,
/// with a warning (the editor must open anyway). Every problem found by
/// [`load_custom_report`] is logged as a warning.
pub fn load_custom(path: &Path) -> Vec<Preset> {
    let (presets, problems) = load_custom_report(path);
    for p in &problems {
        tracing::warn!("{p}");
    }
    presets
}

/// Like [`load_custom`], but hands back what was wrong (an unreadable file,
/// an invalid preset, a preset hidden by a built-in of the same name) as
/// sentences naming the file and the preset, instead of logging it.
pub fn load_custom_report(path: &Path) -> (Vec<Preset>, Vec<String>) {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), Vec::new()),
        Err(e) => {
            return (
                Vec::new(),
                vec![format!("cannot read {}: {e}", path.display())],
            );
        }
    };
    let all = match serde_json::from_slice::<Vec<Preset>>(&bytes) {
        Ok(v) => v,
        Err(e) => {
            return (
                Vec::new(),
                vec![format!("{} is not valid: {e}", path.display())],
            );
        }
    };
    let builtins = builtin();
    let mut ok = Vec::new();
    let mut problems = Vec::new();
    for p in all {
        if let Err(e) = p.check() {
            problems.push(format!(
                "ignoring custom preset `{}` in {}: {e}",
                p.name,
                path.display()
            ));
        } else if builtins.iter().any(|b| b.name == p.name) {
            problems.push(format!(
                "ignoring custom preset `{}` in {}: a built-in preset has the same name",
                p.name,
                path.display()
            ));
        } else {
            ok.push(p);
        }
    }
    (ok, problems)
}

/// Writes the user's presets atomically (temp file, fsync, rename).
pub fn save_custom(path: &Path, presets: &[Preset]) -> Result<()> {
    for p in presets {
        p.check()?;
    }
    write_atomic(path, &serde_json::to_vec_pretty(presets)?)?;
    Ok(())
}

/// Built-in presets, then the custom ones. A custom preset named like a
/// built-in is ignored (the built-ins stay as documented).
pub fn all(custom: &[Preset]) -> Vec<Preset> {
    let mut v = builtin();
    for c in custom {
        if !v.iter().any(|p| p.name == c.name) {
            v.push(c.clone());
        }
    }
    v
}

/// All presets with the custom file read from the default location.
pub fn all_from_config() -> Vec<Preset> {
    all(&config_path().map(|p| load_custom(&p)).unwrap_or_default())
}

/// The preset new exports start from: the one chosen in Settings (`vodsmith
/// settings --preset`), else the first. A chosen preset that no longer
/// exists falls back to the first.
pub fn default_preset() -> Preset {
    default_preset_in(
        &all_from_config(),
        vodsmith_media::library::default_preset().as_deref(),
    )
}

fn default_preset_in(presets: &[Preset], chosen: Option<&str>) -> Preset {
    chosen
        .and_then(|n| presets.iter().find(|p| p.name == n))
        .or(presets.first())
        .cloned()
        .unwrap_or_else(|| builtin()[0].clone())
}

/// Adds or replaces the custom preset `preset` in the default file. A name
/// that belongs to a built-in is refused.
pub fn save_preset(preset: Preset) -> Result<()> {
    preset.check()?;
    if builtin().iter().any(|b| b.name == preset.name) {
        bail!("`{}` is a built-in preset; pick another name", preset.name);
    }
    let path = config_path().context("no config directory")?;
    let mut v = load_custom(&path);
    v.retain(|p| p.name != preset.name);
    v.push(preset);
    save_custom(&path, &v)
}

/// What to export.
#[derive(Clone, Debug)]
pub struct ExportRequest {
    pub preset: Preset,
    pub out: PathBuf,
    /// Timeline range; `None` = everything.
    pub range: Option<Range>,
    pub loudness: Option<Loudness>,
    pub policy: EncoderPolicy,
    /// Also write `<name>.srt` next to the video.
    pub captions: bool,
}

/// The default export name (without `.mp4`): `<outro id>-outro` for an
/// outro, `<series_id>-<NN>-short<MM>` for an episode's short video,
/// `<series_id>-<NN>` when the project has a series and an
/// episode, else the project folder name.
pub fn default_name(paths: &ProjectPaths, meta: &VideoMetadata) -> String {
    if let Some(name) = vodsmith_media::outro::export_name(paths.root()) {
        return name;
    }
    if let Some(name) = short_video_name(paths.root()) {
        return name;
    }
    match vodsmith_core::series::default_render_name(meta) {
        Some(file) => file.trim_end_matches(".mp4").to_string(),
        None => project_name(paths),
    }
}

/// The render name of the short video in `dir`, if it is one.
fn short_video_name(dir: &std::path::Path) -> Option<String> {
    vodsmith_media::videos::short_source(dir)?;
    let id = dir.file_name()?.to_str()?;
    let root = dir.parent()?.parent()?;
    vodsmith_media::videos::VideoList::load_from(root)
        .ok()?
        .short_render_name(id)
}

/// Where exports go: the export folder setting (`vodsmith library
/// --exports`, or "Use as default" in the Export dialog), else the
/// project's `.vodsmith/exports`.
pub fn exports_root(paths: &ProjectPaths) -> PathBuf {
    vodsmith_media::library::exports_root().unwrap_or_else(|| paths.exports_dir())
}

/// `<exports>/<name>/<name>.mp4` (see [`exports_root`], [`default_name`]).
pub fn default_output(paths: &ProjectPaths, meta: &VideoMetadata) -> PathBuf {
    let name = default_name(paths, meta);
    exports_root(paths).join(&name).join(format!("{name}.mp4"))
}

/// `<exports>/<name>`: the folder of the main export, where a short goes
/// under `shorts/` (see `vodsmith_media::shorts::short_outputs`).
pub fn export_dir(paths: &ProjectPaths, meta: &VideoMetadata) -> PathBuf {
    exports_root(paths).join(default_name(paths, meta))
}

/// Video bitrate of a short, kbit/s (1080x1920).
pub const SHORT_BITRATE_KBPS: u32 = 12_000;

/// The [`ShortRenderer`] of the editor and the CLI: renders the
/// short with `vodsmith_engine::render` (NVENC through the export permit,
/// x264 otherwise), the crop, burned-in captions and the main export's
/// loudness step, and carries the engine's progress and the job's
/// cancellation across.
pub fn short_renderer(paths: ProjectPaths, policy: EncoderPolicy) -> ShortRenderer {
    use vodsmith_engine::{EngineError, Reframe, caption_cues};
    use vodsmith_media::jobs::JobError;
    Arc::new(move |req, ctx| {
        let fail = |e: &dyn std::fmt::Display| JobError::Failed(e.to_string());
        let snapshot = export_project(&req.project, Some(req.short.range)).map_err(|e| fail(&e))?;
        if snapshot.clips.is_empty() {
            return Err(fail(&"nothing to render: no clips in the short's range"));
        }
        preflight(&snapshot, &paths).map_err(|e| fail(&format!("{e:#}")))?;
        let style = req.short.captions.unwrap_or_default();
        let captions = req
            .captions
            .as_deref()
            .map(|c| caption_cues(c, &style))
            .unwrap_or_default();
        let (w, h) = (req.project.settings.width, req.project.settings.height);
        let mut settings = RenderSettings::h264(req.out.clone(), w, h, SHORT_BITRATE_KBPS);
        settings.encoder_policy = policy;
        settings.range = Some(req.short.range);
        settings.protect = protected(&paths);
        settings.loudness = req
            .loudness_lufs
            .map(|target_lufs| Loudness { target_lufs });
        settings.reframe = Some(Reframe {
            short: req.short.clone(),
            captions,
            caption_size: style.size,
        });
        let resolver = vodsmith_engine::render_resolver(paths.proxies_dir());
        let job = vodsmith_engine::render(req.project.clone(), resolver, settings)
            .map_err(|e| fail(&e))?;
        while !job.is_finished() {
            if ctx.is_cancelled() {
                job.cancel();
            }
            let p = job.progress();
            let what = match p.stage {
                RenderStage::Preparing => "loading media",
                RenderStage::WaitingForGpu => "waiting for the GPU encoder",
                RenderStage::Encoding => "encoding",
                RenderStage::Remuxing => "writing AAC",
                RenderStage::Done => "finishing",
            };
            ctx.progress((p.fraction() * 0.95) as f32, what);
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        match job.wait() {
            Ok(_) => Ok(()),
            Err(EngineError::Cancelled) => Err(JobError::Cancelled),
            Err(e) => Err(fail(&e)),
        }
    })
}

/// A render of the project in `project_dir` finished: moves the series
/// counter up to this episode (`max(last, episode)`) in the series
/// record found above the project, else in the library. Does nothing without
/// a series and episode; a failure to save is logged only.
pub fn record_episode_done(project_dir: &std::path::Path, meta: &VideoMetadata) {
    if let (Some(series), Some(episode)) = (meta.series.as_deref(), meta.episode) {
        vodsmith_media::series::record_completed_default(project_dir, series, episode, None);
    }
}

pub fn project_name(paths: &ProjectPaths) -> String {
    paths.root().file_name().map_or_else(
        || "export".to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Checks the media, then starts the render of `project` (a snapshot, so
/// edits made while it runs do not affect it). Video comes from the originals,
/// never the proxies.
pub fn start(
    project: Arc<Project>,
    paths: &ProjectPaths,
    req: &ExportRequest,
) -> Result<RenderJob> {
    req.preset.check()?;
    if project.clips.is_empty() {
        bail!("the timeline is empty; add recordings first");
    }
    let snapshot = export_project(&project, req.range).context("cannot export that range")?;
    if snapshot.clips.is_empty() {
        bail!("nothing to export: no clips in range (video tracks that are muted are skipped)");
    }
    preflight(&snapshot, paths)?;
    let (w, h) = req
        .preset
        .size_for(project.settings.width, project.settings.height);
    let seconds = match req.range {
        Some(r) => (r.end - r.start).as_secs_f64(),
        None => project.timeline_duration().as_secs_f64(),
    };
    let fps = f64::from(project.settings.fps.nominal_fps());
    check_space(&req.out, space_needed(&req.preset, w, h, fps, seconds))?;
    // A text overlay's PNG may be missing from this checkout.
    for w in vodsmith_media::textblock::ensure_text_images(&snapshot) {
        tracing::warn!("text: {w}");
    }
    let mut settings = RenderSettings::h264(req.out.clone(), w, h, req.preset.bitrate_kbps);
    settings.video = req.preset.video_codec();
    settings.audio_bitrate_kbps = req.preset.audio_kbps;
    settings.encoder_policy = req.policy;
    settings.range = req.range;
    settings.loudness = req.loudness;
    settings.protect = protected(paths);
    let resolver = vodsmith_engine::render_resolver(paths.proxies_dir());
    vodsmith_engine::render(project, resolver, settings).context("cannot start the render")
}

/// What an export must never write over besides the recordings: the
/// project file and everything in its `.vodsmith` folder (journal, caches,
/// proxies, links) except the default `exports` folder.
fn protected(paths: &ProjectPaths) -> Vec<PathBuf> {
    let exports = paths.exports_dir();
    let mut out = vec![paths.project_file(), paths.project_tmp_file()];
    if let Ok(entries) = std::fs::read_dir(paths.state_dir()) {
        out.extend(
            entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| *p != exports),
        );
    }
    out
}

/// Where the captions of an export go: the video's path with `.srt`.
pub fn captions_path(out: &Path) -> PathBuf {
    out.with_extension("srt")
}

/// `thumbnails/` next to the exported video.
pub fn thumbnails_dir(out: &Path) -> PathBuf {
    out.parent()
        .unwrap_or_else(|| Path::new("."))
        .join("thumbnails")
}

/// Writes up to `max` thumbnail candidates into `dir` from the
/// original recordings.
pub fn generate_thumbnails(
    project: &Project,
    paths: &ProjectPaths,
    dir: &Path,
    max: usize,
) -> Result<Vec<vodsmith_media::thumbs::ThumbOut>> {
    let (out, warnings) = generate_thumbnails_with_warnings(project, paths, dir, max)?;
    for w in &warnings {
        tracing::warn!("{w}");
    }
    Ok(out)
}

/// [`generate_thumbnails`] that returns the non-fatal problems instead of
/// logging them (the CLI shows them in its own output).
pub fn generate_thumbnails_with_warnings(
    project: &Project,
    paths: &ProjectPaths,
    dir: &Path,
    max: usize,
) -> Result<(Vec<vodsmith_media::thumbs::ThumbOut>, Vec<String>)> {
    let db = CacheDb::open(paths).context("cannot open the analysis cache")?;
    let mut warnings = Vec::new();
    let out = vodsmith_media::thumbs::generate_with_warnings(
        project,
        &db,
        dir,
        max,
        &|_, _| {},
        &mut warnings,
    )?;
    layout_versions(project, paths, &out, &mut warnings);
    Ok((out, warnings))
}

/// Each candidate also through the series' thumbnail layout: the
/// logo, episode number and title over it, as a JPG beside the PNG. Nothing
/// for a project with no series or a series with no layout.
fn layout_versions(
    project: &Project,
    paths: &ProjectPaths,
    out: &[vodsmith_media::thumbs::ThumbOut],
    warnings: &mut Vec<String>,
) {
    let Some(id) = project.metadata.series.as_deref() else {
        return;
    };
    let Ok(list) = vodsmith_media::series::SeriesList::for_project(paths.root()) else {
        return;
    };
    let (Some(series), Some(dir)) = (list.get(id), list.dir_of(id)) else {
        return;
    };
    let values = vodsmith_core::thumblayout::EpisodeValues {
        episode: project.metadata.episode,
        title: project.metadata.subtitle.clone(),
    };
    let pngs: Vec<PathBuf> = out.iter().map(|t| t.path.clone()).collect();
    let series = series.with_series_logo(project.metadata.series_logo);
    match vodsmith_media::thumbrender::layout_candidates(&pngs, &series, dir, &values) {
        Ok((_, w)) => warnings.extend(w.into_iter().map(|w| format!("thumbnail layout: {w}"))),
        Err(e) => warnings.push(format!("thumbnail layout not applied: {e}")),
    }
}

/// What [`PendingCaptions::write`] wrote.
#[derive(Clone, Debug)]
pub struct CaptionsOut {
    pub path: PathBuf,
    pub count: usize,
}

/// Captions built for an export but not written yet: the `.srt` beside the
/// video is replaced only once the video itself is (a failed or cancelled
/// render leaves the previous pair as it was).
#[derive(Debug)]
pub struct PendingCaptions {
    path: PathBuf,
    srt: String,
    count: usize,
}

impl PendingCaptions {
    pub fn write(self) -> Result<CaptionsOut> {
        write_atomic(&self.path, self.srt.as_bytes())?;
        Ok(CaptionsOut {
            path: self.path,
            count: self.count,
        })
    }
}

/// Builds the captions of `project` from the cached transcripts, mapped to
/// the edited timeline (words in cut ranges are omitted).
pub fn build_captions(
    project: &Project,
    db: &CacheDb,
    range: Option<Range>,
) -> Result<Vec<vodsmith_core::captions::Caption>> {
    let mut words = Vec::new();
    for a in &project.assets {
        let Some(art) = db.latest_artifact(&a.cache_key, ArtifactKind::Transcript)? else {
            continue;
        };
        let Some(data) = art.data else { continue };
        let tr = Transcript::from_json(&data)?;
        words.extend(tr.words().map(|w| vodsmith_core::captions::SourceWord {
            asset: a.id,
            start: w.start,
            end: w.end,
            text: w.text.clone(),
        }));
    }
    Ok(vodsmith_core::captions::build_captions(
        project, &words, range,
    ))
}

/// Builds the SRT for `req` if it asks for captions, to be written once the
/// video is ([`PendingCaptions::write`]). `None` when it does not. An error
/// (no transcript, nothing spoken) never affects the video.
pub fn prepare_captions(
    project: &Project,
    paths: &ProjectPaths,
    req: &ExportRequest,
) -> Result<Option<PendingCaptions>> {
    if !req.captions {
        return Ok(None);
    }
    let db = CacheDb::open(paths).context("cannot open the analysis cache")?;
    let caps = build_captions(project, &db, req.range)?;
    if caps.is_empty() {
        bail!(
            "no captions: the recordings have no transcript (run transcription first) or no spoken words are on the timeline"
        );
    }
    Ok(Some(PendingCaptions {
        path: captions_path(&req.out),
        srt: vodsmith_core::captions::to_srt(&caps),
        count: caps.len(),
    }))
}

/// Warnings (never errors) about metadata YouTube would reject or cut, shown
/// before and after a render starts.
pub fn metadata_warnings(p: &Project) -> Vec<String> {
    vodsmith_core::edit::youtube_warnings(&p.metadata)
}

/// Checks that everything the render reads exists, with one clear message
/// instead of a pipeline error from deep inside GStreamer.
fn preflight(p: &Project, paths: &ProjectPaths) -> Result<()> {
    let db = CacheDb::open(paths).context("cannot open the analysis cache")?;
    let mut problems: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    // Video is rendered from the original: one refusal naming every offline
    // file, shared with the other jobs that read originals.
    let video_assets = p.clips.iter().filter_map(|c| {
        let on_video = p
            .track(c.track)
            .is_some_and(|t| matches!(t.kind, TrackKind::Video | TrackKind::Overlay));
        p.asset(c.asset).filter(|_| on_video)
    });
    vodsmith_media::relink::require_originals(video_assets, "render")?;
    for c in &p.clips {
        let Some(asset) = p.asset(c.asset) else {
            continue;
        };
        let Some(track) = p.track(c.track) else {
            continue;
        };
        match track.kind {
            TrackKind::Video | TrackKind::Overlay => {}
            TrackKind::Audio => {
                let Some(stream) = c.stream_index else {
                    continue;
                };
                if !seen.insert((asset.id, Some(stream))) {
                    continue;
                }
                let dir = proxy_dir(paths, &asset.cache_key);
                // Render needs only the WAVs (video comes from the original).
                let ready = audio_ready(
                    &db,
                    paths,
                    &asset.cache_key,
                    asset.video.as_ref().map(|v| (v.width, v.height)),
                );
                if !ready || !audio_path(&dir, stream).is_file() {
                    problems.push(format!(
                        "no audio proxy for {} stream {stream}; build it with `vodsmith proxies`",
                        asset.path.display()
                    ));
                }
            }
        }
    }
    if !problems.is_empty() {
        bail!("cannot render:\n  {}", problems.join("\n  "));
    }
    Ok(())
}

/// Desktop notification through `notify-send` (libnotify), best effort: no
/// `notify-send` or no notification daemon is not an error.
pub fn notify(title: &str, body: &str) {
    // Tests render too; they must not pop up on the developer's desktop
    // (`$VODSMITH_NO_DESKTOP`, set by the test harnesses).
    if cfg!(test) || !vodsmith_media::dirs::desktop_allowed() {
        return;
    }
    let spawned = crate::desktop::spawn_detached(std::process::Command::new("notify-send").args([
        "--app-name=VODsmith",
        "--icon=video-x-generic",
        title,
        body,
    ]));
    if let Err(e) = spawned {
        tracing::debug!("no desktop notification: {e}");
    }
}

/// How the API renders shorts: this renderer, into the main
/// export's folder.
pub fn short_render_hook(paths: ProjectPaths) -> vodsmith_api::ShortRenderHook {
    let dir_paths = paths.clone();
    vodsmith_api::ShortRenderHook {
        renderer: short_renderer(paths, EncoderPolicy::Auto),
        export_dir: Arc::new(move |p| export_dir(&dir_paths, &p.metadata)),
    }
}

/// Bytes a render of `seconds` needs free on the output's drive. The
/// encoded video is written as `.render.mov` and then copied into the MP4
/// while the AAC is added, so both are on the drive at the end: twice the
/// video, plus a gigabyte to spare. A quality preset (CQ, CRF) has no fixed
/// rate: CQ is taken at two thirds of its cap (4K60 CQ 16 came out at 59 %
/// of 200 Mbit/s), CRF at 0.25 bit per pixel.
pub fn space_needed(preset: &Preset, w: u32, h: u32, fps: f64, seconds: f64) -> u64 {
    let video_kbps = if preset.crf.is_some() {
        f64::from(w) * f64::from(h) * fps * 0.25 / 1000.0
    } else if preset.cq.is_some() {
        f64::from(preset.bitrate_kbps) * 2.0 / 3.0
    } else {
        f64::from(preset.bitrate_kbps)
    };
    let bytes = (video_kbps + f64::from(preset.audio_kbps)) * 1000.0 / 8.0 * seconds.max(0.0);
    (2.0 * bytes) as u64 + GB
}

const GB: u64 = 1_000_000_000;

/// Free bytes on the drive that holds `path` (or its nearest existing
/// folder); `None` when it cannot be told.
pub fn free_space(path: &Path) -> Option<u64> {
    let dir = path.ancestors().skip(1).find(|d| d.is_dir())?;
    let st = rustix::fs::statvfs(dir).ok()?;
    Some(st.f_bavail.saturating_mul(st.f_frsize))
}

/// Refuses a render that cannot fit on the output's drive, before it
/// starts rather than an hour in.
fn check_space(out: &Path, need: u64) -> Result<()> {
    match free_space(out) {
        Some(free) => space_refusal(out, need, free).map_or(Ok(()), |m| bail!(m)),
        None => Ok(()),
    }
}

fn space_refusal(out: &Path, need: u64, free: u64) -> Option<String> {
    (free < need).then(|| {
        let gb = |b: u64| (b as f64 / GB as f64).round() as u64;
        let dir = out.parent().unwrap_or(out);
        format!(
            "not enough free space for the render in {}: it needs about {} GB \
             (the video is written twice while the audio is added) and {} GB are free",
            dir.display(),
            gb(need),
            gb(free)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_render_that_cannot_fit_on_its_drive_is_refused_up_front() {
        let cq = Preset {
            name: "2160p60-hevc-cq".into(),
            width: 3840,
            height: 2160,
            codec: Codec::Hevc,
            bitrate_kbps: 200_000,
            audio_kbps: 384,
            crf: None,
            cq: Some(16),
        };
        // About an hour of 4K60 CQ 16 (a 66 min episode came out at
        // 57.7 GB) needs about 121 GB: it failed with 72 GB free.
        let need = space_needed(&cq, 3840, 2160, 60.0, 3600.0);
        assert_eq!(need / GB, 121);
        let out = Path::new("/drive/demo-05/demo-05.mp4");
        let m = space_refusal(out, need, 72 * GB).expect("refused");
        assert!(m.contains("needs about 121 GB"), "{m}");
        assert!(m.contains("72 GB are free"), "{m}");
        assert!(m.contains("/drive/demo-05"), "{m}");
        assert_eq!(space_refusal(out, need, 290 * GB), None);

        let fixed = Preset {
            cq: None,
            bitrate_kbps: 24_000,
            audio_kbps: 256,
            ..cq.clone()
        };
        // 10 min at 24.256 Mbit/s: 1.82 GB, twice, plus 1 GB.
        assert_eq!(space_needed(&fixed, 2560, 1440, 60.0, 600.0), 4_638_400_000);
        let crf = Preset {
            crf: Some(15),
            bitrate_kbps: 0,
            ..fixed.clone()
        };
        assert!(space_needed(&crf, 3840, 2160, 60.0, 3600.0) > 100 * GB);

        let d = tempfile::tempdir().unwrap();
        assert!(free_space(&d.path().join("not-yet/out.mp4")).is_some_and(|f| f > 0));
    }

    #[test]
    fn the_chosen_default_preset_is_used_while_it_exists() {
        let all = builtin();
        assert_eq!(default_preset_in(&all, None).name, all[0].name);
        assert_eq!(
            default_preset_in(&all, Some("2160p60-hevc-cq")).name,
            "2160p60-hevc-cq"
        );
        assert_eq!(default_preset_in(&all, Some("gone")).name, all[0].name);
    }

    #[test]
    fn an_overlong_title_is_a_warning_not_a_refusal() {
        use vodsmith_core::testutil::*;
        let mut p = project_with_assets();
        p.metadata.title = "t".repeat(100);
        assert!(metadata_warnings(&p).is_empty());
        p.metadata.title = "t".repeat(101);
        let w = metadata_warnings(&p);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("101 characters") && w[0].contains("YouTube allows 100"));
    }

    #[test]
    fn captions_are_written_next_to_the_video_from_the_cached_transcript() {
        use vodsmith_core::model::Clip;
        use vodsmith_core::testutil::*;
        use vodsmith_media::cache::Artifact;
        use vodsmith_media::transcript::{Segment, Word};

        let dir = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(dir.path());
        std::fs::create_dir_all(paths.state_dir()).unwrap();
        let mut p = project_with_assets();
        let second = Clip {
            source_in: secs(20),
            ..clip(11, V1, secs(10), secs(10))
        };
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10)), second]);
        let word = |start: i64, text: &str| Word {
            start: start * 1_000_000,
            end: (start + 400) * 1_000_000,
            text: format!(" {text}"),
            prob: 1.0,
        };
        let words = vec![
            word(1000, "Hello"),
            word(1500, "there"),
            word(12_000, "cut"), // source 10..20 is not on the timeline
            word(21_000, "Back"),
        ];
        let tr = Transcript {
            model: "t".into(),
            language: "en".into(),
            segments: vec![Segment {
                start: 1_000_000_000,
                end: 21_400_000_000,
                text: "Hello there cut Back".into(),
                words,
            }],
        };
        let asset = p.asset(GAME).unwrap().clone();
        let db = CacheDb::open(&paths).unwrap();
        db.put_artifact(&Artifact::ready(
            &asset.cache_key,
            ArtifactKind::Transcript,
            "h",
            None,
            Some(tr.to_json().unwrap()),
        ))
        .unwrap();

        let mut req = ExportRequest {
            preset: builtin()[0].clone(),
            out: dir.path().join("out/video.mp4"),
            range: None,
            loudness: None,
            policy: EncoderPolicy::Auto,
            captions: false,
        };
        assert!(prepare_captions(&p, &paths, &req).unwrap().is_none());
        req.captions = true;
        let pending = prepare_captions(&p, &paths, &req).unwrap().unwrap();
        // Nothing is written until the video is.
        assert!(!dir.path().join("out/video.srt").exists());
        let done = pending.write().unwrap();
        assert_eq!(done.path, dir.path().join("out/video.srt"));
        assert_eq!(done.count, 2);
        assert_eq!(
            std::fs::read_to_string(&done.path).unwrap(),
            "1\n00:00:01,000 --> 00:00:01,900\nHello there\n\n\
             2\n00:00:11,000 --> 00:00:11,400\nBack\n\n"
        );
        assert!(vodsmith_media::library::no_temp_files(
            done.path.parent().unwrap()
        ));
        assert_eq!(thumbnails_dir(&req.out), dir.path().join("out/thumbnails"));
    }

    #[test]
    fn builtins_are_the_ticket_presets() {
        let b = builtin();
        let p = &b[0];
        assert_eq!(
            (p.width, p.height, p.codec, p.bitrate_kbps, p.audio_kbps),
            (1920, 1080, Codec::H264, 12_000, 256)
        );
        let p = b.iter().find(|p| p.name == "1440p60-hevc").unwrap();
        assert_eq!(
            (p.width, p.height, p.codec, p.bitrate_kbps),
            (2560, 1440, Codec::Hevc, 24_000)
        );
        assert_eq!(p.summary(), "2560x1440 HEVC 24 Mbit/s");
        assert_eq!(p.video_codec().encoder(), "nvh265enc");
        assert!(b.iter().all(|p| p.check().is_ok()));
    }

    #[test]
    fn the_4k_gpu_preset_is_nvenc_constant_quality() {
        let p = builtin()
            .into_iter()
            .find(|p| p.name == "2160p60-hevc-cq")
            .unwrap();
        assert_eq!((p.width, p.height, p.audio_kbps), (3840, 2160, 384));
        assert_eq!(
            p.video_codec(),
            VideoCodec::HevcCq {
                cq: CQ_4K,
                max_kbps: 200_000
            }
        );
        assert_eq!(p.video_codec().encoder(), "nvh265enc");
        assert_eq!(p.summary(), format!("3840x2160 HEVC CQ {CQ_4K} (NVENC)"));
        p.check().unwrap();
        let bad = |f: fn(&mut Preset)| {
            let mut q = p.clone();
            f(&mut q);
            q.check().is_err()
        };
        assert!(bad(|q| q.codec = Codec::H264));
        assert!(bad(|q| q.cq = Some(52)));
        let json = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<Preset>(&json).unwrap(), p);
    }

    #[test]
    fn the_4k_preset_is_the_kdenlive_crf_setting() {
        let p = builtin()
            .into_iter()
            .find(|p| p.name == "2160p60-h264-crf15")
            .unwrap();
        assert_eq!((p.width, p.height, p.audio_kbps), (3840, 2160, 384));
        assert_eq!(p.video_codec(), VideoCodec::H264Crf { crf: 15 });
        assert_eq!(p.video_codec().encoder(), "x264enc");
        assert_eq!(p.summary(), "3840x2160 H.264 CRF 15");
        let bad = |f: fn(&mut Preset)| {
            let mut q = p.clone();
            f(&mut q);
            q.check().is_err()
        };
        assert!(bad(|q| q.codec = Codec::Hevc));
        assert!(bad(|q| q.crf = Some(51)));
        // A user preset in presets.json can be CRF too, and round-trips.
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains("\"crf\":15"));
        assert_eq!(serde_json::from_str::<Preset>(&json).unwrap(), p);
        let plain = serde_json::to_string(&builtin()[0]).unwrap();
        assert!(!plain.contains("crf"), "bitrate presets do not write crf");
    }

    #[test]
    fn custom_presets_round_trip_and_do_not_shadow_builtins() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/presets.json");
        assert!(load_custom(&path).is_empty());
        let mine = Preset {
            name: "720p30".into(),
            width: 1280,
            height: 720,
            codec: Codec::H264,
            bitrate_kbps: 5_000,
            audio_kbps: 192,
            crf: None,
            cq: None,
        };
        let shadow = Preset {
            name: "1080p60-h264".into(),
            bitrate_kbps: 1,
            ..mine.clone()
        };
        save_custom(&path, std::slice::from_ref(&mine)).unwrap();
        assert!(vodsmith_media::library::no_temp_files(
            path.parent().unwrap()
        ));
        assert_eq!(load_custom(&path), vec![mine.clone()]);
        let all = all(&[mine.clone(), shadow]);
        assert_eq!(all.len(), builtin().len() + 1);
        assert_eq!(all[0].bitrate_kbps, 12_000);
        assert_eq!(all.last().unwrap(), &mine);
    }

    #[test]
    fn bad_presets_and_files_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("presets.json");
        std::fs::write(&path, "not json").unwrap();
        assert!(load_custom(&path).is_empty());
        let mut p = builtin()[0].clone();
        p.width = 1921;
        assert!(save_custom(&path, &[p]).is_err());
        std::fs::write(
            &path,
            r#"[{"name":"x","width":0,"height":2,"codec":"h264","bitrate_kbps":1}]"#,
        )
        .unwrap();
        assert!(load_custom(&path).is_empty());
        // audio_kbps defaults.
        std::fs::write(
            &path,
            r#"[{"name":"x","width":2,"height":2,"codec":"hevc","bitrate_kbps":9}]"#,
        )
        .unwrap();
        assert_eq!(load_custom(&path)[0].audio_kbps, 256);
    }

    #[test]
    fn a_vertical_project_renders_the_preset_on_its_side() {
        let p = builtin().into_iter().next().unwrap();
        assert_eq!(p.size_for(1920, 1080), (1920, 1080));
        assert_eq!(p.size_for(1080, 1920), (1080, 1920));
        let k = builtin().into_iter().find(|p| p.width == 3840).unwrap();
        assert_eq!(k.size_for(1080, 1920), (2160, 3840));
    }
}
