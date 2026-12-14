//! The thumbnail layout editor on a temp series: preset, drag with
//! snapping (and Alt), resize, inspector edits, undo, save and cancel.

use std::path::PathBuf;

use egui::{Key, Modifiers, Pos2, Rect, vec2};
use egui_kittest::kittest::Queryable;
use vodsmith_core::series::Series;
use vodsmith_core::thumblayout::{Anchor, Slot, SlotKind};
use vodsmith_media::logos::{self, LogoKind};
use vodsmith_media::series::SeriesList;

use super::Editor;
use crate::ui::panels::left::Tab;

/// A library with the series `brightvale` and a square series logo; returns its
/// root and series folder.
fn library() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("library");
    let mut list = SeriesList::load_from(&root).unwrap();
    list.add(Series {
        id: "brightvale".into(),
        name: "Spirit of Brightvale".into(),
        ..Default::default()
    })
    .unwrap();
    let src = t.path().join("logo.png");
    image::RgbaImage::from_pixel(20, 20, image::Rgba([220, 40, 40, 255]))
        .save(&src)
        .unwrap();
    logos::attach(&mut list, "brightvale", LogoKind::Series, &src).unwrap();
    let dir = list.dir_of("brightvale").unwrap().to_path_buf();
    (t, root, dir)
}

/// The editor window open on a series without a layout (so the Corner badge
/// preset is the starting copy), with the first preview drawn.
fn open_editor(root: PathBuf) -> Editor {
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    ed.settle("the library is scanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some()
    });
    ed.click("Spirit of Brightvale, no episodes yet");
    ed.click("New episode #1");
    ed.settle("the episode opens", |a| a.project().is_some());
    ed.app_mut().left_tab = Tab::Assets;
    ed.frames(3);
    ed.click("Thumbnail layout");
    ed.settle("the window opens and renders", |a| {
        a.thumb_layout().is_open()
            && a.thumb_layout().sample_loaded()
            && a.thumb_layout().renders() >= 1
    });
    ed.frames(2);
    ed
}

fn layout(ed: &Editor) -> vodsmith_core::thumblayout::ThumbLayout {
    ed.app().thumb_layout().layout().expect("open").clone()
}

fn slot(ed: &Editor, id: &str) -> Slot {
    layout(ed).slots.into_iter().find(|s| s.id == id).unwrap()
}

/// Screen position of a canvas pixel.
fn screen(ed: &mut Editor, x: f32, y: f32) -> Pos2 {
    let r: Rect = ed.first_rect("Thumbnail canvas");
    let k = r.width() / layout(ed).size.0 as f32;
    r.min + vec2(x, y) * k
}

fn drag(ed: &mut Editor, from: Pos2, to: Pos2, mods: Modifiers) {
    let h = ed.harness();
    h.event_modifiers(egui::Event::PointerMoved(from), mods);
    h.step();
    h.event_modifiers(
        egui::Event::PointerButton {
            pos: from,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: mods,
        },
        mods,
    );
    h.step();
    for i in 1..=6 {
        let p = from + (to - from) * (i as f32 / 6.0);
        h.event_modifiers(egui::Event::PointerMoved(p), mods);
        h.step();
    }
    h.event_modifiers(
        egui::Event::PointerButton {
            pos: to,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: mods,
        },
        mods,
    );
    h.step();
    h.step();
}

/// Drags the series logo (top-left, 345.6 px square) so its right and
/// bottom edges end `gap` canvas pixels inside the canvas corner.
fn drag_logo_to_corner(ed: &mut Editor, gap: f32, mods: Modifiers) {
    let from = screen(ed, 211.2, 205.2);
    // Right edge now 384 px, bottom edge 378 px.
    let to = screen(
        ed,
        211.2 + (1920.0 - gap - 384.0),
        205.2 + (1080.0 - gap - 378.0),
    );
    drag(ed, from, to, mods);
}

/// Clicks a widget that may sit below the inspector's visible part.
fn click_scrolled(ed: &mut Editor, label: &str) {
    ed.wait_for_label(label);
    ed.harness().get_by_label(label).scroll_to_me();
    ed.frames(3);
    ed.click(label);
}

fn file(dir: &std::path::Path) -> Vec<u8> {
    std::fs::read(vodsmith_media::series::series_file(dir)).unwrap()
}

