//! Editor tests: the add window (one undo step), dragging and
//! scaling the overlay's box on the preview, and the edit window.

use egui::{Event, PointerButton, Pos2, vec2};
use vodsmith_core::model::{Clip, ClipContent};

use super::Editor;
use super::timeline_transitions::secs;

fn editor() -> Option<Editor> {
    let mut ed = Editor::with_recording()?;
    ed.frames(2);
    Some(ed)
}

/// A 200x100 PNG in a throwaway folder; the folder must outlive the test.
fn png() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("logo.png");
    image::RgbaImage::from_pixel(200, 100, image::Rgba([255, 128, 0, 255]))
        .save(&path)
        .unwrap();
    (dir, path)
}

fn overlays(ed: &Editor) -> Vec<Clip> {
    ed.project()
        .clips
        .iter()
        .filter(|c| c.is_image())
        .cloned()
        .collect()
}

fn pointer(ed: &mut Editor, pos: Pos2, pressed: bool) {
    ed.harness().event(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    });
}

fn drag(ed: &mut Editor, from: Pos2, by: egui::Vec2) {
    ed.harness().event(Event::PointerMoved(from));
    ed.frames(1);
    pointer(ed, from, true);
    ed.frames(1);
    for i in 1..=6 {
        ed.harness()
            .event(Event::PointerMoved(from + by * (i as f32 / 6.0)));
        ed.frames(1);
    }
    pointer(ed, from + by, false);
    ed.frames(3);
}

/// Adds a watermark through the window: Edit menu, the file path, Add.
fn add_watermark(ed: &mut Editor, path: &std::path::Path) {
    ed.click("Edit");
    ed.click("Add image overlay\u{2026}");
    assert!(ed.has_label("Add image overlay"), "the window opened");
    let form = ed.app_mut().overlay_state_mut().form.as_mut().unwrap();
    form.path = path.to_string_lossy().into_owned();
    ed.frames(2);
    ed.click("Add");
    ed.frames(3);
}

fn place(c: &Clip) -> vodsmith_core::model::OverlayPlace {
    match &c.content {
        ClipContent::Image { place, .. } => *place,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_add_window_places_a_watermark_over_the_episode_in_one_undo_step() {
    let Some(mut ed) = editor() else { return };
    let (_dir, path) = png();
    let steps = ed.undo_log().len();
    add_watermark(&mut ed, &path);
    let all = overlays(&ed);
    assert_eq!(all.len(), 1, "{:?}", ed.app().toast_texts());
    let c = &all[0];
    assert_eq!(c.timeline_start, vodsmith_core::time::Ns::ZERO);
    assert_eq!(c.duration, ed.project().timeline_duration());
    assert!(place(c).opacity < 0.5, "a watermark is faint");
    assert!(!ed.has_label("Add image overlay"), "the window closed");
    assert_eq!(ed.undo_log().len(), steps + 1, "one undo step");
    // It is selected, and its box is on the preview.
    ed.frames(2);
    assert!(ed.app().overlay_state().box_rect.is_some());
    ed.ctrl(egui::Key::Z);
    assert!(overlays(&ed).is_empty());
    ed.ctrl_shift(egui::Key::Z);
    assert_eq!(overlays(&ed).len(), 1);
}

#[test]
fn the_window_refuses_a_missing_file_and_stays_open() {
    let Some(mut ed) = editor() else { return };
    let steps = ed.undo_log().len();
    add_watermark(&mut ed, std::path::Path::new("/no/such/picture.png"));
    assert!(overlays(&ed).is_empty());
    assert!(ed.has_label("Add image overlay"), "still open");
    assert!(ed.has_label("/no/such/picture.png does not exist."));
    assert_eq!(ed.undo_log().len(), steps);
}

/// A watermark placed and selected, the playhead inside it.
fn with_overlay() -> Option<(Editor, tempfile::TempDir)> {
    let mut ed = editor()?;
    let (dir, path) = png();
    ed.app_mut().set_playhead(secs(1.0));
    add_watermark(&mut ed, &path);
    ed.app_mut().set_playhead(secs(1.0));
    ed.frames(3);
    assert!(ed.app().overlay_state().box_rect.is_some(), "box drawn");
    Some((ed, dir))
}

#[test]
fn dragging_the_box_on_the_preview_moves_the_overlay_in_one_undo_step() {
    let Some((mut ed, _dir)) = with_overlay() else {
        return;
    };
    let before = place(&overlays(&ed)[0]);
    let steps = ed.undo_log().len();
    let b = ed.app().overlay_state().box_rect.unwrap();
    // The preview frame is as wide as the box over its width fraction.
    let frame_w = b.width() / before.w as f32;
    drag(&mut ed, b.center(), vec2(-frame_w * 0.2, 0.0));
    let after = place(&overlays(&ed)[0]);
    assert!(
        (after.x - (before.x - 0.2)).abs() < 0.03,
        "{} -> {}",
        before.x,
        after.x
    );
    assert!((after.y - before.y).abs() < 0.02);
    assert_eq!(after.w, before.w);
    assert_eq!(ed.undo_log().len(), steps + 1);
    ed.ctrl(egui::Key::Z);
    assert!((place(&overlays(&ed)[0]).x - before.x).abs() < 1e-9);
}

#[test]
fn the_corner_handle_scales_and_keeps_the_pictures_shape() {
    let Some((mut ed, _dir)) = with_overlay() else {
        return;
    };
    let before = place(&overlays(&ed)[0]);
    let steps = ed.undo_log().len();
    let b = ed.app().overlay_state().box_rect.unwrap();
    let frame_w = b.width() / before.w as f32;
    let handle = ed.app().overlay_state().handle_rect.unwrap().center();
    // Dragging the corner left narrows the box (the top-right watermark's
    // corner is inside the frame).
    drag(&mut ed, handle, vec2(-frame_w * 0.04, 0.0));
    let after = place(&overlays(&ed)[0]);
    assert!(
        (after.w - (before.w - 0.04)).abs() < 0.01,
        "{} -> {}",
        before.w,
        after.w
    );
    assert_eq!(ed.undo_log().len(), steps + 1);
}

#[test]
fn the_edit_window_sets_a_fade_as_one_undo_step() {
    let Some((mut ed, _dir)) = with_overlay() else {
        return;
    };
    let id = overlays(&ed)[0].id;
    ed.app_mut().overlay_state_mut().editing = Some(id);
    ed.frames(3);
    assert!(ed.has_label("Fade in"), "the edit window opened");
    assert!(ed.has_label("Opacity"));
    let steps = ed.undo_log().len();
    ed.set_value_accesskit("Fade in (seconds)", 1.5);
    ed.frames(3);
    assert_eq!(
        overlays(&ed)[0].fade_in,
        vodsmith_core::time::Ns(1_500_000_000)
    );
    assert_eq!(ed.undo_log().len(), steps + 1);
}
