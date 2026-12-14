//! Builds a GES timeline from a project, ported from the engine spike
//! (decision 0003).
//!
//! Layout: one GES video track and one GES audio track; one GES layer per
//! project track. GES layer 0 is composited on top, so layers are created in
//! the order overlay tracks (project order), video tracks, audio tracks: V1
//! sits under the overlays.
//!
//! [`GesTimeline::sync`] patches the built timeline from a project
//! diff instead of rebuilding it, and [`GesTimeline::apply_mix`] sets
//! track mute/solo/gain, clip gain and fades. Both preview and render use
//! them, since both go through [`build`].
//!
//! Transitions and video fades are built from the project's
//! *effective* form (see [`crate::transitions`]): a dissolve extends the two
//! clips into an overlap, stacks the outgoing one above the incoming one and
//! fades its `alpha` out; fades are control points of a binding on `alpha`
//! (video) and `volume` (audio) that every clip gets when it is added.
//!
//! Workarounds from decision 0003 that this module must keep:
//! - the video track restriction caps pin `format=I420` (bug 2);
//! - assets are loaded with `UriClipAsset::request_sync`, which needs the
//!   global default `MainContext` (bug 1, see the crate docs).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ges::glib;
use ges::prelude::*;
use gst_controller::prelude::*;
use vodsmith_core::diff::{ProjectDiff, diff};
use vodsmith_core::io::{VIDEO_PROXY_FILES, find_video_proxy};
use vodsmith_core::model::{
    Asset, Clip, ClipContent, ClipId, OverlayKey, OverlayPlace, Project, TitlePreset, TitleStyle,
    TrackId, TrackKind,
};
use vodsmith_core::query::effective_track_gain;
use vodsmith_core::time::Ns;

use crate::censor;
use crate::effects;
use crate::error::{EngineError, Result};
use crate::overlay;
use crate::reframe::{Reframe, SHORT_SIZE};
use crate::transitions::{Dissolve, effective};
use crate::zoom;

/// Preview size (decision: proxies are 960x540).
pub const PREVIEW_SIZE: (u32, u32) = (960, 540);

/// The preview size of a `w` x `h` project: its shape, the long side as
/// long as [`PREVIEW_SIZE`]'s (960x540 for 16:9, 540x960 for a short's
/// 9:16 video), even sides.
pub fn preview_size(w: u32, h: u32) -> (u32, u32) {
    let long = f64::from(PREVIEW_SIZE.0);
    let (w, h) = (f64::from(w.max(1)), f64::from(h.max(1)));
    let k = long / w.max(h);
    let even = |v: f64| ((v * k / 2.0).round() as u32 * 2).max(2);
    (even(w), even(h))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Proxies, 960x540.
    Preview,
    /// Project resolution.
    Render,
}

/// Which stream of an asset a clip needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaStream {
    Video,
    /// Audio stream index as in `Clip::stream_index`.
    Audio(u32),
}

/// Maps an asset and stream to a URI, or `None` if no media is available.
/// The engine knows nothing about the cache DB; the app builds the resolver.
pub type MediaResolver = Arc<dyn Fn(&Asset, MediaStream) -> Option<String> + Send + Sync>;

/// Resolver for preview: `<proxies_dir>/<cache_key>/video.mp4` (or
/// the legacy MJPEG `video.mov`, see `vodsmith_core::io::find_video_proxy`) and
/// `audio_<n>.wav` (the layout written by `vodsmith_media::proxy`).
///
/// Video falls back to the original file (`asset.path`) while the video proxy
/// does not exist, so a recording plays right after it is added; with neither
/// there is no media (`None`). Audio is only ever a proxy WAV: GES cannot pick
/// one stream of a multi-audio original (decision 0003), and a clip added with
/// the video track type only exposes the original's video stream.
pub fn proxy_resolver(proxies_dir: std::path::PathBuf) -> MediaResolver {
    Arc::new(move |asset, stream| {
        let dir = proxies_dir.join(&asset.cache_key);
        let file = match stream {
            MediaStream::Video => {
                match find_video_proxy(&dir) {
                    Some(proxy) => proxy,
                    None if asset.path.is_file() => asset.path.clone(),
                    // Nothing exists: name the proxy that would be built.
                    None => dir.join(VIDEO_PROXY_FILES[0]),
                }
            }
            MediaStream::Audio(n) => dir.join(format!("audio_{n}.wav")),
        };
        glib::filename_to_uri(file, None)
            .ok()
            .map(|u| u.to_string())
    })
}

/// Resolver for render: video from the original file (`asset.path`), audio
/// from the proxy WAVs, which are the same samples the preview plays and avoid
/// GES's lack of per-stream selection in multi-audio files (decision 0003).
pub fn render_resolver(proxies_dir: std::path::PathBuf) -> MediaResolver {
    Arc::new(move |asset, stream| {
        let file = match stream {
            MediaStream::Video => asset.path.clone(),
            MediaStream::Audio(n) => proxies_dir
                .join(&asset.cache_key)
                .join(format!("audio_{n}.wav")),
        };
        glib::filename_to_uri(file, None)
            .ok()
            .map(|u| u.to_string())
    })
}

pub(crate) fn clock(ns: Ns) -> Option<gst::ClockTime> {
    u64::try_from(ns.0).ok().map(gst::ClockTime::from_nseconds)
}

pub(crate) fn ns(t: gst::ClockTime) -> Ns {
    Ns(t.nseconds() as i64)
}

/// A built GES timeline plus the maps incremental sync needs.
/// Must only be used on the thread that built it (GES requirement).
pub struct GesTimeline {
    pub timeline: ges::Timeline,
    pub video_track: ges::Track,
    pub audio_track: ges::Track,
    /// One GES layer per project track.
    pub layers: HashMap<TrackId, ges::Layer>,
    /// One GES clip per project clip.
    pub clips: HashMap<ClipId, ges::Clip>,
    /// The dissolves of the project as last built or synced.
    pub dissolves: Vec<Dissolve>,
    /// Mix state last applied per clip: audio volume and fades,
    /// video alpha fades.
    mix: HashMap<ClipId, MixState>,
    /// The effect elements of each clip that has any.
    fx: HashMap<ClipId, effects::Built>,
    /// The positioner bindings of each clip with a zoom.
    zooms: HashMap<ClipId, zoom::Built>,
    /// The effect clip of each censor.
    censors: HashMap<vodsmith_core::model::EffectId, censor::Built>,
    /// Audio layers last set inactive/active (absent = active).
    layer_active: HashMap<TrackId, bool>,
    /// The font family of titles and captions ([`title_family`]); a change
    /// of the project's font rebuilds the timeline (settings changed).
    family: String,
    assets: HashMap<String, ges::UriClipAsset>,
    resolver: MediaResolver,
    mode: Mode,
    /// Set for a short's render: clips are placed in the vertical
    /// frame by [`Reframe::position_clip`].
    reframe: Option<(Reframe, (u32, u32))>,
}

impl GesTimeline {
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// GES timeline duration (end of the last clip).
    pub fn duration(&self) -> Ns {
        ns(self.timeline.duration())
    }

    fn asset(&mut self, uri: &str) -> Result<ges::UriClipAsset> {
        if let Some(a) = self.assets.get(uri) {
            return Ok(a.clone());
        }
        // One loader/dispatcher of the default context at a time, so this
        // thread dispatches its own discovery (see the crate docs).
        let guard = crate::ges_lock();
        let a = ges::UriClipAsset::request_sync(uri);
        drop(guard);
        let a = a.map_err(|e| EngineError::Asset {
            uri: uri.to_string(),
            msg: e.to_string(),
        })?;
        self.assets.insert(uri.to_string(), a.clone());
        Ok(a)
    }

