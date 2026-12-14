//! `AddOverlay` and `EditOverlay`: still-image
//! clips on overlay tracks.
//!
//! An image overlay is a [`Clip`] whose content is [`ClipContent::Image`].
//! It is generated like a title (no asset, stream or source time), so move,
//! trim, split, duplicate, delete and the fade commands work on it as they do
//! on a title; slip and speed are rejected. This module adds the two
//! commands that are specific to it.

use crate::model::{
    AssetId, Clip, ClipContent, ClipId, OverlayKey, OverlayPlace, Project, TrackId, TrackKind,
};
use crate::time::{Ns, Range};

use super::{EditCommand, EditError, replace_clips};

/// The most position keys one overlay may have.
pub const MAX_OVERLAY_KEYS: usize = 256;
/// Longest image path, in bytes.
pub const MAX_IMAGE_PATH: usize = 4096;
/// Limits of a position: the picture may be partly or wholly off the frame
/// (a card slides in from outside), but not further than one frame away.
pub const POS_RANGE: std::ops::RangeInclusive<f64> = -1.0..=2.0;
/// Limits of the width, as a fraction of the frame width.
pub const WIDTH_RANGE: std::ops::RangeInclusive<f64> = 0.01..=2.0;

fn finite_in(v: f64, r: &std::ops::RangeInclusive<f64>) -> bool {
    v.is_finite() && r.contains(&v)
}

/// Checks an image overlay's content; also called for every clip by
/// `validate_clip`.
pub(super) fn check_image(
    image: &str,
    place: &OverlayPlace,
    keys: &[OverlayKey],
) -> Result<(), EditError> {
    if image.trim().is_empty() {
        return Err(EditError::InvalidArgument(
            "overlay image must not be empty",
        ));
    }
    if image.len() > MAX_IMAGE_PATH {
        return Err(EditError::InvalidArgument("overlay image path is too long"));
    }
    if !finite_in(place.x, &POS_RANGE) || !finite_in(place.y, &POS_RANGE) {
        return Err(EditError::InvalidArgument(
            "overlay x and y must be between -1 and 2 (fractions of the frame)",
        ));
    }
    if !finite_in(place.w, &WIDTH_RANGE) {
        return Err(EditError::InvalidArgument(
            "overlay width must be between 0.01 and 2 (a fraction of the frame width)",
        ));
    }
    if !finite_in(place.opacity, &(0.0..=1.0)) {
        return Err(EditError::InvalidArgument(
            "overlay opacity must be between 0 and 1",
        ));
    }
    check_keys(keys)
}

fn check_keys(keys: &[OverlayKey]) -> Result<(), EditError> {
    if keys.len() > MAX_OVERLAY_KEYS {
        return Err(EditError::Invalid(format!(
            "an overlay may have at most {MAX_OVERLAY_KEYS} position keys"
        )));
    }
    for k in keys {
        if k.at.0 < 0 || !k.at.is_sane() {
            return Err(EditError::InvalidArgument(
                "overlay key times must be zero or later (relative to the clip)",
            ));
        }
        if !finite_in(k.x, &POS_RANGE)
            || !finite_in(k.y, &POS_RANGE)
            || !finite_in(k.w, &WIDTH_RANGE)
        {
            return Err(EditError::InvalidArgument(
                "overlay key position or width is out of range",
            ));
        }
    }
    if keys.windows(2).any(|w| w[0].at >= w[1].at) {
        return Err(EditError::InvalidArgument(
            "overlay keys must be in strictly increasing time order",
        ));
    }
    Ok(())
}

