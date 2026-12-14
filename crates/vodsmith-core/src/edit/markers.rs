//! `AddMarker`, `RenameMarker`, `MoveMarker`, `DeleteMarker`, `SetMarkerKind`.
//!
//! Markers are anchored on the timeline (ripple deletes move them, see
//! `delete.rs`) and kept sorted by `(at, id)` by `normalize`. Positions snap
//! to whole frames. Chapters need a name, because the chapter list for the
//! video description is built from them.

use crate::model::{Marker, MarkerId, MarkerKind, Project};
use crate::time::Ns;

use super::{EditCommand, EditError, replace_markers};

/// Longest chapter name, in characters.
pub const MAX_CHAPTER_CHARS: usize = 100;
/// Longest name of a plain marker, in characters.
pub const MAX_MARKER_CHARS: usize = 200;

fn snap(p: &Project, at: Ns, kind: MarkerKind) -> Result<Ns, EditError> {
    if at.0 < 0 {
        return Err(EditError::InvalidArgument(
            "marker time must not be negative",
        ));
    }
    let at = p.settings.fps.snap(at);
    let end = p.timeline_duration();
    if at > end && kind == MarkerKind::Chapter {
        return Err(EditError::Invalid(format!(
            "a chapter at {} would be past the end of the timeline ({}) and be skipped on export; \
             put it before the end",
            at.to_clock(),
            end.to_clock()
        )));
    }
    if at > end {
        return Err(EditError::Invalid(format!(
            "marker time {} is beyond the end of the timeline ({})",
            at.to_clock(),
            end.to_clock()
        )));
    }
    Ok(at)
}

/// A chapter must be inside the video and alone at its time, or the chapter
/// list (which skips both) would silently drop it.
fn check_chapter_slot(p: &Project, at: Ns, except: Option<MarkerId>) -> Result<(), EditError> {
    let end = p.timeline_duration();
    if at > Ns::ZERO && at >= end {
        return Err(EditError::Invalid(format!(
            "a chapter at {} would be at or past the end of the timeline ({}) and be skipped on export; \
             put it before the end",
            at.to_clock(),
            end.to_clock()
        )));
    }
    if let Some(other) = p.markers.iter().find(|m| {
        m.kind == MarkerKind::Chapter
            && m.at.0.div_euclid(1_000_000_000) == at.0.div_euclid(1_000_000_000)
            && Some(m.id) != except
    }) {
        return Err(EditError::Invalid(format!(
            "chapter {} \"{}\" is at {}; two chapters cannot share a time within the same whole second (YouTube would show one timestamp)",
            other.id,
            other.name,
            other.at.to_clock()
        )));
    }
    Ok(())
}

fn check_name(kind: MarkerKind, name: &str) -> Result<(), EditError> {
    if name.chars().any(char::is_control) {
        return Err(EditError::InvalidArgument(
            "a marker name must not contain control characters (newlines, tabs)",
        ));
    }
    if kind == MarkerKind::Chapter && name.trim().is_empty() {
        return Err(EditError::InvalidArgument("a chapter needs a name"));
    }
    let limit = if kind == MarkerKind::Chapter {
        MAX_CHAPTER_CHARS
    } else {
        MAX_MARKER_CHARS
    };
    let n = name.chars().count();
    if n > limit {
        return Err(EditError::Invalid(format!(
            "the {} name is too long ({n} characters, the limit is {limit})",
            if kind == MarkerKind::Chapter {
                "chapter"
            } else {
                "marker"
            }
        )));
    }
    Ok(())
}

fn find(p: &mut Project, id: MarkerId) -> Result<&mut Marker, EditError> {
    p.markers
        .iter_mut()
        .find(|m| m.id == id)
        .ok_or(EditError::UnknownMarker(id))
}

pub(super) fn add_marker(
    p: &mut Project,
    at: Ns,
    name: String,
    kind: MarkerKind,
    notes: &mut Vec<String>,
) -> Result<EditCommand, EditError> {
    let requested = at;
    let at = snap(p, at, kind)?;
    if at != requested {
        notes.push(format!(
            "marker time snapped to the frame grid: {}",
            at.to_clock()
        ));
    }
    check_name(kind, &name)?;
    if kind == MarkerKind::Chapter {
        check_chapter_slot(p, at, None)?;
    }
    let id = MarkerId(p.alloc_id());
    p.markers.push(Marker { id, at, name, kind });
    Ok(EditCommand::DeleteMarker { id })
}