    /// Adds one project clip to its layer and records it in `clips`.
    /// Does not commit.
    pub fn add_clip(&mut self, project: &Project, clip: &Clip) -> Result<()> {
        // GES names new elements from an unlocked global counter.
        let _ges = crate::ges_lock();
        let err = |msg: &str| EngineError::Clip {
            clip: clip.id,
            msg: msg.to_string(),
        };
        let track = project
            .track(clip.track)
            .ok_or_else(|| err("unknown track"))?;
        if let ClipContent::Title { text, style } = &clip.content {
            return self.add_title(project, clip, text, *style, &err);
        }
        if let ClipContent::Image {
            image, place, keys, ..
        } = &clip.content
        {
            return self.add_image(project, clip, image, place, keys, &err);
        }
        let asset = project
            .asset(clip.asset)
            .ok_or_else(|| err("unknown asset"))?;
        let (stream, track_type) = match track.kind {
            TrackKind::Video | TrackKind::Overlay => (MediaStream::Video, ges::TrackType::VIDEO),
            TrackKind::Audio => {
                let n = clip
                    .stream_index
                    .ok_or_else(|| err("audio clip without stream_index"))?;
                (MediaStream::Audio(n), ges::TrackType::AUDIO)
            }
        };
        let uri = (self.resolver)(asset, stream).ok_or_else(|| EngineError::NoMedia {
            asset: asset.id,
            what: format!("{stream:?}"),
        })?;
        let ges_asset = self.asset(&uri)?;
        let layer = self
            .layers
            .get(&clip.track)
            .ok_or_else(|| err("no layer for track"))?;
        let (Some(start), Some(inpoint), Some(duration)) = (
            clock(clip.timeline_start),
            clock(clip.source_in),
            clock(clip.duration),
        ) else {
            return Err(err("negative time"));
        };
        // A sped-up clip is added with a duration the recording can supply at
        // normal speed, then given its time effect, then its real duration
        // (GES clamps a duration to the recording as it is at that moment).
        let max_normal = asset.duration - clip.source_in;
        let first = if clip.speed.is_normal() || max_normal <= Ns::ZERO {
            duration
        } else {
            clock(clip.duration.min(max_normal)).unwrap_or(duration)
        };
        let gc = layer
            .add_asset(&ges_asset, start, inpoint, first, track_type)
            .map_err(|e| err(&format!("add_asset: {e}")))?;
        if !clip.speed.is_normal() {
            attach_time_effect(&gc, clip.speed, track_type).map_err(|m| err(&m))?;
            if !gc.set_duration(duration) {
                return Err(err("GES rejected the sped-up duration"));
            }
        }
        attach_mix_binding(&gc, track_type).map_err(|m| err(&m))?;
        self.attach_effects(project, clip, &gc)
            .map_err(|m| err(&m))?;
        let native = asset.video.as_ref().map(|v| (v.width, v.height));
        if track_type == ges::TrackType::VIDEO
            && let Some(plan) = self.zoom_plan(project, clip, native)
        {
            // The zoom drives the positioner itself, the Short's crop
            // included (see `zoom`).
            let built = zoom::attach(&gc, &plan).map_err(|m| err(&m))?;
            self.zooms.insert(clip.id, built);
        } else if let (Some((reframe, frame)), ges::TrackType::VIDEO) = (&self.reframe, track_type)
        {
            reframe
                .position_clip(&gc, clip, native, *frame)
                .map_err(|m| err(&m))?;
        }
        self.clips.insert(clip.id, gc);
        Ok(())
    }
}

/// The highest `pitch` tempo (the soundtouch element's range).
const MAX_AUDIO_TEMPO: f64 = 10.0;

/// Adds the GES time effect that plays `gc` at `speed`: `videorate rate=`
/// for video, `pitch tempo=` (pitch-corrected) for audio. GES registers
/// exactly these two as rate properties, so it translates the clip's
/// timeline duration to source time itself. (`scaletempo` is not usable
/// here: its `rate` is read-only, it follows the segment rate.) Audio above
/// [`MAX_AUDIO_TEMPO`] gets the highest tempo and must be silent (the clip's
/// mix is muted then, see `SpeedAudio::muted_at`).
fn attach_time_effect(
    gc: &ges::Clip,
    speed: vodsmith_core::time::Speed,
    track_type: ges::TrackType,
) -> std::result::Result<(), String> {
    let rate = speed.as_f64();
    let bin = if track_type == ges::TrackType::AUDIO {
        format!("pitch tempo={}", rate.clamp(0.1, MAX_AUDIO_TEMPO))
    } else {
        format!("videorate rate={rate}")
    };
    let effect = ges::Effect::new(&bin).map_err(|e| format!("time effect {bin}: {e}"))?;
    gc.add_top_effect(&effect, 0)
        .map_err(|e| format!("adding time effect {bin}: {e}"))?;
    if !effect.is_time_effect() {
        return Err(format!("GES does not treat {bin} as a time effect"));
    }
    if track_type != ges::TrackType::AUDIO {
        rebase_input(&effect)?;
    }
    Ok(())
}

/// Makes the stream entering a `videorate` time effect start at zero.
///
/// `videorate` with `rate != 1` mixes up the input and output time domains
/// when its input segment does not start at 0 (a clip with an in-point): it
/// picks frames as if the in-point were divided by the rate, so the picture
/// is late by `in_point * (1 - 1 / rate)` and the first frames repeat
/// (measured on the fixtures: a 4x clip at in-point 1 s shows source frame 61
/// for 11 frames, then runs 63, 67, ...). A probe on the effect's sink pad
/// subtracts the segment start from the segment and from every timestamp, so
/// `videorate` sees the same stream it sees at in-point 0, where it is exact.
/// The probe also nudges timestamps so that ties go to the earlier frame.
fn rebase_input(effect: &ges::Effect) -> std::result::Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    let element = effect
        .element()
        .ok_or("the time effect has no element yet")?;
    let pad = element
        .sink_pads()
        .into_iter()
        .next()
        .ok_or("the time effect has no sink pad")?;
    let offset = Arc::new(AtomicU64::new(0));
    pad.add_probe(
        gst::PadProbeType::EVENT_DOWNSTREAM | gst::PadProbeType::BUFFER,
        move |_pad, info| {
            match &mut info.data {
                Some(gst::PadProbeData::Event(ev)) => {
                    if let gst::EventView::Segment(se) = ev.view()
                        && let Ok(seg) = se.segment().clone().downcast::<gst::format::Time>()
                    {
                        let off = seg.start().map_or(0, |s| s.nseconds());
                        offset.store(off, Ordering::Relaxed);
                        let back = |t: Option<gst::ClockTime>| {
                            t.map(|t| {
                                gst::ClockTime::from_nseconds(t.nseconds().saturating_sub(off))
                            })
                        };
                        let mut n = seg.clone();
                        n.set_start(back(seg.start()));
                        n.set_stop(back(seg.stop()));
                        n.set_time(back(seg.time()));
                        n.set_position(back(seg.position()));
                        let new = gst::event::Segment::builder(&n).seqnum(ev.seqnum()).build();
                        info.data = Some(gst::PadProbeData::Event(new));
                    }
                }
                Some(gst::PadProbeData::Buffer(b)) => {
                    let off = offset.load(Ordering::Relaxed);
                    let b = b.make_mut();
                    // A quarter of a source frame later: `videorate` takes
                    // the input frame nearest to the wanted source time, and
                    // exact ties (half speed lands on one every other frame)
                    // would go either way. With the bias the frame that
                    // contains the time wins, which is what the core's
                    // mapping says.
                    let bias = b.duration().map_or(0, |d| d.nseconds() / 4);
                    let back = |t: Option<gst::ClockTime>| {
                        t.map(|t| {
                            gst::ClockTime::from_nseconds(t.nseconds().saturating_sub(off) + bias)
                        })
                    };
                    b.set_pts(back(b.pts()));
                    b.set_dts(back(b.dts()));
                }
                _ => {}
            }
            gst::PadProbeReturn::Ok
        },
    );
    Ok(())
}

/// Font family of titles when neither the project nor the app chose one.
/// The app registers the bundled Inter files with fontconfig
/// (`register_font_file`); without them Pango falls back to its default sans
/// font.
pub const TITLE_FONT: &str = "Inter";

/// The app's default font: Settings > Default font.
static DEFAULT_FONT: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// Sets the app's default font for titles and captions (`None`: Inter). A
/// project with its own font keeps it. Timelines built from now on use it.
pub fn set_default_font(family: Option<String>) {
    let family = family
        .map(|f| f.trim().to_string())
        .filter(|f| !f.is_empty());
    *DEFAULT_FONT.write().unwrap_or_else(|e| e.into_inner()) = family;
}

/// The font family of `project`'s titles and captions: its own, else the
/// app's default, else [`TITLE_FONT`].
pub fn title_family(project: &Project) -> String {
    project
        .settings
        .font
        .clone()
        .or_else(|| {
            DEFAULT_FONT
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        })
        .unwrap_or_else(|| TITLE_FONT.to_string())
}

