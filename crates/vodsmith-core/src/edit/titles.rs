//! `AddTitle` and `EditTitle`: generated text clips on overlay
//! tracks.
//!
//! A title is a [`Clip`] whose content is [`ClipContent::Title`]. It has no
//! asset, so move, trim, split, duplicate and delete work on it like on any
//! clip (the shared machinery pins `source_in` to zero and lets a trim
//! extend as far as the neighbours allow). Slip is rejected.

use crate::model::{AssetId, Clip, ClipContent, ClipId, Project, TitleStyle, TrackId, TrackKind};
use crate::time::{Ns, Range};

use super::{EditCommand, EditError, replace_clips};

/// Longest title text, in characters.
pub const MAX_TITLE_CHARS: usize = 500;
/// Allowed font sizes (pixels at 1080p).
pub const TITLE_SIZE_RANGE: std::ops::RangeInclusive<u32> = 8..=400;

fn check_text(text: &str) -> Result<(), EditError> {
    if text.trim().is_empty() {
        return Err(EditError::InvalidArgument("title text must not be empty"));
    }
    let n = text.chars().count();
    if n > MAX_TITLE_CHARS {
        return Err(EditError::Invalid(format!(
            "title text is too long ({n} characters, the limit is {MAX_TITLE_CHARS})"
        )));
    }
    Ok(())
}

fn check_style(style: &TitleStyle) -> Result<(), EditError> {
    if !TITLE_SIZE_RANGE.contains(&style.size) {
        return Err(EditError::InvalidArgument(
            "title size must be 8 to 400 pixels",
        ));
    }
    Ok(())
}

/// The title part of `validate_clip`.
pub(super) fn validate_title(
    p: &Project,
    c: &Clip,
    track_kind: TrackKind,
    frames: bool,
) -> Result<(), EditError> {
    let (text, style) = match &c.content {
        ClipContent::Title { text, style } => (text, style),
        ClipContent::Image {
            image, place, keys, ..
        } => {
            super::overlays::check_image(image, place, keys)?;
            return validate_generated(p, c, track_kind, frames);
        }
        ClipContent::Media => unreachable!("caller checked is_title"),
    };
    check_text(text)?;
    check_style(style)?;
    validate_generated(p, c, track_kind, frames)
}

/// The checks shared by the clips that have no asset (titles and image
/// overlays): overlay track, no source, positive frame-aligned times.
fn validate_generated(
    p: &Project,
    c: &Clip,
    track_kind: TrackKind,
    frames: bool,
) -> Result<(), EditError> {
    let invalid = |reason| EditError::InvalidClip { clip: c.id, reason };
    if track_kind != TrackKind::Overlay {
        return Err(EditError::TrackKindMismatch {
            clip: c.id,
            track: c.track,
            reason: "titles and images go on overlay tracks",
        });
    }
    if c.asset != AssetId::NONE || c.stream_index.is_some() || c.source_in != Ns::ZERO {
        return Err(invalid(
            "a title or image has no asset, stream or source_in",
        ));
    }
    if c.duration.0 <= 0 {
        return Err(invalid("duration must be positive"));
    }
    if c.timeline_start.0 < 0 {
        return Err(invalid("timeline_start must not be negative"));
    }
    for (field, t) in [
        ("timeline_start", c.timeline_start),
        ("duration", c.duration),
    ] {
        if frames && !p.settings.fps.is_aligned(t) {
            return Err(EditError::NotFrameAligned { clip: c.id, field });
        }
    }
    if c.fade_in.0 < 0 || c.fade_out.0 < 0 || c.fade_in + c.fade_out > c.duration {
        return Err(invalid("fades must be non-negative and fit in the clip"));
    }
    Ok(())
}

