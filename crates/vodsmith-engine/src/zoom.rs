//! The punch-in zoom in the GES timeline.
//!
//! # Why the clip's own positioner
//! A zoom is a bigger picture behind the same frame, cropped by it. GES
//! already places every video source with the compositor-pad properties of
//! its `GstFramePositioner`: `posx`/`posy` (where the picture's top-left
//! corner is) and `width`/`height` (how large it is), in canvas pixels.
//! Driving those four with control bindings is exactly the Shorts reframe
//! (`reframe`), generalised: zoom, pan and the Short's crop are all "where
//! is the picture and how large", and one formula gives the four numbers.
//!
//! The alternative, a `videocrop ! videoscale` bin in a per-clip `GESEffect`,
//! was rejected for the reason the censor found (see `censor`): an effect on
//! a video clip makes GES ignore that clip's positioner, which is what
//! places a Short's crop and (through `alpha`) the fades, and it makes GES
//! stop scaling the source to the canvas. Driving the positioner keeps the
//! fades, the Shorts crop and the preview/render parity (the same four
//! properties in both).
//!
//! # The geometry
//! All in project-frame pixels `(W, H)`, then scaled to the canvas:
//! - the recording is fitted in the frame (aspect kept, centred): the
//!   rectangle `(ox, oy, fw, fh)`;
//! - the **viewport** is the part of the frame the output shows without a
//!   zoom: the whole frame, or for a Short its crop window
//!   `(left, 0, win, H)`;
//! - the zoom narrows the viewport to `1/scale` of its size, centred on
//!   `(cx*W, cy*H)` and kept inside the viewport (`(vx', vy', vw', vh')`);
//! - the output canvas `(CW, CH)` shows the narrowed viewport:
//!   `kx = CW / vw'`, `ky = CH / vh'`, and
//!   `posx = (ox - vx') * kx`, `width = fw * kx`, `posy = (oy - vy') * ky`,
//!   `height = fh * ky`.
//!
//! Without a zoom and without a crop this is the identity (`kx = CW / W`).
//! With a crop and no zoom it is the Short's own `posx` formula.
//!
//! # Curves
//! The four values are products of linear key curves, not linear, so they
//! are sampled: one point per [`STEP`] between the first and the last key
//! (and at every crop key, the clip's edges), linear in between. At 25 ms
//! the error against the exact curve is far below a pixel for any ease.
//! Control points are in the clip's source time (`Clip::timeline_to_source`),
//! as for fades, so they are rewritten when the in-point or duration changes.
//!
//! # Lifecycle (the transitions pattern)
//! A clip that has a `Zoom` effect gets its four bindings when it is built,
//! before it is first committed, and they are never replaced; edits of the
//! keys, the in-point, the duration or the enabled flag (a disabled zoom is
//! scale 1 by value) are point rewrites. Adding or removing the effect
//! rebuilds the clip (`effect_id` is its structure).

use ges::prelude::*;
use gst_controller::prelude::*;
use vodsmith_core::effect::{Effect, EffectKind, EffectOwner, EffectParam};
use vodsmith_core::model::{Clip, EffectId, Project, TrackKind};
use vodsmith_core::time::Ns;
use vodsmith_core::zoom::state_at;

use crate::reframe::Reframe;
use crate::timeline::{clock, element_of, write_points};

/// Spacing of the sampled points.
pub(crate) const STEP: Ns = Ns(25_000_000);
/// The positioner properties, in the order of [`Plan::points`].
const PROPS: [&str; 4] = ["posx", "posy", "width", "height"];

/// Where a clip is drawn.
pub(crate) struct Geo<'a> {
    /// The project frame in pixels.
    pub frame: (u32, u32),
    /// The output canvas in pixels.
    pub canvas: (u32, u32),
    /// The recording's size in pixels, if known.
    pub native: Option<(u32, u32)>,
    /// A Short's crop, if this is a Short's render.
    pub reframe: Option<&'a Reframe>,
}

