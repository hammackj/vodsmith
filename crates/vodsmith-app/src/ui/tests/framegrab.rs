//! Editor tests: `G` and the camera button save the frame at the
//! playhead; the card offers "Open folder" and "Make thumbnail...".

use egui::Key;
use egui_kittest::kittest::Queryable;
use vodsmith_core::time::Ns;

use super::Editor;

fn at(ed: &mut Editor, secs: f64) {
    let ns = Ns((secs * 1e9) as i64);
    ed.app_mut().set_playhead(ns);
}

#[test]
fn g_saves_the_frame_at_the_playhead_and_the_card_offers_the_next_steps() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.app_mut().framegrab_ui().spawn_programs = false;
    at(&mut ed, 1.0);
    ed.press(Key::G);
    ed.settle("the frame is saved", |a| a.framegrab_saved().is_some());

    let f = ed.app().framegrab_saved().unwrap();
    assert!(f.path.is_file(), "{:?}", f.path);
    assert!(
        f.path
            .starts_with(ed.project_dir().join("thumbnails/frames"))
    );
    assert!(
        f.path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with("_00-00-01-00.jpg")
    );
    assert_eq!(f.info.timeline_ns, 1_000_000_000);
    assert!(
        ed.app()
            .toast_texts()
            .iter()
            .any(|t| t.starts_with("Saved ")),
        "{:?}",
        ed.app().toast_texts()
    );
    // Grabbing does not change the project.
    assert!(ed.undo_log().is_empty() || ed.undo_log().iter().all(|(_, s)| !s.contains("marker")));

    // The card's buttons.
    ed.click("Open folder");
    let launched = ed.app_mut().framegrab_ui().launched.clone();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].program, "xdg-open");
    assert_eq!(launched[0].path, ed.project_dir().join("thumbnails/frames"));

    ed.click("Make thumbnail…");
    ed.frames(2);
    assert!(ed.app_mut().framegrab_ui().dialog_open());
    // No series: the dialog says what is missing instead of failing silently.
    // (The window title has the same text as the button: click the button.)
    ed.harness()
        .get_all_by_role_and_label(egui::accesskit::Role::Button, "Make thumbnail")
        .next()
        .unwrap()
        .click();
    ed.frames(2);
    ed.settle("the make answers", |a| a.framegrab_dialog_error().is_some());
    let err = ed.app().framegrab_dialog_error().unwrap();
    assert!(err.contains("no series"), "{err}");
}

#[test]
fn the_camera_button_does_the_same_and_a_second_grab_gets_its_own_file() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.app_mut().framegrab_ui().spawn_programs = false;
    at(&mut ed, 0.5);
    ed.click("Grab frame");
    ed.settle("the first frame", |a| a.framegrab_saved().is_some());
    let first = ed.app().framegrab_saved().unwrap().path.clone();
    ed.click("Dismiss");
    ed.settle("the card is gone", |a| a.framegrab_saved().is_none());
    ed.click("Grab frame");
    ed.settle("the second frame", |a| a.framegrab_saved().is_some());
    let second = ed.app().framegrab_saved().unwrap().path.clone();
    assert_ne!(first, second);
    assert!(second.to_string_lossy().ends_with("-2.jpg"), "{second:?}");
    assert!(first.is_file() && second.is_file());
}

#[test]
fn g_in_a_gap_reports_it() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.app_mut().framegrab_ui().spawn_programs = false;
    at(&mut ed, 600.0);
    ed.press(Key::G);
    ed.settle("the error toast", |a| {
        a.toast_texts()
            .iter()
            .any(|t| t.contains("Frame grab failed"))
    });
    assert!(ed.app().framegrab_saved().is_none());
}
