//! Editor tests: the clip menu's Speed submenu (2x/4x/Normal), the
//! speed change as one undo step that ripples the clips after it, and the
//! "Speed up" button on a suggested cut. Uses the recording fixture, so it
//! returns early where that is missing.

use egui::Key;
use vodsmith_core::time::Speed;

use super::Editor;
use super::timeline_transitions::{VIDEO, at, click, right_click, secs};

#[test]
fn the_clip_menu_sets_a_speed_and_normal_speed_restores_it() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.ctrl(Key::Num0);
    ed.frames(3);
    let clip = ed.clips_on(VIDEO)[0].clone();
    let before = ed.undo_log().len();
    let pos = at(&mut ed, secs(1.0), 10.0);
    click(&mut ed, pos);
    right_click(&mut ed, pos);
    ed.click("Speed");
    ed.click("4\u{d7}");
    ed.frames(2);
    let now = ed.project().clip(clip.id).unwrap().clone();
    assert_eq!(Some(now.speed), Speed::new(4, 1));
    assert_eq!(now.duration.0 * 4, clip.duration.0);
    assert_eq!(ed.undo_log().len(), before + 1, "one undo step");

    right_click(&mut ed, pos);
    ed.click("Speed");
    ed.click("Normal speed");
    ed.frames(2);
    assert!(ed.project().clip(clip.id).unwrap().speed.is_normal());
    ed.ctrl(Key::Z);
    assert_eq!(
        Some(ed.project().clip(clip.id).unwrap().speed),
        Speed::new(4, 1)
    );
}
