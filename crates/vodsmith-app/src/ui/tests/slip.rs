//! Editor tests: picking which part of a take a clip plays without
//! moving it. Alt-dragging a clip's body slips its source (the outro's
//! footage: which 30 s of the take), and right-click > Source start types
//! where it starts. Each is one undo step.

use egui::{Key, Modifiers, PointerButton};
use egui_kittest::kittest::Queryable;

use super::Editor;
use super::timeline_transitions::{VIDEO, at, button, right_click, secs};

/// A recording split at 2 s; the first clip (0–2 s) has footage after it.
fn editor() -> Option<Editor> {
    let mut ed = Editor::with_recording()?;
    ed.ctrl(Key::Num0);
    ed.app_mut().set_playhead(secs(2.0));
    ed.frames(2);
    ed.press(Key::S);
    ed.ctrl(Key::Num0);
    ed.frames(3);
    Some(ed)
}

#[test]
fn alt_drag_slips_the_source_and_keeps_the_clip_in_place() {
    let Some(mut ed) = editor() else {
        return;
    };
    let before = ed.clips_on(VIDEO)[0].clone();
    assert_eq!(before.source_in, secs(0.0));
    // Alt held from the press: dragging left plays later footage.
    let from = at(&mut ed, secs(1.0), 20.0);
    let to = at(&mut ed, secs(0.5), 20.0);
    ed.harness().event(egui::Event::PointerMoved(from));
    ed.frames(1);
    button(&mut ed, from, PointerButton::Primary, true, Modifiers::ALT);
    ed.frames(1);
    for i in 1..=6 {
        ed.harness().event(egui::Event::PointerMoved(
            from + (to - from) * (i as f32 / 6.0),
        ));
        ed.frames(1);
    }
    let label = ed.app().timeline_for_test().ghost_label_for_test();
    assert!(
        label.is_some_and(|l| l.starts_with("source 0.50 s")),
        "the slip says what it plays: {label:?}"
    );
    button(&mut ed, to, PointerButton::Primary, false, Modifiers::ALT);
    ed.frames(2);
    ed.harness()
        .event(egui::Event::ModifiersChanged(Modifiers::NONE));
    ed.frames(2);
    let after = ed.clips_on(VIDEO)[0].clone();
    assert_eq!(after.timeline_start, before.timeline_start, "not moved");
    assert_eq!(after.duration, before.duration);
    let fps = ed.project().settings.fps;
    assert_eq!(after.source_in, fps.snap(secs(0.5)), "{after:?}");
    ed.ctrl(Key::Z);
    assert_eq!(ed.clips_on(VIDEO)[0].source_in, secs(0.0), "one undo step");
}

#[test]
fn source_start_types_where_the_clip_starts_in_its_file() {
    let Some(mut ed) = editor() else {
        return;
    };
    let before = ed.clips_on(VIDEO)[0].clone();
    let p = at(&mut ed, secs(1.0), 20.0);
    right_click(&mut ed, p);
    ed.click("Source start");
    ed.frames(2);
    let text = egui::accesskit::Role::TextInput;
    ed.harness().get_all_by_role(text).last().unwrap().focus();
    ed.frames(1);
    ed.press_mod(Modifiers::COMMAND, Key::A);
    ed.harness()
        .get_all_by_role(text)
        .last()
        .unwrap()
        .type_text("0.25");
    ed.frames(2);
    assert!(
        ed.harness()
            .query_by_label_contains("plays 0.25 s")
            .is_some()
    );
    ed.click("Apply");
    ed.frames(2);
    let after = ed.clips_on(VIDEO)[0].clone();
    let fps = ed.project().settings.fps;
    assert_eq!(after.source_in, fps.snap(secs(0.25)));
    assert_eq!(after.timeline_start, before.timeline_start, "not moved");
}