#[test]
fn drag_snaps_undo_restores_save_writes_and_cancel_keeps_the_file() {
    let (_t, root, dir) = library();
    let mut ed = open_editor(root.clone());
    assert!(ed.app().thumb_layout().layout().is_some());
    let original = layout(&ed);
    let file_before = file(&dir);
    let project_undo = ed.undo_log().len();

    // Drag the logo to within 3 px of the bottom-right: both edges snap.
    drag_logo_to_corner(&mut ed, 3.0, Modifiers::NONE);
    let logo = slot(&ed, "series_logo");
    assert_eq!(ed.app().thumb_layout().selected(), Some("series_logo"));
    assert!(
        (logo.offset.0 - (1.0 - 0.18)).abs() < 1e-6,
        "{:?}",
        logo.offset
    );
    assert!(
        (logo.offset.1 - (1.0 - 345.6 / 1080.0)).abs() < 1e-6,
        "{:?}",
        logo.offset
    );

    // The preview is redrawn off the UI thread for the new layout.
    let seen = ed.app().thumb_layout().renders();
    ed.settle("the preview follows", |a| a.thumb_layout().renders() > seen);

    // Ctrl+Z undoes the whole drag in one step; redo brings it back.
    ed.ctrl(Key::Z);
    assert_eq!(layout(&ed), original);
    ed.ctrl_shift(Key::Z);
    assert_eq!(slot(&ed, "series_logo").offset, logo.offset);
    // The project's own undo did not run: no edit was made to it.
    assert_eq!(ed.undo_log().len(), project_undo);

    // Cancel leaves the series file as it was.
    ed.click("Cancel");
    assert!(!ed.app().thumb_layout().is_open());
    assert_eq!(file(&dir), file_before);
    assert!(
        SeriesList::load_from(&root)
            .unwrap()
            .get("brightvale")
            .unwrap()
            .thumbnail_layout
            .is_none()
    );

    // Open again, drag, save: the file has the new anchor offset.
    ed.click("Thumbnail layout");
    ed.settle("the window opens", |a| a.thumb_layout().is_open());
    ed.frames(3);
    drag_logo_to_corner(&mut ed, 3.0, Modifiers::NONE);
    ed.click("Save layout");
    assert!(!ed.app().thumb_layout().is_open());
    let saved = SeriesList::load_from(&root).unwrap();
    let l = saved
        .get("brightvale")
        .unwrap()
        .thumbnail_layout
        .clone()
        .unwrap();
    let s = l.slots.iter().find(|s| s.id == "series_logo").unwrap();
    assert_eq!(s.anchor, Anchor::TopLeft);
    assert!((s.offset.0 - 0.82).abs() < 1e-6);
}

#[test]
fn alt_turns_snapping_off() {
    let (_t, root, _dir) = library();
    let mut ed = open_editor(root);
    drag_logo_to_corner(&mut ed, 3.0, Modifiers::ALT);
    let logo = slot(&ed, "series_logo");
    // Right edge stays 3 px inside the canvas: offset x = (1920 - 3 - 345.6) / 1920.
    let want = (1920.0 - 3.0 - 345.6) / 1920.0;
    assert!((logo.offset.0 - want).abs() < 2e-3, "{:?}", logo.offset);
    assert!((logo.offset.0 - 0.82).abs() > 1e-4);
}

#[test]
fn corner_handle_resizes_with_the_aspect_kept() {
    let (_t, root, _dir) = library();
    let mut ed = open_editor(root);
    ed.click("Slot series_logo");
    let before = slot(&ed, "series_logo");
    // Bottom-right corner of the logo: (384, 378) in canvas pixels.
    let from = screen(&mut ed, 384.0, 378.0);
    let to = screen(&mut ed, 384.0 + 100.0, 378.0 + 100.0);
    drag(&mut ed, from, to, Modifiers::NONE);
    let after = slot(&ed, "series_logo");
    assert!(
        after.width > before.width + 0.04,
        "{} -> {}",
        before.width,
        after.width
    );
    // The top-left corner stayed where it was.
    assert!((after.offset.0 - before.offset.0).abs() < 1e-6);
    assert!((after.offset.1 - before.offset.1).abs() < 1e-6);
    ed.ctrl(Key::Z);
    assert_eq!(slot(&ed, "series_logo").width, before.width);
}

#[test]
fn inspector_edits_list_actions_and_the_preset_warning() {
    let (_t, root, _dir) = library();
    let mut ed = open_editor(root);

    // Anchor picker: the slot keeps its place on the canvas.
    ed.click("Slot series_logo");
    let before = slot(&ed, "series_logo");
    ed.click("Anchor bottom right");
    let after = slot(&ed, "series_logo");
    assert_eq!(after.anchor, Anchor::BottomRight);
    let l = layout(&ed);
    let a = before.rect(l.size, Some(1.0));
    let b = after.rect(l.size, Some(1.0));
    assert!((a.x - b.x).abs() < 1e-6 && (a.y - b.y).abs() < 1e-6);

    // Pattern placeholder buttons and the text switches.
    ed.click("Slot number");
    click_scrolled(&mut ed, "Insert {ep_title}");
    click_scrolled(&mut ed, "Uppercase");
    let SlotKind::Text(t) = slot(&ed, "number").kind else {
        panic!("a text slot")
    };
    assert_eq!(t.pattern, "{ep}{ep_title}");
    assert!(t.uppercase);

    // Hide, add, raise, delete.
    ed.click("Hide frame");
    assert!(!slot(&ed, "frame").visible);
    ed.click("Add Panel");
    assert_eq!(ed.app().thumb_layout().selected(), Some("panel1"));
    ed.click("Add Text");
    ed.click("Add Image");
    assert_eq!(layout(&ed).slots.len(), 7);
    ed.click("Raise");
    ed.click("Delete slot");
    assert_eq!(layout(&ed).slots.len(), 6);
    assert!(!layout(&ed).slots.iter().any(|s| s.id == "image1"));

    // Size choice.
    ed.click("1280×720");
    assert_eq!(layout(&ed).size, (1280, 720));

    // The layout is edited: a preset asks before replacing it.
    let edited = layout(&ed);
    ed.click("Big title");
    assert_eq!(layout(&ed), edited);
    assert!(ed.has_label("Replace the edited layout with Big title? Undo brings it back."));
    ed.click("Keep my layout");
    assert_eq!(layout(&ed), edited);
    ed.click("Big title");
    ed.click("Replace");
    let l = layout(&ed);
    assert!(l.slots.iter().any(|s| s.id == "title"));
    assert_eq!(l.size, (1280, 720));
    ed.ctrl(Key::Z);
    assert_eq!(layout(&ed), edited);
}

