//! The censor effect in the GES timeline.
//!
//! # Why an effect clip
//! A `GESEffect` added to a video *clip* sits between the clip's source and
//! the compositor, and from then on GES ignores that clip's compositor pad
//! settings: `width`/`height`/`posx`/`posy` (the Shorts crop) and `alpha`
//! (video fades) stopped working (measured: an `identity` effect already
//! leaves a Short's picture in the corner at its natural size). A
//! `GESEffectClip` does not have that problem (measured: the same effect
//! flips the source and the positioning stays), so each censor is one effect
//! clip on the layer of its track, exactly over its range:
//! - the range is the clip's start and duration, so outside it nothing runs;
//! - it is a track effect that stays put across cuts, and it acts on the
//!   source frame, before the clip's placement (the Short's crop, a zoom, the
//!   fades) is applied: the box is in the source frame, so a zoom
//!   magnifies it with the picture;
//! - an effect clip works on the one source right below it. A censor on an
//!   overlay track would be run over the image below it, so it sits on the
//!   topmost video track's layer instead (`host_track`): it covers the video
//!   and leaves the overlays alone.
//!
//! # What the bin loses, and `carry`
//! GES places a source with a meta stamped on its frames, and a frame the bin
//! rebuilds has none: its compositor pad then had the default `zorder` and
//! geometry, which hid every layer above the censor and the zoom, crop and
//! fades of the clip under it (the cause is in `carry`). The bin
//! passes the meta of its input frames on to its output frames instead, so
//! the mixer places the bin's output exactly as it would the source.
//!
//! # The bin
//! An effect bin has one video stream in and one out, and GES only binds
//! properties of *elements* (not of compositor pads). So the box is drawn into
//! the alpha channel of a copy of the frame, with an element whose
//! properties are fractions of the frame:
//!
//! ```text
//!                 +-> queue ----------------------------------------------+
//! scale -> tee ---+                                                        +-> compositor
//!                 +-> queue -> AYUV -> style -> RGBA -> alphaspot ---------+
//! ```
//!
//! - The bin starts by scaling to a working size: the project's, capped at
//!   1080 lines (the source may be a 640x360 proxy in the preview and the
//!   2560x1440 original in a render, and blur strength is in pixels). The
//!   compositor pad scales the result to the canvas afterwards (from the
//!   carried meta), as for a source.
//! - The first branch is the untouched picture, the compositor's background.
//! - The second hides the whole frame (blur: `gaussianblur` passes; pixelate:
//!   `frei0r-filter-pixeliz0r`, blocks a fraction of the frame; solid:
//!   `frei0r-filter-tint0r`, every pixel one colour) and
//!   `frei0r-filter-alphaspot` writes a rectangle into its alpha channel:
//!   opaque inside, transparent outside. Its position and half-size are
//!   fractions of the frame, which is how the model stores a box, so the
//!   keys drive them directly, in the persistent-binding pattern of
//!   `effects` (attached once, only points rewritten).
//! - `alphaspot`'s `max` is the opacity: 1, or 0 for a disabled censor, so
//!   a toggle is a point rewrite. A new style or project size rebuilds the
//!   clip.
//!
//! `pixelate` (the GStreamer element) is not installed, hence frei0r.

mod carry;

use ges::prelude::*;
use gst_controller::prelude::*;
use vodsmith_core::censor::{CensorParams, CensorStyle, RECT_PARAMS};
use vodsmith_core::effect::{Effect, EffectKind, EffectOwner, Key, eval_keys, window_keys};
use vodsmith_core::model::{EffectId, Project, TrackId, TrackKind};
use vodsmith_core::time::Ns;

use crate::effects::Binding;
use crate::timeline::{clock, write_points};