pub(super) fn add_overlay(
    p: &mut Project,
    track: TrackId,
    range: Range,
    image: String,
    place: OverlayPlace,
    keys: Vec<OverlayKey>,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let t = p.track(track).ok_or(EditError::UnknownTrack(track))?;
    if t.kind != TrackKind::Overlay {
        return Err(EditError::Invalid(format!(
            "image overlays go on overlay tracks; {track} is not one"
        )));
    }
    check_image(&image, &place, &keys)?;
    let fps = p.settings.fps;
    let start = fps.frame_to_ns(fps.ns_to_frame_round(range.start));
    let end = fps.frame_to_ns(fps.ns_to_frame_round(range.end));
    if start.0 < 0 {
        return Err(EditError::Invalid(
            "time is before the start of the timeline; times must not be negative".to_string(),
        ));
    }
    if end <= start {
        return Err(EditError::InvalidArgument(
            "an overlay must be at least one frame long",
        ));
    }
    let timeline_end = p.timeline_duration();
    if start > timeline_end {
        return Err(EditError::Invalid(format!(
            "the overlay starts at {}, after the end of the timeline ({}); \
             start it at or before the end",
            start.to_clock(),
            timeline_end.to_clock()
        )));
    }
    if start != range.start {
        notes.push(format!(
            "overlay start snapped to the frame grid: {}",
            start.to_clock()
        ));
    }
    if let Some(other) = p
        .clips
        .iter()
        .filter(|c| c.track == track && c.is_title())
        .find(|c| c.timeline_start < end && start < c.timeline_start + c.duration)
    {
        return Err(EditError::Invalid(format!(
            "the overlay would overlap clip {} on {track}; use another overlay track",
            other.id
        )));
    }
    // Not `alloc_id`: a rejected command must leave `next_id` alone.
    let id = ClipId(p.next_id);
    let clip = Clip {
        id,
        track,
        asset: AssetId::NONE,
        stream_index: None,
        source_in: Ns::ZERO,
        duration: end - start,
        timeline_start: start,
        gain: 1.0,
        fade_in: Ns::ZERO,
        fade_out: Ns::ZERO,
        link_group: None,
        label: None,
        content: ClipContent::Image {
            image,
            place,
            keys,
            text: None,
            roll: None,
        },
        speed: Default::default(),
        speed_audio: Default::default(),
        jl: Default::default(),
    };
    replace_clips(p, Vec::new(), vec![clip])?;
    Ok(EditCommand::RemoveClips { ids: vec![id] })
}

pub(super) fn edit_overlay(
    p: &mut Project,
    clip: ClipId,
    image: Option<String>,
    place: Option<OverlayPlace>,
    keys: Option<Vec<OverlayKey>>,
) -> Result<EditCommand, EditError> {
    if image.is_none() && place.is_none() && keys.is_none() {
        return Err(EditError::Nothing(
            "no fields given (set image, place or keys)".to_string(),
        ));
    }
    let c = p.clip(clip).ok_or(EditError::UnknownClip(clip))?;
    let ClipContent::Image {
        image: old_image,
        place: old_place,
        keys: old_keys,
        text,
        roll,
    } = &c.content
    else {
        return Err(EditError::InvalidClip {
            clip,
            reason: "not an image overlay",
        });
    };
    // The PNG of a text overlay is drawn from its block; swapping it here
    // would leave the two out of step.
    if text.is_some() && image.as_ref().is_some_and(|i| i != old_image) {
        return Err(EditError::Invalid(format!(
            "{clip} is a text overlay; change its text (EditText), not its image"
        )));
    }
    if roll.is_some() && image.as_ref().is_some_and(|i| i != old_image) {
        return Err(EditError::Invalid(format!(
            "{clip} is a credit roll; change the roll (EditRoll), not its frames"
        )));
    }
    let (text, roll) = (text.clone(), roll.clone());
    let new_image = image.clone().unwrap_or_else(|| old_image.clone());
    let new_place = place.unwrap_or(*old_place);
    let new_keys = keys.clone().unwrap_or_else(|| old_keys.clone());
    check_image(&new_image, &new_place, &new_keys)?;
    if new_image == *old_image && new_place == *old_place && new_keys == *old_keys {
        return Err(EditError::Nothing(format!(
            "overlay {clip} already has that image, place and keys"
        )));
    }
    let inverse = EditCommand::EditOverlay {
        clip,
        image: image.as_ref().map(|_| old_image.clone()),
        place: place.as_ref().map(|_| *old_place),
        keys: keys.as_ref().map(|_| old_keys.clone()),
    };
    let c = p
        .clips
        .iter_mut()
        .find(|c| c.id == clip)
        .expect("checked above");
    c.content = ClipContent::Image {
        image: new_image,
        place: new_place,
        keys: new_keys,
        text,
        roll,
    };
    Ok(inverse)
}

