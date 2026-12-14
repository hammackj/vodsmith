//! The episode thumbnail from the series' layout. Temp library,
//! series and project; nothing is launched (`spawn_programs` is off in
//! tests, launches are only recorded).

use std::path::{Path, PathBuf};

use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use vodsmith_core::series::Series;
use vodsmith_core::thumblayout::{Anchor, FramePlacement, Slot, SlotKind, ThumbLayout};
use vodsmith_media::gallery::{self, Cover};
use vodsmith_media::series::SeriesList;
use vodsmith_media::thumbepisode;

use super::Editor;
use crate::ui::thumbpick::Route;

fn frame_layout() -> ThumbLayout {
    ThumbLayout {
        size: (320, 180),
        slots: vec![Slot {
            id: "frame".into(),
            kind: SlotKind::Frame,
            anchor: Anchor::Center,
            offset: (0.0, 0.0),
            width: 1.0,
            height: Some(1.0),
            z: 0,
            visible: true,
        }],
        background: [0, 0, 0, 255],
    }
}

fn library(krita: bool) -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("library");
    let mut list = SeriesList::load_from(&root).unwrap();
    list.add(Series {
        id: "brightvale".into(),
        name: "Spirit of Brightvale".into(),
        game: Some("eq".into()),
        thumbnail_layout: Some(frame_layout()),
        thumbnail_template: krita.then(|| "/nonexistent/series.kra".to_string()),
        ..Default::default()
    })
    .unwrap();
    (t, root)
}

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
    for (i, s) in [0u32, 62].iter().enumerate() {
        let name = format!("{:02}-peak-00h{:02}m{:02}s.png", i + 1, s / 60, s % 60);
        image::RgbaImage::from_pixel(64, 36, image::Rgba([30 * (i as u8 + 1), 90, 160, 255]))
            .save(dir.join(name))
            .unwrap();
    }
}

fn button(ed: &mut Editor, label: &str) {
    ed.harness()
        .get_all_by_role_and_label(Role::Button, label)
        .last() // the window is drawn above the top bar's own "Export"
        .unwrap_or_else(|| panic!("no button {label:?}"))
        .click();
    ed.frames(2);
}

/// Candidate 2's Adjust…; the template window opens (a click on
/// the candidate itself makes the thumbnail at once).
fn pick_frame(ed: &mut Editor) {
    ed.app_mut().framegrab_ui().spawn_programs = false;
    let dir = ed.project_dir().join("elsewhere/thumbnails");
    write_candidates(&dir);
    ed.app_mut().thumbpick().offer(dir);
    ed.click("Pick thumbnail…");
    ed.frames(2);
    assert_eq!(ed.app_mut().thumbpick().route(), Route::Template);
    ed.harness()
        .get_all_by_label("Adjust…")
        .nth(1)
        .expect("an Adjust… per candidate")
        .click();
    ed.frames(2);
}