impl GesTimeline {
    /// Adds a GES `TitleClip` (a `GESTitleSource`: `videotestsrc` with a
    /// transparent background plus `textoverlay`) to the clip's layer.
    fn add_title(
        &mut self,
        project: &Project,
        clip: &Clip,
        text: &str,
        style: TitleStyle,
        err: &dyn Fn(&str) -> EngineError,
    ) -> Result<()> {
        let layer = self
            .layers
            .get(&clip.track)
            .ok_or_else(|| err("no layer for track"))?;
        let (Some(start), Some(duration)) = (clock(clip.timeline_start), clock(clip.duration))
        else {
            return Err(err("negative time"));
        };
        let tc = ges::TitleClip::new().ok_or_else(|| err("could not create a title clip"))?;
        tc.set_start(start);
        tc.set_duration(duration);
        layer
            .add_clip(&tc)
            .map_err(|e| err(&format!("add_clip: {e}")))?;
        let gc: ges::Clip = tc.upcast();
        apply_title(&gc, text, style, self.title_canvas(), &self.family).map_err(|m| err(&m))?;
        attach_mix_binding(&gc, ges::TrackType::VIDEO).map_err(|m| err(&m))?;
        self.attach_effects(project, clip, &gc)
            .map_err(|m| err(&m))?;
        self.clips.insert(clip.id, gc);
        Ok(())
    }

    /// Adds an image overlay (see the `overlay` module): a
    /// `GESUriClip` on the picture, placed by the pad properties.
    fn add_image(
        &mut self,
        project: &Project,
        clip: &Clip,
        image: &str,
        place: &OverlayPlace,
        keys: &[OverlayKey],
        err: &dyn Fn(&str) -> EngineError,
    ) -> Result<()> {
        let uri = overlay::image_uri(image, project.settings.fps)
            .ok_or_else(|| err("the image path is not absolute"))?;
        let ges_asset = self.asset(&uri)?;
        let native = overlay::native_size(&ges_asset).ok_or_else(|| err("not a picture"))?;
        let layer = self
            .layers
            .get(&clip.track)
            .ok_or_else(|| err("no layer for track"))?;
        let (Some(start), Some(duration)) = (clock(clip.timeline_start), clock(clip.duration))
        else {
            return Err(err("negative time"));
        };
        let gc = layer
            .add_asset(
                &ges_asset,
                start,
                gst::ClockTime::ZERO,
                duration,
                ges::TrackType::VIDEO,
            )
            .map_err(|e| err(&format!("add_asset: {e}")))?;
        overlay::attach(&gc, self.title_canvas(), native, place, keys).map_err(|m| err(&m))?;
        attach_mix_binding(&gc, ges::TrackType::VIDEO).map_err(|m| err(&m))?;
        self.attach_effects(project, clip, &gc)
            .map_err(|m| err(&m))?;
        self.clips.insert(clip.id, gc);
        Ok(())
    }

    /// The zoom curves of `clip`, if it has a zoom. `native` is the
    /// recording's size.
    fn zoom_plan(
        &self,
        project: &Project,
        clip: &Clip,
        native: Option<(u32, u32)>,
    ) -> Option<zoom::Plan> {
        let geo = zoom::Geo {
            frame: (project.settings.width, project.settings.height),
            canvas: self.title_canvas(),
            native,
            reframe: self.reframe.as_ref().map(|(r, _)| r),
        };
        zoom::plan(project, clip, &geo)
    }

    /// Adds the clip's effects, if it has any, and remembers them.
    fn attach_effects(
        &mut self,
        project: &Project,
        clip: &Clip,
        gc: &ges::Clip,
    ) -> std::result::Result<(), String> {
        let plan = effects::plan(project, clip);
        if plan.is_empty() {
            return Ok(());
        }
        let built = effects::attach(gc, &plan)?;
        self.fx.insert(clip.id, built);
        Ok(())
    }

    /// Output size in pixels, which scales the font size.
    fn title_canvas(&self) -> (u32, u32) {
        let caps = self.video_track.restriction_caps();
        let get = |f: &str| {
            caps.as_ref()
                .and_then(|c| c.structure(0).and_then(|s| s.get::<i32>(f).ok()))
        };
        (
            get("width").map_or(1920, |v| v.max(1) as u32),
            get("height").map_or(1080, |v| v.max(1) as u32),
        )
    }
}

/// Font size in pango points for `size` pixels at 1080p on a `w`x`h` output.
///
/// `textoverlay` auto-resizes: it renders at 96 dpi scaled by `width / 640`
/// (measured: a 640 px wide frame shows 1 pt as 1.33 px, a 1920 px one as 4
/// px). So pick the point size that gives `size * h / 1080` pixels, which
/// makes the preview (960x540) and the render look alike.
fn title_font_desc(family: &str, size: u32, (w, h): (u32, u32)) -> String {
    let px = f64::from(size) * f64::from(h) / 1080.0;
    let pt = px / (TITLE_PX_PER_PT * f64::from(w) / 640.0);
    format!("{family} SemiBold {:.1}", pt.max(1.0))
}

/// Pixels per point at 640 px width (96 dpi).
const TITLE_PX_PER_PT: f64 = 4.0 / 3.0;

/// Sets a title clip's text, font and position from the project's style.
fn apply_title(
    gc: &ges::Clip,
    text: &str,
    style: TitleStyle,
    canvas: (u32, u32),
    family: &str,
) -> std::result::Result<(), String> {
    let set = |name: &str, v: glib::Value| {
        gc.set_child_property_by_pspec(
            gc.lookup_child(name)
                .ok_or_else(|| format!("title has no child property {name}"))?
                .1,
            v,
        );
        Ok::<(), String>(())
    };
    let enum_value = |name: &str, value: i32| -> std::result::Result<glib::Value, String> {
        let (_, pspec) = gc
            .lookup_child(name)
            .ok_or_else(|| format!("title has no child property {name}"))?;
        glib::EnumClass::with_type(pspec.value_type())
            .and_then(|c| c.to_value(value))
            .ok_or_else(|| format!("{name}: no value {value}"))
    };
    set("text", text.to_value())?;
    set(
        "font-desc",
        title_font_desc(family, style.size, canvas).to_value(),
    )?;
    // `textoverlay` alignment values. The nicks of "absolute" are long
    // phrases, so the numbers are used: halignment 1 = center, 5 = absolute;
    // valignment 4 = center, 5 = absolute. In absolute mode `x-absolute` /
    // `y-absolute` (0..1) place the text box's left / top edge. (The
    // "position" mode ignored xpos in a render, so it is not used.)
    const H_CENTER: i32 = 1;
    const H_ABSOLUTE: i32 = 5;
    const V_CENTER: i32 = 4;
    const V_ABSOLUTE: i32 = 5;
    // Text box height is about 1.35 lines of the font size.
    let box_h = 1.35 * f64::from(style.size) / 1080.0;
    let (h, v, x, y) = match style.preset {
        TitlePreset::LowerThird => (H_ABSOLUTE, V_ABSOLUTE, 0.05, (0.93 - box_h).max(0.5)),
        TitlePreset::Center => (H_CENTER, V_CENTER, 0.5, 0.5),
        TitlePreset::Top => (H_CENTER, V_ABSOLUTE, 0.5, 0.05),
        // The bottom of the last line on the shorts' caption line.
        TitlePreset::Caption => {
            let lines = text.lines().count().max(1) as f64;
            (
                H_CENTER,
                V_ABSOLUTE,
                0.5,
                (crate::reframe::CAPTION_BOTTOM - lines * box_h).max(0.5),
            )
        }
    };
    // Placed by hand: both absolute, which keeps the text in the frame.
    let (h, v, x, y) = match style.place {
        Some(p) => {
            let (x, y) = p.fractions();
            (H_ABSOLUTE, V_ABSOLUTE, x, y)
        }
        None => (h, v, x, y),
    };
    set("halignment", enum_value("halignment", h)?)?;
    set("valignment", enum_value("valignment", v)?)?;
    set("x-absolute", x.to_value())?;
    set("y-absolute", y.to_value())?;
    set("draw-shadow", true.to_value())?;
    // The source is a solid `videotestsrc`; its default colour is opaque
    // white, so make it fully transparent (ARGB) to overlay only the text.
    set("foreground-color", 0u32.to_value())?;
    Ok(())
}