/// One gaussian pass takes a sigma of at most this.
const MAX_SIGMA: f64 = 20.0;
/// At most this many passes (the cost grows with them).
const MAX_PASSES: usize = 4;
/// The size the bin works and outputs at. GES scales a clip's source to the
/// track's canvas only when no effect is in the way (measured), so when the
/// canvas has the project's aspect (preview and render) the bin does it:
/// the canvas size. A Short's canvas is 9:16 and its clips are placed by
/// explicit `width`/`height`/`posx`, which want the source's aspect: the
/// project's size, capped at 1080 lines (the cost of the bin grows with it).
pub(crate) fn work_size(canvas: (u32, u32), project: (u32, u32)) -> (u32, u32) {
    let aspect = |s: (u32, u32)| f64::from(s.0.max(1)) / f64::from(s.1.max(1));
    if (aspect(canvas) / aspect(project) - 1.0).abs() < 0.01 {
        return (canvas.0.max(2), canvas.1.max(2));
    }
    let (w, h) = (project.0.max(2), project.1.max(2));
    if h <= 1080 {
        return (w, h);
    }
    let w = (u64::from(w) * 1080 / u64::from(h)) as u32;
    (w.max(2) & !1, 1080)
}

/// Whether frei0r's `tint0r` takes the bytes of a BGRA frame for RGBA, so
/// that asking it for red gives blue. frei0r 3.7 did; 3.9 reads
/// them as BGRA. Measured once, by tinting one small frame red; when that
/// cannot run, the older behaviour is assumed.
fn tint0r_swaps_red_and_blue() -> bool {
    static SWAPS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SWAPS.get_or_init(|| {
        let swaps = measure_tint0r();
        if swaps.is_none() {
            tracing::warn!("could not measure frei0r tint0r's channel order; assuming RGBA");
        }
        swaps.unwrap_or(true)
    })
}

/// Tints a 4x4 BGRA frame pure red through `tint0r` and reads which byte
/// came out full: the red one (`Some(false)`) or the blue one (`Some(true)`).
fn measure_tint0r() -> Option<bool> {
    // GES first: initialising it while another pipeline runs can hang.
    ges::init().ok()?;
    let pipeline = gst::parse::launch(
        "videotestsrc num-buffers=1 ! \
         capsfilter caps=video/x-raw,format=BGRA,width=4,height=4 ! \
         frei0r-filter-tint0r tint-amount=1 \
         map-black-to-r=1 map-black-to-g=0 map-black-to-b=0 \
         map-white-to-r=1 map-white-to-g=0 map-white-to-b=0 ! \
         appsink name=sink sync=false",
    )
    .ok()?
    .downcast::<gst::Pipeline>()
    .ok()?;
    let sink = pipeline
        .by_name("sink")?
        .downcast::<gst_app::AppSink>()
        .ok()?;
    pipeline.set_state(gst::State::Playing).ok()?;
    let sample = sink.try_pull_sample(gst::ClockTime::from_seconds(5));
    let _ = pipeline.set_state(gst::State::Null);
    let buffer = sample?.buffer_owned()?;
    let map = buffer.map_readable().ok()?;
    // BGRA: byte 0 is blue, byte 2 is red.
    match (map.first()?, map.get(2)?) {
        (b, r) if *r > 200 && *b < 50 => Some(false),
        (b, r) if *b > 200 && *r < 50 => Some(true),
        _ => None,
    }
}

