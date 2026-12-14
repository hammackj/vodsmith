//! Standalone videos on the library page.

use egui_kittest::kittest::Queryable;

use super::Editor;

/// New video… asks for a name, makes the video in the library and opens it
/// in the editor; back on the library page it has a card.
#[test]
fn new_video_makes_one_and_opens_it() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("library");
    std::fs::create_dir_all(&root).unwrap();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root.clone());
    ed.settle("the library is scanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some()
    });
    ed.wait_for_label("VIDEOS");
    ed.click("New video\u{2026}");
    ed.wait_for_label("Create video");
    let name = ed.harness().get_by_role(egui::accesskit::Role::TextInput);
    name.focus();
    name.type_text("Raid Night");
    ed.frames(2);
    ed.click("Create video");
    ed.settle("the video opens", |a| a.project().is_some());
    let dir = root.join("videos/raid-night");
    assert!(dir.join("video.vodsmith.json").is_file());
    assert_eq!(
        ed.app().project().unwrap().metadata.title,
        "Raid Night",
        "titled with its name"
    );
    ed.app_mut().close_episode_for_test();
    ed.settle("back on the library", |a| a.project().is_none());
    ed.app_mut().use_library_for_test(root);
    ed.settle("rescanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some_and(|s| s.videos.len() == 1)
    });
}