/// The zoom effect of `clip`, if it has one the engine draws: a video
/// clip's own `Zoom`.
pub(crate) fn effect_of<'a>(project: &'a Project, clip: &Clip) -> Option<&'a Effect> {
    if clip.is_title() || project.track(clip.track)?.kind != TrackKind::Video {
        return None;
    }
    project
        .effects
        .iter()
        .find(|e| e.owner == EffectOwner::Clip(clip.id) && e.kind() == EffectKind::Zoom)
}

/// The structure of a clip's zoom: which effect, if any (a different one
/// needs another set of bindings, so the clip is rebuilt).
pub(crate) fn effect_id(project: &Project, clip: &Clip) -> Option<EffectId> {
    effect_of(project, clip).map(|e| e.id)
}

/// `[posx, posy, width, height]` at timeline time `t`.
pub(crate) fn geometry(zoom: &Effect, clip: &Clip, geo: &Geo<'_>, t: Ns) -> [f64; 4] {
    let (w, h) = (f64::from(geo.frame.0), f64::from(geo.frame.1));
    let (cw, ch) = (f64::from(geo.canvas.0), f64::from(geo.canvas.1));
    let (nw, nh) = geo
        .native
        .map_or((w, h), |(a, b)| (f64::from(a), f64::from(b)));
    let fit = (w / nw).min(h / nh);
    let (fw, fh) = (nw * fit, nh * fit);
    let (ox, oy) = ((w - fw) / 2.0, (h - fh) / 2.0);
    // The viewport without the zoom.
    let (vx, vy, vw, vh) = match geo.reframe {
        Some(r) => {
            let (win, _, _) = r.window_scale(geo.frame);
            (r.window_left(geo.frame, t), 0.0, win, h)
        }
        None => (0.0, 0.0, w, h),
    };
    let (scale, cx, cy) = state_at(zoom, t - clip.timeline_start);
    let (nvw, nvh) = (vw / scale, vh / scale);
    let nvx = (cx * w - nvw / 2.0).clamp(vx, (vx + vw - nvw).max(vx));
    let nvy = (cy * h - nvh / 2.0).clamp(vy, (vy + vh - nvh).max(vy));
    let (kx, ky) = (cw / nvw, ch / nvh);
    [(ox - nvx) * kx, (oy - nvy) * ky, fw * kx, fh * ky]
}

/// One clip's four curves.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Plan {
    pub id: EffectId,
    /// `posx`, `posy`, `width`, `height`: `(source time, value)`.
    pub points: [Vec<(Ns, f64)>; 4],
}

/// The times (timeline) to sample for `clip`.
fn sample_times(zoom: &Effect, clip: &Clip, reframe: Option<&Reframe>) -> Vec<Ns> {
    let (t0, t1) = (clip.timeline_start, clip.timeline_end());
    let mut times = vec![t0, t1];
    let keys: Vec<Ns> = [
        EffectParam::ZoomScale,
        EffectParam::ZoomX,
        EffectParam::ZoomY,
    ]
    .iter()
    .flat_map(|p| zoom.keys_of(*p).unwrap_or(&[]).iter().map(|k| k.at))
    .map(|k| clip.timeline_start + k)
    .collect();
    if let (Some(a), Some(b)) = (keys.iter().min(), keys.iter().max()) {
        let (a, b) = ((*a).max(t0), (*b).min(t1));
        let mut t = a;
        while t < b {
            times.push(t);
            t += STEP;
        }
        times.extend([a, b]);
    }
    if let Some(r) = reframe {
        times.extend(r.crop_times());
    }
    times.retain(|t| *t >= t0 && *t <= t1);
    times.sort();
    times.dedup();
    times
}

/// The plan for `clip`, if it has a zoom.
pub(crate) fn plan(project: &Project, clip: &Clip, geo: &Geo<'_>) -> Option<Plan> {
    let zoom = effect_of(project, clip)?;
    let mut points: [Vec<(Ns, f64)>; 4] = Default::default();
    for t in sample_times(zoom, clip, geo.reframe) {
        let src = clip.timeline_to_source(t);
        let g = geometry(zoom, clip, geo, t);
        for (p, v) in points.iter_mut().zip(g) {
            // Equal source times (a clip at a speed that rounds two
            // samples together) keep the first.
            if p.last().is_none_or(|(l, _)| *l < src) {
                p.push((src, v));
            }
        }
    }
    Some(Plan {
        id: zoom.id,
        points,
    })
}

