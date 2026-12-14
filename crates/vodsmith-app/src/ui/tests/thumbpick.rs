//! Pick a thumbnail from the export candidates. The export itself
//! is not run (it needs a render): the candidates are written where it
//! writes them and the app is told, as the export's end does.

use std::path::{Path, PathBuf};

use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use vodsmith_core::series::Series;
use vodsmith_media::series::SeriesList;
use vodsmith_media::testsupport::synthetic_kra;

use super::Editor;

/// A library with the series `brightvale`; its template is a synthetic `.kra`
/// when `template` is given.
fn library(template: Option<&Path>) -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("library");
    let mut list = SeriesList::load_from(&root).unwrap();
    list.add(Series {
        id: "brightvale".into(),
        name: "Spirit of Brightvale".into(),
        game: Some("eq".into()),
        thumbnail_template: template.map(|p| p.display().to_string()),
        ..Default::default()
    })
    .unwrap();
    (t, root)
}

/// Episode 1 of `brightvale` open in the editor.
fn open_episode(root: PathBuf) -> Editor {
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    ed.settle("the library is scanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some()
    });
    ed.click("Spirit of Brightvale, no episodes yet");
    ed.click("New episode #1");
    ed.settle("the episode opens", |a| a.project().is_some());
    ed
}

fn write_candidates(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    for (i, (kind, s)) in [("marker", 0u32), ("peak", 62), ("peak", 3725)]
        .iter()
        .enumerate()
    {
        let name = format!(
            "{:02}-{kind}-{:02}h{:02}m{:02}s.png",
            i + 1,
            s / 3600,
            (s / 60) % 60,
            s % 60
        );
        image::RgbaImage::from_pixel(64, 36, image::Rgba([30 * (i as u8 + 1), 90, 160, 255]))
            .save(dir.join(name))
            .unwrap();
    }
}

fn button(ed: &mut Editor, label: &str) {
    ed.harness()
        .get_all_by_role_and_label(Role::Button, label)
        .next()
        .unwrap_or_else(|| panic!("no button {label:?}"))
        .click();
    ed.frames(2);
}

#[test]
fn the_card_opens_the_grid_and_a_candidate_opens_make_thumbnail() {
    let (_t, root) = library(None);
    let mut ed = open_episode(root);
    ed.app_mut().framegrab_ui().spawn_programs = false;
    let dir = ed.project_dir().join("elsewhere/thumbnails");
    write_candidates(&dir);

    ed.app_mut().thumbpick().offer(dir);
    ed.click("Pick thumbnail…");
    ed.frames(2);
    assert!(ed.app_mut().thumbpick().is_open());
    // Accessible labels carry the kind and the timeline time.
    for label in [
        "Use candidate 1 (marker, 0:00:00)",
        "Use candidate 2 (peak, 0:01:02)",
        "Use candidate 3 (peak, 1:02:05)",
    ] {
        ed.wait_for_label(label);
    }
    assert!(!ed.app_mut().framegrab_ui().dialog_open());

    ed.click("Use candidate 2 (peak, 0:01:02)");
    ed.frames(2);
    assert!(ed.app_mut().framegrab_ui().dialog_open());
    assert!(!ed.app_mut().thumbpick().is_open());
    assert!(ed.has_label("Background: 02-peak-00h01m02s.png"));
}

#[test]
fn no_candidates_no_card_and_the_episode_panel_shows_the_current_jpg() {
    let (_t, root) = library(None);
    let mut ed = open_episode(root);
    assert!(!ed.app_mut().thumbpick().offered());
    assert!(!ed.has_label("Pick thumbnail…"));

    // An episode JPG exists (made earlier).
    let jpg = ed.project_dir().join("thumbnails/brightvale_ep01.jpg");
    std::fs::create_dir_all(jpg.parent().unwrap()).unwrap();
    image::RgbImage::from_pixel(64, 36, image::Rgb([200, 40, 40]))
        .save(&jpg)
        .unwrap();

    ed.click("Spirit of Brightvale › #1");
    ed.click("Thumbnail…");
    ed.frames(2);
    assert!(ed.app_mut().thumbpick().is_open());
    ed.wait_for_label("Current thumbnail image");
    assert!(ed.has_label("No candidates yet: Find candidates looks for the first and last frame and the busiest moments, or grab a frame with G."));
    assert!(ed.has_label("Find candidates"));
    // No .kra beside it: nothing to open or re-export from.
    assert!(!ed.has_label("Open in Krita"));
}

