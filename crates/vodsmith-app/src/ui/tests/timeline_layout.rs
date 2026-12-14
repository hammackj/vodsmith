//! Editor tests: dragging lane edges resizes the rows, the heights
//! are kept per episode in `.vodsmith/ui-state.json`, never in the project.

use egui::vec2;
use egui_kittest::kittest::Queryable;
use vodsmith_core::io::ProjectPaths;
use vodsmith_media::upgrade::UiState;

use super::Editor;

const RESIZE_A1: &str = "Resize A1 Mic lane height";

fn lane_h(ed: &Editor, name: &str) -> f32 {
    let id = ed.track(name).id;
    let t = ed.app().timeline_for_test();
    t.view_for_test().lane_for_track(id).expect("lane").height
}

#[test]
fn dragging_an_edge_resizes_saves_and_survives_reopening() {
    let mut ed = Editor::new();
    let before = lane_h(&ed, "A1 Mic");
    let project_file = ProjectPaths::new(ed.project_dir()).project_file();
    let project_json = std::fs::read(&project_file).unwrap();

    ed.drag_label_by(RESIZE_A1, vec2(0.0, 40.0));
    ed.frames(3);
    let after = lane_h(&ed, "A1 Mic");
    assert!((after - (before + 40.0)).abs() < 4.0, "{before} -> {after}");

    // Saved when the drag ended; the project file is untouched.
    let paths = ProjectPaths::new(ed.project_dir());
    let saved = UiState::load(&paths);
    let id = ed.track("A1 Mic").id.0;
    assert_eq!(saved.track_heights.get(&id).copied(), Some(after));
    assert_eq!(std::fs::read(&project_file).unwrap(), project_json);
    assert!(ed.undo_log().is_empty(), "resizing is not an edit");

    // Reopen the episode: same height.
    let dir = ed.project_dir();
    ed.app_mut().open_other_for_test(dir);
    ed.frames(3);
    assert_eq!(lane_h(&ed, "A1 Mic"), after);
}

#[test]
fn heights_clamp_and_the_menu_resets_them() {
    let mut ed = Editor::new();
    let default = lane_h(&ed, "A1 Mic");
    // (The upper limit is covered by the geometry tests: the edge of a
    // very tall lane is beyond the test window's timeline panel.)
    ed.drag_label_by(RESIZE_A1, vec2(0.0, -600.0));
    ed.frames(3);
    assert_eq!(lane_h(&ed, "A1 Mic"), 24.0);

    // The header's context menu resets every lane. (The edge's
    // double-click reset is egui's `double_clicked`, which the test harness's
    // fixed frame time cannot reproduce reliably.)
    ed.wait_for_label("Track A1 Mic");
    ed.harness().get_by_label("Track A1 Mic").click_secondary();
    ed.frames(2);
    ed.click("Reset all track heights");
    ed.frames(2);
    assert_eq!(lane_h(&ed, "A1 Mic"), default);
    let paths = ProjectPaths::new(ed.project_dir());
    assert!(UiState::load(&paths).track_heights.is_empty());
}