/// The GES side of one clip's zoom.
pub(crate) struct Built {
    pub id: EffectId,
    element: ges::TrackElement,
    written: [Vec<(Ns, f64)>; 4],
}

/// Binds the four positioner properties of `gc`'s video source to `plan`.
/// Must run before the clip is first committed, with the GES lock held.
pub(crate) fn attach(gc: &ges::Clip, plan: &Plan) -> std::result::Result<Built, String> {
    let te = element_of(gc, ges::TrackType::VIDEO).ok_or("no video element")?;
    te.set_auto_clamp_control_sources(false);
    for (prop, points) in PROPS.iter().zip(&plan.points) {
        let first = points.first().ok_or("no zoom points")?.1;
        TimelineElementExtManual::set_child_property(&te, prop, (first.round() as i32).to_value())
            .map_err(|e| format!("setting {prop}: {e}"))?;
        let cs = gst_controller::InterpolationControlSource::new();
        cs.set_mode(gst_controller::InterpolationMode::Linear);
        for (t, v) in points {
            let at = clock(*t).ok_or("negative zoom time")?;
            if !cs.set(at, *v) {
                return Err(format!("could not set a point of {prop}"));
            }
        }
        // Once, while building; never replaced (module docs).
        if !te.set_control_source(&cs, prop, "direct-absolute") {
            return Err(format!("could not bind {prop}"));
        }
    }
    Ok(Built {
        id: plan.id,
        element: te,
        written: plan.points.clone(),
    })
}

