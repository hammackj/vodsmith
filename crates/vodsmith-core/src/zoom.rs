//! The model of the punch-in zoom: a clip is shown
//! larger than the frame, around a point, for a while.
//!
//! # Shape
//! - `Zoom` is a **clip effect** on a clip of a video track (not on a
//!   track: a zoom belongs to the shot, so it follows the clip through
//!   cuts, splits and moves).
//! - Three animatable parameters, all fractions or factors of the frame:
//!   [`EffectParam::ZoomScale`] (`1 ..= ZOOM_MAX`, 1 shows the whole
//!   picture), [`EffectParam::ZoomX`] and [`EffectParam::ZoomY`] (the
//!   point the zoom looks at, `0 ..= 1` from the left / top). The static
//!   values in [`ZoomParams`] hold where a parameter has no keys; with keys
//!   it follows them (linear, held outside), key times relative to the
//!   clip. The brief's `ZoomKey{at, scale, cx, cy}` is these three key
//!   lists (the generic effect commands animate them).
//! - A **punch-in** is a short stretch of keys: the scale rises from 1 to
//!   `S` over `ease`, holds, and falls back to 1 over `ease`, while the
//!   centre keys hold the point looked at. [`punch_in_keys`] builds them and
//!   the `PunchIn` command adds them (creating the clip's zoom effect if
//!   it has none). Several punch-ins on one clip are one effect with
//!   several stretches.
//!
//! # The window
//! At scale `s` the picture shows a window `1/s` wide and high, centred on
//! `(cx, cy)` and kept inside the frame ([`window`]): a point near an edge
//! cannot be centred without showing what is outside, so the window stops
//! at the edge. The engine and the preview's centre handle both use this
//! one function.

use serde::{Deserialize, Serialize};

use crate::effect::{
    Effect, EffectKind, EffectParam, EffectParams, Key, KindInfo, ParamInfo, check_keys, eval_keys,
};
use crate::model::{ClipId, Project, TrackKind};
use crate::time::Ns;

/// The largest zoom factor.
pub const ZOOM_MAX: f64 = 4.0;
/// The factor of "Punch in here".
pub const PUNCH_SCALE: f64 = 1.3;
/// How long "Punch in here" lasts.
pub const PUNCH_LEN: Ns = Ns(3_000_000_000);
/// The ease in and the ease out of a punch-in.
pub const PUNCH_EASE: Ns = Ns(250_000_000);
/// The shortest punch-in (ease included).
pub const PUNCH_MIN: Ns = Ns(100_000_000);
/// A scale this close to 1 is "not zoomed".
pub const EPS: f64 = 1e-6;

/// Parameters of [`EffectKind::Zoom`]: the values used where a parameter
/// has no keys. The default does nothing (scale 1).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ZoomParams {
    /// `1 ..= ZOOM_MAX`.
    pub scale: f64,
    /// The point looked at, fractions of the frame, `0 ..= 1`.
    pub cx: f64,
    pub cy: f64,
}

impl ZoomParams {
    pub const DEFAULT: ZoomParams = ZoomParams {
        scale: 1.0,
        cx: 0.5,
        cy: 0.5,
    };

    pub fn validate(&self) -> Result<(), String> {
        for (p, v) in [
            (EffectParam::ZoomScale, self.scale),
            (EffectParam::ZoomX, self.cx),
            (EffectParam::ZoomY, self.cy),
        ] {
            crate::effect::check_value(EffectKind::Zoom, p, v)?;
        }
        Ok(())
    }

    pub(crate) fn value(&self, p: EffectParam) -> Option<f64> {
        match p {
            EffectParam::ZoomScale => Some(self.scale),
            EffectParam::ZoomX => Some(self.cx),
            EffectParam::ZoomY => Some(self.cy),
            _ => None,
        }
    }

    pub(crate) fn with_value(&self, p: EffectParam, v: f64) -> Option<ZoomParams> {
        let mut z = *self;
        match p {
            EffectParam::ZoomScale => z.scale = v,
            EffectParam::ZoomX => z.cx = v,
            EffectParam::ZoomY => z.cy = v,
            _ => return None,
        }
        Some(z)
    }
}

const fn info(
    param: EffectParam,
    label: &'static str,
    min: f64,
    max: f64,
    neutral: f64,
) -> ParamInfo {
    ParamInfo {
        param,
        label,
        min,
        max,
        neutral,
    }
}

