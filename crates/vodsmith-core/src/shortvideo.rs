//! A short as its own video: the episode's timeline over the
//! short's range, turned into a 1080x1920 project the user edits and
//! exports like any other.
//!
//! The render of a short (`vodsmith_engine::reframe`) crops a 9:16 window out
//! of the 16:9 frame. A vertical project has no window: its frame is 9:16, so
//! a recording is fitted across the width (a band in the middle) and a punch
//! in fills the height. The short's crop becomes that punch-in:
//!
//! - **scale** `S = H / fh`, where `fh` is the recording's height when fitted
//!   in the vertical frame: the zoomed viewport is as tall as the picture,
//!   and then exactly as wide as the short's window was (both are the
//!   picture's height times 9/16);
//! - **centre x** is the crop key's `x` (the window's centre, a fraction of
//!   the picture's width, which spans the frame);
//! - **centre y** is the middle.
//!
//! A punch-in the episode already had on the clip (scale `s0` looking at
//! `cx0, cy0`) narrows the short's window as the render does: the scale is
//! `S * s0` (at most [`ZOOM_MAX`]) and the centre is `cx0`, `cy0` kept inside
//! the window. Where either is animated the keys are sampled.
//!
//! Captions become plain title clips (the `Caption` preset) on their own
//! overlay track, one per cue, so they can be edited, moved or deleted; the
//! series logo, when there is one, an image overlay over the whole video.

use crate::edit::{crop_at, crop_window_width, crop_x_bounds, normalize};
use crate::effect::{Effect, EffectOwner, EffectParam, EffectParams, Key};
use crate::model::{
    AssetId, Bookends, Clip, ClipContent, ClipId, EffectId, OverlayPlace, Project, Short,
    TitlePreset, TitleStyle, Track, TrackId, TrackKind, VideoMetadata,
};
use crate::overlay::anchor_xy;
use crate::series::ShortLayout;
use crate::thumblayout::Anchor;
use crate::time::{Ns, Range};
use crate::zoom::{ZOOM_MAX, ZoomParams, state_at};

/// The size of a short's project, in pixels.
pub const SIZE: (u32, u32) = (1080, 1920);
/// The logo's width, a fraction of the frame width.
pub const LOGO_WIDTH: f64 = 0.24;
/// Spacing of the sampled keys where the episode's own punch-in moves.
const STEP: Ns = Ns(100_000_000);

/// The series logo to place.
#[derive(Clone, Debug, PartialEq)]
pub struct Logo {
    pub image: String,
    /// Width over height of the picture.
    pub aspect: f64,
}