/// `AddRoll`: an image overlay on the frame sequence, at the window's top.
pub(super) fn add_roll(
    p: &mut Project,
    track: TrackId,
    range: Range,
    roll: crate::textblock::Roll,
    image: String,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    roll.check().map_err(EditError::Invalid)?;
    let place = OverlayPlace {
        x: 0.0,
        y: roll.window.top / crate::textblock::REFERENCE_HEIGHT,
        w: 1.0,
        opacity: 1.0,
    };
    let inverse = add_overlay(p, track, range, image, place, Vec::new(), notes)?;
    let EditCommand::RemoveClips { ids } = &inverse else {
        unreachable!("add_overlay's inverse removes the clip it added");
    };
    let c = p
        .clips
        .iter_mut()
        .find(|c| c.id == ids[0])
        .expect("just added");
    if let ClipContent::Image { roll: r, .. } = &mut c.content {
        *r = Some(roll);
    }
    Ok(inverse)
}

/// `EditRoll`: a new roll and its frames; the place follows the window.
pub(super) fn edit_roll(
    p: &mut Project,
    clip: ClipId,
    roll: crate::textblock::Roll,
    image: String,
) -> Result<EditCommand, EditError> {
    roll.check().map_err(EditError::Invalid)?;
    let c = p.clip(clip).ok_or(EditError::UnknownClip(clip))?;
    let ClipContent::Image {
        image: old_image,
        place,
        keys,
        roll: Some(old_roll),
        ..
    } = &c.content
    else {
        return Err(EditError::InvalidClip {
            clip,
            reason: "not a credit roll",
        });
    };
    let new_place = OverlayPlace {
        y: roll.window.top / crate::textblock::REFERENCE_HEIGHT,
        ..*place
    };
    check_image(&image, &new_place, keys)?;
    if *old_roll == roll && *old_image == image {
        return Err(EditError::Nothing(format!("{clip} already has that roll")));
    }
    let inverse = EditCommand::EditRoll {
        clip,
        roll: old_roll.clone(),
        image: old_image.clone(),
    };
    let c = p
        .clips
        .iter_mut()
        .find(|c| c.id == clip)
        .expect("checked above");
    if let ClipContent::Image {
        image: i,
        place: pl,
        roll: r,
        ..
    } = &mut c.content
    {
        *i = image;
        *pl = new_place;
        *r = Some(roll);
    }
    Ok(inverse)
}

/// Checks a text overlay's block.
fn check_text_block(text: &crate::textblock::TextBlock) -> Result<(), EditError> {
    if text.lines.iter().all(|l| l.text.trim().is_empty()) {
        return Err(EditError::InvalidArgument("text must not be empty"));
    }
    text.check().map_err(EditError::Invalid)
}

/// `AddText`: an image overlay across the full width, carrying its block.
pub(super) fn add_text(
    p: &mut Project,
    track: TrackId,
    range: Range,
    text: crate::textblock::TextBlock,
    image: String,
    y: f64,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    check_text_block(&text)?;
    let place = OverlayPlace {
        x: 0.0,
        y,
        w: 1.0,
        opacity: 1.0,
    };
    let inverse = add_overlay(p, track, range, image, place, Vec::new(), notes)?;
    let EditCommand::RemoveClips { ids } = &inverse else {
        unreachable!("add_overlay's inverse removes the clip it added");
    };
    let c = p
        .clips
        .iter_mut()
        .find(|c| c.id == ids[0])
        .expect("just added");
    if let ClipContent::Image { text: t, .. } = &mut c.content {
        *t = Some(text);
    }
    Ok(inverse)
}

