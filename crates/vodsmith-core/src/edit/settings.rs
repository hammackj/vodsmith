//! `SetProjectSettings`: the project's fps and output size.
//!
//! Rule for fps (decision Q9 only defaults the settings to the first
//! recording): a new fps is accepted only while the timeline has no clips and
//! no markers, because every stored time sits on the frame grid of the old
//! fps. Re-snapping would silently move cuts, so it is refused instead. The
//! size can change at any time (it does not affect the grid). Limits match
//! `vodsmith new`: fps 1..=240 (stored reduced), even sizes, long side at most
//! 7680 and short side at most 4320.
//!
//! The inverse restores the previous fps, size and `explicit` flag exactly.

use crate::model::{Project, ProxyCodec};
use crate::time::FrameRate;

use super::{EditCommand, EditError};

pub const MAX_LONG_SIDE: u32 = 7680;
pub const MAX_SHORT_SIDE: u32 = 4320;
pub const MIN_FPS: u32 = 1;
pub const MAX_FPS: u32 = 240;

/// `SetProjectFont`: the project's own font, or none (the app's
/// default). A name is trimmed; an empty one counts as none.
pub fn set_project_font(p: &mut Project, font: Option<String>) -> Result<EditCommand, EditError> {
    let font = font.map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
    if font.as_ref().is_some_and(|f| f.len() > 200) {
        return Err(EditError::InvalidArgument("the font name is too long"));
    }
    let old = std::mem::replace(&mut p.settings.font, font);
    Ok(EditCommand::SetProjectFont { font: old })
}

/// Validates an fps (positive, 1 to 240) and returns it reduced.
pub fn check_fps(fps: FrameRate) -> Result<FrameRate, EditError> {
    if !fps.is_valid() {
        return Err(EditError::InvalidArgument(
            "the frame rate must be positive",
        ));
    }
    let r = fps.reduced();
    let (num, den) = (u64::from(r.num), u64::from(r.den));
    if num < u64::from(MIN_FPS) * den {
        return Err(EditError::Invalid(format!(
            "frame rate {}/{} is below the minimum of {MIN_FPS} fps",
            r.num, r.den
        )));
    }
    if num > u64::from(MAX_FPS) * den {
        return Err(EditError::Invalid(format!(
            "frame rate {}/{} is above the maximum of {MAX_FPS} fps",
            r.num, r.den
        )));
    }
    Ok(r)
}

/// Validates an output size: at least 2, even, within the 8K limits.
pub fn check_size(width: u32, height: u32) -> Result<(), EditError> {
    if width < 2 || height < 2 {
        return Err(EditError::InvalidArgument(
            "width and height must be at least 2",
        ));
    }
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(EditError::Invalid(format!(
            "size {width}x{height} must have an even width and height (the encoder needs even sizes)"
        )));
    }
    if width.max(height) > MAX_LONG_SIDE || width.min(height) > MAX_SHORT_SIDE {
        return Err(EditError::Invalid(format!(
            "size {width}x{height} is above the maximum of {MAX_LONG_SIDE}x{MAX_SHORT_SIDE} (either orientation)"
        )));
    }
    Ok(())
}

