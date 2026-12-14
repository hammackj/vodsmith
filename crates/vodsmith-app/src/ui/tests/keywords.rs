//! Transcript keywords in the editor.

use super::Editor;

/// The Transcript panel's Keywords… opens the window with the lists (the
/// shared test config is never written: nothing is added here).
#[test]
fn keywords_opens_from_the_transcript_panel() {
    let mut ed = Editor::new();
    assert!(!ed.app().keywords_open());
    ed.click("Keywords\u{2026}");
    ed.settle("the window opens", |a| a.keywords_open());
    ed.wait_for_label("ALL VIDEOS");
    ed.wait_for_label("Suggest from the transcript");
    ed.wait_for_label("Chapters at keywords");
}