/// The vertical project of `short`. `snapshot` is the episode cut to the
/// short's range and moved to zero (the export snapshot); `frame` the
/// episode's frame size; `cues` the caption lines, times relative to the
/// short's start; `caption_px` their font size in pixels of the 1920-high
/// frame. `layout` (the series' saved short layout) places the logo and
/// styles the captions instead of the built-in layout.
pub fn vertical_project(
    snapshot: &Project,
    short: &Short,
    frame: (u32, u32),
    cues: &[(Range, String)],
    caption_px: u32,
    logo: Option<&Logo>,
    layout: Option<&ShortLayout>,
) -> Project {
    let mut p = snapshot.clone();
    if short.hide_titles {
        p.clips.retain(|c| !c.is_title());
        let left: std::collections::HashSet<ClipId> = p.clips.iter().map(|c| c.id).collect();
        p.transitions
            .retain(|t| left.contains(&t.left) && left.contains(&t.right));
        p.effects.retain(|e| match e.owner {
            EffectOwner::Clip(c) => left.contains(&c),
            EffectOwner::Track(_) => true,
        });
    }
    p.settings.width = SIZE.0;
    p.settings.height = SIZE.1;
    p.revision = 0;
    p.shorts.clear();
    p.markers.clear();
    p.suggested_cuts.clear();
    p.bookends = Bookends::default();
    p.metadata = VideoMetadata {
        title: short.name.clone(),
        tags: snapshot.metadata.tags.clone(),
        ..VideoMetadata::default()
    };

    let video: Vec<ClipId> = p
        .clips
        .iter()
        .filter(|c| !c.is_title() && p.track(c.track).is_some_and(|t| t.kind == TrackKind::Video))
        .map(|c| c.id)
        .collect();
    for id in video {
        let clip = p.clip(id).expect("listed above").clone();
        let native = p
            .asset(clip.asset)
            .and_then(|a| a.video.as_ref())
            .map_or(frame, |v| (v.width, v.height));
        let old = p.effects.iter().position(|e| {
            e.owner == EffectOwner::Clip(id) && matches!(e.params, EffectParams::Zoom(_))
        });
        let zoom = punch_in(
            &clip,
            short,
            frame,
            native,
            old.map(|i| &p.effects[i]),
            EffectId(0),
        );
        match old {
            Some(i) => {
                p.effects[i] = Effect {
                    id: p.effects[i].id,
                    ..zoom
                }
            }
            None => {
                let id = EffectId(p.alloc_id());
                p.effects.push(Effect { id, ..zoom });
            }
        }
    }

    let duration = p.timeline_duration();
    let fps = p.settings.fps;
    let snap = |t: Ns| fps.frame_to_ns(fps.ns_to_frame_round(t.max(Ns::ZERO)));
    if !cues.is_empty() {
        let track = new_overlay(&mut p, "Captions");
        // TitleStyle sizes are at 1080 high; the engine scales them to 1920.
        let size = ((f64::from(caption_px) * 1080.0 / f64::from(SIZE.1)).round() as u32).max(8);
        let mut last = Ns::ZERO;
        for (range, text) in cues {
            let start = snap(range.start).max(last);
            let end = snap(range.end).min(duration);
            if end <= start || text.trim().is_empty() {
                continue;
            }
            last = end;
            let id = ClipId(p.alloc_id());
            p.clips.push(generated(
                id,
                track,
                start,
                end - start,
                ClipContent::Title {
                    text: text.clone(),
                    style: layout.and_then(|l| l.caption).unwrap_or(TitleStyle {
                        preset: TitlePreset::Caption,
                        size,
                        place: None,
                    }),
                },
            ));
        }
    }
    if let Some(l) = logo
        && duration > Ns::ZERO
    {
        let track = new_overlay(&mut p, "Logo");
        let frame_aspect = f64::from(SIZE.0) / f64::from(SIZE.1);
        let (x, y) = anchor_xy(Anchor::TopCenter, LOGO_WIDTH, l.aspect, frame_aspect);
        let place = layout.and_then(|l| l.logo).unwrap_or(OverlayPlace {
            x,
            y,
            w: LOGO_WIDTH,
            opacity: 1.0,
        });
        let id = ClipId(p.alloc_id());
        p.clips.push(generated(
            id,
            track,
            Ns::ZERO,
            duration,
            ClipContent::Image {
                image: l.image.clone(),
                place,
                keys: Vec::new(),
                text: None,
                roll: None,
            },
        ));
    }
    normalize(&mut p);
    p
}

/// The layout of a short video as the user arranged it, to save for the
/// series: the place of the image on the "Logo" track and the style of the
/// first title on the "Captions" track (the tracks [`vertical_project`]
/// makes). `None` when neither is there.
pub fn layout_of(p: &Project) -> Option<ShortLayout> {
    let track = |name: &str| {
        p.tracks
            .iter()
            .find(|t| t.kind == TrackKind::Overlay && t.name == name)
            .map(|t| t.id)
    };
    let first = |name: &str| {
        let id = track(name)?;
        p.clips
            .iter()
            .filter(|c| c.track == id)
            .min_by_key(|c| c.timeline_start)
    };
    let logo = first("Logo").and_then(|c| match &c.content {
        ClipContent::Image { place, .. } => Some(*place),
        _ => None,
    });
    let caption = first("Captions").and_then(|c| match &c.content {
        ClipContent::Title { style, .. } => Some(*style),
        _ => None,
    });
    (logo.is_some() || caption.is_some()).then_some(ShortLayout { logo, caption })
}

/// A new overlay track on top.
fn new_overlay(p: &mut Project, name: &str) -> TrackId {
    let id = TrackId(p.alloc_id());
    p.tracks.insert(
        0,
        Track {
            id,
            kind: TrackKind::Overlay,
            name: name.to_string(),
            role: None,
            muted: false,
            solo: false,
            gain: 1.0,
        },
    );
    id
}

/// A title or image clip.
fn generated(id: ClipId, track: TrackId, start: Ns, duration: Ns, content: ClipContent) -> Clip {
    Clip {
        id,
        track,
        asset: AssetId::NONE,
        stream_index: None,
        source_in: Ns::ZERO,
        duration,
        timeline_start: start,
        gain: 1.0,
        fade_in: Ns::ZERO,
        fade_out: Ns::ZERO,
        link_group: None,
        label: None,
        content,
        speed: Default::default(),
        speed_audio: Default::default(),
        jl: Default::default(),
    }
}