pub static ZOOM_INFO: KindInfo = KindInfo {
    kind: EffectKind::Zoom,
    name: "zoom",
    label: "Zoom",
    audio: false,
    video: true,
    params: &[
        info(EffectParam::ZoomScale, "Scale", 1.0, ZOOM_MAX, 1.0),
        info(EffectParam::ZoomX, "Centre X", 0.0, 1.0, 0.5),
        info(EffectParam::ZoomY, "Centre Y", 0.0, 1.0, 0.5),
    ],
    // A disabled zoom has scale 1 by value; the engine's structure stays.
    bypass_by_value: true,
};

/// The window shown at `scale` around `(cx, cy)`: `(left, top, width,
/// height)` as fractions of the frame, inside the frame.
pub fn window(scale: f64, cx: f64, cy: f64) -> (f64, f64, f64, f64) {
    let s = scale.clamp(1.0, ZOOM_MAX);
    let side = 1.0 / s;
    let at = |c: f64| (c - side / 2.0).clamp(0.0, 1.0 - side);
    (at(cx), at(cy), side, side)
}

/// `(scale, cx, cy)` of `zoom` at `t` (relative to its clip): its keys, else
/// its static values. A disabled zoom is `(1, 0.5, 0.5)`, the whole frame.
pub fn state_at(zoom: &Effect, t: Ns) -> (f64, f64, f64) {
    if !zoom.enabled {
        return (1.0, 0.5, 0.5);
    }
    let v = |p, d| zoom.value_at(p, t).unwrap_or(d);
    (
        v(EffectParam::ZoomScale, 1.0).clamp(1.0, ZOOM_MAX),
        v(EffectParam::ZoomX, 0.5),
        v(EffectParam::ZoomY, 0.5),
    )
}

/// The window of `zoom` at `t` (see [`state_at`]).
pub fn window_at(zoom: &Effect, t: Ns) -> (f64, f64, f64, f64) {
    let (s, cx, cy) = state_at(zoom, t);
    window(s, cx, cy)
}

/// The ease actually used for a punch-in of `len`: [`PUNCH_EASE`], or half
/// of `len` when it is too short for both.
pub fn ease_for(len: Ns) -> Ns {
    PUNCH_EASE.min(Ns(len.0 / 2))
}

/// The three key lists of a punch-in of `scale` at `(cx, cy)` from `at` for
/// `len` (times relative to the clip): `(scale keys, x keys, y keys)`.
pub fn punch_in_keys(
    at: Ns,
    len: Ns,
    scale: f64,
    cx: f64,
    cy: f64,
) -> (Vec<Key>, Vec<Key>, Vec<Key>) {
    let ease = ease_for(len);
    let k = |t: Ns, value: f64| Key { at: t, value };
    let end = at + len;
    let mut s = vec![k(at, 1.0)];
    if ease > Ns::ZERO && ease.0 * 2 < len.0 {
        s.extend([k(at + ease, scale), k(end - ease, scale)]);
    } else {
        s.push(k(at + Ns(len.0 / 2), scale));
    }
    s.push(k(end, 1.0));
    let held = |v: f64| vec![k(at, v), k(end, v)];
    (s, held(cx), held(cy))
}

/// The stretch `[start, end]` (clip time) of the punch-in that `t` is in:
/// from the last scale key at or before `t` that is 1 to the first one
/// after it that is 1. `None` where `t` is not zoomed in, or the zoom has
/// no scale keys.
pub fn stretch_at(zoom: &Effect, t: Ns) -> Option<(Ns, Ns)> {
    let keys = zoom.keys_of(EffectParam::ZoomScale)?;
    let v = eval_keys(keys, t)?;
    if v <= 1.0 + EPS {
        return None;
    }
    let before = keys
        .iter()
        .rev()
        .find(|k| k.at <= t && k.value <= 1.0 + EPS)?;
    let after = keys.iter().find(|k| k.at >= t && k.value <= 1.0 + EPS)?;
    Some((before.at, after.at))
}

/// The key lists that move the centre of the punch-in at `t` to `(cx, cy)`:
/// the centre keys inside the stretch are replaced by one pair holding the
/// new point. `(x keys, y keys)`; `None` when `t` is not in a punch-in.
pub fn recentre_keys(zoom: &Effect, t: Ns, cx: f64, cy: f64) -> Option<(Vec<Key>, Vec<Key>)> {
    let (a, b) = stretch_at(zoom, t)?;
    let redo = |param: EffectParam, v: f64| {
        let mut keys: Vec<Key> = zoom
            .keys_of(param)
            .unwrap_or(&[])
            .iter()
            .copied()
            .filter(|k| k.at < a || k.at > b)
            .collect();
        keys.extend([Key { at: a, value: v }, Key { at: b, value: v }]);
        keys.sort_by_key(|k| k.at);
        keys
    };
    Some((
        redo(EffectParam::ZoomX, cx.clamp(0.0, 1.0)),
        redo(EffectParam::ZoomY, cy.clamp(0.0, 1.0)),
    ))
}