pub(super) fn add_title(
    p: &mut Project,
    track: TrackId,
    range: Range,
    text: String,
    style: TitleStyle,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let t = p.track(track).ok_or(EditError::UnknownTrack(track))?;
    if t.kind != TrackKind::Overlay {
        return Err(EditError::Invalid(format!(
            "titles go on overlay tracks; {track} is {} track",
            match t.kind {
                TrackKind::Video => "a video",
                TrackKind::Audio => "an audio",
                TrackKind::Overlay => "an overlay",
            }
        )));
    }
    let fps = p.settings.fps;
    let start = fps.frame_to_ns(fps.ns_to_frame_round(range.start));
    let end = fps.frame_to_ns(fps.ns_to_frame_round(range.end));
    if end <= start {
        return Err(EditError::InvalidArgument(
            "a title must be at least one frame long",
        ));
    }
    let timeline_end = p.timeline_duration();
    if start > timeline_end {
        return Err(EditError::Invalid(format!(
            "the title starts at {}, after the end of the timeline ({}); \
             start it at or before the end",
            start.to_clock(),
            timeline_end.to_clock()
        )));
    }
    if start != range.start {
        notes.push(format!(
            "title start snapped to the frame grid: {}",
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
            "the title would overlap title {} on {track}",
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
        content: ClipContent::Title { text, style },
        speed: Default::default(),
        speed_audio: Default::default(),
        jl: Default::default(),
    };
    replace_clips(p, Vec::new(), vec![clip])?;
    Ok(EditCommand::RemoveClips { ids: vec![id] })
}

pub(super) fn edit_title(
    p: &mut Project,
    clip: ClipId,
    text: Option<String>,
    style: Option<TitleStyle>,
) -> Result<EditCommand, EditError> {
    if text.is_none() && style.is_none() {
        return Err(EditError::Nothing(
            "no fields given (set text, style or size)".to_string(),
        ));
    }
    let c = p.clip(clip).ok_or(EditError::UnknownClip(clip))?;
    let ClipContent::Title {
        text: old_text,
        style: old_style,
    } = &c.content
    else {
        return Err(EditError::InvalidClip {
            clip,
            reason: "not a title",
        });
    };
    if let Some(t) = &text {
        check_text(t)?;
    }
    if let Some(s) = &style {
        check_style(s)?;
    }
    if text.as_ref().is_none_or(|t| t == old_text) && style.is_none_or(|s| s == *old_style) {
        return Err(EditError::Nothing(format!(
            "title {clip} already has that text, style and size"
        )));
    }
    let inverse = EditCommand::EditTitle {
        clip,
        text: text.as_ref().map(|_| old_text.clone()),
        style: style.as_ref().map(|_| *old_style),
    };
    let c = p
        .clips
        .iter_mut()
        .find(|c| c.id == clip)
        .expect("checked above");
    if let ClipContent::Title { text: t, style: s } = &mut c.content {
        if let Some(n) = text {
            *t = n;
        }
        if let Some(n) = style {
            *s = n;
        }
    }
    Ok(inverse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{Edge, Executor};
    use crate::model::{Author, TitlePreset};
    use crate::query::check_invariants;
    use crate::testutil::*;

    /// Assets plus a 60 s clip, so titles have a timeline to sit on.
    fn base() -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(100, V1, secs(0), secs(60))]);
        p
    }

    /// The title clips, in clip order.
    fn tl(p: &Project) -> Vec<&Clip> {
        p.clips.iter().filter(|c| c.is_title()).collect()
    }

    fn add(start: i64, end: i64) -> EditCommand {
        EditCommand::AddTitle {
            track: O1,
            range: Range::new(secs(start), secs(end)),
            text: "Boss fight".into(),
            style: TitleStyle::default(),
        }
    }

    #[test]
    fn add_title_round_trip_and_redo_ids() {
        let p = base();
        let after = assert_round_trip(&p, add(2, 5));
        let c = &tl(&after)[0];
        assert!(c.is_title());
        assert_eq!((c.timeline_start, c.duration), (secs(2), secs(3)));
        assert_eq!(c.asset, AssetId::NONE);

        // Redo replays the resolved command with the same id.
        let mut w = p.clone();
        let a = Executor::execute(&mut w, add(2, 5), Author::User).unwrap();
        Executor::execute(&mut w, a.inverse, Author::User).unwrap();
        Executor::execute(&mut w, a.command, Author::User).unwrap();
        assert_eq!(w.clips, after.clips);
    }

    #[test]
    fn add_title_rounds_to_frames_and_validates() {
        let p = base();
        let mut w = p.clone();
        let cmd = EditCommand::AddTitle {
            track: O1,
            range: Range::new(Ns(1_000_000_001), Ns(2_000_000_000)),
            text: "x".into(),
            style: TitleStyle::default(),
        };
        run(&mut w, cmd);
        assert_eq!(tl(&w)[0].timeline_start, secs(1));
        check_invariants(&w).unwrap();

        for bad in [
            EditCommand::AddTitle {
                track: V1,
                range: Range::new(secs(0), secs(1)),
                text: "x".into(),
                style: TitleStyle::default(),
            },
            EditCommand::AddTitle {
                track: O1,
                range: Range::new(secs(1), secs(1)),
                text: "x".into(),
                style: TitleStyle::default(),
            },
            EditCommand::AddTitle {
                track: O1,
                range: Range::new(secs(0), secs(1)),
                text: "  ".into(),
                style: TitleStyle::default(),
            },
            EditCommand::AddTitle {
                track: O1,
                range: Range::new(secs(0), secs(1)),
                text: "x".into(),
                style: TitleStyle {
                    size: 1,
                    ..TitleStyle::default()
                },
            },
            EditCommand::AddTitle {
                track: TrackId(99),
                range: Range::new(secs(0), secs(1)),
                text: "x".into(),
                style: TitleStyle::default(),
            },
        ] {
            let mut w = p.clone();
            assert!(bad.clone().apply(&mut w).is_err(), "{bad:?}");
            assert_eq!(w, p);
        }
    }

    #[test]
    fn overlapping_title_is_rejected() {
        let mut p = base();
        run(&mut p, add(2, 5));
        let before = p.clone();
        let err = add(4, 6).apply(&mut p).unwrap_err();
        assert!(err.to_string().contains("would overlap title"), "{err}");
        assert_eq!(p, before);
    }

    #[test]
    fn edit_title_round_trip() {
        let mut p = base();
        run(&mut p, add(2, 5));
        let id = tl(&p)[0].id;
        let new_style = TitleStyle {
            preset: TitlePreset::Top,
            size: 90,
            place: None,
        };
        for cmd in [
            EditCommand::EditTitle {
                clip: id,
                text: Some("New".into()),
                style: None,
            },
            EditCommand::EditTitle {
                clip: id,
                text: None,
                style: Some(new_style),
            },
            EditCommand::EditTitle {
                clip: id,
                text: Some("Both".into()),
                style: Some(new_style),
            },
        ] {
            let after = assert_round_trip(&p, cmd);
            assert!(tl(&after)[0].content != tl(&p)[0].content);
        }
        let mut w = p.clone();
        for bad in [
            EditCommand::EditTitle {
                clip: id,
                text: None,
                style: None,
            },
            EditCommand::EditTitle {
                clip: id,
                text: Some("Boss fight".into()),
                style: None,
            },
            EditCommand::EditTitle {
                clip: id,
                text: Some("".into()),
                style: None,
            },
            EditCommand::EditTitle {
                clip: ClipId(99),
                text: Some("a".into()),
                style: None,
            },
        ] {
            assert!(bad.apply(&mut w).is_err());
        }
        insert(&mut w, vec![clip(30, V1, secs(60), secs(2))]);
        assert!(matches!(
            EditCommand::EditTitle {
                clip: ClipId(30),
                text: Some("a".into()),
                style: None
            }
            .apply(&mut w),
            Err(EditError::InvalidClip { .. })
        ));
    }

    #[test]
    fn title_moves_trims_splits_duplicates() {
        let mut p = base();
        run(&mut p, add(2, 5));
        let id = tl(&p)[0].id;
        for cmd in [
            EditCommand::MoveClips {
                ids: vec![id],
                delta: secs(3),
                to_track: None,
            },
            EditCommand::Trim {
                clip: id,
                edge: Edge::Out,
                to: secs(20),
                ripple: false,
            },
            EditCommand::Trim {
                clip: id,
                edge: Edge::In,
                to: secs(0),
                ripple: false,
            },
            EditCommand::Trim {
                clip: id,
                edge: Edge::In,
                to: secs(3),
                ripple: false,
            },
            EditCommand::Split {
                at: secs(3),
                clips: None,
            },
            EditCommand::Duplicate {
                ids: vec![id],
                at: Some(secs(10)),
            },
        ] {
            let after = assert_round_trip(&p, cmd.clone());
            for c in after.clips.iter().filter(|c| c.is_title()) {
                assert_eq!(c.source_in, Ns::ZERO, "{cmd:?}");
                assert!(c.is_title());
            }
        }
        let after = assert_round_trip(
            &p,
            EditCommand::Trim {
                clip: id,
                edge: Edge::Out,
                to: secs(20),
                ripple: false,
            },
        );
        assert_eq!(tl(&after)[0].duration, secs(18));
        let after = assert_round_trip(
            &p,
            EditCommand::Trim {
                clip: id,
                edge: Edge::In,
                to: secs(0),
                ripple: false,
            },
        );
        assert_eq!(tl(&after)[0].timeline_start, secs(0));
        // Split halves keep the same text.
        let after = assert_round_trip(
            &p,
            EditCommand::Split {
                at: secs(3),
                clips: None,
            },
        );
        assert_eq!(tl(&after).len(), 2);
        assert_eq!(tl(&after)[0].content, tl(&after)[1].content);
        assert!(matches!(
            EditCommand::Slip {
                clip: id,
                delta: secs(1)
            }
            .apply(&mut p.clone()),
            Err(EditError::InvalidClip { .. })
        ));
        assert_round_trip(&p, EditCommand::RippleDeleteClips { ids: vec![id] });
        assert_round_trip(&p, EditCommand::Lift { ids: vec![id] });
    }

    #[test]
    fn title_serde_and_migration() {
        let mut p = base();
        run(&mut p, add(2, 5));
        let json = serde_json::to_string(&p).unwrap();
        assert!(json.contains("\"kind\":\"title\""));
        assert!(json.contains("\"preset\":\"lower_third\""));
        assert_eq!(serde_json::from_str::<Project>(&json).unwrap(), p);
    }

    #[test]
    fn add_title_checks_before_building_a_clip() {
        let mut p = base();
        // Video track: friendly kind message, no clip id.
        let e = EditCommand::AddTitle {
            track: V1,
            range: Range::new(secs(1), secs(2)),
            text: "x".into(),
            style: TitleStyle::default(),
        }
        .apply(&mut p)
        .unwrap_err();
        assert!(e.to_string().contains("titles go on overlay tracks"), "{e}");
        // Negative start (V14).
        let e = add(-1, 2).apply(&mut p).unwrap_err();
        assert!(e.to_string().contains("before the start"), "{e}");
        // Too large (V15).
        let e = EditCommand::AddTitle {
            track: O1,
            range: Range::new(secs(1), Ns(i64::MAX)),
            text: "x".into(),
            style: TitleStyle::default(),
        }
        .apply(&mut p)
        .unwrap_err();
        assert!(e.to_string().contains("too large"), "{e}");
        // Past the end (V16); start == end is allowed.
        let e = add(61, 62).apply(&mut p).unwrap_err();
        assert!(e.to_string().contains("after the end"), "{e}");
        assert!(add(60, 62).apply(&mut p).is_ok());
    }

    #[test]
    fn title_text_limit_and_noop_messages() {
        let mut p = base();
        let e = EditCommand::AddTitle {
            track: O1,
            range: Range::new(secs(1), secs(2)),
            text: "z".repeat(501),
            style: TitleStyle::default(),
        }
        .apply(&mut p)
        .unwrap_err();
        assert!(
            e.to_string().contains("501 characters, the limit is 500"),
            "{e}"
        );
        run(&mut p, add(2, 5));
        let id = tl(&p)[0].id;
        let e = EditCommand::EditTitle {
            clip: id,
            text: None,
            style: None,
        }
        .apply(&mut p)
        .unwrap_err();
        assert!(e.to_string().contains("no fields given"), "{e}");
        let e = EditCommand::EditTitle {
            clip: id,
            text: Some("Boss fight".into()),
            style: None,
        }
        .apply(&mut p)
        .unwrap_err();
        assert!(e.to_string().contains("already has that text"), "{e}");
    }

    #[test]
    fn add_title_notes_and_summary_show_the_snapped_start() {
        let mut p = base();
        let a = run(
            &mut p,
            EditCommand::AddTitle {
                track: O1,
                range: Range::new(Ns(6_001_000_000), secs(8)),
                text: "x".into(),
                style: TitleStyle::default(),
            },
        );
        assert_eq!(a.summary, "Add title \"x\" at 0:00:06.000");
        assert!(
            a.notes.iter().any(|n| n.contains("snapped")),
            "{:?}",
            a.notes
        );
    }
}
