//! Series intro and outro in the gallery and the editor, with a temp
//! series whose video assets are made by ffmpeg.

use std::path::{Path, PathBuf};
use std::process::Command;

use egui::Key;
use egui_kittest::kittest::Queryable;
use vodsmith_core::model::{BookendTransition, TransitionKind};
use vodsmith_core::series::Series;
use vodsmith_core::time::Ns;
use vodsmith_media::series::SeriesList;

use super::Editor;

fn make_video(path: &Path, secs: u32) -> bool {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc=size=640x360:rate=30:duration={secs}"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency=440:duration={secs}"))
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
        .arg(path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// A library with the series `brightvale` and an intro and outro video asset.
fn library(with_bookends: bool) -> Option<(tempfile::TempDir, PathBuf, PathBuf)> {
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
    if !make_video(&dir.join("assets/video/intro.mp4"), 1)
        || !make_video(&dir.join("assets/video/outro.mp4"), 2)
    {
        eprintln!("skipping: ffmpeg cannot make test videos");
        return None;
    }
    if with_bookends {
        list.edit("brightvale", |s| {
            s.intro = Some("intro.mp4".into());
            s.outro = Some("outro.mp4".into());
            s.intro_transition = Some(BookendTransition {
                kind: TransitionKind::DipToBlack,
                duration: Ns(200_000_000),
            });
        })
        .unwrap();
    }
    Some((t, root, dir))
}

fn start(root: PathBuf) -> Editor {
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    ed.settle("the library is scanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some()
    });
    ed.click("Spirit of Brightvale, no episodes yet");
    ed
}

#[test]
fn the_series_dialog_stores_the_intro_outro_and_transition() {
    let Some((_t, root, _dir)) = library(false) else {
        return;
    };
    let mut ed = start(root.clone());
    ed.wait_for_label("Edit");
    ed.harness()
        .get_all_by_label("Edit")
        .last()
        .unwrap()
        .click();
    ed.frames(2);
    ed.wait_for_label("Intro");
    assert!(ed.has_label("Outro"));
    assert!(ed.has_label("Intro/outro transition"));
    let t = BookendTransition {
        kind: TransitionKind::Dissolve,
        duration: Ns(500_000_000),
    };
    ed.app_mut()
        .gallery_mut()
        .dialog_mut()
        .expect("dialog is open")
        .set_bookends_for_test("intro.mp4", "outro.mp4", t);
    ed.click("Save");
    let saved = SeriesList::load_from(&root)
        .unwrap()
        .get("brightvale")
        .cloned()
        .unwrap();
    assert_eq!(saved.intro.as_deref(), Some("intro.mp4"));
    assert_eq!(saved.outro.as_deref(), Some("outro.mp4"));
    assert_eq!(saved.intro_transition, Some(t));
}

#[test]
fn a_new_episode_starts_with_the_intro_and_ends_with_the_outro_and_undoes() {
    let Some((_t, root, _dir)) = library(true) else {
        return;
    };
    let mut ed = start(root);
    ed.click("New episode #1");
    ed.settle("the episode opens", |a| a.project().is_some());
    ed.settle("the intro and outro are placed", |a| {
        a.project().is_some_and(|p| !p.bookends.outro.is_empty())
    });
    let p = ed.project();
    let (intro, outro) = vodsmith_media::bookends::current(&p);
    assert!(!intro.is_empty() && !outro.is_empty());
    let starts = |ids: &[vodsmith_core::model::ClipId]| {
        ids.iter()
            .map(|id| p.clip(*id).unwrap().timeline_start)
            .collect::<Vec<_>>()
    };
    assert!(starts(&intro).iter().all(|s| *s == Ns::ZERO));
    assert!(starts(&outro).iter().all(|s| *s == Ns(1_000_000_000)));
    assert_eq!(
        p.bookends.transition.unwrap().kind,
        TransitionKind::DipToBlack
    );

    // Placing is one user step on top of the episode edit: one undo removes it.
    let n = ed.undo_log().len();
    ed.ctrl(Key::Z);
    assert_eq!(ed.undo_log().len(), n - 1);
    assert!(ed.project().clips.is_empty());
    assert!(ed.project().bookends.intro.is_empty());
}

