//! Editor tests: the razor tool (C, the "Cut" toggle), its snapping,
//! Shift+click for every track, "Split here" on the right-click menu, the
//! Split and Ripple delete buttons, and one undo step for each split.

use egui::{Event, Key, Modifiers, PointerButton};
use egui_kittest::kittest::Queryable;
use vodsmith_core::model::ClipId;
use vodsmith_core::time::Ns;

use super::Editor;
use super::timeline_transitions::{VIDEO, at, button, click, right_click, secs};

fn cut_tool(ed: &Editor) -> bool {
    ed.app().timeline_for_test().cut_tool
}

fn editor() -> Option<Editor> {
    let mut ed = Editor::with_recording()?;
    ed.ctrl(Key::Num0);
    ed.frames(3);
    Some(ed)
}

fn mod_click(ed: &mut Editor, pos: egui::Pos2, mods: Modifiers) {
    ed.harness().event(Event::ModifiersChanged(mods));
    ed.harness().event(Event::PointerMoved(pos));
    ed.frames(1);
    button(ed, pos, PointerButton::Primary, true, mods);
    button(ed, pos, PointerButton::Primary, false, mods);
    ed.frames(2);
    ed.harness().event(Event::ModifiersChanged(Modifiers::NONE));
    ed.frames(1);
}

fn starts(ed: &Editor) -> Vec<Ns> {
    ed.clips_on(VIDEO)
        .iter()
        .map(|c| c.timeline_start)
        .collect()
}

#[test]
fn c_and_the_toolbar_toggle_the_tool_and_escape_leaves_it() {
    let Some(mut ed) = editor() else { return };
    assert!(!cut_tool(&ed));
    ed.press(Key::C);
    assert!(cut_tool(&ed));
    ed.press(Key::C);
    assert!(!cut_tool(&ed));
    ed.click("Cut");
    assert!(cut_tool(&ed), "the toolbar toggle turns it on");
    ed.press(Key::Escape);
    assert!(!cut_tool(&ed), "Esc returns to the select tool");
}

#[test]
fn clicking_a_clip_splits_it_and_its_linked_clips_and_one_undo_restores() {
    let Some(mut ed) = editor() else { return };
    let (clips, steps) = (ed.project().clips.len(), ed.undo_log().len());
    ed.press(Key::C);
    let p = at(&mut ed, secs(2.0), 20.0);
    click(&mut ed, p);
    assert_eq!(ed.clips_on(VIDEO).len(), 2, "{:?}", ed.app().toast_texts());
    let cut = starts(&ed)[1];
    assert!((cut.0 - secs(2.0).0).abs() < secs(0.1).0, "cut at {cut:?}");
    assert!(ed.project().clips.len() >= clips + 2, "linked audio split");
    assert_eq!(ed.undo_log().len(), steps + 1, "one undo step");
    assert!(cut_tool(&ed), "the tool stays on");
    ed.ctrl(Key::Z);
    assert_eq!(ed.clips_on(VIDEO).len(), 1);
    assert_eq!(ed.project().clips.len(), clips);
}

#[test]
fn the_cut_snaps_to_the_playhead() {
    let Some(mut ed) = editor() else { return };
    ed.app_mut().set_playhead(secs(3.0));
    ed.frames(2);
    ed.press(Key::C);
    // A few pixels off the playhead snaps onto it.
    let p = at(&mut ed, secs(3.0), 20.0) + egui::vec2(3.0, 0.0);
    click(&mut ed, p);
    assert_eq!(
        starts(&ed).get(1),
        Some(&secs(3.0)),
        "snapped to the playhead"
    );
}

#[test]
fn shift_click_splits_every_track_but_a_plain_click_only_the_linked_clips() {
    let Some(mut ed) = editor() else { return };
    // Unlink so "linked clips" and "every track" differ.
    let id: ClipId = ed.clips_on(VIDEO)[0].id;
    let project = ed.project();
    ed.app_mut()
        .timeline_for_test_mut()
        .selection
        .select_clip(&project, id, false);
    ed.ctrl_shift(Key::L);
    let total = ed.project().clips.len();
    assert!(total > 1);
    ed.press(Key::C);
    let p = at(&mut ed, secs(2.0), 20.0);
    click(&mut ed, p);
    assert_eq!(ed.project().clips.len(), total + 1, "only the video clip");
    ed.ctrl(Key::Z);
    assert_eq!(ed.project().clips.len(), total);
    mod_click(&mut ed, p, Modifiers::SHIFT);
    assert_eq!(ed.project().clips.len(), total * 2, "every track split");
    ed.ctrl(Key::Z);
    assert_eq!(ed.project().clips.len(), total, "one undo");
}

