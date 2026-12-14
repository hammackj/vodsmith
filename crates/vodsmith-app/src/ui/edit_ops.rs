//! Turns an [`EditOp`] plus the selection and playhead into exactly one
//! [`EditCommand`]. Pure, so it is unit-tested; the app
//! executes the result through the session.

use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{MarkerKind, Project, TitleStyle, TrackKind};
use vodsmith_core::time::{Ns, Range};

use super::keymap::EditOp;
use super::timeline::Selection;
use super::timeline::transitions;

/// Empty: the keys A, R and Enter do nothing without a selected cut, and
/// that is not worth a toast.
pub const NO_CUT: &str = "";

/// Length of a new title.
pub const DEFAULT_TITLE_LEN: Ns = Ns(3_000_000_000);

/// The command for `op`, or a short reason it does not apply (shown as a
/// toast). Commands the core rejects (e.g. a split at a clip edge) are
/// reported by the session instead.
pub fn command_for(
    op: EditOp,
    project: &Project,
    sel: &Selection,
    playhead: Ns,
) -> Result<EditCommand, &'static str> {
    let ids = || sel.clips.iter().copied().collect::<Vec<_>>();
    match op {
        EditOp::Split => Ok(EditCommand::Split {
            at: playhead,
            clips: (!sel.clips.is_empty()).then(ids),
        }),
        EditOp::Delete if sel.transition.is_some() => sel
            .transition
            .map(|id| EditCommand::RemoveTransition { id })
            .ok_or("Select a transition first"),
        EditOp::Delete => match sel.marker {
            Some(id) => Ok(EditCommand::DeleteMarker { id }),
            None if !sel.cuts.is_empty() => command_for(EditOp::RejectCuts, project, sel, playhead),
            // Like Premiere: Delete lifts clips (leaves the gap) and
            // Shift+Delete ripple-deletes them. A range has nothing to lift,
            // so Delete closes it up.
            None if !sel.clips.is_empty() => command_for(EditOp::Lift, project, sel, playhead),
            None => command_for(EditOp::RippleDelete, project, sel, playhead),
        },
        EditOp::RippleDelete => {
            if !sel.clips.is_empty() {
                Ok(EditCommand::RippleDeleteClips { ids: ids() })
            } else if let Some(range) = sel.range {
                Ok(EditCommand::RippleDelete { range })
            } else {
                Err("Select clips or a range first")
            }
        }
        EditOp::Lift if sel.clips.is_empty() => Err("Select clips to lift"),
        EditOp::Lift => Ok(EditCommand::Lift { ids: ids() }),
        EditOp::Duplicate if sel.clips.is_empty() => Err("Select clips to duplicate"),
        EditOp::Duplicate => Ok(EditCommand::Duplicate {
            ids: ids(),
            at: None,
        }),
        EditOp::Link if sel.clips.len() < 2 => Err("Select at least two clips to link"),
        EditOp::Link => Ok(EditCommand::Link { ids: ids() }),
        EditOp::Unlink if sel.clips.is_empty() => Err("Select clips to unlink"),
        EditOp::Unlink => Ok(EditCommand::Unlink { ids: ids() }),
        EditOp::UnlinkAll => {
            let linked: Vec<_> = project
                .clips
                .iter()
                .filter(|c| c.link_group.is_some())
                .map(|c| c.id)
                .collect();
            if linked.is_empty() {
                Err("No clips are linked")
            } else {
                Ok(EditCommand::Unlink { ids: linked })
            }
        }
        EditOp::AddMarker => Ok(EditCommand::AddMarker {
            at: playhead,
            name: "Marker".into(),
            kind: MarkerKind::Note,
        }),
        EditOp::AcceptCuts if sel.cuts.is_empty() => Err(NO_CUT),
        EditOp::AcceptCuts => Ok(EditCommand::AcceptCuts {
            ids: sel.cuts.iter().copied().collect(),
        }),
        EditOp::RejectCuts if sel.cuts.is_empty() => Err(NO_CUT),
        EditOp::RejectCuts => Ok(EditCommand::RejectCuts {
            ids: sel.cuts.iter().copied().collect(),
        }),
        EditOp::KeepAsVoiceOver if sel.cuts.is_empty() => Err(NO_CUT),
        EditOp::KeepAsVoiceOver => Ok(crate::rough::keep_as_voice_over(
            project,
            sel.cuts.iter().copied().collect(),
        )),
        // The app passes the user's default duration (`add_transition`).
        EditOp::AddTransition => {
            add_transition(project, sel, playhead, transitions::DEFAULT_DURATION)
                .map_err(|_| "There is no cut to put a transition on")
        }
        EditOp::AddTitle => {
            let track = project
                .tracks
                .iter()
                .find(|t| t.kind == TrackKind::Overlay)
                .ok_or("There is no overlay track")?;
            let fps = project.settings.fps;
            let start = fps.snap(playhead.max(Ns::ZERO));
            Ok(EditCommand::AddTitle {
                track: track.id,
                range: Range::new(start, fps.snap(start + DEFAULT_TITLE_LEN)),
                text: "Title".into(),
                style: TitleStyle::default(),
            })
        }
        EditOp::AddChapter => {
            let n = project
                .markers
                .iter()
                .filter(|m| m.kind == MarkerKind::Chapter)
                .count();
            Ok(EditCommand::AddMarker {
                at: playhead,
                name: format!("Chapter {}", n + 1),
                kind: MarkerKind::Chapter,
            })
        }
    }
}