/// What [`GesTimeline::sync`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SyncStats {
    pub added: usize,
    pub removed: usize,
    /// Clips changed in place (`set_start`/`set_inpoint`/`set_duration`).
    pub updated: usize,
    /// Clips that could not be changed in place and were removed and added
    /// again (asset/stream/track change, or a rejected `set_*`).
    pub readded: usize,
    /// Transitions added, changed or removed in the project. Their
    /// clips are counted in `updated`.
    pub transitions: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    /// Nothing that affects the GES timeline changed.
    Unchanged,
    /// Changes applied and committed.
    Applied(SyncStats),
    /// The change cannot be applied incrementally (tracks, settings or
    /// assets changed); the caller rebuilds from scratch.
    RebuildNeeded(&'static str),
}

/// Longest wait for a commit on a timeline that is in a running pipeline.
/// Commits normally take 8–25 ms (decision 0003).
const COMMIT_TIMEOUT: Duration = Duration::from_secs(3);

impl GesTimeline {
    /// Commits pending changes, waiting at most [`COMMIT_TIMEOUT`].
    ///
    /// Not `commit_sync`: on a timeline in a PAUSED or PLAYING pipeline,
    /// `ges_timeline_commit_sync` waits on a condition variable with no
    /// timeout until both nlecompositions emit `commited`, and they do that
    /// from their own task thread. When the commit lands on a pipeline whose
    /// seek has not completed (the player stops waiting for a seek after
    /// 2 s), the signal never comes and the caller blocks forever. That
    /// deadlocked the player thread under load: every thread in `futex_wait`,
    /// the engine in `ges_timeline_commit_sync`, both `*_nlecomposition`
    /// task threads idle in `g_cond_wait`, the stack's streaming threads
    /// stuck pushing into full queues. Here the commit is asynchronous and
    /// the wait is bounded; a timeout is an error, and the player rebuilds
    /// the pipeline.
    ///
    /// A timeline below PAUSED (being built, or used without a pipeline)
    /// commits synchronously inside `commit_sync`, which cannot block then.
    fn commit(&self) -> Result<()> {
        if self.timeline.current_state() < gst::State::Paused {
            // Returns false when nothing changed; not an error.
            self.timeline.commit_sync();
            return Ok(());
        }
        // `commit_sync` first waits, unbounded, for the timeline's state to
        // settle; do the same, bounded.
        if let (Ok(gst::StateChangeSuccess::Async), _, _) = self.timeline.state(
            gst::ClockTime::from_mseconds(COMMIT_TIMEOUT.as_millis() as u64),
        ) {
            return Err(EngineError::Gst(format!(
                "timeline state did not settle in {COMMIT_TIMEOUT:?}; not committing"
            )));
        }
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let id = self.timeline.connect("commited", false, move |_| {
            let _ = tx.send(());
            None
        });
        // False means there was nothing to commit, so no signal will come.
        let pending = self.timeline.commit();
        let done = !pending || rx.recv_timeout(COMMIT_TIMEOUT).is_ok();
        self.timeline.disconnect(id);
        if done {
            Ok(())
        } else {
            Err(EngineError::Gst(format!(
                "timeline commit did not finish in {COMMIT_TIMEOUT:?}"
            )))
        }
    }

    /// Applies the difference between `old` (what this timeline was last
    /// synced with) and `new`, then commits once. The caller must
    /// rebuild after an `Err` or `RebuildNeeded`: a failed sync can leave the
    /// timeline half updated.
    ///
    /// Clips are matched by id. Order: removals, in-place changes, additions,
    /// then the clips whose in-place change was rejected are removed and
    /// added again last, when every other clip is already in its final place
    /// (a transient overlap is what makes GES reject a `set_start`).
    pub fn sync(&mut self, old: &Project, new: &Project) -> Result<SyncOutcome> {
        // Clips are compared in their effective form (dissolves extended,
        // transition fades applied), so a changed transition changes only the
        // clips it touches.
        let (old, new_eff) = (effective(old).project, effective(new));
        let new = &new_eff.project;
        self.dissolves = new_eff.dissolves.clone();
        let d = diff(&old, new);
        if let Some(why) = rebuild_reason(&d) {
            return Ok(SyncOutcome::RebuildNeeded(why));
        }

        let mut stats = SyncStats {
            transitions: d.transitions.added.len()
                + d.transitions.removed.len()
                + d.transitions.changed.len(),
            ..SyncStats::default()
        };
        self.remove_clips(&d, &mut stats);
        let mut readd = self.change_clips_in_place(&d, &mut stats);
        self.find_effect_rebuilds(new, &d, &mut readd);
        for c in &d.clips.added {
            self.add_clip(new, c)?;
            stats.added += 1;
        }
        self.readd_clips(new, readd, &mut stats)?;
        let censors_changed = self.sync_censors(new)?;
        self.commit()?;
        let mix_changed = self.apply_effective_mix(new)? || censors_changed;
        if stats == SyncStats::default() && !mix_changed {
            return Ok(SyncOutcome::Unchanged);
        }
        Ok(SyncOutcome::Applied(stats))
    }

    /// Sync step: the clips the diff removed leave the timeline.
    fn remove_clips(&mut self, d: &ProjectDiff, stats: &mut SyncStats) {
        for c in &d.clips.removed {
            if let Some(gc) = self.clips.remove(&c.id) {
                self.remove_ges_clip(c.track, &gc);
                self.mix.remove(&c.id);
                self.fx.remove(&c.id);
                self.zooms.remove(&c.id);
                stats.removed += 1;
            }
        }
    }