#[test]
fn the_episode_panel_toggles_and_updates_the_bookends() {
    let Some((_t, root, dir)) = library(true) else {
        return;
    };
    let mut ed = start(root);
    ed.click("New episode #1");
    ed.settle("the intro and outro are placed", |a| {
        a.project().is_some_and(|p| !p.bookends.outro.is_empty())
    });
    ed.click("Spirit of Brightvale › #1");
    ed.wait_for_label("SERIES INTRO AND OUTRO");

    // Intro off: the outro ripples to the start.
    ed.click("Intro");
    assert!(
        ed.project().bookends.intro.is_empty() || {
            vodsmith_media::bookends::current(&ed.project())
                .0
                .is_empty()
        }
    );
    let p = ed.project();
    let (_, outro) = vodsmith_media::bookends::current(&p);
    assert!(
        outro
            .iter()
            .all(|id| p.clip(*id).unwrap().timeline_start == Ns::ZERO)
    );
    ed.ctrl(Key::Z);
    assert!(
        !vodsmith_media::bookends::current(&ed.project())
            .0
            .is_empty()
    );

    // The series asset changes: Update replaces both.
    assert!(make_video(&dir.join("assets/video/intro.mp4"), 3));
    ed.click("Update intro/outro");
    let p = ed.project();
    let (intro, outro) = vodsmith_media::bookends::current(&p);
    assert!(
        intro
            .iter()
            .all(|id| p.clip(*id).unwrap().duration == Ns(3_000_000_000))
    );
    assert!(
        outro
            .iter()
            .all(|id| p.clip(*id).unwrap().timeline_start == Ns(3_000_000_000))
    );
}

/// Edit > Append outro to end of video puts the series' outro after the last
/// clip; without one it says what is missing instead of doing nothing.
#[test]
fn the_edit_menu_appends_the_series_outro() {
    let Some((_t, root, _dir)) = library(false) else {
        return;
    };
    let mut ed = start(root.clone());
    ed.click("New episode #1");
    ed.settle("the episode is open", |a| a.project().is_some());
    let menu = |ed: &mut Editor| {
        ed.click("Edit");
        ed.click("Text and outro");
        ed.click("Append outro to end of video");
        ed.frames(3);
    };

    menu(&mut ed);
    assert!(
        ed.app()
            .toast_texts()
            .iter()
            .any(|t| t.contains("has no outro yet")),
        "{:?}",
        ed.app().toast_texts()
    );
    assert!(ed.project().bookends.outro.is_empty());

    SeriesList::load_from(&root)
        .unwrap()
        .edit("brightvale", |s| s.outro = Some("outro.mp4".into()))
        .unwrap();
    menu(&mut ed);
    ed.settle("the outro is placed", |a| {
        a.project().is_some_and(|p| !p.bookends.outro.is_empty())
    });
    let p = ed.project();
    let (intro, outro) = vodsmith_media::bookends::current(&p);
    assert!(intro.is_empty(), "only the outro was asked for");
    let end = outro
        .iter()
        .map(|id| p.clip(*id).unwrap().timeline_end())
        .max()
        .unwrap();
    assert_eq!(
        end,
        p.timeline_duration(),
        "the outro is the end of the video"
    );
}

/// The series window's Outro list has the library's outros; the
/// one picked is what Append outro puts at the end.
#[test]
fn the_series_picks_a_library_outro_and_append_uses_it() {
    let Some((_t, root, dir)) = library(false) else {
        return;
    };
    let mut outros = vodsmith_media::outros::OutroList::load_from(&root).unwrap();
    outros
        .add(vodsmith_media::outros::Outro {
            id: "eq".into(),
            name: "EverQuest members".into(),
            ..Default::default()
        })
        .unwrap();
    // Its "render": the test clip.
    std::fs::copy(
        dir.join("assets/video/outro.mp4"),
        outros.dir_of("eq").join("outro.mp4"),
    )
    .unwrap();
    let mut ed = start(root.clone());
    ed.wait_for_label("Edit");
    ed.harness()
        .get_all_by_label("Edit")
        .last()
        .unwrap()
        .click();
    ed.frames(2);
    ed.wait_for_label("Outro");
    // The lists: intro, outro, transition.
    ed.harness()
        .get_all_by_role(egui::accesskit::Role::ComboBox)
        .nth(1)
        .unwrap()
        .click();
    ed.frames(2);
    ed.click("Outro: EverQuest members");
    ed.frames(2);
    ed.click("Save");
    let saved = SeriesList::load_from(&root)
        .unwrap()
        .get("brightvale")
        .cloned()
        .unwrap();
    assert_eq!(saved.outro_link.as_deref(), Some("eq"));
    assert_eq!(saved.outro, None);

    ed.click("New episode #1");
    ed.settle("the episode is open", |a| a.project().is_some());
    ed.click("Edit");
    ed.click("Text and outro");
    ed.click("Append outro to end of video");
    ed.settle("the outro is placed", |a| {
        a.project().is_some_and(|p| !p.bookends.outro.is_empty())
    });
    assert!(
        ed.app()
            .toast_texts()
            .iter()
            .any(|t| t.contains("EverQuest members")),
        "{:?}",
        ed.app().toast_texts()
    );
}