/// Shift+D: a dissolve of `duration` at the cut nearest the playhead on the
/// selected video track. A cut without handles is refused by the core when
/// the command runs, and the reason is shown.
pub fn add_transition(
    project: &Project,
    sel: &Selection,
    playhead: Ns,
    duration: Ns,
) -> Result<EditCommand, String> {
    transitions::add_at_playhead(
        project,
        sel,
        playhead,
        vodsmith_core::model::TransitionKind::Dissolve,
        duration,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::{ClipId, CutId, MarkerId};
    use vodsmith_core::testutil::{A1, A2, V1, clip, insert, project_with_assets, secs};
    use vodsmith_core::time::Range;

    fn p() -> Project {
        project_with_assets()
    }

    fn sel_clips(ids: &[u64]) -> Selection {
        let mut s = Selection::default();
        s.clips.extend(ids.iter().map(|i| ClipId(*i)));
        s
    }

    #[test]
    fn add_title_goes_on_the_overlay_track_at_the_playhead() {
        let c = command_for(EditOp::AddTitle, &p(), &Selection::default(), secs(4)).unwrap();
        let EditCommand::AddTitle {
            track, range, text, ..
        } = c
        else {
            panic!("expected AddTitle");
        };
        assert_eq!(track, vodsmith_core::testutil::O1);
        assert_eq!(range, Range::new(secs(4), secs(7)));
        assert_eq!(text, "Title");
        let mut no_overlay = p();
        no_overlay.tracks.retain(|t| t.kind != TrackKind::Overlay);
        assert!(
            command_for(
                EditOp::AddTitle,
                &no_overlay,
                &Selection::default(),
                secs(4)
            )
            .is_err()
        );
    }

    #[test]
    fn split_targets_selection_or_everything_under_the_playhead() {
        let c = command_for(EditOp::Split, &p(), &sel_clips(&[3, 5]), secs(4)).unwrap();
        assert_eq!(
            c,
            EditCommand::Split {
                at: secs(4),
                clips: Some(vec![ClipId(3), ClipId(5)])
            }
        );
        let c = command_for(EditOp::Split, &p(), &Selection::default(), secs(4)).unwrap();
        assert_eq!(
            c,
            EditCommand::Split {
                at: secs(4),
                clips: None
            }
        );
    }

    #[test]
    fn cut_keys_need_a_selected_cut_and_delete_rejects_it() {
        let none = Selection::default();
        for op in [EditOp::AcceptCuts, EditOp::RejectCuts] {
            assert_eq!(command_for(op, &p(), &none, Ns::ZERO), Err(NO_CUT));
        }
        let mut s = Selection::default();
        s.cuts.extend([CutId(9), CutId(4)]);
        assert_eq!(
            command_for(EditOp::AcceptCuts, &p(), &s, Ns::ZERO).unwrap(),
            EditCommand::AcceptCuts {
                ids: vec![CutId(4), CutId(9)]
            }
        );
        let reject = EditCommand::RejectCuts {
            ids: vec![CutId(4), CutId(9)],
        };
        assert_eq!(
            command_for(EditOp::RejectCuts, &p(), &s, Ns::ZERO).unwrap(),
            reject
        );
        // Backspace / Delete reject while cuts are selected.
        assert_eq!(
            command_for(EditOp::Delete, &p(), &s, Ns::ZERO).unwrap(),
            reject
        );
    }

    #[test]
    fn delete_prefers_marker_then_lifts_clips_then_closes_a_range() {
        let mut s = sel_clips(&[3]);
        s.marker = Some(MarkerId(7));
        assert_eq!(
            command_for(EditOp::Delete, &p(), &s, Ns::ZERO).unwrap(),
            EditCommand::DeleteMarker { id: MarkerId(7) }
        );
        s.marker = None;
        assert_eq!(
            command_for(EditOp::Delete, &p(), &s, Ns::ZERO).unwrap(),
            EditCommand::Lift {
                ids: vec![ClipId(3)]
            }
        );
        assert_eq!(
            command_for(EditOp::RippleDelete, &p(), &s, Ns::ZERO).unwrap(),
            EditCommand::RippleDeleteClips {
                ids: vec![ClipId(3)]
            }
        );
        let r = Selection {
            range: Some(Range::new(secs(1), secs(2))),
            ..Default::default()
        };
        assert_eq!(
            command_for(EditOp::Delete, &p(), &r, Ns::ZERO).unwrap(),
            EditCommand::RippleDelete {
                range: Range::new(secs(1), secs(2))
            }
        );
        assert!(command_for(EditOp::Delete, &p(), &Selection::default(), Ns::ZERO).is_err());
        // The Ripple delete button never deletes a marker.
        let m = Selection {
            marker: Some(MarkerId(7)),
            ..Default::default()
        };
        assert!(command_for(EditOp::RippleDelete, &p(), &m, Ns::ZERO).is_err());
    }

    /// Unlink all clips: every linked clip, whatever is selected.
    #[test]
    fn unlink_all_takes_every_linked_clip() {
        use vodsmith_core::edit::{EditCommand as C, Executor};
        use vodsmith_core::model::Author;
        let mut p = p();
        assert_eq!(
            command_for(EditOp::UnlinkAll, &p, &Selection::default(), Ns::ZERO),
            Err("No clips are linked")
        );
        insert(
            &mut p,
            vec![
                clip(11, V1, secs(0), secs(5)),
                clip(12, A1, secs(0), secs(5)),
                clip(13, V1, secs(5), secs(5)),
                clip(14, A1, secs(5), secs(5)),
                clip(15, A2, secs(20), secs(5)),
            ],
        );
        Executor::execute(
            &mut p,
            C::Link {
                ids: vec![ClipId(11), ClipId(12)],
            },
            Author::User,
        )
        .unwrap();
        Executor::execute(
            &mut p,
            C::Link {
                ids: vec![ClipId(13), ClipId(14)],
            },
            Author::User,
        )
        .unwrap();
        let cmd = command_for(EditOp::UnlinkAll, &p, &Selection::default(), Ns::ZERO).unwrap();
        let C::Unlink { mut ids } = cmd.clone() else {
            panic!("{cmd:?}")
        };
        ids.sort();
        assert_eq!(ids, [ClipId(11), ClipId(12), ClipId(13), ClipId(14)]);
        Executor::execute(&mut p, cmd, Author::User).unwrap();
        assert!(p.clips.iter().all(|c| c.link_group.is_none()));
    }

    #[test]
    fn clip_ops_need_a_selection() {
        let none = Selection::default();
        for op in [
            EditOp::Lift,
            EditOp::Duplicate,
            EditOp::Link,
            EditOp::Unlink,
        ] {
            assert!(command_for(op, &p(), &none, Ns::ZERO).is_err(), "{op:?}");
        }
        assert!(command_for(EditOp::Link, &p(), &sel_clips(&[1]), Ns::ZERO).is_err());
        assert_eq!(
            command_for(EditOp::Link, &p(), &sel_clips(&[1, 2]), Ns::ZERO).unwrap(),
            EditCommand::Link {
                ids: vec![ClipId(1), ClipId(2)]
            }
        );
        assert_eq!(
            command_for(EditOp::Lift, &p(), &sel_clips(&[1]), Ns::ZERO).unwrap(),
            EditCommand::Lift {
                ids: vec![ClipId(1)]
            }
        );
        assert_eq!(
            command_for(EditOp::Duplicate, &p(), &sel_clips(&[1]), Ns::ZERO).unwrap(),
            EditCommand::Duplicate {
                ids: vec![ClipId(1)],
                at: None
            }
        );
    }

    #[test]
    fn chapters_are_numbered() {
        let c = command_for(EditOp::AddChapter, &p(), &Selection::default(), secs(2)).unwrap();
        assert_eq!(
            c,
            EditCommand::AddMarker {
                at: secs(2),
                name: "Chapter 1".into(),
                kind: MarkerKind::Chapter
            }
        );
        let c = command_for(EditOp::AddMarker, &p(), &Selection::default(), secs(2)).unwrap();
        assert!(matches!(
            c,
            EditCommand::AddMarker {
                kind: MarkerKind::Note,
                ..
            }
        ));
    }

    #[test]
    fn delete_removes_a_selected_transition_and_shift_d_needs_a_cut() {
        let s = Selection {
            transition: Some(vodsmith_core::model::TransitionId(21)),
            ..Default::default()
        };
        assert_eq!(
            command_for(EditOp::Delete, &p(), &s, Ns::ZERO).unwrap(),
            EditCommand::RemoveTransition {
                id: vodsmith_core::model::TransitionId(21)
            }
        );
        // The ripple button never deletes a transition.
        assert!(command_for(EditOp::RippleDelete, &p(), &s, Ns::ZERO).is_err());
        // No clips: no cut to put a transition on.
        assert!(command_for(EditOp::AddTransition, &p(), &Selection::default(), secs(1)).is_err());
        assert!(add_transition(&p(), &Selection::default(), secs(1), secs(1)).is_err());
    }
}
