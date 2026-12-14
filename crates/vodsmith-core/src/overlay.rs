//! Image overlay presets: watermark, corner
//! card and subscribe card. They are plain data (a place and position keys)
//! that `AddOverlay` stores, so the editor, the CLI and the agent all place
//! them the same way and the result is editable like any overlay.

use crate::edit::EditCommand;
use crate::model::{OverlayKey, OverlayPlace, Project, TrackId, TrackKind};
use crate::thumblayout::Anchor;
use crate::time::{Ns, Range};

/// Gap between a preset image and the frame edge, as a fraction of the frame
/// width (the same absolute gap is used vertically).
pub const MARGIN: f64 = 0.02;

/// A frame corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Corner {
    TopLeft,
    #[default]
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Corner::TopLeft => "top-left",
            Corner::TopRight => "top-right",
            Corner::BottomLeft => "bottom-left",
            Corner::BottomRight => "bottom-right",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Corner::TopLeft => "Top left",
            Corner::TopRight => "Top right",
            Corner::BottomLeft => "Bottom left",
            Corner::BottomRight => "Bottom right",
        }
    }

    /// The same point among the thumbnail layout's nine.
    pub fn anchor(self) -> Anchor {
        match self {
            Corner::TopLeft => Anchor::TopLeft,
            Corner::TopRight => Anchor::TopRight,
            Corner::BottomLeft => Anchor::BottomLeft,
            Corner::BottomRight => Anchor::BottomRight,
        }
    }
}

impl std::str::FromStr for Corner {
    type Err = String;
    fn from_str(s: &str) -> Result<Corner, String> {
        let want = s.trim().to_ascii_lowercase().replace('_', "-");
        Corner::ALL
            .into_iter()
            .find(|c| c.name() == want)
            .ok_or_else(|| {
                format!("unknown corner {s:?} (top-left, top-right, bottom-left or bottom-right)")
            })
    }
}

/// What a preset adds.
#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub place: OverlayPlace,
    pub keys: Vec<OverlayKey>,
    /// Suggested fade at both ends.
    pub fade: Ns,
}

/// The default watermark width (fraction of the frame width).
pub const WATERMARK_WIDTH: f64 = 0.12;
/// The default watermark opacity.
pub const WATERMARK_OPACITY: f64 = 0.35;
/// The default corner card width.
pub const CARD_WIDTH: f64 = 0.22;
/// The default time a card takes to slide in, and to slide out.
pub const CARD_SLIDE: Ns = Ns(500_000_000);

/// Where an image `w` wide sits in `corner`, with the margin. `aspect` is
/// width over height of the picture; `frame` is the frame's width over its
/// height. The bottom corners need the height, which follows from both.
pub fn corner_xy(corner: Corner, w: f64, aspect: f64, frame_aspect: f64) -> (f64, f64) {
    anchor_xy(corner.anchor(), w, aspect, frame_aspect)
}

/// Where an image `w` wide sits at `anchor`, one of the thumbnail layout's
/// nine points (the same position helper): against the edge with the
/// margin, or centred. Conventions as [`corner_xy`].
pub fn anchor_xy(anchor: Anchor, w: f64, aspect: f64, frame_aspect: f64) -> (f64, f64) {
    let h = w * frame_aspect / aspect.max(1e-6);
    let (ax, ay) = anchor.fraction();
    let my = MARGIN * frame_aspect;
    (
        MARGIN + ax * (1.0 - 2.0 * MARGIN - w),
        my + ay * (1.0 - 2.0 * my - h),
    )
}

/// The anchor an image at `(x, y)`, `w` wide, sits at, if it sits at one
/// (to light that point in the position grid).
pub fn anchor_at(x: f64, y: f64, w: f64, aspect: f64, frame_aspect: f64) -> Option<Anchor> {
    Anchor::ALL.into_iter().find(|a| {
        let (ax, ay) = anchor_xy(*a, w, aspect, frame_aspect);
        (ax - x).abs() < 1e-3 && (ay - y).abs() < 1e-3
    })
}

/// A watermark: small, low opacity, in a corner, for as long as the clip
/// lasts (the caller gives it the whole episode).
pub fn watermark(corner: Corner, aspect: f64, frame_aspect: f64) -> Preset {
    let (x, y) = corner_xy(corner, WATERMARK_WIDTH, aspect, frame_aspect);
    Preset {
        place: OverlayPlace {
            x,
            y,
            w: WATERMARK_WIDTH,
            opacity: WATERMARK_OPACITY,
        },
        keys: Vec::new(),
        fade: Ns::ZERO,
    }
}