    /// Sync step: changed clips are updated in place where GES allows it
    /// (times, title text and style, overlay place and keys); the ones that
    /// need rebuilding, or whose in-place change was rejected, are returned
    /// to be added again.
    fn change_clips_in_place<'d>(
        &mut self,
        d: &'d ProjectDiff,
        stats: &mut SyncStats,
    ) -> Vec<&'d Clip> {
        let mut readd: Vec<&Clip> = Vec::new();
        for ch in &d.clips.changed {
            let (before, after) = (&ch.before, &ch.after);
            let structural = ["track", "asset", "stream_index", "speed"]
                .iter()
                .any(|f| ch.fields.contains(f));
            let timing = ["source_in", "duration", "timeline_start"]
                .iter()
                .any(|f| ch.fields.contains(f));
            let content = ch.fields.contains(&"content");
            let image_changed = match (&before.content, &after.content) {
                (ClipContent::Image { image: a, .. }, ClipContent::Image { image: b, .. }) => {
                    a != b
                }
                _ => false,
            };
            if structural
                || (content && before.is_title() != after.is_title())
                || (content && before.is_image() != after.is_image())
                || image_changed
            {
                readd.push(after);
            } else if timing || content {
                let canvas = self.title_canvas();
                let ok = self.clips.get(&after.id).is_some_and(|gc| {
                    let mut ok = !timing || set_times(gc, before, after);
                    // Text and style change in place: no rebuild.
                    if let (true, ClipContent::Title { text, style }) = (content, &after.content) {
                        ok &= apply_title(gc, text, *style, canvas, &self.family).is_ok();
                    }
                    // An overlay's place and keys rewrite its bound points.
                    if let (true, ClipContent::Image { place, keys, .. }) =
                        (content, &after.content)
                    {
                        ok &= overlay::clip_native_size(gc).is_some_and(|native| {
                            overlay::rewrite(gc, canvas, native, place, keys).is_ok()
                        });
                    }
                    ok
                });
                if ok {
                    stats.updated += 1;
                } else {
                    readd.push(after);
                }
            }
        }
        readd
    }

    /// Sync step: a clip whose effects were added, removed, reordered or
    /// changed in a way that needs another element is rebuilt (pushed onto
    /// `readd`). Value and key changes are point rewrites, done with the
    /// mix.
    fn find_effect_rebuilds<'a>(
        &self,
        new: &'a Project,
        d: &ProjectDiff,
        readd: &mut Vec<&'a Clip>,
    ) {
        let added: std::collections::HashSet<ClipId> = d.clips.added.iter().map(|c| c.id).collect();
        for clip in &new.clips {
            if added.contains(&clip.id)
                || readd.iter().any(|c| c.id == clip.id)
                || !self.clips.contains_key(&clip.id)
            {
                continue;
            }
            let want = effects::plan(new, clip).structure();
            let have = self.fx.get(&clip.id).map(|b| b.structure().clone());
            let zoom_changed = zoom::effect_id(new, clip) != self.zooms.get(&clip.id).map(|b| b.id);
            if have.unwrap_or_default() != want || zoom_changed {
                readd.push(clip);
            }
        }
    }

    /// Sync step: the clips to rebuild are removed and added again, last,
    /// when every other clip is in its final place.
    fn readd_clips(
        &mut self,
        new: &Project,
        readd: Vec<&Clip>,
        stats: &mut SyncStats,
    ) -> Result<()> {
        // All of them leave before any comes back: two clips that swap
        // places (a speed change moves a clip over its neighbour's old
        // extent) would otherwise reject each other.
        for c in &readd {
            if let Some(gc) = self.clips.remove(&c.id) {
                // The layer is the clip's current one (not necessarily
                // `c.track`); removing through it is always right.
                if let Some(layer) = gc.layer() {
                    let _ = layer.remove_clip(&gc);
                }
            }
            self.mix.remove(&c.id);
            self.fx.remove(&c.id);
            self.zooms.remove(&c.id);
        }
        for c in readd {
            self.add_clip(new, c)?;
            stats.readded += 1;
        }
        Ok(())
    }

    /// Brings the censors' effect clips up to date with `project`:
    /// adds, removes and rebuilds the ones whose element changed, moves
    /// ranges and rewrites points. Does not commit; true if anything changed.
    fn sync_censors(&mut self, project: &Project) -> Result<bool> {
        let plans = censor::plan(project, self.title_canvas());
        let fail = |msg: String| EngineError::Gst(msg);
        let mut changed = false;
        // Clips that go (removed, or replaced because their element or range
        // changed) leave first and are committed away before the new ones
        // arrive: replacing one in the same commit left the old one playing.
        let stale: Vec<_> = self
            .censors
            .iter()
            .filter(|(id, b)| {
                plans
                    .iter()
                    .find(|p| p.id == **id)
                    .is_none_or(|p| b.is_stale(p))
            })
            .map(|(id, _)| *id)
            .collect();
        if !stale.is_empty() {
            {
                let _ges = crate::ges_lock();
                for id in &stale {
                    if let Some(b) = self.censors.remove(id) {
                        b.remove().map_err(fail)?;
                    }
                }
            }
            self.commit()?;
            changed = true;
        }
        let _ges = crate::ges_lock();
        for p in &plans {
            if let Some(b) = self.censors.get_mut(&p.id) {
                changed |= censor::rewrite(b, p).map_err(fail)?;
            } else if let Some(layer) = self.layers.get(&p.track) {
                let built = censor::attach(layer, p).map_err(fail)?;
                self.censors.insert(p.id, built);
                changed = true;
            }
        }
        Ok(changed)
    }

    fn remove_ges_clip(&self, track: TrackId, gc: &ges::Clip) {
        let layer = gc.layer().or_else(|| self.layers.get(&track).cloned());
        if let Some(layer) = layer {
            let _ = layer.remove_clip(gc);
        }
    }
}

/// Highest value of the GES audio source's `volume` property.
const MAX_VOLUME: f64 = 10.0;

/// What was last applied to an audio clip's `volume`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MixState {
    /// Track gain (mute/solo applied) times clip gain, clamped to 0..=10.
    volume: f64,
    fade_in: Ns,
    fade_out: Ns,
    /// Only meaningful with a fade: the fade points are in source time.
    inpoint: Ns,
    duration: Ns,
}

impl MixState {
    fn of(project: &Project, clip: &Clip) -> MixState {
        let track_gain = effective_track_gain(project, clip.track);
        let mut volume = track_gain * clip.gain;
        if volume > MAX_VOLUME {
            tracing::warn!(clip = %clip.id, volume, "gain above the engine maximum; clamped to {MAX_VOLUME}");
            volume = MAX_VOLUME;
        }
        if clip.speed_audio.muted_at(clip.speed) {
            // Sped-up audio the user did not keep is silent.
            volume = 0.0;
        }
        let fades = clip.fade_in > Ns::ZERO || clip.fade_out > Ns::ZERO;
        MixState {
            volume: volume.max(0.0),
            fade_in: clip.speed.to_source(clip.fade_in),
            fade_out: clip.speed.to_source(clip.fade_out),
            inpoint: if fades { clip.source_in } else { Ns::ZERO },
            duration: if fades { clip.source_len() } else { Ns::ZERO },
        }
    }

    /// A video or overlay clip: `volume` is the fixed full `alpha`; only the
    /// fades vary. Title clips have no in-point, their fade points start at 0.
    fn video(clip: &Clip) -> MixState {
        let fades = clip.fade_in > Ns::ZERO || clip.fade_out > Ns::ZERO;
        // An image overlay's opacity is the level its fades ramp to.
        let volume = match &clip.content {
            ClipContent::Image { place, .. } => place.opacity.clamp(0.0, 1.0),
            _ => 1.0,
        };
        MixState {
            volume,
            fade_in: clip.speed.to_source(clip.fade_in),
            fade_out: clip.speed.to_source(clip.fade_out),
            inpoint: if fades && !clip.is_title() {
                clip.source_in
            } else {
                Ns::ZERO
            },
            duration: if fades { clip.source_len() } else { Ns::ZERO },
        }
    }

    /// What a fresh mix binding holds: a constant 1.0.
    const UNITY: MixState = MixState {
        volume: 1.0,
        fade_in: Ns::ZERO,
        fade_out: Ns::ZERO,
        inpoint: Ns::ZERO,
        duration: Ns::ZERO,
    };

    fn has_fades(&self) -> bool {
        self.fade_in > Ns::ZERO || self.fade_out > Ns::ZERO
    }

    /// The state of a freshly added clip: unity gain, no fades.
    fn is_default(&self) -> bool {
        *self == Self::UNITY
    }
}

/// The clip's track element of one track type (audio `volume`, video
/// `alpha` live there).
///
/// Only the clip's *source*: effects are track elements of the same
/// track type, with a `volume` property of their own, and must not be taken
/// for it.
pub(crate) fn element_of(gc: &ges::Clip, track_type: ges::TrackType) -> Option<ges::TrackElement> {
    gc.children(false)
        .into_iter()
        .filter(|c| c.is::<ges::Source>())
        .filter_map(|c| c.downcast::<ges::TrackElement>().ok())
        .find(|e| e.track_type() == track_type)
}

/// The mix property of a track element: `volume` (audio) or `alpha`
/// (video, overlay and title clips).
fn mix_prop(track_type: ges::TrackType) -> &'static str {
    if track_type == ges::TrackType::AUDIO {
        "volume"
    } else {
        "alpha"
    }
}

/// Binds a linear `InterpolationControlSource` (`direct-absolute`: values
/// are the property itself) to the clip's mix property, holding a constant
/// 1.0 (what [`MixState::UNITY`] describes). Must run before the clip is
/// first committed, while no streaming thread uses its elements.
///
/// The binding stays for the clip's whole life: fades and gain changes only
/// rewrite its control points ([`set_mix_points`]). GStreamer's
/// `gst_object_sync_values` walks an element's binding list without a lock
/// (the lock is commented out upstream as a deadlock risk), so adding or
/// removing a binding while the pipeline streams frees list nodes under the
/// streaming thread, which crashed in `volume_before_transform`. Control
/// points, by contrast, are guarded by the control source's own mutex.
///
/// GES's `auto-clamp-control-sources` is turned off: on every in-point or
/// duration change GES would rewrite the points itself, extrapolating the
/// end ramps past their ends (to negative volumes and alphas for a
/// `direct-absolute` binding, which GES does not clamp). [`set_mix_points`]
/// writes exact points for the new times instead.
fn attach_mix_binding(
    gc: &ges::Clip,
    track_type: ges::TrackType,
) -> std::result::Result<(), String> {
    let prop = mix_prop(track_type);
    let te = element_of(gc, track_type).ok_or_else(|| format!("no {prop} element"))?;
    te.set_auto_clamp_control_sources(false);
    let cs = gst_controller::InterpolationControlSource::new();
    cs.set_mode(gst_controller::InterpolationMode::Linear);
    for (t, v) in fade_points(&MixState::UNITY) {
        let at = clock(t).ok_or("negative fade time")?;
        if !cs.set(at, v) {
            return Err("could not set a mix point".into());
        }
    }
    if !te.set_control_source(&cs, prop, "direct-absolute") {
        return Err(format!("could not bind {prop}"));
    }
    Ok(())
}