pub(super) fn set_project_settings(
    p: &mut Project,
    fps: Option<FrameRate>,
    width: Option<u32>,
    height: Option<u32>,
    explicit: Option<bool>,
    proxy_codec: Option<ProxyCodec>,
) -> Result<EditCommand, EditError> {
    if fps.is_none()
        && width.is_none()
        && height.is_none()
        && explicit.is_none()
        && proxy_codec.is_none()
    {
        return Err(EditError::Nothing(
            "no fields given (set an fps, a size or a proxy codec)".to_string(),
        ));
    }
    let fps = fps.map(check_fps).transpose()?;
    let s = &p.settings;
    let new_w = width.unwrap_or(s.width);
    let new_h = height.unwrap_or(s.height);
    if width.is_some() || height.is_some() {
        check_size(new_w, new_h)?;
    }
    let new_fps = fps.unwrap_or(s.fps);
    // Choosing only a proxy codec says nothing about fps and size.
    let only_codec = fps.is_none() && width.is_none() && height.is_none() && explicit.is_none();
    let new_explicit = explicit.unwrap_or(if only_codec { s.explicit } else { true });
    let new_codec = proxy_codec.unwrap_or(s.proxy_codec);
    if new_fps != s.fps && (!p.clips.is_empty() || !p.markers.is_empty()) {
        return Err(EditError::Invalid(
            "the frame rate can only change while the timeline has no clips or markers \
             (their times sit on the current frame grid)"
                .to_string(),
        ));
    }
    if new_fps == s.fps
        && new_w == s.width
        && new_h == s.height
        && new_explicit == s.explicit
        && new_codec == s.proxy_codec
    {
        return Err(EditError::Nothing(
            "the project settings are unchanged".to_string(),
        ));
    }
    let inverse = EditCommand::SetProjectSettings {
        fps: Some(s.fps),
        width: Some(s.width),
        height: Some(s.height),
        explicit: Some(s.explicit),
        proxy_codec: Some(s.proxy_codec),
    };
    let s = &mut p.settings;
    s.fps = new_fps;
    s.width = new_w;
    s.height = new_h;
    s.explicit = new_explicit;
    s.proxy_codec = new_codec;
    Ok(inverse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Marker, MarkerId, MarkerKind};
    use crate::testutil::*;
    use crate::time::Ns;

    fn set(fps: Option<FrameRate>, w: Option<u32>, h: Option<u32>) -> EditCommand {
        EditCommand::SetProjectSettings {
            fps,
            width: w,
            height: h,
            explicit: None,
            proxy_codec: None,
        }
    }

    fn empty() -> crate::model::Project {
        crate::model::Project::new(settings())
    }

    #[test]
    fn round_trip_fps_and_size_on_empty_timeline() {
        let p = empty();
        let after = assert_round_trip(
            &p,
            set(Some(FrameRate::new(120, 2)), Some(2560), Some(1440)),
        );
        assert_eq!(after.settings.fps, FrameRate::new(60, 1));
        assert_eq!((after.settings.width, after.settings.height), (2560, 1440));
        assert!(after.settings.explicit);
    }

    #[test]
    fn inverse_restores_the_explicit_flag() {
        let p = empty();
        assert!(!p.settings.explicit);
        let cmd = EditCommand::SetProjectSettings {
            fps: Some(FrameRate::new(60, 1)),
            width: None,
            height: None,
            explicit: Some(false),
            proxy_codec: None,
        };
        let after = assert_round_trip(&p, cmd);
        assert!(!after.settings.explicit);
        let after = assert_round_trip(&p, set(None, Some(1280), None));
        assert!(after.settings.explicit);
    }

    #[test]
    fn proxy_codec_round_trips_and_keeps_explicit() {
        let mut p = project_with_assets();
        p.clips.push(clip(7, V1, secs(0), secs(2)));
        p.next_id = 8;
        assert_eq!(p.settings.proxy_codec, ProxyCodec::H264);
        let cmd = EditCommand::SetProjectSettings {
            fps: None,
            width: None,
            height: None,
            explicit: None,
            proxy_codec: Some(ProxyCodec::Mjpeg),
        };
        let after = assert_round_trip(&p, cmd.clone());
        assert_eq!(after.settings.proxy_codec, ProxyCodec::Mjpeg);
        let mut q = p.clone();
        cmd.apply(&mut q).unwrap();
        assert_eq!(q.settings.proxy_codec, ProxyCodec::Mjpeg);
        assert!(!q.settings.explicit, "only the codec changed");
        // The same codec again changes nothing.
        let same = EditCommand::SetProjectSettings {
            fps: None,
            width: None,
            height: None,
            explicit: None,
            proxy_codec: Some(ProxyCodec::Mjpeg),
        };
        assert!(matches!(same.apply(&mut q), Err(EditError::Nothing(_))));
    }

    #[test]
    fn size_changes_with_clips_but_fps_does_not() {
        let mut p = project_with_assets();
        p.clips.push(clip(7, V1, secs(0), secs(2)));
        p.next_id = 8;
        let after = assert_round_trip(&p, set(None, Some(1280), Some(720)));
        assert_eq!(after.settings.width, 1280);
        let err = set(Some(FrameRate::new(60, 1)), None, None)
            .apply(&mut p.clone())
            .unwrap_err();
        assert!(matches!(err, EditError::Invalid(_)), "{err}");
        assert!(err.to_string().contains("no clips or markers"));
    }

    #[test]
    fn markers_block_an_fps_change() {
        let mut p = empty();
        p.markers.push(Marker {
            id: MarkerId(p.next_id),
            at: Ns(1_000_000_000),
            kind: MarkerKind::Chapter,
            name: "m".into(),
        });
        p.next_id += 1;
        assert!(
            set(Some(FrameRate::new(60, 1)), None, None)
                .apply(&mut p.clone())
                .is_err()
        );
    }

    #[test]
    fn validation() {
        let mut p = empty();
        p.settings.explicit = true;
        let fails = |cmd: EditCommand| cmd.apply(&mut p.clone()).unwrap_err();
        assert!(matches!(
            fails(set(Some(FrameRate::new(241, 1)), None, None)),
            EditError::Invalid(_)
        ));
        assert!(matches!(
            fails(set(Some(FrameRate::new(1, 2)), None, None)),
            EditError::Invalid(_)
        ));
        assert!(matches!(
            fails(set(Some(FrameRate::new(0, 1)), None, None)),
            EditError::InvalidArgument(_)
        ));
        assert!(matches!(
            fails(set(None, Some(1921), None)),
            EditError::Invalid(_)
        ));
        assert!(matches!(
            fails(set(None, Some(7682), None)),
            EditError::Invalid(_)
        ));
        assert!(matches!(
            fails(set(None, Some(4322), Some(4322))),
            EditError::Invalid(_)
        ));
        assert!(matches!(
            fails(set(None, None, None)),
            EditError::Nothing(_)
        ));
        // Unchanged values.
        assert!(matches!(
            fails(set(Some(FPS), Some(1920), Some(1080))),
            EditError::Nothing(_)
        ));
        // Portrait within limits is fine.
        assert!(
            set(None, Some(2160), Some(3840))
                .apply(&mut p.clone())
                .is_ok()
        );
    }

    /// The project's own font, undoable, and back to the default.
    #[test]
    fn the_project_font_is_set_undone_and_cleared() {
        let mut p = empty();
        let a = run(
            &mut p,
            EditCommand::SetProjectFont {
                font: Some(" TikTok Sans ".into()),
            },
        );
        assert_eq!(p.settings.font.as_deref(), Some("TikTok Sans"));
        assert_eq!(a.summary, "Project font TikTok Sans");
        assert_eq!(a.inverse, EditCommand::SetProjectFont { font: None });
        run(&mut p, a.inverse);
        assert_eq!(p.settings.font, None);
        run(
            &mut p,
            EditCommand::SetProjectFont {
                font: Some("  ".into()),
            },
        );
        assert_eq!(p.settings.font, None, "blank is the default");
    }

    #[test]
    fn summary_names_only_what_changed() {
        let mut p = empty();
        let a = run(&mut p, set(None, Some(1280), Some(720)));
        assert_eq!(a.summary, "Set project size to 1280x720");
        let mut p = empty();
        let a = run(&mut p, set(Some(FPS), None, None));
        assert!(
            a.summary
                .starts_with("Keep project settings 1920x1080 @ 30 fps"),
            "{}",
            a.summary
        );
    }
}