/// A card that slides in from the nearest side edge over `slide`, stays, and
/// slides out over `slide` before the clip ends. `duration` is the clip's.
/// The slide is shortened so the two always fit.
pub fn corner_card(
    corner: Corner,
    width: f64,
    duration: Ns,
    slide: Ns,
    aspect: f64,
    frame_aspect: f64,
) -> Preset {
    card_at(
        corner.anchor(),
        width,
        duration,
        slide,
        aspect,
        frame_aspect,
    )
}

/// [`corner_card`] at any of the nine anchors: a card in the middle column
/// slides in from the nearer of the top and bottom edges instead.
pub fn card_at(
    anchor: Anchor,
    width: f64,
    duration: Ns,
    slide: Ns,
    aspect: f64,
    frame_aspect: f64,
) -> Preset {
    let (x, y) = anchor_xy(anchor, width, aspect, frame_aspect);
    let h = width * frame_aspect / aspect.max(1e-6);
    let slide = Ns(slide.0.clamp(0, duration.0 / 2));
    let (ax, ay) = anchor.fraction();
    let off = |at: Ns| {
        let (ox, oy) = if ax < 0.5 {
            (-width, y)
        } else if ax > 0.5 {
            (1.0, y)
        } else if ay < 0.5 {
            (x, -h)
        } else {
            (x, 1.0)
        };
        OverlayKey {
            at,
            x: ox,
            y: oy,
            w: width,
        }
    };
    let on = |at: Ns| OverlayKey { at, x, y, w: width };
    let keys = if slide.0 == 0 {
        Vec::new()
    } else {
        vec![
            off(Ns::ZERO),
            on(slide),
            on(duration - slide),
            off(duration),
        ]
    };
    Preset {
        place: OverlayPlace {
            x,
            y,
            w: width,
            opacity: 1.0,
        },
        keys,
        fade: Ns::ZERO,
    }
}

/// The first overlay track with no clip inside `range`, if there is one.
pub fn free_overlay_track(p: &Project, range: Range) -> Option<TrackId> {
    p.tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Overlay)
        .find(|t| {
            !p.clips.iter().any(|c| {
                c.track == t.id && c.timeline_start < range.end && range.start < c.timeline_end()
            })
        })
        .map(|t| t.id)
}

/// The command that places an overlay: on `track` if given, else on the first
/// overlay track that is free over `range`, else (one undo step) on a new
/// overlay track below the others, which an `AddTrack` in a `Batch` makes. A
/// batch's `AddTrack` takes `p.next_id`, so the overlay's track id is known.
pub fn add_command(
    p: &Project,
    track: Option<TrackId>,
    range: Range,
    image: String,
    place: OverlayPlace,
    keys: Vec<OverlayKey>,
) -> EditCommand {
    let add = |track| EditCommand::AddOverlay {
        track,
        range,
        image: image.clone(),
        place,
        keys: keys.clone(),
    };
    if let Some(t) = track.or_else(|| free_overlay_track(p, range)) {
        return add(t);
    }
    let overlays = p
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Overlay)
        .count();
    let index = p
        .tracks
        .iter()
        .rposition(|t| t.kind == TrackKind::Overlay)
        .map_or(0, |i| i + 1);
    EditCommand::Batch {
        commands: vec![
            EditCommand::AddTrack {
                kind: TrackKind::Overlay,
                name: format!("Overlay {}", overlays + 1),
                role: None,
                index: Some(index),
            },
            add(TrackId(p.next_id)),
        ],
    }
}

/// The command that places a styled text overlay: `text` drawn to
/// `image`, across the frame with its top at `y`, on the first overlay track
/// that is free over `range` (else on a new one, as [`add_command`] does),
/// and faded in over `fade_in`. One undo step either way.
pub fn add_text_command(
    p: &Project,
    range: Range,
    text: crate::textblock::TextBlock,
    image: String,
    y: f64,
    fade_in: crate::time::Ns,
) -> EditCommand {
    let mut commands = Vec::new();
    let mut next = p.next_id;
    let track = match free_overlay_track(p, range) {
        Some(t) => t,
        None => {
            let overlays = p
                .tracks
                .iter()
                .filter(|t| t.kind == TrackKind::Overlay)
                .count();
            let index = p
                .tracks
                .iter()
                .rposition(|t| t.kind == TrackKind::Overlay)
                .map_or(0, |i| i + 1);
            commands.push(EditCommand::AddTrack {
                kind: TrackKind::Overlay,
                name: format!("Overlay {}", overlays + 1),
                role: None,
                index: Some(index),
            });
            next += 1;
            TrackId(p.next_id)
        }
    };
    commands.push(EditCommand::AddText {
        track,
        range,
        text,
        image,
        y,
    });
    if fade_in.0 > 0 {
        // The clip takes the next id, after the track's when one is added.
        commands.push(EditCommand::SetClipFades {
            clips: vec![crate::model::ClipId(next)],
            fade_in: Some(fade_in),
            fade_out: None,
        });
    }
    if commands.len() == 1 {
        commands.pop().expect("one command")
    } else {
        EditCommand::Batch { commands }
    }
}