#[test]
fn a_click_on_a_gap_does_nothing_but_say_so() {
    let Some(mut ed) = editor() else { return };
    ed.press(Key::C);
    // Leave a gap: split at 2 s and lift the first half.
    ed.app_mut().set_playhead(secs(2.0));
    ed.frames(2);
    ed.press(Key::S);
    let first = ed.clips_on(VIDEO)[0].id;
    let project = ed.project();
    ed.app_mut()
        .timeline_for_test_mut()
        .selection
        .select_clip(&project, first, false);
    ed.press(Key::Delete);
    assert_eq!(ed.clips_on(VIDEO).len(), 1);
    let steps = ed.undo_log().len();
    let p = at(&mut ed, secs(1.0), 20.0);
    click(&mut ed, p);
    assert_eq!(ed.undo_log().len(), steps);
    assert!(
        ed.app()
            .toast_texts()
            .iter()
            .any(|t| t.contains("No clip under the mouse")),
        "{:?}",
        ed.app().toast_texts()
    );
}

#[test]
fn right_click_split_here_cuts_at_the_clicked_frame() {
    let Some(mut ed) = editor() else { return };
    let p = at(&mut ed, secs(2.0), 20.0);
    right_click(&mut ed, p);
    ed.click("Split here");
    assert_eq!(ed.clips_on(VIDEO).len(), 2, "{:?}", ed.app().toast_texts());
    let cut = starts(&ed)[1];
    assert!((cut.0 - secs(2.0).0).abs() < secs(0.1).0, "cut at {cut:?}");
    ed.ctrl(Key::Z);
    assert_eq!(ed.clips_on(VIDEO).len(), 1);
    // The menu keeps its old items and names the gap-leaving delete.
    right_click(&mut ed, p);
    ed.frames(3);
    for item in ["Split at playhead", "Ripple delete", "Delete, leave gap"] {
        ed.frames(1);
        assert!(
            ed.harness()
                .query_all_by_label_contains(item)
                .next()
                .is_some(),
            "menu item {item}"
        );
    }
}

#[test]
fn the_toolbar_buttons_do_what_s_and_delete_do() {
    let Some(mut ed) = editor() else { return };
    ed.app_mut().set_playhead(secs(2.0));
    ed.frames(2);
    // (The preview's own Split button comes first; the timeline's is last.)
    ed.wait_for_label("Split");
    ed.harness()
        .get_all_by_label("Split")
        .last()
        .expect("the timeline's Split button")
        .click();
    ed.frames(2);
    assert_eq!(ed.clips_on(VIDEO).len(), 2, "{:?}", ed.app().toast_texts());
    let first = ed.clips_on(VIDEO)[0].id;
    let project = ed.project();
    ed.app_mut()
        .timeline_for_test_mut()
        .selection
        .select_clip(&project, first, false);
    ed.frames(2);
    ed.wait_for_label("Ripple delete");
    ed.harness()
        .get_all_by_label("Ripple delete")
        .last()
        .expect("the timeline's Ripple delete button")
        .click();
    ed.frames(2);
    assert_eq!(ed.clips_on(VIDEO).len(), 1, "the first half is gone");
    assert_eq!(starts(&ed), vec![Ns::ZERO], "the rest closed up");
}

#[test]
fn shift_click_snaps_and_alt_turns_snapping_off() {
    let Some(mut ed) = editor() else { return };
    ed.app_mut().set_playhead(secs(3.0));
    ed.frames(2);
    ed.press(Key::C);
    let near = at(&mut ed, secs(3.0), 20.0) + egui::vec2(3.0, 0.0);
    // Shift+click: every track, at the snapped frame.
    let total = ed.project().clips.len();
    mod_click(&mut ed, near, Modifiers::SHIFT);
    assert_eq!(starts(&ed).get(1), Some(&secs(3.0)), "Shift+click snaps");
    assert!(ed.project().clips.len() > total);
    ed.ctrl(Key::Z);
    // Alt+click: the same spot, no magnet.
    mod_click(&mut ed, near, Modifiers::ALT);
    let cut = *starts(&ed).get(1).expect("split");
    assert_ne!(cut, secs(3.0), "Alt+click does not snap: {cut:?}");
    assert!((cut.0 - secs(3.0).0).abs() < secs(0.2).0);
}