#[test]
fn krita_template_export_writes_the_series_file_and_asks_before_overwriting() {
    if vodsmith_media::kra::kritarunner().is_none() {
        eprintln!("skipping: kritarunner is not installed");
        return;
    }
    let (_t, root, dir) = library();
    let mut ed = open_editor(root.clone());
    ed.click("Export as Krita template");
    ed.settle_krita("the export finishes", |a| a.thumb_layout().kra_done() >= 1);
    let status = ed.app().thumb_layout().kra_status().unwrap().to_owned();
    let kra = dir.join("thumbnail_template.kra");
    assert!(kra.is_file(), "{status}");
    let list = SeriesList::load_from(&root).unwrap();
    assert_eq!(
        list.get("brightvale")
            .unwrap()
            .thumbnail_template
            .as_deref(),
        // Inside the series folder: stored relative to it.
        Some("thumbnail_template.kra")
    );

    // A second export asks first; keeping leaves the file alone.
    let before = std::fs::read(&kra).unwrap();
    ed.click("Export as Krita template");
    assert!(
        ed.has_label("thumbnail_template.kra already exists in the series folder. Overwrite it?")
    );
    ed.click("Keep existing file");
    assert_eq!(ed.app().thumb_layout().kra_done(), 1);
    assert_eq!(std::fs::read(&kra).unwrap(), before);
}

/// The series page itself has a Thumbnail layout… button.
#[test]
fn the_series_page_opens_the_layout_editor() {
    let (_t, root, _dir) = library();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    ed.settle("the library is scanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some()
    });
    ed.click("Spirit of Brightvale, no episodes yet");
    ed.wait_for_label("Thumbnail layout\u{2026}");
    assert!(!ed.app().thumb_layout().is_open());
    ed.click("Thumbnail layout\u{2026}");
    ed.settle("the layout editor opens", |a| a.thumb_layout().is_open());
}

#[test]
fn the_gallery_series_settings_open_the_layout_editor() {
    let (_t, root, _dir) = library();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    ed.settle("the library is scanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some()
    });
    ed.click("Spirit of Brightvale, no episodes yet");
    ed.wait_for_label("Edit");
    ed.harness()
        .get_all_by_label("Edit")
        .last()
        .unwrap()
        .click();
    ed.frames(2);
    ed.wait_for_label("Thumbnail layout…");
    assert!(!ed.app().thumb_layout().is_open());
    // The dialog's (the series page has one too).
    ed.harness()
        .get_all_by_label("Thumbnail layout…")
        .last()
        .unwrap()
        .click();
    ed.settle("the layout editor opens", |a| a.thumb_layout().is_open());
}

#[test]
fn every_series_logo_can_be_previewed_without_changing_the_layout() {
    let (t, root, _dir) = library();
    let mut list = SeriesList::load_from(&root).unwrap();
    for rgb in [[40, 200, 40], [40, 40, 220]] {
        let src = t.path().join(format!("alt-{}.png", rgb[1]));
        image::RgbaImage::from_pixel(40, 20, image::Rgba([rgb[0], rgb[1], rgb[2], 255]))
            .save(&src)
            .unwrap();
        logos::add_alt(&mut list, "brightvale", &src).unwrap();
    }
    let mut ed = open_editor(root);
    let before = layout(&ed);
    assert!(ed.has_label("Logo 1") && ed.has_label("Logo 2") && ed.has_label("Logo 3"));
    let renders = ed.app().thumb_layout().renders();
    ed.click("Logo 3");
    ed.settle("the preview is drawn with logo 3", |a| {
        a.thumb_layout().renders() > renders
    });
    // Only the preview changed: the slot still stands for the episode's pick.
    assert_eq!(layout(&ed), before);
}