/// The command that places a credit roll: on the first overlay
/// track free over `range`, else on a new one (one undo step).
pub fn add_roll_command(
    p: &Project,
    range: Range,
    roll: crate::textblock::Roll,
    image: String,
) -> EditCommand {
    let add = |track| EditCommand::AddRoll {
        track,
        range,
        roll: roll.clone(),
        image: image.clone(),
    };
    if let Some(t) = free_overlay_track(p, range) {
        return add(t);
    }
    let overlays = p
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Overlay)
        .count();
    let index = p
        .tracks
        .iter()
        .rposition(|t| t.kind == TrackKind::Overlay)
        .map_or(0, |i| i + 1);
    EditCommand::Batch {
        commands: vec![
            EditCommand::AddTrack {
                kind: TrackKind::Overlay,
                name: format!("Overlay {}", overlays + 1),
                role: None,
                index: Some(index),
            },
            add(TrackId(p.next_id)),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    #[test]
    fn corners_keep_the_margin() {
        // A square logo on a 16:9 frame.
        let fa = 16.0 / 9.0;
        let (x, y) = corner_xy(Corner::TopLeft, 0.1, 1.0, fa);
        assert!((x - MARGIN).abs() < 1e-9 && (y - MARGIN * fa).abs() < 1e-9);
        let (x, y) = corner_xy(Corner::BottomRight, 0.1, 1.0, fa);
        // Right edge at 1 - margin; bottom edge likewise.
        assert!((x + 0.1 - (1.0 - MARGIN)).abs() < 1e-9);
        assert!((y + 0.1 * fa - (1.0 - MARGIN * fa)).abs() < 1e-9);
    }

    #[test]
    fn the_nine_anchors_match_the_corners_and_centre() {
        let fa = 9.0 / 16.0;
        assert_eq!(
            anchor_xy(Anchor::BottomRight, 0.2, 2.0, fa),
            corner_xy(Corner::BottomRight, 0.2, 2.0, fa)
        );
        let (x, y) = anchor_xy(Anchor::Center, 0.2, 2.0, fa);
        let h = 0.2 * fa / 2.0;
        assert!((x + 0.1 - 0.5).abs() < 1e-9 && (y + h / 2.0 - 0.5).abs() < 1e-9);
        assert_eq!(anchor_at(x, y, 0.2, 2.0, fa), Some(Anchor::Center));
        assert_eq!(anchor_at(x + 0.05, y, 0.2, 2.0, fa), None);
        // A centre-column card slides in from the nearer edge, top or bottom.
        let c = card_at(Anchor::BottomCenter, 0.2, secs(6), secs(1), 2.0, fa);
        assert_eq!((c.keys[0].x, c.keys[0].y), (c.place.x, 1.0));
    }

    #[test]
    fn watermark_is_faint_and_static() {
        let w = watermark(Corner::BottomRight, 2.0, 16.0 / 9.0);
        assert_eq!(w.place.opacity, WATERMARK_OPACITY);
        assert!(w.keys.is_empty());
        assert!(w.place.x + w.place.w <= 1.0);
    }

    #[test]
    fn corner_card_slides_in_and_out() {
        let d = secs(6);
        let c = corner_card(Corner::BottomRight, 0.2, d, secs(1), 2.0, 16.0 / 9.0);
        assert_eq!(c.keys.len(), 4);
        // Off the right edge, in place, in place, off again.
        assert_eq!(c.keys[0].x, 1.0);
        assert_eq!(c.keys[1].x, c.place.x);
        assert_eq!(c.keys[2].at, secs(5));
        assert_eq!(c.keys[3].at, d);
        assert_eq!(c.keys[3].x, 1.0);
        let l = corner_card(Corner::TopLeft, 0.2, d, secs(1), 2.0, 16.0 / 9.0);
        assert_eq!(l.keys[0].x, -0.2);
        // A short card shortens the slide so the keys stay ordered.
        let s = corner_card(Corner::TopLeft, 0.2, secs(1), secs(5), 2.0, 16.0 / 9.0);
        assert!(s.keys.windows(2).all(|w| w[0].at <= w[1].at));
        assert_eq!(s.keys[1].at, Ns(500_000_000));
    }

    #[test]
    fn free_track_skips_busy_ones() {
        let mut p = project_with_assets();
        let r = Range::new(secs(0), secs(10));
        assert_eq!(free_overlay_track(&p, r), Some(O1));
        let mut c = clip(300, O1, secs(2), secs(2));
        c.asset = crate::model::AssetId::NONE;
        p.clips.push(c);
        assert_eq!(free_overlay_track(&p, r), None);
        assert_eq!(
            free_overlay_track(&p, Range::new(secs(5), secs(8))),
            Some(O1)
        );
    }

    #[test]
    fn a_busy_track_gets_a_new_one_in_the_same_undo_step() {
        use crate::edit::Executor;
        use crate::model::Author;
        let mut p = project_with_assets();
        let place = OverlayPlace {
            x: 0.1,
            y: 0.1,
            w: 0.1,
            opacity: 1.0,
        };
        let r = Range::new(secs(0), secs(5));
        let go = |p: &mut Project| {
            let cmd = add_command(p, None, r, "/i/a.png".into(), place, Vec::new());
            Executor::execute(p, cmd, Author::User).unwrap()
        };
        let a = go(&mut p);
        // The first one used the free default track: no new track.
        assert_eq!(p.tracks.len(), 4);
        let before = p.clone();
        let b = go(&mut p);
        assert_eq!(p.tracks.len(), 5);
        let new = p.tracks.iter().find(|t| t.name == "Overlay 2").unwrap().id;
        let overlays: Vec<_> = p.clips.iter().filter(|c| c.is_image()).collect();
        assert_eq!(overlays.len(), 2);
        assert!(overlays.iter().any(|c| c.track == new));
        crate::query::check_invariants(&p).unwrap();
        // One undo takes back the clip and the track; redo puts both back.
        let mut w = p.clone();
        Executor::execute(&mut w, b.inverse, Author::User).unwrap();
        assert_eq!((w.tracks.len(), w.clips.len()), (4, before.clips.len()));
        Executor::execute(&mut w, b.command, Author::User).unwrap();
        assert_eq!(w.tracks, p.tracks);
        assert_eq!(w.clips, p.clips);
        let _ = a;
    }

    #[test]
    fn corner_names_parse() {
        for c in Corner::ALL {
            assert_eq!(c.name().parse::<Corner>().unwrap(), c);
        }
        assert_eq!("top_left".parse::<Corner>().unwrap(), Corner::TopLeft);
        assert!("middle".parse::<Corner>().is_err());
    }

    #[test]
    fn a_text_overlay_is_one_undo_step_with_its_fade_in() {
        use crate::edit::Executor;
        use crate::model::{Author, ClipContent};
        use crate::textblock::{FontSource, TextBlock, TextLine, TextStyle};
        let block = TextBlock {
            styles: vec![TextStyle {
                font: FontSource::Family("TikTok Sans".into()),
                weight: 700,
                size: 92.0,
                colour: [255, 255, 255, 255],
                tracking: 0.0,
                outline: None,
                shadow: None,
            }],
            lines: vec![TextLine {
                text: "Thank You".into(),
                style: 0,
                before: 0.0,
                advance: 98.0,
            }],
            bottom: 0.0,
        };
        for with_track in [true, false] {
            let mut p = project_with_assets();
            insert(&mut p, vec![clip(100, V1, secs(0), secs(30))]);
            if !with_track {
                p.tracks.retain(|t| t.kind != TrackKind::Overlay);
            }
            let before = p.clone();
            let cmd = add_text_command(
                &p,
                Range::new(secs(0), secs(30)),
                block.clone(),
                "/t.png".into(),
                0.65,
                crate::time::Ns(1_250_000_000),
            );
            let applied = Executor::execute(&mut p, cmd, Author::User).unwrap();
            let c = p
                .clips
                .iter()
                .find(|c| matches!(&c.content, ClipContent::Image { text: Some(_), .. }))
                .expect("the text overlay");
            // Snapped to the project's frames (75 at 60 fps).
            let want = p.settings.fps.snap(crate::time::Ns(1_250_000_000));
            assert_eq!(c.fade_in, want, "with_track {with_track}");
            Executor::execute(&mut p, applied.inverse, Author::User).unwrap();
            assert_eq!(p.clips, before.clips, "one undo removes it all");
            assert_eq!(p.tracks, before.tracks);
        }
    }
}