/// With a layout, a click on a candidate makes it the thumbnail.
#[test]
fn a_click_on_a_candidate_makes_it_the_thumbnail() {
    let (_t, root) = library(false);
    let mut ed = open_episode(root);
    ed.app_mut().framegrab_ui().spawn_programs = false;
    let dir = ed.project_dir().join("elsewhere/thumbnails");
    write_candidates(&dir);
    ed.app_mut().thumbpick().offer(dir);
    ed.click("Pick thumbnail…");
    ed.frames(2);
    ed.click("Use candidate 2 (peak, 0:01:02)");
    let jpg = ed.project_dir().join("thumbnails/brightvale_ep01.jpg");
    for _ in 0..300 {
        ed.frames(1);
        if jpg.is_file() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(jpg.is_file(), "the thumbnail was made");
    assert!(
        ed.app_mut()
            .thumbpick()
            .episode_window()
            .is_none_or(|w| !w.is_open()),
        "no placement window"
    );
}

#[test]
fn layout_without_krita_exports_the_jpg_the_counter_and_the_cover() {
    let (_t, root) = library(false);
    let mut ed = open_episode(root.clone());
    pick_frame(&mut ed);
    // The Krita dialog stays closed; the template window is open.
    assert!(!ed.app_mut().framegrab_ui().dialog_open());
    assert!(ed.app_mut().thumbpick().episode_window().unwrap().is_open());
    for _ in 0..200 {
        ed.frames(1);
        if ed
            .app_mut()
            .thumbpick()
            .episode_window()
            .unwrap()
            .rendered()
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        ed.app_mut()
            .thumbpick()
            .episode_window()
            .unwrap()
            .rendered()
    );

    let placement = FramePlacement {
        zoom: 1.5,
        pan: (0.25, -0.5),
    };
    ed.app_mut()
        .thumbpick()
        .episode_window()
        .unwrap()
        .set_choices(placement, "Big fight");
    button(&mut ed, "Export");
    let jpg = ed.project_dir().join("thumbnails/brightvale_ep01.jpg");
    let paths = vodsmith_core::io::ProjectPaths::new(ed.project_dir());
    // The sidecar is written last (after the JPG and the PNG).
    for _ in 0..300 {
        ed.frames(1);
        if jpg.is_file() && thumbepisode::saved_choices(&paths, "brightvale", 1).is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(jpg.is_file(), "the thumbnail was not exported");
    assert!(std::fs::metadata(&jpg).unwrap().len() <= 2_000_000);
    // A copy beside the rendered video (no export folder set in tests).
    let beside = ed
        .project_dir()
        .join(".vodsmith/exports/brightvale-01/brightvale-01.jpg");
    assert!(beside.is_file(), "no copy beside the video");
    let side = thumbepisode::saved_choices(&paths, "brightvale", 1).unwrap();
    assert_eq!(side.placement, placement);
    assert_eq!(side.title_override.as_deref(), Some("Big fight"));

    // The series counter and the gallery cover moved.
    let mut seen = false;
    for _ in 0..100 {
        let list = SeriesList::load_from(&root).unwrap();
        if list.get("brightvale").unwrap().last_episode == 1 {
            let scan = gallery::scan(&list);
            let entry = scan
                .series
                .iter()
                .find(|s| s.series.id == "brightvale")
                .unwrap();
            let ep = entry.episodes.iter().find(|e| e.number == 1).unwrap();
            assert!(matches!(ep.cover, Cover::Thumbnail(_)), "{:?}", ep.cover);
            seen = true;
            break;
        }
        ed.frames(1);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(seen, "last_episode was not recorded");

    // Reopen from the picker: the sidecar is restored.
    ed.app_mut().thumbpick().episode_window().unwrap().reset();
    ed.frames(2);
    ed.click("Spirit of Brightvale › #1");
    ed.click("Thumbnail…");
    ed.wait_for_label("Current thumbnail image");
    button(&mut ed, "Adjust placement…");
    let win = ed.app_mut().thumbpick().episode_window().unwrap();
    assert!(win.is_open());
    assert_eq!(win.placement(), Some(placement));
    assert_eq!(win.title_override(), Some("Big fight"));
}

/// A layout saved elsewhere (the layout editor, the agent) shows in the
/// open window without reopening it.
#[test]
fn the_open_window_follows_a_saved_layout() {
    let (_t, root) = library(false);
    let mut ed = open_episode(root.clone());
    pick_frame(&mut ed);
    assert!(ed.app_mut().thumbpick().episode_window().unwrap().is_open());
    let mut red = frame_layout();
    red.background = [200, 0, 0, 255];
    SeriesList::load_from(&root)
        .unwrap()
        .edit("brightvale", |s| s.thumbnail_layout = Some(red.clone()))
        .unwrap();
    for _ in 0..200 {
        ed.frames(1);
        if ed.app_mut().thumbpick().episode_window().unwrap().layout() == Some(&red) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(
        ed.app_mut().thumbpick().episode_window().unwrap().layout(),
        Some(&red)
    );
}

#[test]
fn with_both_templates_krita_stays_the_default_and_the_route_can_switch() {
    let (_t, root) = library(true);
    let mut ed = open_episode(root);
    ed.app_mut().framegrab_ui().spawn_programs = false;
    let dir = ed.project_dir().join("elsewhere/thumbnails");
    write_candidates(&dir);
    ed.app_mut().thumbpick().offer(dir);
    ed.click("Pick thumbnail…");
    ed.frames(2);
    assert_eq!(ed.app_mut().thumbpick().route(), Route::Krita);
    ed.wait_for_label("Template");
    // Krita route: the Make thumbnail dialog, unchanged.
    ed.click("Use candidate 1 (peak, 0:00:00)");
    ed.frames(2);
    assert!(ed.app_mut().framegrab_ui().dialog_open());
    assert!(
        !ed.app_mut()
            .thumbpick()
            .episode_window()
            .is_some_and(|w| w.is_open())
    );
}

#[test]
fn open_in_krita_writes_the_kra_and_launches_krita() {
    if vodsmith_media::kra::kritarunner().is_none() {
        eprintln!("skipping: kritarunner is not installed");
        return;
    }
    let (_t, root) = library(false);
    let mut ed = open_episode(root);
    pick_frame(&mut ed);
    button(&mut ed, "Open in Krita");
    ed.settle_krita("krita is launched", |a| {
        a.launched_programs().iter().any(|l| l.program == "krita")
    });
    let last = ed.app_mut().framegrab_ui().launched.last().unwrap().clone();
    assert_eq!(last.program, "krita");
    assert!(last.path.ends_with("thumbnails/brightvale_ep01.kra"));
    assert!(last.path.is_file());
}

#[test]
fn the_picker_route_is_the_shared_rule() {
    // A blank template entry counts as none for the editor, the CLI and
    // the agent alike.
    let (_t, root) = library(false);
    let mut list = SeriesList::load_from(&root).unwrap();
    list.edit("brightvale", |s| s.thumbnail_template = Some("  ".into()))
        .unwrap();
    let series = list.get("brightvale").unwrap().clone();
    assert_eq!(
        vodsmith_media::thumbepisode::auto_route(Some(&series)),
        vodsmith_media::thumbepisode::AutoRoute::Layout
    );
    let mut ed = open_episode(root);
    ed.app_mut().framegrab_ui().spawn_programs = false;
    pick_frame(&mut ed);
    assert_eq!(ed.app_mut().thumbpick().route(), Route::Template);
}

#[test]
fn the_zoom_controls_scale_the_frame_in_its_slot() {
    let (_t, root) = library(false);
    let mut ed = open_episode(root);
    pick_frame(&mut ed);
    let zoom = |ed: &mut Editor| {
        ed.app_mut()
            .thumbpick()
            .episode_window()
            .unwrap()
            .placement()
            .unwrap()
            .zoom
    };
    assert_eq!(zoom(&mut ed), 1.0);
    button(&mut ed, "2×");
    assert!((zoom(&mut ed) - 2.0).abs() < 1e-9);
    button(&mut ed, "+");
    assert!((zoom(&mut ed) - 2.5).abs() < 1e-9);
    button(&mut ed, "\u{2212}");
    button(&mut ed, "\u{2212}");
    assert!((zoom(&mut ed) - 1.6).abs() < 1e-9);
    // Never below just covering the slot.
    for _ in 0..5 {
        button(&mut ed, "\u{2212}");
    }
    assert_eq!(zoom(&mut ed), 1.0);
    button(&mut ed, "1.5×");
    button(&mut ed, "Reset frame");
    assert_eq!(zoom(&mut ed), 1.0);
}