/// The bin description for `c`: works at `work` (see [`work_size`]) on a
/// project of `size`.
pub(crate) fn bin(c: &CensorParams, size: (u32, u32), work: (u32, u32)) -> String {
    let scale = f64::from(work.0) / f64::from(size.0.max(1));
    let head = format!(
        "videoscale add-borders=true ! \
         capsfilter caps=video/x-raw,width={},height={},pixel-aspect-ratio=1/1 ! \
         tee name=t ! queue ! comp.sink_0 \
         t. ! queue ! videoconvert ! capsfilter caps=video/x-raw,format=AYUV",
        work.0, work.1
    );
    let style = match c.style {
        CensorStyle::Blur { strength } => {
            let total = f64::from(strength) * scale;
            let passes = ((total / MAX_SIGMA).ceil() as usize).clamp(1, MAX_PASSES);
            let sigma = (total / passes as f64).min(MAX_SIGMA);
            vec![format!("gaussianblur sigma={sigma:.3}"); passes].join(" ! ")
        }
        CensorStyle::Pixelate { size: px } => {
            let bw = f64::from(px) / f64::from(size.0.max(1));
            let bh = f64::from(px) / f64::from(size.1.max(1));
            format!("frei0r-filter-pixeliz0r block-width={bw:.6} block-height={bh:.6}")
        }
        CensorStyle::Solid { colour: [r, g, b] } => {
            let f = |v: u8| f64::from(v) / 255.0;
            // tint0r's red and blue are the BGRA caps' blue and red in
            // frei0r 3.7 and match them in 3.9: ask it which.
            let (r, b) = if tint0r_swaps_red_and_blue() {
                (b, r)
            } else {
                (r, b)
            };
            format!(
                "videoconvert ! capsfilter caps=video/x-raw,format=BGRA ! \
                 frei0r-filter-tint0r tint-amount=1 \
                 map-black-to-r={r} map-black-to-g={g} map-black-to-b={b} \
                 map-white-to-r={r} map-white-to-g={g} map-white-to-b={b}",
                r = f(r),
                g = f(g),
                b = f(b),
            )
        }
    };
    format!(
        "{head} ! {style} ! videoconvert ! capsfilter caps=video/x-raw,format=RGBA ! \
         frei0r-filter-alphaspot shape=0 transition-width=0 min=0 operation=0 ! \
         comp.sink_1 compositor name=comp ! \
         capsfilter caps=video/x-raw,width={},height={} ! videoconvert",
        work.0, work.1
    )
}

/// A box `x y w h` (fractions, may reach past the frame) as `alphaspot`
/// wants it: `(centre x, centre y, half width, half height)`, clipped to the
/// frame.
fn spot(x: f64, y: f64, w: f64, h: f64) -> (f64, f64, f64, f64) {
    let axis = |pos: f64, len: f64| {
        let (a, b) = (pos.clamp(0.0, 1.0), (pos + len).clamp(0.0, 1.0));
        ((a + b) / 2.0, (b - a) / 2.0)
    };
    let ((cx, hw), (cy, hh)) = (axis(x, w), axis(y, h));
    (cx, cy, hw, hh)
}

/// The bindings of the censor `e` (params `c`): points relative to the start
/// of its range, which is where the effect clip starts.
fn bindings(e: &Effect, c: &CensorParams) -> Vec<Binding> {
    let len = c.end - c.start;
    let curves: Vec<Option<Vec<Key>>> = RECT_PARAMS
        .iter()
        .map(|p| {
            e.keys_of(*p)
                .map(|k| window_keys(k, c.start, Ns::ZERO, len))
        })
        .collect();
    let mut times: Vec<Ns> = vec![Ns::ZERO];
    for k in curves.iter().flatten() {
        times.extend(k.iter().map(|k| k.at));
    }
    times.sort();
    times.dedup();
    let value = |i: usize, t: Ns| match &curves[i] {
        Some(k) => eval_keys(k, t).unwrap_or(0.0),
        None => c.rect_value(RECT_PARAMS[i]).unwrap_or(0.0),
    };
    let spots: Vec<(Ns, (f64, f64, f64, f64))> = times
        .iter()
        .map(|t| {
            (
                *t,
                spot(value(0, *t), value(1, *t), value(2, *t), value(3, *t)),
            )
        })
        .collect();
    let series = |f: &dyn Fn((f64, f64, f64, f64)) -> f64| -> Vec<(Ns, f64)> {
        spots.iter().map(|(t, b)| (*t, f(*b))).collect()
    };
    let opacity = if e.enabled { 1.0 } else { 0.0 };
    vec![
        Binding {
            prop: "position-x",
            points: series(&|b| b.0),
        },
        Binding {
            prop: "position-y",
            points: series(&|b| b.1),
        },
        Binding {
            prop: "size-x",
            points: series(&|b| b.2),
        },
        Binding {
            prop: "size-y",
            points: series(&|b| b.3),
        },
        Binding {
            prop: "max",
            points: vec![(Ns::ZERO, opacity)],
        },
    ]
}