#[test]
fn pick_a_candidate_and_make_the_episode_jpg() {
    if vodsmith_media::kra::kritarunner().is_none() {
        eprintln!("skipping: kritarunner is not installed");
        return;
    }
    let scratch = tempfile::tempdir().unwrap();
    let template = scratch.path().join("series.kra");
    synthetic_kra(&template, 640, 360, 0);
    let (_t, root) = library(Some(&template));
    let mut ed = open_episode(root);
    ed.app_mut().framegrab_ui().spawn_programs = false;
    let dir = ed.project_dir().join("elsewhere/thumbnails");
    write_candidates(&dir);

    ed.app_mut().thumbpick().offer(dir);
    ed.click("Pick thumbnail…");
    ed.click("Use candidate 1 (marker, 0:00:00)");
    assert!(ed.app_mut().framegrab_ui().dialog_open());
    button(&mut ed, "Make thumbnail");
    let jpg = ed.project_dir().join("thumbnails/brightvale_ep01.jpg");
    ed.settle_krita("the thumbnail is made", |_| jpg.is_file());
    assert!(std::fs::metadata(&jpg).unwrap().len() <= 2_000_000);
    assert!(
        ed.project_dir()
            .join("thumbnails/brightvale_ep01.kra")
            .is_file()
    );
    // The template was only read.
    assert!(template.is_file());

    // The panel's entry now shows it, with the Krita actions.
    ed.settle("the dialog is idle", |a| {
        a.framegrab_dialog_error().is_none()
    });
    ed.click("Spirit of Brightvale › #1");
    ed.click("Thumbnail…");
    ed.wait_for_label("Current thumbnail image");
    ed.wait_for_label("Open in Krita");
    // The Make dialog is still open and has the same button.
    button(&mut ed, "Open in Krita");
    let launched = ed.app_mut().framegrab_ui().launched.clone();
    let last = launched.last().unwrap();
    assert_eq!(last.program, "krita");
    assert!(last.path.ends_with("thumbnails/brightvale_ep01.kra"));
}

#[test]
fn the_open_picker_shows_a_thumbnail_rendered_elsewhere() {
    let (_t, root) = library(None);
    let mut ed = open_episode(root);
    let dir = ed.project_dir().join("elsewhere/thumbnails");
    write_candidates(&dir);
    ed.app_mut().thumbpick().offer(dir);
    ed.click("Pick thumbnail…");
    ed.frames(2);
    assert!(ed.app_mut().thumbpick().is_open());
    assert!(ed.app_mut().thumbpick().current_image().is_none());

    // The agent or the CLI renders the episode JPG while the window is open.
    let jpg = ed.project_dir().join("thumbnails/brightvale_ep01.jpg");
    std::fs::create_dir_all(jpg.parent().unwrap()).unwrap();
    image::RgbImage::from_pixel(64, 36, image::Rgb([200, 20, 20]))
        .save(&jpg)
        .unwrap();
    let appeared = |ed: &mut Editor| {
        for _ in 0..200 {
            ed.frames(1);
            if ed.app_mut().thumbpick().current_image().is_some() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    };
    assert!(appeared(&mut ed), "the new JPG shows without reopening");

    // A re-render (new modified time) replaces the shown image.
    let before = ed.app_mut().thumbpick().current_image().cloned().unwrap();
    let later = before.mtime.unwrap() + std::time::Duration::from_secs(5);
    std::fs::File::options()
        .write(true)
        .open(&jpg)
        .unwrap()
        .set_modified(later)
        .unwrap();
    for _ in 0..200 {
        ed.frames(1);
        if ed.app_mut().thumbpick().current_image() != Some(&before) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let after = ed.app_mut().thumbpick().current_image().cloned().unwrap();
    assert_eq!(after.mtime, Some(later));
}
