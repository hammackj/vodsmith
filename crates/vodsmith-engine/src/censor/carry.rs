//! Carrying a source's compositor placement through a censor bin.
//!
//! # Why this is needed
//! GES does not place a video source on the compositor itself. The source's
//! `GstFramePositioner` stamps every buffer with a `GESFrameCompositionMeta`
//! (`alpha`, `posx`, `posy`, `width`, `height`, `zorder`), and the smart
//! mixer, on each frame, copies the meta of the buffer waiting at each of its
//! pads onto that compositor pad. `zorder` is `G_MAXUINT - priority`.
//!
//! The censor's bin rebuilds every frame (`tee`, `compositor`, ...), and a
//! rebuilt frame has no meta. The mixer then leaves the pad as it was
//! created: the default `zorder` (the pad's index, 1, 2, ...), which the
//! compositor compares as a *signed* difference against the sources' huge
//! values, so it sorts above every source with a meta (the titles and
//! overlays on the layers above vanished behind it), and the default size and
//! position (the zoom, the Short's crop and the fades of the clip under the
//! censor were not drawn). Measured: pad `zorder` 2 against 4294967292 for an
//! overlay; setting the former to 4e9 made the overlay show again.
//!
//! # What it does
//! A probe on the bin's input reads the meta of each incoming frame, and a
//! probe on its output stamps the frame that comes out with the same values,
//! so the mixer treats the bin's output exactly like the source it replaced:
//! same layer, same geometry, same alpha. The two sides are matched by
//! presentation time (the bin is one frame deep at most; a short history
//! absorbs queues).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ges::prelude::*;

/// How many incoming frames are remembered.
const HISTORY: usize = 16;

/// The placement of one frame (a `GESFrameCompositionMeta`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Placement {
    alpha: f64,
    posx: f64,
    posy: f64,
    width: f64,
    height: f64,
    zorder: u32,
    operator: i32,
}

type History = Arc<Mutex<VecDeque<(Option<gst::ClockTime>, Placement)>>>;

/// The placement stamped on `buf`, if it has one.
#[allow(unsafe_code)] // reads a GStreamer meta through the C API, see below
fn read(buf: &gst::BufferRef) -> Option<Placement> {
    // SAFETY: `buf` is a valid buffer for the call. `gst_buffer_get_meta`
    // returns NULL or a pointer to a meta of the requested API type, which
    // for GES's API is a `GESFrameCompositionMeta`; it lives as long as the
    // buffer and is only read here, copying the plain numbers out. There is
    // no safe binding for this meta in the tree.
    unsafe {
        let ty = ges::ffi::ges_frame_composition_meta_api_get_type();
        let m = gst::ffi::gst_buffer_get_meta(buf.as_mut_ptr(), ty)
            .cast::<ges::ffi::GESFrameCompositionMeta>();
        let m = m.as_ref()?;
        Some(Placement {
            alpha: m.alpha,
            posx: m.posx,
            posy: m.posy,
            width: m.width,
            height: m.height,
            zorder: m.zorder,
            operator: m.operator,
        })
    }
}

/// Stamps `p` on `buf`, replacing any meta it has.
#[allow(unsafe_code)] // writes a GStreamer meta through the C API, see below
fn write(buf: &mut gst::BufferRef, p: Placement) {
    // SAFETY: `buf` is a writable buffer (the caller made it so).
    // `ges_buffer_add_frame_composition_meta` adds (or returns) a meta of
    // GES's own type and returns a pointer into it, valid while the buffer
    // is; the fields written are plain numbers of that struct.
    unsafe {
        let m = ges::ffi::ges_buffer_add_frame_composition_meta(buf.as_mut_ptr());
        if let Some(m) = m.as_mut() {
            m.alpha = p.alpha;
            m.posx = p.posx;
            m.posy = p.posy;
            m.width = p.width;
            m.height = p.height;
            m.zorder = p.zorder;
            m.operator = p.operator;
        }
    }
}

/// The placement of the frame at `pts`: the newest remembered frame that is
/// not later, else the oldest one.
fn pick(
    h: &VecDeque<(Option<gst::ClockTime>, Placement)>,
    pts: Option<gst::ClockTime>,
) -> Option<Placement> {
    let at = pts?;
    h.iter()
        .rev()
        .find(|(t, _)| t.is_some_and(|t| t <= at))
        .or_else(|| h.front())
        .map(|(_, p)| *p)
}

/// Makes the bin of `effect` pass the placement of its input frames on to
/// its output frames. Does nothing if the bin is not built yet.
pub(crate) fn install(effect: &ges::Effect) -> Result<(), String> {
    let bin = effect.element().ok_or("the censor bin is not built yet")?;
    let sink = bin.sink_pads().into_iter().next();
    let src = bin.src_pads().into_iter().next();
    let (Some(sink), Some(src)) = (sink, src) else {
        let pads: Vec<_> = bin.pads().iter().map(|p| p.name().to_string()).collect();
        return Err(format!(
            "the censor bin ({}) has no sink and src: {pads:?}",
            bin.type_().name()
        ));
    };
    let history: History = Arc::default();
    let h = history.clone();
    sink.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        if let Some(gst::PadProbeData::Buffer(buf)) = &info.data
            && let Some(p) = read(buf)
        {
            let mut h = h.lock().unwrap_or_else(|e| e.into_inner());
            h.push_back((buf.pts(), p));
            while h.len() > HISTORY {
                h.pop_front();
            }
        }
        gst::PadProbeReturn::Ok
    });
    src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        if let Some(gst::PadProbeData::Buffer(buf)) = &mut info.data {
            let pts = buf.pts();
            let p = {
                let h = history.lock().unwrap_or_else(|e| e.into_inner());
                pick(&h, pts)
            };
            if let Some(p) = p {
                write(buf.make_mut(), p);
            }
        }
        gst::PadProbeReturn::Ok
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(z: u32) -> Placement {
        Placement {
            alpha: 1.0,
            posx: 0.0,
            posy: 0.0,
            width: 0.0,
            height: 0.0,
            zorder: z,
            operator: 0,
        }
    }

    #[test]
    fn a_frame_takes_the_newest_placement_not_after_it() {
        let ms = gst::ClockTime::from_mseconds;
        let mut h = VecDeque::new();
        h.push_back((Some(ms(0)), place(1)));
        h.push_back((Some(ms(40)), place(2)));
        h.push_back((Some(ms(80)), place(3)));
        assert_eq!(pick(&h, Some(ms(40))).unwrap().zorder, 2);
        assert_eq!(pick(&h, Some(ms(70))).unwrap().zorder, 2);
        assert_eq!(pick(&h, Some(ms(500))).unwrap().zorder, 3);
        // Before everything remembered: the oldest.
        h.pop_front();
        assert_eq!(pick(&h, Some(ms(1))).unwrap().zorder, 2);
        assert!(pick(&h, None).is_none());
    }

    #[test]
    fn placement_round_trips_through_a_buffer() {
        gst::init().unwrap();
        ges::init().unwrap();
        let mut buf = gst::Buffer::new();
        assert!(read(&buf).is_none());
        let p = Placement {
            alpha: 0.5,
            posx: 12.0,
            posy: -3.0,
            width: 640.0,
            height: 360.0,
            zorder: u32::MAX - 1004,
            operator: 0,
        };
        write(buf.make_mut(), p);
        assert_eq!(read(&buf), Some(p));
    }
}