/// Why a punch-in of `[at, at + len]` cannot be merged into `zoom`'s keys,
/// if it cannot: it would overlap another stretch, or the zoom is a
/// constant that the keys would replace.
pub fn merge_problem(zoom: &Effect, at: Ns, len: Ns) -> Option<String> {
    if zoom.keys_of(EffectParam::ZoomScale).is_none() && (zoom.params_scale() - 1.0).abs() > EPS {
        return Some(format!(
            "this clip has a constant {:.2}x zoom; set it to 1 or remove it before punching in",
            zoom.params_scale()
        ));
    }
    if let Some(keys) = zoom.keys_of(EffectParam::ZoomScale) {
        let end = at + len;
        let zoomed = |t: Ns| eval_keys(keys, t).is_some_and(|v| v > 1.0 + EPS);
        if keys.iter().any(|k| k.at >= at && k.at <= end) || zoomed(at) || zoomed(end) {
            return Some("this overlaps another punch-in on the clip".to_string());
        }
    }
    None
}

/// The clip a punch-in at timeline time `t` goes on: the clip under `t` on
/// the first video track that has one (tracks in their order, title clips
/// skipped).
pub fn clip_at(project: &Project, t: Ns) -> Option<ClipId> {
    project
        .tracks
        .iter()
        .filter(|tr| tr.kind == TrackKind::Video)
        .find_map(|tr| {
            project
                .clips
                .iter()
                .find(|c| {
                    c.track == tr.id
                        && !c.is_title()
                        && c.timeline_start <= t
                        && t < c.timeline_end()
                })
                .map(|c| c.id)
        })
}

/// The `PunchIn` for a request: `clip` (default: [`clip_at`] `at`), from
/// `at` for `duration` (default [`PUNCH_LEN`]), `scale` (default
/// [`PUNCH_SCALE`]) around `(cx, cy)` (default the middle).
pub fn punch_in_command(
    project: &Project,
    clip: Option<ClipId>,
    at: Ns,
    duration: Option<Ns>,
    scale: Option<f64>,
    centre: Option<(f64, f64)>,
) -> Result<crate::edit::EditCommand, String> {
    let clip = match clip {
        Some(c) => c,
        None => clip_at(project, at)
            .ok_or_else(|| format!("no video clip at {}; give `clip`", at.to_clock()))?,
    };
    let (cx, cy) = centre.unwrap_or((0.5, 0.5));
    Ok(crate::edit::EditCommand::PunchIn {
        clip,
        at,
        duration: duration.unwrap_or(PUNCH_LEN),
        scale: scale.unwrap_or(PUNCH_SCALE),
        cx,
        cy,
    })
}

/// Checks a key list of a zoom parameter.
pub fn check(param: EffectParam, keys: &[Key], max_at: Option<Ns>) -> Result<(), String> {
    check_keys(EffectKind::Zoom, param, keys, max_at)
}