/// The control source [`attach_mix_binding`] bound to `prop`.
pub(crate) fn mix_source(
    te: &ges::TrackElement,
    prop: &str,
) -> Option<gst_controller::TimedValueControlSource> {
    te.control_binding(prop)?
        .property::<Option<gst::ControlSource>>("control-source")?
        .downcast()
        .ok()
}

/// The control points of a mix state, in the clip's source time, with
/// values in `0..=want.volume`: one constant point without fades, else
/// linear ramps from 0 at the clip's edges. Fades longer than the clip are
/// cut to it. Where the fade-in and fade-out overlap (a user fade combined
/// with a transition's can), the envelope is the lower of the two ramps:
/// it peaks where they cross, below full.
fn fade_points(want: &MixState) -> Vec<(Ns, f64)> {
    let v = want.volume;
    if !want.has_fades() {
        return vec![(Ns::ZERO, v)];
    }
    let ip = want.inpoint;
    let d = want.duration.max(Ns::ZERO);
    let end = ip + d;
    let fi = want.fade_in.clamp(Ns::ZERO, d);
    let fo = want.fade_out.clamp(Ns::ZERO, d);
    if fi + fo > d {
        // Both are positive here (each is at most `d`). The ramps
        // `v * (t - ip) / fi` and `v * (end - t) / fo` cross at
        // `t - ip = d * fi / (fi + fo)`, at `v * d / (fi + fo)`.
        let sum = i128::from(fi.0) + i128::from(fo.0);
        let x = (i128::from(d.0) * i128::from(fi.0) / sum) as i64;
        let peak = v * d.0 as f64 / sum as f64;
        return dedup_lower(vec![(ip, 0.0), (ip + Ns(x), peak), (end, 0.0)]);
    }
    let mut pts = Vec::with_capacity(4);
    if fi > Ns::ZERO {
        pts.extend([(ip, 0.0), (ip + fi, v)]);
    } else {
        pts.push((ip, v));
    }
    if fo > Ns::ZERO {
        pts.extend([(end - fo, v), (end, 0.0)]);
    } else {
        pts.push((end, v));
    }
    dedup_lower(pts)
}

/// Merges points at the same time (a rounded crossing on an edge, or fades
/// that meet), keeping the lower value.
fn dedup_lower(mut pts: Vec<(Ns, f64)>) -> Vec<(Ns, f64)> {
    pts.dedup_by(|later, kept| {
        let same = later.0 == kept.0;
        if same {
            kept.1 = kept.1.min(later.1);
        }
        same
    });
    pts
}

/// Rewrites the mix binding's control points for `want`. The new points are
/// set before the stale ones are removed, so a streaming thread reading the
/// source in between never finds it empty (`volume` posts an error then)
/// and only sees values within the old and new ranges.
fn set_mix_points(
    te: &ges::TrackElement,
    prop: &str,
    want: &MixState,
) -> std::result::Result<(), String> {
    let cs = mix_source(te, prop).ok_or_else(|| format!("{prop} is not bound"))?;
    write_points(&cs, &fade_points(want))
}

/// Makes `cs` hold exactly `points`: the new points are set before the stale
/// ones are removed (see [`set_mix_points`]).
pub(crate) fn write_points(
    cs: &gst_controller::TimedValueControlSource,
    points: &[(Ns, f64)],
) -> std::result::Result<(), String> {
    let mut keep = Vec::new();
    for (t, v) in points {
        let at = clock(*t).ok_or("negative control point time")?;
        if !cs.set(at, *v) {
            return Err("could not set a control point".into());
        }
        keep.push(at);
    }
    for old in cs.list_control_points().iter() {
        if !keep.contains(&old.timestamp()) {
            cs.unset(old.timestamp());
        }
    }
    Ok(())
}

/// True if any of the clip's mix bindings holds a fade (points that are not
/// all the same value). For tests and diagnostics.
pub fn has_fade(gc: &ges::Clip) -> bool {
    gc.children(false)
        .into_iter()
        .filter(|c| c.is::<ges::Source>())
        .filter_map(|c| c.downcast::<ges::TrackElement>().ok())
        .filter_map(|te| mix_source(&te, mix_prop(te.track_type())))
        .any(|cs| {
            let pts = cs.list_control_points();
            pts.iter().any(|p| p.value() != pts[0].value())
        })
}

impl GesTimeline {
    /// Stacks the outgoing clip of every dissolve above the incoming one
    /// (`zorder`: higher is on top). GES gives a later-added clip a lower
    /// `zorder`, which is the right way round for clips added in order, but
    /// sync and undo can add them in any order, so it is checked on every
    /// pass. Later dissolves go first, so a clip that is incoming in one
    /// dissolve and outgoing in the next ends up between its neighbours.
    /// Returns true if any `zorder` changed.
    fn stack_dissolves(&self) -> Result<bool> {
        let mut order: Vec<&Dissolve> = self.dissolves.iter().collect();
        order.sort_by_key(|d| std::cmp::Reverse(d.cut));
        let mut changed = false;
        for d in order {
            let (Some(l), Some(r)) = (self.clips.get(&d.left), self.clips.get(&d.right)) else {
                continue;
            };
            let z = |gc: &ges::Clip| {
                gc.child_property("zorder")
                    .and_then(|v| v.get::<u32>().ok())
            };
            let (Some(zl), Some(zr)) = (z(l), z(r)) else {
                continue;
            };
            if zl <= zr {
                l.set_child_property("zorder", zr.saturating_add(1))
                    .map_err(|e| EngineError::Clip {
                        clip: d.left,
                        msg: format!("setting zorder: {e}"),
                    })?;
                changed = true;
            }
        }
        Ok(changed)
    }

    /// Brings track mute/solo/gain and clip gain/fades in line with
    /// `project`. Returns true if anything changed. Commits if it changed
    /// which layers are active.
    ///
    /// - A muted video or overlay track has its layer deactivated for the
    ///   video track, so its clips neither show nor are decoded (the render
    ///   drops them from its snapshot; this makes the preview agree, with no
    ///   rebuild). Video solo is ignored by both.
    /// - A track with an effective gain of 0 (muted, or not soloed while
    ///   another audio track is) has its layer deactivated for the audio
    ///   track, so nothing is decoded for it.
    /// - Every audio clip's `volume` is track gain times clip gain.
    /// - Gain and fades are the control points of a linear
    ///   `InterpolationControlSource` bound to `volume` (`alpha` for video)
    ///   when the clip was added (`direct-absolute`: values are the volume
    ///   itself; see `attach_mix_binding`). The binding is per sample inside
    ///   GStreamer's `volume` element, so a fade is sample accurate. Control
    ///   points are in the clip's source time, so they are rewritten
    ///   whenever the in-point or duration changes.
    pub fn apply_mix(&mut self, project: &Project) -> Result<bool> {
        self.apply_effective_mix(&effective(project).project)
    }