/// `(scale, cx, cy)` at `t` into `clip` (see the module docs).
fn state(
    clip: &Clip,
    short: &Short,
    frame: (u32, u32),
    native: (u32, u32),
    old: Option<&Effect>,
    t: Ns,
) -> (f64, f64, f64) {
    let (vw, vh) = (f64::from(SIZE.0), f64::from(SIZE.1));
    let (nw, nh) = (f64::from(native.0.max(1)), f64::from(native.1.max(1)));
    let fit = (vw / nw).min(vh / nh);
    let fh = nh * fit;
    let oy = (vh - fh) / 2.0;
    let fill = vh / fh;
    // The short's window, fractions of the picture's width.
    let win = f64::from(crop_window_width(frame.0, frame.1)) / f64::from(frame.0.max(1));
    let bounds = crop_x_bounds(frame.0, frame.1);
    let x = crop_at(short, clip.timeline_start + t).clamp(bounds.0, bounds.1);
    let left = (x - win / 2.0).clamp(0.0, (1.0 - win).max(0.0));
    let (s0, cx0, cy0) = old.map_or((1.0, 0.5, 0.5), |z| state_at(z, t));
    let half = win / s0 / 2.0;
    let cx = cx0.clamp(left + half, (left + win - half).max(left + half));
    let hy = 1.0 / s0 / 2.0;
    let cy_pic = cy0.clamp(hy, (1.0 - hy).max(hy));
    let cy = (oy + cy_pic * fh) / vh;
    ((fill * s0).clamp(1.0, ZOOM_MAX), cx, cy)
}