impl Effect {
    /// The static scale of a zoom (1 for another kind).
    fn params_scale(&self) -> f64 {
        match &self.params {
            EffectParams::Zoom(z) => z.scale,
            _ => 1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::EffectOwner;
    use crate::model::{ClipId, EffectId};

    fn secs(s: f64) -> Ns {
        Ns::from_secs_f64(s)
    }

    fn zoom_with(s: Vec<Key>, x: Vec<Key>, y: Vec<Key>) -> Effect {
        let mut e = Effect {
            id: EffectId(1),
            owner: EffectOwner::Clip(ClipId(1)),
            enabled: true,
            params: EffectParams::Zoom(ZoomParams::DEFAULT),
            keys: Vec::new(),
        };
        e.set_keys(EffectParam::ZoomScale, s);
        e.set_keys(EffectParam::ZoomX, x);
        e.set_keys(EffectParam::ZoomY, y);
        e
    }

    #[test]
    fn the_window_is_one_over_scale_and_stays_in_the_frame() {
        let (l, t, w, h) = window(2.0, 0.5, 0.5);
        assert_eq!((l, t, w, h), (0.25, 0.25, 0.5, 0.5));
        // Near the corner it stops at the edge.
        let (l, t, ..) = window(2.0, 0.0, 1.0);
        assert_eq!((l, t), (0.0, 0.5));
        assert_eq!(window(1.0, 0.9, 0.9), (0.0, 0.0, 1.0, 1.0));
        // Out of range scales are clamped.
        assert_eq!(window(0.2, 0.5, 0.5).2, 1.0);
        assert_eq!(window(99.0, 0.5, 0.5).2, 1.0 / ZOOM_MAX);
    }

    #[test]
    fn a_punch_in_eases_in_holds_and_eases_out() {
        let (s, x, y) = punch_in_keys(secs(2.0), PUNCH_LEN, 1.3, 0.25, 0.75);
        let at: Vec<f64> = s.iter().map(|k| k.at.as_secs_f64()).collect();
        let v: Vec<f64> = s.iter().map(|k| k.value).collect();
        assert_eq!(at, [2.0, 2.25, 4.75, 5.0]);
        assert_eq!(v, [1.0, 1.3, 1.3, 1.0]);
        assert_eq!(x.len(), 2);
        assert_eq!((x[0].value, y[1].value), (0.25, 0.75));
        // Too short for two eases: a peak in the middle.
        let (s, ..) = punch_in_keys(Ns::ZERO, secs(0.2), 1.5, 0.5, 0.5);
        assert_eq!(s.len(), 3);
        assert_eq!(s[1].at, secs(0.1));
    }

    #[test]
    fn stretches_are_found_and_recentred() {
        let (s, x, y) = punch_in_keys(secs(2.0), PUNCH_LEN, 1.3, 0.5, 0.5);
        let z = zoom_with(s, x, y);
        assert_eq!(stretch_at(&z, secs(3.0)), Some((secs(2.0), secs(5.0))));
        assert_eq!(stretch_at(&z, secs(1.0)), None);
        assert_eq!(stretch_at(&z, secs(6.0)), None);
        let (x2, y2) = recentre_keys(&z, secs(3.0), 0.2, 2.0).unwrap();
        assert_eq!(x2.iter().map(|k| k.value).collect::<Vec<_>>(), [0.2, 0.2]);
        assert_eq!(y2.iter().map(|k| k.value).collect::<Vec<_>>(), [1.0, 1.0]);
        assert!(recentre_keys(&z, secs(1.0), 0.2, 0.2).is_none());
    }

    #[test]
    fn overlaps_and_constants_block_a_merge() {
        let (s, x, y) = punch_in_keys(secs(2.0), PUNCH_LEN, 1.3, 0.5, 0.5);
        let z = zoom_with(s, x, y);
        assert!(merge_problem(&z, secs(0.0), secs(1.5)).is_none());
        assert!(merge_problem(&z, secs(6.0), secs(2.0)).is_none());
        assert!(
            merge_problem(&z, secs(1.0), secs(2.0)).is_some(),
            "ends inside"
        );
        assert!(
            merge_problem(&z, secs(3.0), secs(1.0)).is_some(),
            "starts inside"
        );
        assert!(
            merge_problem(&z, secs(1.0), secs(6.0)).is_some(),
            "covers it"
        );
        let mut c = zoom_with(vec![], vec![], vec![]);
        c.params = EffectParams::Zoom(ZoomParams {
            scale: 1.5,
            ..ZoomParams::DEFAULT
        });
        assert!(merge_problem(&c, secs(1.0), secs(2.0)).is_some());
    }

    #[test]
    fn a_disabled_zoom_shows_the_whole_frame() {
        let (s, x, y) = punch_in_keys(Ns::ZERO, PUNCH_LEN, 2.0, 0.2, 0.2);
        let mut z = zoom_with(s, x, y);
        assert!(window_at(&z, secs(1.5)).2 < 1.0);
        z.enabled = false;
        assert_eq!(window_at(&z, secs(1.5)), (0.0, 0.0, 1.0, 1.0));
    }

    #[test]
    fn default_params_are_valid_and_neutral() {
        assert!(ZoomParams::DEFAULT.validate().is_ok());
        assert!(
            ZoomParams {
                scale: 5.0,
                ..ZoomParams::DEFAULT
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn the_target_clip_is_the_first_video_clip_under_the_time() {
        use crate::testutil::*;
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10))]);
        insert(&mut p, vec![clip(11, A1, secs(0), secs(10))]);
        assert_eq!(clip_at(&p, secs(5)), Some(ClipId(10)));
        assert_eq!(clip_at(&p, secs(10)), None, "the end is exclusive");
        let c = punch_in_command(&p, None, secs(5), None, None, None).unwrap();
        assert!(matches!(
            c,
            crate::edit::EditCommand::PunchIn { clip, scale, duration, .. }
                if clip == ClipId(10) && scale == PUNCH_SCALE && duration == PUNCH_LEN
        ));
        assert!(punch_in_command(&p, None, secs(50), None, None, None).is_err());
    }
}