    /// [`apply_mix`](Self::apply_mix) on an already effective project (clips
    /// as GES has them, transition fades included).
    fn apply_effective_mix(&mut self, project: &Project) -> Result<bool> {
        let mut changed = false;
        let mut layers_changed = false;
        for t in &project.tracks {
            // Video and overlay tracks: muted means hidden, as in the render
            // (`render::export_project` drops their clips). Solo does not
            // apply to them: it is an audio concept, and the render ignores
            // it for video too.
            let (active, track) = match t.kind {
                TrackKind::Audio => (effective_track_gain(project, t.id) > 0.0, &self.audio_track),
                TrackKind::Video | TrackKind::Overlay => (!t.muted, &self.video_track),
            };
            if self.layer_active.get(&t.id).copied().unwrap_or(true) != active
                && let Some(layer) = self.layers.get(&t.id)
            {
                layer.set_active_for_tracks(active, std::slice::from_ref(track));
                self.layer_active.insert(t.id, active);
                layers_changed = true;
            }
        }
        if layers_changed {
            self.commit()?;
            changed = true;
        }
        for clip in &project.clips {
            if let Some(built) = self.fx.get_mut(&clip.id) {
                let plan = effects::plan(project, clip);
                if plan.structure() == *built.structure()
                    && effects::rewrite(built, &plan)
                        .map_err(|msg| EngineError::Clip { clip: clip.id, msg })?
                {
                    changed = true;
                }
            }
            if self.zooms.contains_key(&clip.id) {
                let native = project
                    .asset(clip.asset)
                    .and_then(|a| a.video.as_ref())
                    .map(|v| (v.width, v.height));
                if let Some(plan) = self.zoom_plan(project, clip, native)
                    && let Some(built) = self.zooms.get_mut(&clip.id)
                    && built.id == plan.id
                    && zoom::rewrite(built, &plan)
                        .map_err(|msg| EngineError::Clip { clip: clip.id, msg })?
                {
                    changed = true;
                }
            }
            let Some(gc) = self.clips.get(&clip.id) else {
                continue;
            };
            let Some(kind) = project.track(clip.track).map(|t| t.kind) else {
                continue;
            };
            let audio = kind == TrackKind::Audio;
            let want = if audio {
                MixState::of(project, clip)
            } else {
                MixState::video(clip)
            };
            let need = match self.mix.get(&clip.id) {
                Some(prev) => *prev != want,
                None => !want.is_default(),
            };
            if !need {
                continue;
            }
            let err = |msg: String| EngineError::Clip { clip: clip.id, msg };
            let track_type = if audio {
                ges::TrackType::AUDIO
            } else {
                ges::TrackType::VIDEO
            };
            let prop = mix_prop(track_type);
            let te = element_of(gc, track_type).ok_or_else(|| err(format!("no {prop} element")))?;
            // Only the points change; the binding is never replaced while
            // the pipeline may be streaming (see `attach_mix_binding`).
            set_mix_points(&te, prop, &want).map_err(err)?;
            // The binding writes the property from the next buffer on; set
            // the full level now too, so the property reads right before
            // playback.
            // On the source element, not the clip: an effect on the clip may
            // have a property of the same name.
            TimelineElementExtManual::set_child_property(&te, prop, want.volume.to_value())
                .map_err(|e| err(format!("setting {prop}: {e}")))?;
            self.mix.insert(clip.id, want);
            changed = true;
        }
        if self.stack_dissolves()? {
            changed = true;
        }
        Ok(changed)
    }
}

/// Changes a GES clip's times in an order that never grows past the final
/// extent first. False if GES rejected any step.
fn set_times(gc: &ges::Clip, old: &Clip, new: &Clip) -> bool {
    let (Some(start), Some(inpoint), Some(duration)) = (
        clock(new.timeline_start),
        clock(new.source_in),
        clock(new.duration),
    ) else {
        return false;
    };
    let mut ok = true;
    if new.duration < old.duration {
        ok &= gc.set_duration(duration);
    }
    if new.source_in != old.source_in {
        ok &= gc.set_inpoint(inpoint);
    }
    if new.timeline_start != old.timeline_start {
        ok &= gc.set_start(start);
    }
    if new.duration > old.duration {
        ok &= gc.set_duration(duration);
    }
    ok
}

/// Builds the GES timeline for `project`. Commits before returning.
///
/// Must run on a thread that uses the global default `MainContext`
/// (see the crate docs).
pub fn build(project: &Project, media: MediaResolver, mode: Mode) -> Result<GesTimeline> {
    let s = &project.settings;
    let size = match mode {
        Mode::Preview => preview_size(s.width, s.height),
        Mode::Render => (s.width, s.height),
    };
    build_sized(project, media, mode, size)
}

/// Like [`build`] with an explicit output size (the render size of an export
/// preset, which may differ from the project size).
pub fn build_sized(
    project: &Project,
    media: MediaResolver,
    mode: Mode,
    size: (u32, u32),
) -> Result<GesTimeline> {
    build_inner(project, media, mode, size, None)
}

/// Builds the render timeline of a short (see [`crate::reframe`]):
/// a 1080x1920 video track, every video clip placed and animated by the
/// crop, and a top layer of caption titles. `project` is the export
/// snapshot, which starts at the short's first frame.
pub fn build_short(
    project: &Project,
    media: MediaResolver,
    reframe: &Reframe,
) -> Result<GesTimeline> {
    let frame = (project.settings.width, project.settings.height);
    let stripped;
    let project = if reframe.short.hide_titles {
        stripped = without_titles(project);
        &stripped
    } else {
        project
    };
    build_inner(
        project,
        media,
        Mode::Render,
        SHORT_SIZE,
        Some((reframe.clone(), frame)),
    )
}

/// `project` without its title clips (and the transitions that touched
/// one): a short with "hide titles" renders the footage only.
fn without_titles(project: &Project) -> Project {
    let mut p = project.clone();
    p.clips.retain(|c| !c.is_title());
    let left: std::collections::HashSet<_> = p.clips.iter().map(|c| c.id).collect();
    p.transitions
        .retain(|t| left.contains(&t.left) && left.contains(&t.right));
    p
}

fn build_inner(
    project: &Project,
    media: MediaResolver,
    mode: Mode,
    (w, h): (u32, u32),
    reframe: Option<(Reframe, (u32, u32))>,
) -> Result<GesTimeline> {
    crate::init()?;
    let timeline = ges::Timeline::new_audio_video();
    timeline.set_auto_transition(false);
    let s = &project.settings;
    if !s.fps.is_valid() {
        return Err(EngineError::Invalid("frame rate".into()));
    }
    let (mut video_track, mut audio_track) = (None, None);
    for track in timeline.tracks() {
        if track.track_type() == ges::TrackType::VIDEO {
            // format=I420 is required: without it the smart mixer fails to
            // negotiate 4:2:2 sources at 1440p and the pipeline stalls
            // silently (decision 0003, bug 2).
            track.set_restriction_caps(
                &gst::Caps::builder("video/x-raw")
                    .field("format", "I420")
                    .field("width", w as i32)
                    .field("height", h as i32)
                    .field(
                        "framerate",
                        gst::Fraction::new(s.fps.num as i32, s.fps.den as i32),
                    )
                    .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                    .build(),
            );
            video_track = Some(track);
        } else if track.track_type() == ges::TrackType::AUDIO {
            track.set_restriction_caps(
                &gst::Caps::builder("audio/x-raw")
                    .field("rate", 48_000i32)
                    .field("channels", 2i32)
                    .build(),
            );
            audio_track = Some(track);
        }
    }
    let (Some(video_track), Some(audio_track)) = (video_track, audio_track) else {
        return Err(EngineError::Gst(
            "timeline lacks audio or video track".into(),
        ));
    };

    let mut layers = HashMap::new();
    // Captions go on the top layer (GES composites layer 0 on top).
    let caption_layer = reframe
        .as_ref()
        .filter(|(r, _)| !r.captions.is_empty())
        .map(|_| timeline.append_layer());
    for kind in [TrackKind::Overlay, TrackKind::Video, TrackKind::Audio] {
        for t in project.tracks.iter().filter(|t| t.kind == kind) {
            layers.insert(t.id, timeline.append_layer());
        }
    }
    let eff = effective(project);
    let mut gt = GesTimeline {
        timeline,
        video_track,
        audio_track,
        layers,
        clips: HashMap::new(),
        dissolves: eff.dissolves.clone(),
        mix: HashMap::new(),
        fx: HashMap::new(),
        zooms: HashMap::new(),
        censors: HashMap::new(),
        layer_active: HashMap::new(),
        family: title_family(project),
        assets: HashMap::new(),
        resolver: media,
        mode,
        reframe,
    };
    for clip in &eff.project.clips {
        gt.add_clip(&eff.project, clip)?;
    }
    if let (Some(layer), Some((r, _))) = (&caption_layer, &gt.reframe) {
        let _ges = crate::ges_lock();
        r.add_captions(layer, &gt.family)
            .map_err(EngineError::Render)?;
    }
    gt.sync_censors(project)?;
    // commit_sync returns false when nothing changed; not an error.
    gt.timeline.commit_sync();
    gt.apply_effective_mix(&eff.project)?;
    tracing::debug!(clips = gt.clips.len(), "built GES timeline");
    Ok(gt)
}