/// One censor as the timeline must hold it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Planned {
    pub id: EffectId,
    pub track: TrackId,
    pub start: Ns,
    pub end: Ns,
    pub bin: String,
    pub bindings: Vec<Binding>,
}

/// The track whose layer holds the effect clip of a censor on `track`. An
/// effect clip works on the source right below it, so a censor on an overlay
/// track (above the video, with images on the tracks below it) sits on the
/// topmost video track instead: it covers the video, and no overlay is run
/// through its bin (measured: an image consumed by it was stretched over the
/// frame, drawn with the bin's black bars).
fn host_track(project: &Project, track: TrackId) -> TrackId {
    match project.track(track) {
        Some(t) if t.kind == TrackKind::Overlay => project
            .tracks
            .iter()
            .find(|t| t.kind == TrackKind::Video)
            .map_or(track, |t| t.id),
        _ => track,
    }
}

/// Every censor of `project` that has a video layer to sit on, planned.
pub(crate) fn plan(project: &Project, canvas: (u32, u32)) -> Vec<Planned> {
    let size = (project.settings.width, project.settings.height);
    let work = work_size(canvas, size);
    project
        .effects
        .iter()
        .filter_map(|e| {
            let (EffectOwner::Track(track), vodsmith_core::effect::EffectParams::Censor(c)) =
                (e.owner, &e.params)
            else {
                return None;
            };
            debug_assert_eq!(e.kind(), EffectKind::Censor);
            let t = project.track(track)?;
            if t.kind == TrackKind::Audio || c.end <= c.start {
                return None;
            }
            Some(Planned {
                id: e.id,
                track: host_track(project, track),
                bin: bin(c, size, work),
                bindings: bindings(e, c),
                start: c.start,
                end: c.end,
            })
        })
        .collect()
}

/// The GES side of one censor.
pub(crate) struct Built {
    clip: ges::Clip,
    effect: ges::Effect,
    track: TrackId,
    bin: String,
    range: (Ns, Ns),
    written: Vec<Vec<(Ns, f64)>>,
}

impl Built {
    /// True if `p` needs another effect clip: a new style or size, another
    /// track, or another range (moving a live effect clip was measured not
    /// to take effect, so a changed range replaces the clip).
    pub fn is_stale(&self, p: &Planned) -> bool {
        self.bin != p.bin || self.track != p.track || self.range != (p.start, p.end)
    }

    pub fn remove(&self) -> Result<(), String> {
        let layer = self.clip.layer().ok_or("a censor clip has no layer")?;
        layer
            .remove_clip(&self.clip)
            .map_err(|e| format!("removing a censor: {e}"))
    }
}

/// Adds the effect clip of `p` to `layer` and binds its parameters, once.
/// Must run before the timeline is committed and with the GES lock held.
pub(crate) fn attach(layer: &ges::Layer, p: &Planned) -> Result<Built, String> {
    let ec = ges::EffectClip::new(Some(&p.bin), None)
        .ok_or_else(|| format!("censor {} ({}): no effect clip", p.id, p.bin))?;
    let (start, end) = (
        clock(p.start).ok_or("negative censor time")?,
        clock(p.end).ok_or("negative censor time")?,
    );
    ec.set_start(start);
    ec.set_duration(end - start);
    layer
        .add_clip(&ec)
        .map_err(|e| format!("adding censor {}: {e}", p.id))?;
    let effect = ec
        .children(false)
        .into_iter()
        .find_map(|c| c.downcast::<ges::Effect>().ok())
        .ok_or_else(|| format!("censor {} has no effect element", p.id))?;
    effect.set_auto_clamp_control_sources(false);
    carry::install(&effect).map_err(|e| format!("censor {}: {e}", p.id))?;
    for b in &p.bindings {
        let cs = gst_controller::InterpolationControlSource::new();
        cs.set_mode(gst_controller::InterpolationMode::Linear);
        for (t, v) in &b.points {
            let at = clock(*t).ok_or("negative censor time")?;
            if !cs.set(at, *v) {
                return Err(format!("could not set a point of censor {}", p.id));
            }
        }
        if !effect.set_control_source(&cs, b.prop, "direct-absolute") {
            return Err(format!("could not bind {} of censor {}", b.prop, p.id));
        }
    }
    Ok(Built {
        clip: ec.upcast(),
        effect,
        track: p.track,
        bin: p.bin.clone(),
        range: (p.start, p.end),
        written: p.bindings.iter().map(|b| b.points.clone()).collect(),
    })
}

