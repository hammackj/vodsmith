//! Editor tests: Punch in at the playhead, panning a punch-in by
//! dragging the preview, and accepting suggestions. Each is one undo step.

use egui::{Event, PointerButton, Pos2, vec2};
use vodsmith_core::effect::{EffectKind, EffectParam};
use vodsmith_core::model::Effect;

use super::Editor;
use super::timeline_transitions::secs;

fn editor() -> Option<Editor> {
    let mut ed = Editor::with_recording()?;
    ed.frames(2);
    Some(ed)
}

fn steps(ed: &Editor) -> usize {
    ed.undo_log().len()
}

fn zooms(ed: &Editor) -> Vec<Effect> {
    ed.project()
        .effects
        .iter()
        .filter(|e| e.kind() == EffectKind::Zoom)
        .cloned()
        .collect()
}

fn centre_x(e: &Effect) -> Vec<f64> {
    e.keys_of(EffectParam::ZoomX)
        .map(|k| k.iter().map(|k| k.value).collect())
        .unwrap_or_default()
}

#[test]
fn punch_in_adds_an_eased_zoom_in_one_undo_step() {
    let Some(mut ed) = editor() else { return };
    ed.app_mut().set_playhead(secs(1.0));
    let before = steps(&ed);
    ed.click("Punch in");
    ed.frames(3);
    let z = zooms(&ed);
    assert_eq!(z.len(), 1, "{:?}", ed.app().toast_texts());
    let scale = z[0].keys_of(EffectParam::ZoomScale).expect("scale keys");
    assert_eq!(
        scale.iter().map(|k| k.value).collect::<Vec<_>>(),
        [1.0, 1.3, 1.3, 1.0]
    );
    assert_eq!(steps(&ed), before + 1);
    ed.ctrl(egui::Key::Z);
    assert!(zooms(&ed).is_empty());
}

#[test]
fn dragging_the_preview_inside_a_punch_in_moves_its_centre_in_one_step() {
    let Some(mut ed) = editor() else { return };
    ed.app_mut().set_playhead(secs(1.0));
    ed.click("Punch in");
    ed.frames(2);
    ed.app_mut().set_playhead(secs(2.0));
    ed.frames(4);
    assert_eq!(centre_x(&zooms(&ed)[0]), [0.5, 0.5]);
    let frame = ed.app().zoom_state().frame_rect.expect("pannable preview");
    let from = frame.center();
    let by = vec2(frame.width() * 0.2, 0.0);
    ed.harness().event(Event::PointerMoved(from));
    ed.frames(1);
    let button = |ed: &mut Editor, pos: Pos2, pressed| {
        ed.harness().event(Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
    };
    button(&mut ed, from, true);
    ed.frames(1);
    for i in 1..=6 {
        ed.harness()
            .event(Event::PointerMoved(from + by * (i as f32 / 6.0)));
        ed.frames(1);
    }
    button(&mut ed, from + by, false);
    ed.frames(3);
    let before = steps(&ed);
    let x = centre_x(&zooms(&ed)[0]);
    assert_eq!(x.len(), 2);
    // The picture followed the pointer right, so the window moved left.
    assert!(x[0] < 0.5 && (x[0] - x[1]).abs() < 1e-9, "{x:?}");
    assert_eq!(steps(&ed), before, "the drag is already one step");
    ed.ctrl(egui::Key::Z);
    assert_eq!(centre_x(&zooms(&ed)[0]), [0.5, 0.5]);
}

#[test]
fn accepting_a_suggestion_adds_the_zoom_in_one_undo_step() {
    let Some(mut ed) = editor() else { return };
    ed.click("Punch-ins");
    ed.frames(2);
    let shared = ed.app().shared().expect("open");
    let rev = shared.snapshot().revision;
    shared.replace_punch_in_suggestions(
        vec![vodsmith_media::highlights::PunchInSuggestion {
            at: secs(1.0),
            len: secs(3.0),
            score: 3.0,
            reason: "1 death from the agent".into(),
        }],
        rev,
    );
    ed.settle("the panel shows it", |_| true);
    ed.frames(3);
    assert!(ed.has_label("1 death from the agent"));
    let before = steps(&ed);
    ed.click("Accept");
    ed.frames(3);
    assert_eq!(zooms(&ed).len(), 1, "{:?}", ed.app().toast_texts());
    assert_eq!(steps(&ed), before + 1);
    assert!(shared.punch_in_suggestions().is_empty());
    ed.ctrl(egui::Key::Z);
    assert!(zooms(&ed).is_empty());
}

#[test]
fn rejecting_a_suggestion_changes_nothing_in_the_project() {
    let Some(mut ed) = editor() else { return };
    ed.click("Punch-ins");
    let shared = ed.app().shared().expect("open");
    let rev = shared.snapshot().revision;
    shared.replace_punch_in_suggestions(
        vec![vodsmith_media::highlights::PunchInSuggestion {
            at: secs(1.0),
            len: secs(3.0),
            score: 3.0,
            reason: "a moment".into(),
        }],
        rev,
    );
    ed.settle("the panel shows it", |_| true);
    ed.frames(3);
    let before = steps(&ed);
    ed.click("Reject");
    ed.frames(3);
    assert!(shared.punch_in_suggestions().is_empty());
    assert_eq!(steps(&ed), before);
    assert!(zooms(&ed).is_empty());
}