/// Why a sync cannot patch the timeline and it must be rebuilt: the
/// settings, the tracks (added, removed, reordered, kind) or an asset's
/// media changed.
fn rebuild_reason(d: &ProjectDiff) -> Option<&'static str> {
    if d.settings_changed {
        return Some("project settings changed");
    }
    if !d.tracks.added.is_empty() || !d.tracks.removed.is_empty() || d.tracks_reordered {
        return Some("tracks added, removed or moved");
    }
    if d.tracks.changed.iter().any(|c| c.fields.contains(&"kind")) {
        return Some("track kind changed");
    }
    if !d.assets.removed.is_empty()
        || d.assets
            .changed
            .iter()
            .any(|c| c.before.path != c.after.path || c.before.cache_key != c.after.cache_key)
    {
        return Some("asset media changed");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::{GAME, project_with_assets};

    #[test]
    fn the_preview_has_the_projects_shape() {
        assert_eq!(preview_size(1920, 1080), PREVIEW_SIZE);
        assert_eq!(preview_size(2560, 1440), PREVIEW_SIZE);
        assert_eq!(preview_size(1080, 1920), (540, 960));
        assert_eq!(preview_size(1440, 1080), (960, 720));
    }

    /// The project's font, else the app's default, else Inter;
    /// titles are set semibold in it.
    #[test]
    fn titles_use_the_project_font_else_the_default() {
        let mut p = vodsmith_core::testutil::project_with_assets();
        assert_eq!(title_family(&p), TITLE_FONT);
        set_default_font(Some("TikTok Sans".into()));
        assert_eq!(title_family(&p), "TikTok Sans");
        p.settings.font = Some("Bebas Neue".into());
        assert_eq!(title_family(&p), "Bebas Neue");
        set_default_font(None);
        assert!(
            title_font_desc("Bebas Neue", 64, (1920, 1080)).starts_with("Bebas Neue SemiBold ")
        );
    }

    #[test]
    fn proxy_resolver_finds_mp4_and_legacy_mov() {
        let p = project_with_assets();
        let mut asset = p.asset(GAME).unwrap().clone();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(&asset.cache_key);
        std::fs::create_dir_all(&dir).unwrap();
        let r = proxy_resolver(tmp.path().to_path_buf());
        let tail = |a: &vodsmith_core::model::Asset| {
            r(a, MediaStream::Video)
                .unwrap()
                .rsplit('/')
                .next()
                .unwrap()
                .to_string()
        };
        // Nothing yet: the proxy that would be built.
        asset.path = tmp.path().join("missing.mkv");
        assert_eq!(tail(&asset), "video.mp4");
        // Legacy MJPEG only.
        std::fs::write(dir.join("video.mov"), b"x").unwrap();
        assert_eq!(tail(&asset), "video.mov");
        // Both: the new one wins.
        std::fs::write(dir.join("video.mp4"), b"x").unwrap();
        assert_eq!(tail(&asset), "video.mp4");
        // No proxy, online original: the original.
        std::fs::remove_file(dir.join("video.mp4")).unwrap();
        std::fs::remove_file(dir.join("video.mov")).unwrap();
        asset.path = tmp.path().join("orig.mkv");
        std::fs::write(&asset.path, b"x").unwrap();
        assert_eq!(tail(&asset), "orig.mkv");
    }

    #[test]
    fn proxy_resolver_layout() {
        let p = project_with_assets();
        let asset = p.asset(GAME).unwrap();
        let r = proxy_resolver("/tmp/proxies".into());
        assert_eq!(
            r(asset, MediaStream::Video).unwrap(),
            "file:///tmp/proxies/key-game/video.mp4"
        );
        assert_eq!(
            r(asset, MediaStream::Audio(2)).unwrap(),
            "file:///tmp/proxies/key-game/audio_2.wav"
        );
    }

    fn mix(volume: f64, fade_in: i64, fade_out: i64, inpoint: i64, duration: i64) -> MixState {
        MixState {
            volume,
            fade_in: Ns(fade_in),
            fade_out: Ns(fade_out),
            inpoint: Ns(inpoint),
            duration: Ns(duration),
        }
    }

    fn pts(v: &[(i64, f64)]) -> Vec<(Ns, f64)> {
        v.iter().map(|&(t, x)| (Ns(t), x)).collect()
    }

    #[test]
    fn fade_points_plain() {
        assert_eq!(fade_points(&MixState::UNITY), pts(&[(0, 1.0)]));
        assert_eq!(fade_points(&mix(0.5, 0, 0, 0, 0)), pts(&[(0, 0.5)]));
        assert_eq!(
            fade_points(&mix(0.8, 10, 20, 100, 100)),
            pts(&[(100, 0.0), (110, 0.8), (180, 0.8), (200, 0.0)])
        );
        assert_eq!(
            fade_points(&mix(1.0, 0, 20, 100, 100)),
            pts(&[(100, 1.0), (180, 1.0), (200, 0.0)])
        );
        assert_eq!(
            fade_points(&mix(1.0, 20, 0, 100, 100)),
            pts(&[(100, 0.0), (120, 1.0), (200, 1.0)])
        );
        // Fades that meet exactly: one shared full point.
        assert_eq!(
            fade_points(&mix(1.0, 40, 60, 100, 100)),
            pts(&[(100, 0.0), (140, 1.0), (200, 0.0)])
        );
    }

    /// A user fade combined with a transition's ("the longer one wins") can
    /// make the fades overlap or outlast the clip. The points must stay in
    /// `0..=volume` and in time order inside the clip: a negative value is
    /// what `volume` warned about, and an out-of-order point broke the
    /// envelope.
    #[test]
    fn fade_points_overlapping_fades_stay_in_range() {
        // 60 + 60 over 100: the ramps cross at 50, at 1.0 * 100 / 120.
        let p = fade_points(&mix(1.0, 60, 60, 100, 100));
        assert_eq!(p.len(), 3);
        assert_eq!(p[0], (Ns(100), 0.0));
        assert_eq!(p[1].0, Ns(150));
        assert!((p[1].1 - 100.0 / 120.0).abs() < 1e-12);
        assert_eq!(p[2], (Ns(200), 0.0));
        // Asymmetric: crossing at d * fi / (fi + fo) = 100 * 90 / 120 = 75.
        let p = fade_points(&mix(2.0, 90, 30, 0, 100));
        assert_eq!(p[1].0, Ns(75));
        assert!((p[1].1 - 2.0 * 100.0 / 120.0).abs() < 1e-12);
        // A fade-out longer than the clip is cut to it.
        assert_eq!(
            fade_points(&mix(1.0, 0, 500, 100, 100)),
            pts(&[(100, 1.0), (200, 0.0)])
        );
        for m in [
            mix(1.0, 60, 60, 100, 100),
            mix(0.3, 150, 10, 0, 100),
            mix(1.0, 7, 500, 3, 11),
            mix(10.0, 1, 1, 0, 1),
            mix(1.0, 5, 5, 50, 0),
        ] {
            let p = fade_points(&m);
            let end = m.inpoint + m.duration;
            for w in p.windows(2) {
                assert!(w[0].0 < w[1].0, "{m:?}: points out of order {p:?}");
            }
            for &(t, v) in &p {
                assert!(t >= m.inpoint && t <= end, "{m:?}: {t:?} outside the clip");
                assert!(
                    (0.0..=m.volume).contains(&v),
                    "{m:?}: value {v} out of range"
                );
            }
        }
    }

    #[test]
    fn hiding_titles_drops_title_clips_only() {
        let mut p = project_with_assets();
        let n = p.clips.len();
        p.clips.push(vodsmith_core::testutil::clip(
            10,
            vodsmith_core::testutil::V1,
            Ns(0),
            Ns(1_000_000_000),
        ));
        let mut title = p.clips[n].clone();
        title.id = vodsmith_core::model::ClipId(11);
        title.content = vodsmith_core::model::ClipContent::Title {
            text: "T".into(),
            style: vodsmith_core::model::TitleStyle {
                preset: vodsmith_core::model::TitlePreset::Center,
                size: 80,
                place: None,
            },
        };
        p.clips.push(title);
        let q = without_titles(&p);
        assert_eq!(q.clips.len(), n + 1);
        assert!(q.clips.iter().all(|c| !c.is_title()));
    }

    #[test]
    fn clock_rejects_negative() {
        assert!(clock(Ns(-1)).is_none());
        assert_eq!(clock(Ns(5)).unwrap().nseconds(), 5);
    }
}
