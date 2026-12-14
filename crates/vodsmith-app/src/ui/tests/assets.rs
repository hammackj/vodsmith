//! The Assets tab with a temp series: add, list, remove, and the
//! no-series explanation. Native file dialogs are not driven; the tab's
//! `add_file` is what the dialog and drops end in.

use std::path::{Path, PathBuf};

use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use vodsmith_core::series::Series;
use vodsmith_media::series::SeriesList;

use super::Editor;
use crate::ui::panels::left::Tab;

/// A library with the series `brightvale`; returns its root and series folder.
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
    let dir = list.dir_of("brightvale").unwrap().to_path_buf();
    (t, root, dir)
}

fn open_assets_tab(root: PathBuf) -> Editor {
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
    ed
}

fn button(ed: &mut Editor, label: &str) {
    ed.harness()
        .get_all_by_role_and_label(Role::Button, label)
        .next()
        .unwrap_or_else(|| panic!("no button {label:?}"))
        .click();
    ed.frames(3);
}

fn png(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    image::RgbaImage::from_pixel(16, 9, image::Rgba([200, 40, 40, 255]))
        .save(&p)
        .unwrap();
    p
}

#[test]
fn add_shows_the_asset_and_remove_asks_then_deletes() {
    let (_t, root, series_dir) = library();
    let mut ed = open_assets_tab(root);
    let src = tempfile::tempdir().unwrap();

    let p = png(src.path(), "overlay.png");
    ed.app_mut().assets().add_file(&p);
    ed.frames(3);
    let stored = series_dir.join("assets/images/overlay.png");
    assert!(stored.is_file());
    assert!(ed.has_label("Asset overlay.png"));

    // A renamed text file is refused and nothing is stored.
    let fake = src.path().join("notes.png");
    std::fs::write(&fake, b"not an image").unwrap();
    ed.app_mut().assets().add_file(&fake);
    ed.frames(3);
    assert!(!series_dir.join("assets/images/notes.png").exists());
    assert!(!ed.has_label("Asset notes.png"));

    // Remove asks first: Cancel keeps the file, Remove deletes it.
    button(&mut ed, "Remove…");
    assert!(ed.has_label("Remove overlay.png from the series? The file is deleted."));
    button(&mut ed, "Cancel");
    assert!(stored.is_file());
    button(&mut ed, "Remove…");
    button(&mut ed, "Remove");
    assert!(!stored.exists());
    assert!(!ed.has_label("Asset overlay.png"));
}

#[test]
fn an_image_can_become_the_series_logo_and_reveal_opens_its_folder() {
    let (_t, root, series_dir) = library();
    let mut ed = open_assets_tab(root.clone());
    ed.app_mut().framegrab_ui().spawn_programs = false;
    let src = tempfile::tempdir().unwrap();
    ed.app_mut().assets().add_file(&png(src.path(), "mark.png"));
    ed.frames(3);

    button(&mut ed, "Set as series logo");
    assert!(series_dir.join("logos/series.png").is_file());
    let list = SeriesList::load_from(&root).unwrap();
    assert_eq!(
        list.get("brightvale").unwrap().series_logo.as_deref(),
        Some("logos/series.png")
    );
    // The asset stays in the series folder as well.
    assert!(series_dir.join("assets/images/mark.png").is_file());

    button(&mut ed, "Reveal in folder");
    let launched = ed.app_mut().framegrab_ui().launched.clone();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].program, "xdg-open");
    assert_eq!(launched[0].path, series_dir.join("assets/images"));
}

#[test]
fn an_audio_asset_is_listed_and_a_dropped_one_is_imported_into_the_episode() {
    let (_t, root, series_dir) = library();
    let mut ed = open_assets_tab(root);
    let src = tempfile::tempdir().unwrap();
    let wav = src.path().join("bed.wav");
    std::fs::write(&wav, silent_wav()).unwrap();
    ed.app_mut().assets().add_file(&wav);
    ed.frames(3);
    let stored = series_dir.join("assets/audio/bed.wav");
    assert!(stored.is_file());
    assert!(ed.has_label("Asset bed.wav"));

    // Releasing a dragged asset on the timeline hands it to the media code.
    super::init_gst();
    let before = ed.project().assets.len();
    ed.app_mut().assets().import_for_test(&stored);
    ed.frames(2);
    ed.click("Add to timeline");
    ed.settle("the audio is imported", |a| {
        a.project().is_some_and(|p| p.assets.len() > before) && a.media_idle()
    });
}

#[test]
fn without_a_series_the_tab_explains() {
    let mut ed = Editor::new();
    ed.app_mut().left_tab = Tab::Assets;
    ed.frames(3);
    assert!(ed.has_label(
        "Open a project from a series to use its assets: logos, fonts, images, music and intro clips shared by every episode."
    ));
}

fn silent_wav() -> Vec<u8> {
    let (rate, samples) = (8000u32, 4000u32);
    let data = samples * 2;
    let mut b = Vec::new();
    b.extend(b"RIFF");
    b.extend((36 + data).to_le_bytes());
    b.extend(b"WAVEfmt ");
    b.extend(16u32.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(1u16.to_le_bytes());
    b.extend(rate.to_le_bytes());
    b.extend((rate * 2).to_le_bytes());
    b.extend(2u16.to_le_bytes());
    b.extend(16u16.to_le_bytes());
    b.extend(b"data");
    b.extend(data.to_le_bytes());
    b.extend(vec![0u8; data as usize]);
    b
}
