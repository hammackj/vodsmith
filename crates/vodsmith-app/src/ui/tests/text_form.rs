//! Editor tests: Edit > Add text… places a styled text overlay
//! (drawn to a cached PNG, faded in, one undo step), and Edit text… changes
//! it, with undo bringing back the old text and picture.

use egui::Key;
use egui_kittest::kittest::Queryable;
use vodsmith_core::model::{Clip, ClipContent};

use super::Editor;
use super::timeline_transitions::secs;

/// A font file from the repo, so the test does not depend on what is
/// installed.
const INTER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/assets/fonts/Inter-Regular.ttf"
);

fn texts(ed: &Editor) -> Vec<Clip> {
    ed.project()
        .clips
        .iter()
        .filter(|c| matches!(&c.content, ClipContent::Image { text: Some(_), .. }))
        .cloned()
        .collect()
}

fn image_and_text(c: &Clip) -> (String, String) {
    let ClipContent::Image {
        image,
        text: Some(b),
        ..
    } = &c.content
    else {
        panic!("not a text overlay")
    };
    let t = b
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    (image.clone(), t)
}

fn menu(ed: &mut Editor, item: &str) {
    ed.click("Edit");
    ed.click("Text and outro");
    ed.harness().get_by_label_contains(item).click();
    ed.frames(3);
}

#[test]
fn add_text_places_a_styled_overlay_and_edit_text_changes_it_with_undo() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.frames(2);
    ed.app_mut().set_playhead(secs(1.0));
    menu(&mut ed, "Add text");
    {
        let f = ed.app_mut().text_form_mut().expect("the window opened");
        assert_eq!(f.text, "Thank You\nFor Watching!", "the outro's defaults");
        f.text = "Hello\nWorld".into();
        f.font = INTER.into();
        f.bold = false;
        f.length = 3.0;
    }
    ed.frames(2);
    ed.click("Add");
    ed.frames(2);
    assert!(ed.app_mut().text_form_mut().is_none(), "the window closed");
    let added = texts(&ed);
    assert_eq!(added.len(), 1);
    let c = &added[0];
    let (image, text) = image_and_text(c);
    assert_eq!(text, "Hello\nWorld");
    assert!(std::path::Path::new(&image).is_file(), "the PNG was drawn");
    assert!(image.contains("/.vodsmith/text/"));
    let fps = ed.project().settings.fps;
    assert_eq!(c.fade_in, fps.snap(secs(1.25)));
    assert_eq!((c.timeline_start, c.duration), (secs(1.0), secs(3.0)));
    let ClipContent::Image { place, .. } = &c.content else {
        unreachable!()
    };
    assert!((place.y - 700.0 / 1080.0).abs() < 1e-9);

    // One undo step for the text and its fade.
    ed.ctrl(Key::Z);
    assert!(texts(&ed).is_empty());
    ed.ctrl_shift(Key::Z);
    assert_eq!(texts(&ed).len(), 1);

    // Edit text… on the selected overlay.
    let id = texts(&ed)[0].id;
    let project = ed.project();
    ed.app_mut()
        .timeline
        .selection
        .select_clip(&project, id, false);
    ed.frames(2);
    menu(&mut ed, "Edit text");
    {
        let f = ed
            .app_mut()
            .text_form_mut()
            .expect("the edit window opened");
        assert_eq!(f.editing, Some(id));
        assert_eq!(f.text, "Hello\nWorld");
        f.text = "Changed".into();
    }
    ed.frames(2);
    ed.click("Save");
    ed.frames(2);
    let (new_image, new_text) = image_and_text(&texts(&ed)[0]);
    assert_eq!(new_text, "Changed");
    assert_ne!(new_image, image, "a new picture for the new text");
    assert!(std::path::Path::new(&new_image).is_file());
    ed.ctrl(Key::Z);
    assert_eq!(
        image_and_text(&texts(&ed)[0]),
        (image, "Hello\nWorld".to_string())
    );
}