pub(super) fn delete_marker(p: &mut Project, id: MarkerId) -> Result<EditCommand, EditError> {
    let removed = replace_markers(p, vec![id], Vec::new())?;
    Ok(EditCommand::ReplaceMarkers {
        remove: Vec::new(),
        insert: removed,
    })
}

pub(super) fn rename_marker(
    p: &mut Project,
    id: MarkerId,
    name: String,
) -> Result<EditCommand, EditError> {
    let m = find(p, id)?;
    check_name(m.kind, &name)?;
    if m.name == name {
        return Err(EditError::Nothing(format!(
            "marker {id} is already named \"{name}\""
        )));
    }
    let old = std::mem::replace(&mut m.name, name);
    Ok(EditCommand::RenameMarker { id, name: old })
}

pub(super) fn move_marker(p: &mut Project, id: MarkerId, to: Ns) -> Result<EditCommand, EditError> {
    let kind = p
        .markers
        .iter()
        .find(|m| m.id == id)
        .map_or(MarkerKind::Note, |m| m.kind);
    let to = snap(p, to, kind)?;
    let m = find(p, id)?;
    if m.at == to {
        return Err(EditError::Nothing(format!(
            "marker {id} is already at {}",
            to.to_clock()
        )));
    }
    if m.kind == MarkerKind::Chapter {
        check_chapter_slot(p, to, Some(id))?;
    }
    let m = find(p, id)?;
    // The inverse restores the exact old marker, whether or not its
    // position sat on a frame boundary.
    let old = m.clone();
    m.at = to;
    Ok(EditCommand::ReplaceMarkers {
        remove: vec![id],
        insert: vec![old],
    })
}