/// Rewrites the points that changed; true if anything did. The bin, track
/// and range must be the same (see [`Built::is_stale`]).
pub(crate) fn rewrite(built: &mut Built, p: &Planned) -> Result<bool, String> {
    let mut changed = false;
    for (j, b) in p.bindings.iter().enumerate() {
        if built.written[j] == b.points {
            continue;
        }
        let cs = built
            .effect
            .control_binding(b.prop)
            .ok_or_else(|| format!("{} of censor {} is not bound", b.prop, p.id))?
            .property::<Option<gst::ControlSource>>("control-source")
            .and_then(|c| c.downcast::<gst_controller::TimedValueControlSource>().ok())
            .ok_or_else(|| format!("{} of censor {} has no control source", b.prop, p.id))?;
        write_points(&cs, &b.points)?;
        built.written[j] = b.points.clone();
        changed = true;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::effect::{EffectOwner, EffectParam, EffectParams};
    use vodsmith_core::testutil::*;

    const SIZE: (u32, u32) = (640, 360);

    fn project(c: CensorParams) -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(20))]);
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Track(V1),
                params: EffectParams::Censor(c),
                index: None,
            },
        );
        p
    }

    fn prop<'a>(b: &'a [Binding], name: &str) -> &'a [(Ns, f64)] {
        &b.iter().find(|b| b.prop == name).unwrap().points
    }

    fn params(p: &Project) -> CensorParams {
        match p.effects[0].params {
            EffectParams::Censor(c) => c,
            _ => panic!(),
        }
    }

    fn key(at: i64, value: f64) -> Key {
        Key {
            at: secs(at),
            value,
        }
    }

    #[test]
    fn a_censor_is_one_planned_effect_clip_over_its_range() {
        let p = project(CensorParams {
            start: secs(2),
            end: secs(6),
            x: 0.25,
            y: 0.5,
            w: 0.5,
            h: 0.25,
            ..CensorParams::DEFAULT
        });
        let plans = plan(&p, SIZE);
        assert_eq!(plans.len(), 1);
        let pl = &plans[0];
        assert_eq!((pl.track, pl.start, pl.end), (V1, secs(2), secs(6)));
        let b = &pl.bindings;
        assert_eq!(prop(b, "position-x"), &[(Ns::ZERO, 0.5)]);
        assert_eq!(prop(b, "position-y"), &[(Ns::ZERO, 0.625)]);
        assert_eq!(prop(b, "size-x"), &[(Ns::ZERO, 0.25)]);
        assert_eq!(prop(b, "size-y"), &[(Ns::ZERO, 0.125)]);
        assert_eq!(prop(b, "max"), &[(Ns::ZERO, 1.0)]);
        // Nothing for an audio track.
        let mut q = p.clone();
        q.effects[0].owner = EffectOwner::Track(A1);
        assert!(plan(&q, SIZE).is_empty());
    }

    #[test]
    fn keys_become_points_relative_to_the_range_start() {
        let mut p = project(CensorParams {
            start: secs(1),
            end: secs(9),
            ..CensorParams::DEFAULT
        });
        let id = p.effects[0].id;
        for (param, vals) in [
            (EffectParam::CensorX, [0.0, 0.5]),
            (EffectParam::CensorY, [0.1, 0.1]),
        ] {
            run(
                &mut p,
                EditCommand::SetEffectKeys {
                    id,
                    param,
                    keys: vec![key(2, vals[0]), key(4, vals[1])],
                },
            );
        }
        let b = bindings(&p.effects[0], &params(&p));
        let cx = prop(&b, "position-x");
        // Keys at 2 s and 4 s are 1 s and 3 s into a range that starts at
        // 1 s. Held before the first key; the width (0.2) is static, so the
        // centre is x + 0.1.
        assert_eq!(cx[0], (Ns::ZERO, 0.1));
        assert!(cx.contains(&(secs(1), 0.1)));
        assert!(
            cx.iter()
                .any(|(t, v)| *t == secs(3) && (v - 0.6).abs() < 1e-9)
        );
        assert!(
            prop(&b, "size-x")
                .iter()
                .all(|(_, v)| (v - 0.1).abs() < 1e-9)
        );
        let t: Vec<Ns> = cx.iter().map(|p| p.0).collect();
        for pr in ["position-y", "size-x", "size-y"] {
            assert_eq!(prop(&b, pr).iter().map(|p| p.0).collect::<Vec<_>>(), t);
        }
    }

    #[test]
    fn a_box_past_the_frame_is_clipped_to_it() {
        let (cx, cy, hw, hh) = spot(0.9, 0.0, 0.3, 1.0);
        assert!((cx - 0.95).abs() < 1e-9 && (hw - 0.05).abs() < 1e-9);
        assert_eq!((cy, hh), (0.5, 0.5));
        assert_eq!(spot(0.0, 0.0, 1.0, 1.0), (0.5, 0.5, 0.5, 0.5));
    }

    #[test]
    fn disabled_is_opacity_zero_with_the_same_bin() {
        let mut p = project(CensorParams::DEFAULT);
        let on = plan(&p, SIZE).remove(0);
        let id = p.effects[0].id;
        run(
            &mut p,
            EditCommand::EditEffect {
                id,
                enabled: Some(false),
                params: None,
            },
        );
        let off = plan(&p, SIZE).remove(0);
        assert_eq!(prop(&off.bindings, "max"), &[(Ns::ZERO, 0.0)]);
        assert_eq!(off.bin, on.bin);
    }

    #[test]
    fn every_style_has_a_bin_and_blur_scales_with_the_work_size() {
        for style in [
            CensorStyle::Blur { strength: 5 },
            CensorStyle::Pixelate { size: 16 },
            CensorStyle::Solid {
                colour: [255, 0, 0],
            },
        ] {
            let b = bin(
                &CensorParams {
                    style,
                    ..CensorParams::DEFAULT
                },
                SIZE,
                SIZE,
            );
            assert!(b.contains("frei0r-filter-alphaspot"), "{b}");
        }
        let blur = |strength, work: (u32, u32)| {
            bin(
                &CensorParams {
                    style: CensorStyle::Blur { strength },
                    ..CensorParams::DEFAULT
                },
                SIZE,
                work,
            )
        };
        assert_eq!(blur(15, SIZE).matches("gaussianblur").count(), 1);
        assert_eq!(blur(60, SIZE).matches("gaussianblur").count(), 3);
        assert!(blur(10, (960, 540)).contains("sigma=15.000"));
        assert!(blur(60, (2560, 1440)).matches("gaussianblur").count() <= MAX_PASSES);
        assert!(blur(10, (960, 540)).contains("width=960,height=540"));
    }

    #[test]
    fn the_work_size_follows_the_canvas_only_at_the_projects_aspect() {
        assert_eq!(work_size((960, 540), SIZE), (960, 540));
        assert_eq!(work_size((1920, 1080), (2560, 1440)), (1920, 1080));
        // A Short's 9:16 canvas: the project's size, capped at 1080 lines.
        assert_eq!(work_size((1080, 1920), SIZE), SIZE);
        assert_eq!(work_size((1080, 1920), (2560, 1440)), (1920, 1080));
    }
}