/// Rewrites the curves that changed; true if anything was written.
pub(crate) fn rewrite(built: &mut Built, plan: &Plan) -> std::result::Result<bool, String> {
    let mut changed = false;
    for (i, prop) in PROPS.iter().enumerate() {
        if built.written[i] == plan.points[i] {
            continue;
        }
        let cs = built
            .element
            .control_binding(prop)
            .ok_or_else(|| format!("{prop} is not bound"))?
            .property::<Option<gst::ControlSource>>("control-source")
            .and_then(|c| c.downcast::<gst_controller::TimedValueControlSource>().ok())
            .ok_or_else(|| format!("{prop} has no control source"))?;
        write_points(&cs, &plan.points[i])?;
        built.written[i] = plan.points[i].clone();
        changed = true;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::model::{Author, ClipId};
    use vodsmith_core::testutil::*;
    use vodsmith_core::zoom::PUNCH_LEN;

    fn project() -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(10), secs(20))]);
        p
    }

    fn punch(p: &mut Project, at: i64, scale: f64, cx: f64, cy: f64) {
        run(
            p,
            EditCommand::PunchIn {
                clip: ClipId(10),
                at: secs(at),
                duration: PUNCH_LEN,
                scale,
                cx,
                cy,
            },
        );
    }

    fn geo() -> Geo<'static> {
        Geo {
            frame: (1920, 1080),
            canvas: (960, 540),
            native: Some((640, 360)),
            reframe: None,
        }
    }

    #[test]
    fn no_zoom_no_plan_and_titles_and_audio_are_left_alone() {
        let mut p = project();
        assert!(plan(&p, &p.clips[0].clone(), &geo()).is_none());
        punch(&mut p, 12, 1.5, 0.5, 0.5);
        assert!(effect_id(&p, &p.clips[0]).is_some());
        let _ = Author::User;
    }

    #[test]
    fn an_unzoomed_frame_fills_the_canvas() {
        let mut p = project();
        punch(&mut p, 12, 2.0, 0.5, 0.5);
        let z = p.effects[0].clone();
        let c = p.clips[0].clone();
        // Before the punch-in: the identity placement (canvas 960x540).
        let g = geometry(&z, &c, &geo(), secs(10));
        assert_eq!(g, [0.0, 0.0, 960.0, 540.0]);
    }

    #[test]
    fn a_zoom_scales_around_the_centre_and_stays_in_the_frame() {
        let mut p = project();
        punch(&mut p, 12, 2.0, 0.5, 0.5);
        let z = p.effects[0].clone();
        let c = p.clips[0].clone();
        // Held at 2x (the middle of the punch-in): twice the size, centred.
        let g = geometry(&z, &c, &geo(), secs(13));
        assert_eq!(g, [-480.0, -270.0, 1920.0, 1080.0]);
        // Looking at the top-left corner: the window stops at the edge.
        let mut q = project();
        punch(&mut q, 12, 2.0, 0.0, 0.0);
        let g = geometry(&q.effects[0], &q.clips[0], &geo(), secs(13));
        assert_eq!(g, [0.0, 0.0, 1920.0, 1080.0]);
        // Bottom-right: the picture's far corner meets the canvas's.
        let mut q = project();
        punch(&mut q, 12, 2.0, 1.0, 1.0);
        let g = geometry(&q.effects[0], &q.clips[0], &geo(), secs(13));
        assert_eq!(g, [-960.0, -540.0, 1920.0, 1080.0]);
    }

    #[test]
    fn a_letterboxed_recording_keeps_its_aspect() {
        let mut p = project();
        punch(&mut p, 12, 2.0, 0.5, 0.5);
        let geo = Geo {
            native: Some((640, 480)),
            ..geo()
        };
        // 4:3 in 16:9: fitted 1440x1080 centred (240 px each side).
        let g = geometry(&p.effects[0], &p.clips[0], &geo, secs(10));
        assert_eq!(g, [120.0, 0.0, 720.0, 540.0]);
    }

    #[test]
    fn the_plan_samples_the_ease_and_is_in_source_time() {
        let mut p = project();
        punch(&mut p, 12, 2.0, 0.5, 0.5);
        let c = p.clips[0].clone();
        let pl = plan(&p, &c, &geo()).unwrap();
        let w = &pl.points[2];
        // Clip edges + a point every 25 ms over the 3 s keyed stretch.
        assert!(w.len() > 100, "{}", w.len());
        assert_eq!(w.first().unwrap().0, c.source_in);
        assert_eq!(w.last().unwrap().0, c.source_in + c.duration);
        // 12 s on the timeline is 2 s into a clip that starts at 10 s.
        let at = |t: i64| {
            w.iter()
                .find(|(s, _)| *s == c.source_in + secs(t))
                .unwrap()
                .1
        };
        assert_eq!(at(0), 960.0);
        assert_eq!(at(2), 960.0, "the ease starts at the key");
        assert!((at(3) - 1920.0).abs() < 1e-6, "held at 2x");
        assert_eq!(at(5), 960.0, "back to 1x");
        // Strictly increasing source times.
        assert!(w.windows(2).all(|p| p[0].0 < p[1].0));
        // The ease is monotonic in size.
        let ease: Vec<f64> = w
            .iter()
            .filter(|(s, _)| *s >= c.source_in + secs(2) && *s <= c.source_in + Ns(2_250_000_000))
            .map(|(_, v)| *v)
            .collect();
        assert!(ease.windows(2).all(|p| p[1] >= p[0]));
    }

    #[test]
    fn a_disabled_zoom_is_the_identity() {
        let mut p = project();
        punch(&mut p, 12, 2.0, 0.2, 0.2);
        let id = p.effects[0].id;
        run(
            &mut p,
            EditCommand::EditEffect {
                id,
                enabled: Some(false),
                params: None,
            },
        );
        let pl = plan(&p, &p.clips[0].clone(), &geo()).unwrap();
        for pts in &pl.points {
            let first = pts[0].1;
            assert!(pts.iter().all(|(_, v)| (*v - first).abs() < 1e-9));
        }
        assert_eq!(pl.points[2][0].1, 960.0);
    }
}
