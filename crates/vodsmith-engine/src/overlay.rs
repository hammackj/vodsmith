//! Image overlays: a still image on an
//! overlay layer, placed and animated through the compositor-pad properties
//! of its video source.
//!
//! The picture is a `GESUriClip` on the image file (GES makes a
//! `GESImageSource`, an `imagefreeze` after the decoder, so the clip can be
//! any length). `posx`, `posy`, `width` and `height` are canvas pixels; the
//! clip's `alpha` is the opacity times the fades (`timeline::MixState`).
//! All four position properties carry one linear
//! `InterpolationControlSource` (`direct-absolute`), attached when the clip
//! is built and never replaced, only rewritten: the persistent-binding
//! pattern of the fades (`timeline::attach_mix_binding`) and of the Shorts
//! crop (`reframe`). Key times are relative to the clip, which for an image
//! is also its source time (the in-point is 0).
//!
//! The overlay sits on an overlay layer above the video layer, so the
//! censor boxes (effect clips on the video track's layer) do not touch it;
//! a Short's reframe scales only the clips it positions itself.

use ges::prelude::*;
use gst_controller::prelude::*;
use vodsmith_core::model::{OverlayKey, OverlayPlace};
use vodsmith_core::time::Ns;

use crate::timeline::{clock, element_of, mix_source, write_points};

/// The four animated properties.
const PROPS: [&str; 4] = ["posx", "posy", "width", "height"];

/// Whether `path` names a numbered image sequence (`…/%05d.png`) rather
/// than one picture: the pre-rendered frames of a credit roll.
pub fn is_sequence(path: &str) -> bool {
    std::path::Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.contains("%0") && n.contains('d'))
}

/// The URI of an image path: `file://` for a picture, `imagesequence://`
/// at `fps` for a numbered sequence. `filename_to_uri` escapes the `%` of
/// the pattern as `%25`, which `imagesequencesrc` decodes back (measured: a
/// bare `%05` is read as a control byte).
pub(crate) fn image_uri(path: &str, fps: vodsmith_core::time::FrameRate) -> Option<String> {
    let uri = ges::glib::filename_to_uri(path, None).ok()?.to_string();
    if !is_sequence(path) {
        return Some(uri);
    }
    let rest = uri.strip_prefix("file://")?;
    Some(format!(
        "imagesequence://{rest}?framerate={}/{}",
        fps.num, fps.den
    ))
}

/// Width and height of the image the asset decodes to.
pub(crate) fn native_size(asset: &ges::UriClipAsset) -> Option<(u32, u32)> {
    asset
        .info()
        .video_streams()
        .first()
        .map(|v| (v.width(), v.height()))
        .filter(|(w, h)| *w > 0 && *h > 0)
}

/// The native size of the image a built clip shows.
pub(crate) fn clip_native_size(gc: &ges::Clip) -> Option<(u32, u32)> {
    gc.asset()?
        .downcast::<ges::UriClipAsset>()
        .ok()
        .and_then(|a| native_size(&a))
}

/// One property's control points (clip time, canvas pixels).
type Points = Vec<(Ns, f64)>;

/// The control points of `posx`, `posy`, `width`, `height`, in that order.
fn points(
    canvas: (u32, u32),
    native: (u32, u32),
    place: &OverlayPlace,
    keys: &[OverlayKey],
) -> [Points; 4] {
    let (cw, ch) = (f64::from(canvas.0), f64::from(canvas.1));
    let aspect = f64::from(native.1) / f64::from(native.0);
    let at = |t: Ns, x: f64, y: f64, w: f64| {
        let wp = (w * cw).round().max(1.0);
        [
            (t, (x * cw).round()),
            (t, (y * ch).round()),
            (t, wp),
            (t, (wp * aspect).round().max(1.0)),
        ]
    };
    let rows: Vec<[(Ns, f64); 4]> = if keys.is_empty() {
        vec![at(Ns::ZERO, place.x, place.y, place.w)]
    } else {
        keys.iter().map(|k| at(k.at, k.x, k.y, k.w)).collect()
    };
    let mut out: [Points; 4] = Default::default();
    for row in rows {
        for (i, p) in row.into_iter().enumerate() {
            out[i].push(p);
        }
    }
    out
}

/// Sets the initial position and binds the four properties. Must run before
/// the clip is first committed.
pub(crate) fn attach(
    gc: &ges::Clip,
    canvas: (u32, u32),
    native: (u32, u32),
    place: &OverlayPlace,
    keys: &[OverlayKey],
) -> std::result::Result<(), String> {
    let te = element_of(gc, ges::TrackType::VIDEO).ok_or("no video element")?;
    te.set_auto_clamp_control_sources(false);
    let pts = points(canvas, native, place, keys);
    for (name, pts) in PROPS.iter().zip(&pts) {
        let first = pts[0].1;
        TimelineElementExtManual::set_child_property(&te, name, (first as i32).to_value())
            .map_err(|e| format!("setting {name}: {e}"))?;
        let cs = gst_controller::InterpolationControlSource::new();
        cs.set_mode(gst_controller::InterpolationMode::Linear);
        for (t, v) in pts {
            let at = clock(*t).ok_or("negative key time")?;
            if !cs.set(at, *v) {
                return Err(format!("could not set a point of {name}"));
            }
        }
        if !te.set_control_source(&cs, name, "direct-absolute") {
            return Err(format!("could not bind {name}"));
        }
    }
    Ok(())
}

/// Rewrites the bound points for a new place or keys.
pub(crate) fn rewrite(
    gc: &ges::Clip,
    canvas: (u32, u32),
    native: (u32, u32),
    place: &OverlayPlace,
    keys: &[OverlayKey],
) -> std::result::Result<(), String> {
    let te = element_of(gc, ges::TrackType::VIDEO).ok_or("no video element")?;
    let pts = points(canvas, native, place, keys);
    for (name, pts) in PROPS.iter().zip(&pts) {
        let cs = mix_source(&te, name).ok_or_else(|| format!("{name} is not bound"))?;
        write_points(&cs, pts)?;
        TimelineElementExtManual::set_child_property(&te, name, (pts[0].1 as i32).to_value())
            .map_err(|e| format!("setting {name}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_follow_the_keys_in_canvas_pixels() {
        let place = OverlayPlace {
            x: 0.5,
            y: 0.1,
            w: 0.25,
            opacity: 1.0,
        };
        // A 2:1 image on a 1000x500 canvas: 250 px wide, 125 tall.
        let p = points((1000, 500), (200, 100), &place, &[]);
        assert_eq!(p[0], vec![(Ns::ZERO, 500.0)]);
        assert_eq!(p[1], vec![(Ns::ZERO, 50.0)]);
        assert_eq!(p[2], vec![(Ns::ZERO, 250.0)]);
        assert_eq!(p[3], vec![(Ns::ZERO, 125.0)]);

        let keys = [
            OverlayKey {
                at: Ns::ZERO,
                x: 1.0,
                y: 0.1,
                w: 0.25,
            },
            OverlayKey {
                at: Ns(1_000),
                x: 0.5,
                y: 0.1,
                w: 0.25,
            },
        ];
        let p = points((1000, 500), (200, 100), &place, &keys);
        assert_eq!(p[0], vec![(Ns::ZERO, 1000.0), (Ns(1_000), 500.0)]);
        assert_eq!(p[3].len(), 2);
    }
}