pub(super) fn set_marker_kind(
    p: &mut Project,
    id: MarkerId,
    kind: MarkerKind,
) -> Result<EditCommand, EditError> {
    let m = find(p, id)?;
    check_name(kind, &m.name)?;
    if m.kind == kind {
        return Err(EditError::Nothing(format!(
            "marker {id} is already a {}",
            match kind {
                MarkerKind::Note => "note",
                MarkerKind::Chapter => "chapter",
                MarkerKind::Thumbnail => "thumbnail marker",
            }
        )));
    }
    let old = std::mem::replace(&mut m.kind, kind);
    Ok(EditCommand::SetMarkerKind { id, kind: old })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Author;
    use crate::testutil::*;

    fn add(at: Ns, name: &str, kind: MarkerKind) -> EditCommand {
        EditCommand::AddMarker {
            at,
            name: name.into(),
            kind,
        }
    }

    /// Assets plus a 30 s clip, so markers have a timeline to sit on.
    fn base() -> Project {
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(30))]);
        p
    }

    fn with_markers() -> Project {
        let mut p = base();
        for (at, name) in [(10, "ten"), (5, "five")] {
            run(&mut p, add(secs(at), name, MarkerKind::Note));
        }
        p
    }

    fn names(p: &Project) -> Vec<&str> {
        p.markers.iter().map(|m| m.name.as_str()).collect()
    }

    #[test]
    fn add_round_trip_sorted_and_redo_keeps_the_id() {
        let p = with_markers();
        assert_eq!(names(&p), ["five", "ten"]);
        let after = assert_round_trip(&p, add(secs(7), "seven", MarkerKind::Chapter));
        assert_eq!(names(&after), ["five", "seven", "ten"]);
        assert_eq!(after.markers[1].kind, MarkerKind::Chapter);

        let mut work = p.clone();
        let applied = crate::edit::Executor::execute(
            &mut work,
            add(secs(1), "x", MarkerKind::Note),
            Author::Agent,
        )
        .unwrap();
        // Redo replays the exact marker, same id.
        assert!(matches!(
            applied.command,
            EditCommand::ReplaceMarkers { .. }
        ));
        assert_eq!(applied.summary, "Add marker \"x\" at 0:00:01.000");
    }

    #[test]
    fn add_snaps_to_a_frame() {
        let p = base();
        let after = assert_round_trip(&p, add(Ns(1_010_000_000), "m", MarkerKind::Note));
        assert_eq!(after.markers[0].at, frames(30));
    }

    #[test]
    fn delete_round_trip() {
        let p = with_markers();
        let id = p.markers[0].id;
        let after = assert_round_trip(&p, EditCommand::DeleteMarker { id });
        assert_eq!(names(&after), ["ten"]);
    }

    #[test]
    fn rename_move_and_kind_round_trip() {
        let p = with_markers();
        let id = p.markers[0].id; // "five"
        let after = assert_round_trip(
            &p,
            EditCommand::RenameMarker {
                id,
                name: "boss".into(),
            },
        );
        assert_eq!(after.markers[0].name, "boss");
        // Moving past another marker re-sorts.
        let after = assert_round_trip(&p, EditCommand::MoveMarker { id, to: secs(20) });
        assert_eq!(names(&after), ["ten", "five"]);
        let after = assert_round_trip(
            &p,
            EditCommand::SetMarkerKind {
                id,
                kind: MarkerKind::Chapter,
            },
        );
        assert_eq!(after.markers[0].kind, MarkerKind::Chapter);
    }

    #[test]
    fn markers_at_the_same_time_are_ordered_by_id() {
        let mut p = base();
        run(&mut p, add(secs(3), "b", MarkerKind::Note));
        run(&mut p, add(secs(3), "a", MarkerKind::Note));
        assert_eq!(names(&p), ["b", "a"]);
        crate::query::check_invariants(&p).unwrap();
    }

    #[test]
    fn validation() {
        let p = with_markers();
        let id = p.markers[0].id;
        let mut w = p.clone();
        let cases = [(
            add(secs(1), " ", MarkerKind::Chapter),
            "a chapter needs a name",
        )];
        for (cmd, msg) in cases {
            assert_eq!(cmd.apply(&mut w), Err(EditError::InvalidArgument(msg)));
        }
        // Notes may have empty names; chapters may not, however they got there.
        assert!(
            EditCommand::RenameMarker {
                id,
                name: "".into()
            }
            .apply(&mut w)
            .is_ok()
        );
        assert_eq!(
            EditCommand::SetMarkerKind {
                id,
                kind: MarkerKind::Chapter
            }
            .apply(&mut w),
            Err(EditError::InvalidArgument("a chapter needs a name"))
        );
        let unknown = MarkerId(999);
        for cmd in [
            EditCommand::DeleteMarker { id: unknown },
            EditCommand::MoveMarker {
                id: unknown,
                to: secs(1),
            },
            EditCommand::RenameMarker {
                id: unknown,
                name: "x".into(),
            },
            EditCommand::SetMarkerKind {
                id: unknown,
                kind: MarkerKind::Note,
            },
        ] {
            assert_eq!(cmd.apply(&mut w), Err(EditError::UnknownMarker(unknown)));
        }
        // No-ops.
        let m = p.markers[1].clone();
        let mut w = p.clone();
        for cmd in [
            EditCommand::MoveMarker { id: m.id, to: m.at },
            EditCommand::RenameMarker {
                id: m.id,
                name: m.name.clone(),
            },
            EditCommand::SetMarkerKind {
                id: m.id,
                kind: m.kind,
            },
        ] {
            assert!(
                matches!(cmd.apply(&mut w), Err(EditError::Nothing(m)) if m.contains("already")),
            );
        }
        assert_eq!(w, p);
    }

    #[test]
    fn r10_negative_marker_times_are_rejected() {
        let p = with_markers();
        let id = p.markers[0].id;
        for cmd in [
            add(Ns(-1), "m", MarkerKind::Note),
            EditCommand::MoveMarker { id, to: Ns(-1) },
        ] {
            let e = cmd.apply(&mut p.clone()).unwrap_err();
            assert!(e.to_string().contains("must not be negative"), "{e}");
        }
    }

    #[test]
    fn r15_rename_to_the_same_name_says_why() {
        let p = with_markers();
        let m = &p.markers[0];
        let e = EditCommand::RenameMarker {
            id: m.id,
            name: m.name.clone(),
        }
        .apply(&mut p.clone())
        .unwrap_err();
        assert_eq!(
            e.to_string(),
            format!(
                "nothing to do: marker {} is already named \"{}\"",
                m.id, m.name
            )
        );
    }

    #[test]
    fn r07_marker_add_reports_the_snapped_time() {
        use crate::edit::Executor;
        use crate::model::Author;
        let mut p = with_markers();
        // Half a frame past 2 s at the test frame rate snaps back.
        let half = Ns(p.settings.fps.frame_to_ns(1).0 / 4);
        let a = Executor::execute(
            &mut p,
            add(secs(2) + half, "x", MarkerKind::Note),
            Author::User,
        )
        .unwrap();
        assert!(
            a.notes.iter().any(|n| n.contains("snapped")),
            "{:?}",
            a.notes
        );
    }

    #[test]
    fn control_characters_in_names_are_rejected() {
        let p = with_markers();
        for name in ["a\nb", "a\tb", "a\r0:05 Fake"] {
            for kind in [MarkerKind::Chapter, MarkerKind::Note] {
                assert!(
                    matches!(
                        add(secs(1), name, kind).apply(&mut p.clone()),
                        Err(EditError::InvalidArgument(m)) if m.contains("control")
                    ),
                    "{name:?}"
                );
            }
            let id = p.markers[0].id;
            let rename = EditCommand::RenameMarker {
                id,
                name: name.into(),
            };
            assert!(rename.apply(&mut p.clone()).is_err());
        }
    }

    #[test]
    fn t13_chapters_at_the_end_or_on_another_chapter_are_rejected() {
        let mut p = with_markers(); // timeline is 30 s
        let err = add(secs(30), "end", MarkerKind::Chapter)
            .apply(&mut p.clone())
            .unwrap_err();
        assert!(err.to_string().contains("skipped on export"), "{err}");
        add(secs(5), "One", MarkerKind::Chapter)
            .apply(&mut p)
            .unwrap();
        let err = add(secs(5), "Dup", MarkerKind::Chapter)
            .apply(&mut p.clone())
            .unwrap_err();
        assert!(err.to_string().contains("share a time"), "{err}");
        // A note at the same time is fine.
        assert!(add(secs(5), "n", MarkerKind::Note).apply(&mut p).is_ok());
    }

    #[test]
    fn u09_chapters_in_the_same_second_are_rejected() {
        let mut p = with_markers();
        add(secs(8), "Three", MarkerKind::Chapter)
            .apply(&mut p)
            .unwrap();
        for at in [Ns(8_500_000_000), Ns(8_900_000_000)] {
            let err = add(at, "Half", MarkerKind::Chapter)
                .apply(&mut p.clone())
                .unwrap_err();
            assert!(err.to_string().contains("share a time"), "{err}");
        }
        // The next second is fine.
        assert!(
            add(secs(9), "Four", MarkerKind::Chapter)
                .apply(&mut p)
                .is_ok()
        );
    }

    #[test]
    fn markers_beyond_the_timeline_end_are_rejected() {
        let p = with_markers(); // timeline is 30 s
        let err = add(secs(31), "late", MarkerKind::Chapter)
            .apply(&mut p.clone())
            .unwrap_err();
        assert!(err.to_string().contains("past the end"), "{err}");
        // Exactly at the end is fine.
        assert!(
            add(secs(30), "end", MarkerKind::Note)
                .apply(&mut p.clone())
                .is_ok()
        );
        let id = p.markers[0].id;
        assert!(
            EditCommand::MoveMarker { id, to: secs(999) }
                .apply(&mut p.clone())
                .is_err()
        );
    }

    #[test]
    fn name_length_limits_and_chapter_end_message() {
        let p = base();
        let e = add(secs(1), &"x".repeat(101), MarkerKind::Chapter)
            .apply(&mut p.clone())
            .unwrap_err();
        assert!(
            e.to_string().contains("101 characters, the limit is 100"),
            "{e}"
        );
        assert!(
            add(secs(1), &"x".repeat(100), MarkerKind::Chapter)
                .apply(&mut p.clone())
                .is_ok()
        );
        assert!(
            add(secs(1), &"x".repeat(200), MarkerKind::Note)
                .apply(&mut p.clone())
                .is_ok()
        );
        let e = add(secs(1), &"x".repeat(201), MarkerKind::Note)
            .apply(&mut p.clone())
            .unwrap_err();
        assert!(e.to_string().contains("limit is 200"), "{e}");
        let e = add(secs(999), "Late", MarkerKind::Chapter)
            .apply(&mut p.clone())
            .unwrap_err();
        assert!(e.to_string().contains("a chapter at"), "{e}");
    }
}