/// The zoom of `clip` in the vertical project (its id is the caller's).
fn punch_in(
    clip: &Clip,
    short: &Short,
    frame: (u32, u32),
    native: (u32, u32),
    old: Option<&Effect>,
    id: EffectId,
) -> Effect {
    let len = clip.duration;
    let mut times = vec![Ns::ZERO, len];
    times.extend(
        short
            .crop
            .iter()
            .map(|k| k.at - clip.timeline_start)
            .filter(|t| *t > Ns::ZERO && *t < len),
    );
    if let Some(z) = old {
        let keyed: Vec<Ns> = [
            EffectParam::ZoomScale,
            EffectParam::ZoomX,
            EffectParam::ZoomY,
        ]
        .iter()
        .flat_map(|p| z.keys_of(*p).unwrap_or(&[]).iter().map(|k| k.at))
        .collect();
        if let (Some(a), Some(b)) = (keyed.iter().min(), keyed.iter().max()) {
            let (a, b) = ((*a).max(Ns::ZERO), (*b).min(len));
            let mut t = a;
            while t < b {
                times.push(t);
                t += STEP;
            }
            times.extend([a, b]);
        }
    }
    times.retain(|t| *t >= Ns::ZERO && *t <= len);
    times.sort();
    times.dedup();
    let samples: Vec<(Ns, (f64, f64, f64))> = times
        .iter()
        .map(|t| (*t, state(clip, short, frame, native, old, *t)))
        .collect();
    let first = samples[0].1;
    let mut e = Effect {
        id,
        owner: EffectOwner::Clip(clip.id),
        enabled: true,
        params: EffectParams::Zoom(ZoomParams {
            scale: first.0,
            cx: first.1,
            cy: first.2,
        }),
        keys: Vec::new(),
    };
    for (param, pick) in [
        (EffectParam::ZoomScale, 0usize),
        (EffectParam::ZoomX, 1),
        (EffectParam::ZoomY, 2),
    ] {
        let get = |s: &(f64, f64, f64)| match pick {
            0 => s.0,
            1 => s.1,
            _ => s.2,
        };
        let v0 = get(&first);
        if samples.iter().all(|(_, s)| (get(s) - v0).abs() < 1e-9) {
            continue;
        }
        let keys = samples
            .iter()
            .map(|(at, s)| Key {
                at: *at,
                value: get(s),
            })
            .collect();
        e.set_keys(param, keys);
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{CropKey, ShortId};
    use crate::testutil::{V1, clip, insert, project_with_assets, secs};

    fn short(crop: Vec<CropKey>) -> Short {
        Short {
            id: ShortId(1),
            name: "Big Pull".into(),
            range: Range::new(Ns::ZERO, secs(20)),
            crop,
            captions: None,
            hide_titles: false,
            created_by: crate::model::Author::User,
        }
    }

    fn base() -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(100, V1, secs(0), secs(20))]);
        p
    }

    fn zoom_of(p: &Project) -> &Effect {
        p.effects
            .iter()
            .find(|e| e.owner == EffectOwner::Clip(ClipId(100)))
            .unwrap()
    }

    #[test]
    fn the_crop_becomes_a_punch_in_that_fills_the_height() {
        let s = short(vec![
            CropKey {
                at: secs(0),
                x: 0.3,
            },
            CropKey {
                at: secs(10),
                x: 0.7,
            },
        ]);
        let p = vertical_project(&base(), &s, (1920, 1080), &[], 72, None, None);
        assert_eq!((p.settings.width, p.settings.height), SIZE);
        assert_eq!(p.metadata.title, "Big Pull");
        let z = zoom_of(&p);
        // 16:9 in 9:16: fitted 1080 x 607.5, so 1920 / 607.5 to fill.
        let (sc, cx, cy) = state_at(z, secs(5));
        assert!((sc - 1920.0 / 607.5).abs() < 1e-6, "{sc}");
        assert!((cx - 0.5).abs() < 1e-6, "halfway between the keys: {cx}");
        assert!((cy - 0.5).abs() < 1e-9);
        assert!((state_at(z, secs(0)).1 - 0.3).abs() < 1e-6);
        assert!((state_at(z, secs(15)).1 - 0.7).abs() < 1e-6);
        // The viewport is as wide as the short's window was.
        let vw = 1.0 / sc;
        let win = 608.0 / 1920.0;
        assert!((vw - win).abs() < 0.002, "{vw} vs {win}");
        crate::query::check_invariants(&p).unwrap();
    }

    #[test]
    fn captions_and_the_logo_go_on_their_own_tracks() {
        let cues = vec![
            (Range::new(secs(1), secs(3)), "we pull".to_string()),
            (Range::new(secs(2), secs(5)), "now".to_string()),
            (Range::new(secs(30), secs(31)), "past the end".to_string()),
        ];
        let logo = Logo {
            image: "/s/logo.png".into(),
            aspect: 2.0,
        };
        let p = vertical_project(
            &base(),
            &short(vec![]),
            (1920, 1080),
            &cues,
            72,
            Some(&logo),
            None,
        );
        let caps: Vec<&Clip> = p
            .clips
            .iter()
            .filter(|c| matches!(c.content, ClipContent::Title { .. }))
            .collect();
        assert_eq!(caps.len(), 2, "the one past the end is dropped");
        assert_eq!(caps[1].timeline_start, secs(3), "no overlap");
        let ClipContent::Title { style, .. } = &caps[0].content else {
            unreachable!()
        };
        assert_eq!(style.preset, TitlePreset::Caption);
        assert_eq!(style.size, 41);
        let img = p.clips.iter().find(|c| c.content.is_image()).unwrap();
        assert_eq!(img.duration, secs(20));
        let ClipContent::Image { place, .. } = &img.content else {
            unreachable!()
        };
        assert!((place.x + place.w / 2.0 - 0.5).abs() < 1e-9, "centred");
        assert_eq!(p.tracks[0].name, "Logo");
        assert_eq!(p.tracks[1].name, "Captions");
        crate::query::check_invariants(&p).unwrap();

        // The user moves the logo to the bottom, larger, and the captions
        // up: saved as the series' layout, the next short starts that way.
        let mut arranged = p.clone();
        for c in &mut arranged.clips {
            match &mut c.content {
                ClipContent::Image { place, .. } => {
                    *place = OverlayPlace {
                        x: 0.2,
                        y: 0.8,
                        w: 0.6,
                        opacity: 1.0,
                    };
                }
                ClipContent::Title { style, .. } => {
                    style.size = 60;
                    style.place = Some(crate::model::TitlePlace::from_fractions(0.5, 0.3));
                }
                _ => {}
            }
        }
        let layout = layout_of(&arranged).unwrap();
        assert_eq!(layout.logo.unwrap().w, 0.6);
        assert_eq!(layout.caption.unwrap().size, 60);
        let next = vertical_project(
            &base(),
            &short(vec![]),
            (1920, 1080),
            &cues,
            72,
            Some(&logo),
            Some(&layout),
        );
        assert_eq!(layout_of(&next), Some(layout));
        assert_eq!(layout_of(&base()), None, "no logo or captions: nothing");
    }
}