/// `EditText`: a new block and the PNG drawn from it.
pub(super) fn edit_text(
    p: &mut Project,
    clip: ClipId,
    text: crate::textblock::TextBlock,
    image: String,
) -> Result<EditCommand, EditError> {
    check_text_block(&text)?;
    let c = p.clip(clip).ok_or(EditError::UnknownClip(clip))?;
    let ClipContent::Image {
        image: old_image,
        place,
        keys,
        text: Some(old_text),
        ..
    } = &c.content
    else {
        return Err(EditError::InvalidClip {
            clip,
            reason: "not a text overlay",
        });
    };
    check_image(&image, place, keys)?;
    if *old_text == text && *old_image == image {
        return Err(EditError::Nothing(format!("{clip} already has that text")));
    }
    let inverse = EditCommand::EditText {
        clip,
        text: old_text.clone(),
        image: old_image.clone(),
    };
    let c = p
        .clips
        .iter_mut()
        .find(|c| c.id == clip)
        .expect("checked above");
    if let ClipContent::Image {
        image: i, text: t, ..
    } = &mut c.content
    {
        *i = image;
        *t = Some(text);
    }
    Ok(inverse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Executor;
    use crate::model::Author;
    use crate::query::check_invariants;
    use crate::testutil::*;

    fn base() -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(100, V1, secs(0), secs(60))]);
        p
    }

    fn place() -> OverlayPlace {
        OverlayPlace {
            x: 0.8,
            y: 0.05,
            w: 0.15,
            opacity: 0.4,
        }
    }

    fn add(start: i64, end: i64) -> EditCommand {
        EditCommand::AddOverlay {
            track: O1,
            range: Range::new(secs(start), secs(end)),
            image: "/img/logo.png".into(),
            place: place(),
            keys: Vec::new(),
        }
    }

    fn overlays(p: &Project) -> Vec<&Clip> {
        p.clips.iter().filter(|c| c.is_image()).collect()
    }

    #[test]
    fn add_overlay_round_trip_and_redo_ids() {
        let p = base();
        let after = assert_round_trip(&p, add(2, 10));
        let c = overlays(&after)[0];
        assert_eq!((c.timeline_start, c.duration), (secs(2), secs(8)));
        assert_eq!(c.asset, AssetId::NONE);
        assert!(c.is_title(), "generated clips share the title guards");
        check_invariants(&after).unwrap();

        let mut w = p.clone();
        let a = Executor::execute(&mut w, add(2, 10), Author::User).unwrap();
        Executor::execute(&mut w, a.inverse, Author::User).unwrap();
        Executor::execute(&mut w, a.command, Author::User).unwrap();
        assert_eq!(w.clips, after.clips);
    }

    #[test]
    fn add_overlay_validates() {
        let p = base();
        let bad_place = |f: fn(&mut OverlayPlace)| {
            let mut pl = place();
            f(&mut pl);
            EditCommand::AddOverlay {
                track: O1,
                range: Range::new(secs(0), secs(1)),
                image: "a.png".into(),
                place: pl,
                keys: Vec::new(),
            }
        };
        let key = |at: i64, w: f64| OverlayKey {
            at: secs(at),
            x: 0.1,
            y: 0.1,
            w,
        };
        let with_keys = |keys: Vec<OverlayKey>| EditCommand::AddOverlay {
            track: O1,
            range: Range::new(secs(0), secs(5)),
            image: "a.png".into(),
            place: place(),
            keys,
        };
        for bad in [
            bad_place(|p| p.opacity = 1.5),
            bad_place(|p| p.opacity = f64::NAN),
            bad_place(|p| p.w = 0.0),
            bad_place(|p| p.x = 9.0),
            EditCommand::AddOverlay {
                track: V1,
                range: Range::new(secs(0), secs(1)),
                image: "a.png".into(),
                place: place(),
                keys: Vec::new(),
            },
            EditCommand::AddOverlay {
                track: O1,
                range: Range::new(secs(1), secs(1)),
                image: "a.png".into(),
                place: place(),
                keys: Vec::new(),
            },
            EditCommand::AddOverlay {
                track: O1,
                range: Range::new(secs(0), secs(1)),
                image: " ".into(),
                place: place(),
                keys: Vec::new(),
            },
            with_keys(vec![key(2, 0.2), key(1, 0.2)]),
            with_keys(vec![key(1, 0.2), key(1, 0.3)]),
            with_keys(vec![key(1, 5.0)]),
        ] {
            let mut w = p.clone();
            assert!(bad.clone().apply(&mut w).is_err(), "{bad:?}");
            assert_eq!(w, p);
        }
    }

    #[test]
    fn overlapping_overlay_is_rejected() {
        let mut p = base();
        run(&mut p, add(2, 10));
        let before = p.clone();
        let err = add(5, 12).apply(&mut p).unwrap_err();
        assert!(err.to_string().contains("would overlap"), "{err}");
        assert_eq!(p, before);
    }

    #[test]
    fn edit_overlay_round_trip() {
        let mut p = base();
        run(&mut p, add(2, 10));
        let id = overlays(&p)[0].id;
        let new_place = OverlayPlace {
            x: 0.0,
            y: 0.0,
            w: 0.3,
            opacity: 1.0,
        };
        let keys = vec![
            OverlayKey {
                at: Ns::ZERO,
                x: -0.3,
                y: 0.0,
                w: 0.3,
            },
            OverlayKey {
                at: secs(1),
                x: 0.0,
                y: 0.0,
                w: 0.3,
            },
        ];
        let after = assert_round_trip(
            &p,
            EditCommand::EditOverlay {
                clip: id,
                image: Some("/img/other.png".into()),
                place: Some(new_place),
                keys: Some(keys.clone()),
            },
        );
        let ClipContent::Image {
            image,
            place,
            keys: k,
            ..
        } = &after.clip(id).unwrap().content
        else {
            panic!("not an image")
        };
        assert_eq!(image, "/img/other.png");
        assert_eq!(*place, new_place);
        assert_eq!(*k, keys);

        // Only the given fields change and undo restores only those.
        assert_round_trip(
            &p,
            EditCommand::EditOverlay {
                clip: id,
                image: None,
                place: Some(new_place),
                keys: None,
            },
        );
    }

    #[test]
    fn edit_overlay_rejects_nothing_wrong_clip_and_bad_values() {
        let mut p = base();
        run(&mut p, add(2, 10));
        let id = overlays(&p)[0].id;
        let before = p.clone();
        for bad in [
            EditCommand::EditOverlay {
                clip: id,
                image: None,
                place: None,
                keys: None,
            },
            EditCommand::EditOverlay {
                clip: id,
                image: None,
                place: Some(place()),
                keys: None,
            },
            EditCommand::EditOverlay {
                clip: ClipId(100),
                image: Some("x.png".into()),
                place: None,
                keys: None,
            },
            EditCommand::EditOverlay {
                clip: id,
                image: None,
                place: Some(OverlayPlace {
                    opacity: -1.0,
                    ..place()
                }),
                keys: None,
            },
        ] {
            assert!(bad.clone().apply(&mut p).is_err(), "{bad:?}");
            assert_eq!(p, before);
        }
    }

    #[test]
    fn overlay_trims_moves_and_fades_like_a_title() {
        let mut p = base();
        run(&mut p, add(2, 10));
        let id = overlays(&p)[0].id;
        assert_round_trip(
            &p,
            EditCommand::SetClipFades {
                clips: vec![id],
                fade_in: Some(secs(1)),
                fade_out: Some(secs(1)),
            },
        );
        assert_round_trip(
            &p,
            EditCommand::MoveClips {
                ids: vec![id],
                delta: secs(3),
                to_track: None,
            },
        );
        // Slip and speed do not apply.
        assert!(
            EditCommand::Slip {
                clip: id,
                delta: secs(1)
            }
            .apply(&mut p.clone())
            .is_err()
        );
    }

    #[test]
    fn place_at_follows_the_keys() {
        let pl = place();
        let keys = vec![
            OverlayKey {
                at: secs(1),
                x: 0.0,
                y: 0.0,
                w: 0.1,
            },
            OverlayKey {
                at: secs(3),
                x: 1.0,
                y: 0.5,
                w: 0.3,
            },
        ];
        assert_eq!(pl.at(&[], secs(1)), pl);
        assert_eq!(pl.at(&keys, secs(0)).x, 0.0);
        let mid = pl.at(&keys, secs(2));
        assert!((mid.x - 0.5).abs() < 1e-9 && (mid.y - 0.25).abs() < 1e-9);
        assert!((mid.w - 0.2).abs() < 1e-9 && mid.opacity == 0.4);
        assert_eq!(pl.at(&keys, secs(9)).x, 1.0);
    }

    // ---------------------------------------------- text overlays

    fn block(text: &str) -> crate::textblock::TextBlock {
        use crate::textblock::{FontSource, TextBlock, TextLine, TextStyle};
        TextBlock {
            styles: vec![TextStyle {
                font: FontSource::Family("TikTok Sans".into()),
                weight: 700,
                size: 92.0,
                colour: [255, 255, 255, 255],
                tracking: 0.0,
                outline: Some((2.0, [0, 0, 0, 190])),
                shadow: None,
            }],
            lines: text
                .lines()
                .map(|l| TextLine {
                    text: l.into(),
                    style: 0,
                    before: 0.0,
                    advance: 98.0,
                })
                .collect(),
            bottom: 0.0,
        }
    }

    fn add_text(start: i64, end: i64) -> EditCommand {
        EditCommand::AddText {
            track: O1,
            range: Range::new(secs(start), secs(end)),
            text: block("Thank You\nFor Watching!"),
            image: "/p/.vodsmith/text/a.png".into(),
            y: 700.0 / 1080.0,
        }
    }

    fn text_of(c: &Clip) -> Option<&crate::textblock::TextBlock> {
        match &c.content {
            ClipContent::Image { text, .. } => text.as_ref(),
            _ => None,
        }
    }

    #[test]
    fn add_text_round_trip_spans_the_frame_and_keeps_the_block() {
        let p = base();
        let after = assert_round_trip(&p, add_text(0, 30));
        let c = overlays(&after)[0];
        assert_eq!(text_of(c), Some(&block("Thank You\nFor Watching!")));
        let ClipContent::Image { place, image, .. } = &c.content else {
            panic!()
        };
        assert_eq!((place.x, place.w, place.opacity), (0.0, 1.0, 1.0));
        assert!((place.y - 700.0 / 1080.0).abs() < 1e-12);
        assert_eq!(image, "/p/.vodsmith/text/a.png");
        check_invariants(&after).unwrap();
        // It survives a save and load.
        let json = serde_json::to_string(&after.clips).unwrap();
        let back: Vec<Clip> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, after.clips);
    }

    #[test]
    fn edit_text_round_trip_and_its_guards() {
        let mut p = base();
        Executor::execute(&mut p, add_text(0, 30), Author::User).unwrap();
        let id = overlays(&p)[0].id;
        let after = assert_round_trip(
            &p,
            EditCommand::EditText {
                clip: id,
                text: block("Thanks!"),
                image: "/p/.vodsmith/text/b.png".into(),
            },
        );
        assert_eq!(text_of(after.clip(id).unwrap()), Some(&block("Thanks!")));

        // Empty text, the same text, and a plain image overlay are refused.
        let edit = |text, image: &str| EditCommand::EditText {
            clip: id,
            text,
            image: image.into(),
        };
        assert!(edit(block(" "), "/x.png").apply(&mut p.clone()).is_err());
        assert!(matches!(
            edit(block("Thank You\nFor Watching!"), "/p/.vodsmith/text/a.png")
                .apply(&mut p.clone()),
            Err(EditError::Nothing(_))
        ));
        let mut q = base();
        Executor::execute(&mut q, add(2, 10), Author::User).unwrap();
        let plain = overlays(&q)[0].id;
        assert!(
            EditCommand::EditText {
                clip: plain,
                text: block("x"),
                image: "/x.png".into()
            }
            .apply(&mut q.clone())
            .is_err()
        );
    }

    #[test]
    fn edit_overlay_moves_a_text_overlay_but_does_not_swap_its_picture() {
        let mut p = base();
        Executor::execute(&mut p, add_text(0, 30), Author::User).unwrap();
        let id = overlays(&p)[0].id;
        let moved = assert_round_trip(
            &p,
            EditCommand::EditOverlay {
                clip: id,
                image: None,
                place: Some(OverlayPlace {
                    x: 0.0,
                    y: 0.5,
                    w: 1.0,
                    opacity: 1.0,
                }),
                keys: None,
            },
        );
        assert!(
            text_of(moved.clip(id).unwrap()).is_some(),
            "the block stays"
        );
        let swap = EditCommand::EditOverlay {
            clip: id,
            image: Some("/img/logo.png".into()),
            place: None,
            keys: None,
        };
        assert!(swap.apply(&mut p.clone()).is_err());
    }

    // ------------------------------------------------ credit rolls

    fn roll() -> crate::textblock::Roll {
        crate::textblock::Roll {
            block: block("A\nB\nC"),
            window: crate::textblock::RollWindow::default(),
            frames: 1800,
        }
    }

    #[test]
    fn add_and_edit_roll_round_trip_and_follow_the_window() {
        let p = base();
        let add = EditCommand::AddRoll {
            track: O1,
            range: Range::new(secs(0), secs(30)),
            roll: roll(),
            image: "/p/.vodsmith/roll/a/%05d.png".into(),
        };
        let after = assert_round_trip(&p, add);
        let c = overlays(&after)[0].clone();
        let ClipContent::Image { place, roll: r, .. } = &c.content else {
            panic!()
        };
        assert_eq!(r.as_ref(), Some(&roll()));
        assert!(
            (place.y - 40.0 / 1080.0).abs() < 1e-12,
            "at the window's top"
        );
        assert_eq!((place.x, place.w), (0.0, 1.0));

        let mut moved = roll();
        moved.window.top = 100.0;
        let edited = assert_round_trip(
            &after,
            EditCommand::EditRoll {
                clip: c.id,
                roll: moved,
                image: "/p/.vodsmith/roll/b/%05d.png".into(),
            },
        );
        let ClipContent::Image { place, image, .. } = &edited.clip(c.id).unwrap().content else {
            panic!()
        };
        assert!((place.y - 100.0 / 1080.0).abs() < 1e-12);
        assert_eq!(image, "/p/.vodsmith/roll/b/%05d.png");
        // Its frames cannot be swapped by EditOverlay, and a bad roll is refused.
        assert!(
            EditCommand::EditOverlay {
                clip: c.id,
                image: Some("/x.png".into()),
                place: None,
                keys: None
            }
            .apply(&mut after.clone())
            .is_err()
        );
        let mut bad = roll();
        bad.frames = 1;
        assert!(
            EditCommand::EditRoll {
                clip: c.id,
                roll: bad,
                image: "/c/%05d.png".into()
            }
            .apply(&mut after.clone())
            .is_err()
        );
    }
}
