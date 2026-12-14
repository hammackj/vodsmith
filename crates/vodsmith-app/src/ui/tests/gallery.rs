//! The series gallery start screen: library -> series -> episode,
//! by pointer and by keyboard, with accessible card labels. Every test uses
//! a temp library with programmatically made images.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use egui::Key;
use egui_kittest::kittest::Queryable;
use vodsmith_core::model::ProjectSettings;
use vodsmith_core::series::Series;
use vodsmith_core::time::FrameRate;
use vodsmith_media::logos::{self, LogoKind};
use vodsmith_media::series::SeriesList;

use super::Editor;

fn image(path: &Path, w: u32, h: u32, rgb: [u8; 3]) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    image::RgbImage::from_pixel(w, h, image::Rgb(rgb))
        .save(path)
        .unwrap();
    path.to_path_buf()
}

fn episode(list: &SeriesList, id: &str, n: u32, age: Duration) -> PathBuf {
    let dir = list.episode_dir(id, n).unwrap();
    vodsmith_core::io::create(
        &dir,
        ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080),
    )
    .unwrap();
    std::fs::File::options()
        .write(true)
        .open(dir.join("project.vodsmith.json"))
        .unwrap()
        .set_modified(SystemTime::now() - age)
        .unwrap();
    dir
}

const HOUR: u64 = 3600;

/// Three series: `brightvale` (logos, episodes 1 and 2), `nj` (no episodes) and
/// `gate` (episode 3 with a saved cover frame).
fn library() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("library");
    let mut list = SeriesList::load_from(&root).unwrap();
    for (id, name, game, last) in [
        ("brightvale", "Spirit of Brightvale", Some("eq"), 2),
        ("nj", "Testchar's Journey", None, 0),
        ("gate", "Gate Runners", None, 3),
    ] {
        list.add(Series {
            id: id.into(),
            name: name.into(),
            game: game.map(String::from),
            title_pattern: Some("{series} #{ep}".into()),
            last_episode: last,
            ..Default::default()
        })
        .unwrap();
    }
    let art = t.path().join("art");
    logos::attach(
        &mut list,
        "brightvale",
        LogoKind::Series,
        &image(&art.join("series.png"), 200, 100, [200, 40, 40]),
    )
    .unwrap();
    logos::attach(
        &mut list,
        "brightvale",
        LogoKind::Game,
        &image(&art.join("game.png"), 64, 64, [40, 40, 200]),
    )
    .unwrap();
    episode(&list, "brightvale", 1, Duration::from_secs(50 * HOUR));
    episode(&list, "brightvale", 2, Duration::from_secs(30 * HOUR));
    let gate = episode(&list, "gate", 3, Duration::from_secs(5 * 24 * HOUR));
    image(&gate.join(".vodsmith/cover.jpg"), 480, 270, [30, 160, 30]);
    (t, root)
}

fn on_library() -> (Editor, tempfile::TempDir, PathBuf) {
    let (t, root) = library();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root.clone());
    wait_for_scan(&mut ed);
    (ed, t, root)
}

fn wait_for_scan(ed: &mut Editor) {
    ed.settle("the library is scanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some()
    });
    ed.frames(2);
}

fn order(ed: &Editor) -> Vec<String> {
    ed.app()
        .gallery()
        .scan()
        .unwrap()
        .series
        .iter()
        .map(|s| s.series.id.clone())
        .collect()
}

/// No episode is on YouTube: both are drafts (the pill on the cover).
const BRIGHTVALE: &str =
    "Spirit of Brightvale, episode 2, edited yesterday, 2 drafts not on YouTube yet";

#[test]
fn library_shows_a_card_per_series_with_labels_and_images() {
    let (_t, root) = library();
    let mut ed = Editor::on_start_screen();
    ed.frames(2);
    let base = textures(&mut ed);
    ed.app_mut().use_library_for_test(root);
    wait_for_scan(&mut ed);
    assert_eq!(
        order(&ed),
        ["brightvale", "gate", "nj"],
        "newest activity first"
    );

    // Accessible labels: name, latest episode, last edit.
    assert!(ed.has_label(BRIGHTVALE));
    assert!(ed.has_label("Gate Runners, episode 3, edited 5 days ago, 1 draft not on YouTube yet"));
    assert!(ed.has_label("Testchar's Journey, no episodes yet"));
    assert!(ed.has_label("New series…"));

    use vodsmith_media::gallery::Cover;
    let scan = ed.app().gallery().scan().unwrap().clone();
    assert!(matches!(scan.series[0].cover, Cover::Logo(_)));
    assert!(matches!(scan.series[1].cover, Cover::Frame(_)));
    assert!(matches!(scan.series[2].cover, Cover::Placeholder));
    assert_eq!(scan.series[0].latest_episode(), Some(2));

    // The images arrive after the first frame: series logo (cover), game
    // logo and the saved frame become textures.
    wait_textures(&mut ed, base + 3);
}

fn textures(ed: &mut Editor) -> usize {
    ed.harness().ctx.tex_manager().read().allocated().count()
}

fn wait_textures(ed: &mut Editor, at_least: usize) {
    let end = std::time::Instant::now() + super::TIMEOUT;
    while textures(ed) < at_least {
        assert!(
            std::time::Instant::now() < end,
            "only {} textures",
            textures(ed)
        );
        ed.frames(1);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn series_then_new_episode_opens_the_editor_and_moves_the_series_first() {
    let (mut ed, _t, root) = on_library();
    ed.click("Gate Runners, episode 3, edited 5 days ago, 1 draft not on YouTube yet");
    assert_eq!(
        ed.app().gallery().view(),
        &crate::ui::gallery::View::Series("gate".into())
    );
    // The series view: header, the new-episode button and the episode card.
    assert!(ed.has_label("Gate Runners, episode 3, edited 5 days ago, media online"));
    assert!(ed.has_label("← Library"));
    assert!(ed.has_label("Edit"));

    ed.click("New episode #4");
    ed.settle("the new episode opens", |a| a.project().is_some());
    let p = ed.project();
    assert_eq!(p.metadata.series.as_deref(), Some("gate"));
    assert_eq!(p.metadata.episode, Some(4));
    assert_eq!(p.metadata.title, "Gate Runners #4");
    assert!(
        root.join("gate/episodes/ep004/project.vodsmith.json")
            .is_file()
    );
    assert_eq!(ed.undo_log()[0].0, vodsmith_core::model::Author::User);

    // Back on the start screen the series with the new episode is first.
    ed.app_mut().close_project_for_test();
    wait_for_scan(&mut ed);
    assert_eq!(order(&ed)[0], "gate");
    assert!(ed.has_label("Gate Runners, episode 4, edited just now, media online"));
}

#[test]
fn an_episode_opens_from_the_keyboard() {
    let (mut ed, _t, root) = on_library();
    // The first card has focus: Enter opens its series.
    ed.press(Key::Enter);
    assert_eq!(
        ed.app().gallery().view(),
        &crate::ui::gallery::View::Series("brightvale".into())
    );
    // Tab to the second episode card ("episode 1") and open it.
    ed.harness()
        .get_by_label_contains("Spirit of Brightvale, episode 1, ")
        .focus();
    ed.frames(1);
    ed.press(Key::Enter);
    ed.settle("the episode opens", |a| a.project().is_some());
    assert_eq!(
        ed.project_dir().canonicalize().unwrap(),
        root.join("brightvale/episodes/ep001")
            .canonicalize()
            .unwrap()
    );
}

#[test]
fn escape_goes_back_to_the_library() {
    let (mut ed, _t, _root) = on_library();
    ed.click(BRIGHTVALE);
    assert!(ed.has_label("← Library"));
    ed.press(Key::Escape);
    assert_eq!(
        ed.app().gallery().view(),
        &crate::ui::gallery::View::Library
    );
    assert!(ed.has_label("New series…"));
}

#[test]
fn new_series_dialog_creates_the_series_with_logos() {
    let (mut ed, t, root) = on_library();
    ed.click("New series…");
    ed.wait_for_label("Create series");
    let logo = image(&t.path().join("art/new.png"), 100, 50, [250, 250, 0]);
    ed.app_mut()
        .gallery_mut()
        .dialog_mut()
        .expect("dialog is open")
        .set_logo_for_test(LogoKind::Series, logo);
    // Id (0) and Name (1) are the first two text fields; the id follows
    // the name.
    let name = ed
        .harness()
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .nth(1)
        .unwrap();
    name.focus();
    name.type_text("Brand New Show");
    ed.frames(2);
    ed.click("Create series");
    ed.settle("the library is scanned again", |a| {
        !a.gallery().scanning()
            && a.gallery()
                .scan()
                .is_some_and(|s| s.series.iter().any(|e| e.series.id == "brand_new_show"))
    });
    ed.frames(2);
    assert!(ed.has_label("Brand New Show, no episodes yet"));
    let list = SeriesList::load_from(&root).unwrap();
    let s = list.get("brand_new_show").unwrap();
    assert_eq!(s.name, "Brand New Show");
    assert!(logos::path(&list, "brand_new_show", LogoKind::Series).is_some());
}

#[test]
fn new_series_dialog_reports_problems_and_keeps_open() {
    let (mut ed, _t, root) = on_library();
    ed.click("New series…");
    ed.click("Create series");
    assert!(ed.has_label("give the series a name"));
    assert!(ed.app_mut().gallery_mut().dialog_mut().is_some());
    assert_eq!(SeriesList::load_from(&root).unwrap().series.len(), 3);
    ed.click("Cancel");
    assert!(ed.app_mut().gallery_mut().dialog_mut().is_none());
}

#[test]
fn start_screen_keeps_open_project_and_recent_projects() {
    let mut ed = Editor::on_start_screen();
    ed.frames(3);
    assert!(ed.has_label("Open project…"));
    assert!(ed.has_label("New project…"));
    assert!(ed.has_label("New series…"));
}

#[test]
fn the_series_page_shows_the_game_name_not_its_id() {
    let (mut ed, _t, _root) = on_library();
    ed.click(BRIGHTVALE);
    assert!(ed.has_label("EverQuest"));
    assert!(!ed.has_label("eq"));
}

/// Gives an episode of the library a series, number, subtitle and title.
fn name_episode(list: &SeriesList, id: &str, n: u32, sub: &str, title: &str) {
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::model::Author;
    use vodsmith_core::session::ProjectSession;
    let mut s = ProjectSession::open(list.episode_dir(id, n).unwrap()).unwrap();
    for c in [
        EditCommand::SetEpisode {
            series: Some(id.into()),
            episode: Some(n),
            subtitle: Some(sub.into()),
        },
        EditCommand::SetMetadata {
            title: Some(title.into()),
            description: None,
            tags: None,
        },
    ] {
        s.execute(c, Author::User, None, None).unwrap();
    }
}

fn type_pattern(ed: &mut Editor, text: &str) {
    // Text fields: the series page's subtitle (0), then the dialog's name (1)
    // and title pattern (2).
    let field = |ed: &mut Editor| {
        ed.harness()
            .get_all_by_role(egui::accesskit::Role::TextInput)
            .nth(2)
            .unwrap()
            .focus();
    };
    field(ed);
    ed.frames(1);
    ed.press_mod(egui::Modifiers::COMMAND, Key::A);
    ed.harness()
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .nth(2)
        .unwrap()
        .type_text(text);
    ed.frames(2);
}

#[test]
fn series_dialog_previews_validates_and_updates_following_episodes() {
    let (_t, root) = library();
    let list = SeriesList::load_from(&root).unwrap();
    name_episode(&list, "brightvale", 1, "First", "My own title");
    name_episode(
        &list,
        "brightvale",
        2,
        "Dead End",
        "Spirit of Brightvale #2",
    );
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root.clone());
    wait_for_scan(&mut ed);
    ed.click("Spirit of Brightvale, episode 2, edited just now, 2 drafts not on YouTube yet");
    ed.wait_for_label("Edit");
    ed.harness()
        .get_all_by_label("Edit")
        .last()
        .unwrap()
        .click();
    ed.frames(2);
    ed.wait_for_label("Save");
    assert!(
        ed.harness().query_by_label_contains("{ep_title}").is_some(),
        "the placeholders are listed"
    );

    type_pattern(&mut ed, "{ep_title} - {series} - {ep:03}");
    assert!(ed.has_label("Episode 2: Dead End - Spirit of Brightvale - 002"));

    // An unknown placeholder shows the error inline and is not saved.
    type_pattern(&mut ed, "{foo} - {series}");
    assert!(
        ed.harness()
            .query_by_label_contains("unknown placeholder {foo}")
            .is_some()
    );
    ed.click("Save");
    assert!(ed.app_mut().gallery_mut().dialog_mut().is_some());
    let pattern = |root: &Path| {
        SeriesList::load_from(root).unwrap().series[0..3]
            .iter()
            .find(|s| s.id == "brightvale")
            .unwrap()
            .title_pattern
            .clone()
    };
    assert_eq!(pattern(&root).as_deref(), Some("{series} #{ep}"));

    type_pattern(&mut ed, "{ep_title} - {series} - {ep}");
    ed.click("Update following episodes");
    ed.wait_for_label("Updated 1 episode title(s).");
    assert_eq!(
        pattern(&root).as_deref(),
        Some("{ep_title} - {series} - {ep}")
    );
    let title = |n: u32| {
        vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(
            list.episode_dir("brightvale", n).unwrap(),
        ))
        .unwrap()
        .metadata
        .title
    };
    assert_eq!(title(2), "Dead End - Spirit of Brightvale - 2");
    assert_eq!(title(1), "My own title");
}

/// The series window sets the number the next episode gets, and the
/// series page's "New episode" button follows it. A number at or below an
/// existing episode is explained, not silently ignored.
#[test]
fn series_dialog_sets_the_next_episode_number() {
    let (mut ed, _t, root) = on_library();
    ed.click(BRIGHTVALE);
    ed.wait_for_label("New episode #3");
    let open_edit = |ed: &mut Editor| {
        ed.harness()
            .get_all_by_label("Edit")
            .last()
            .unwrap()
            .click();
        ed.frames(2);
        ed.wait_for_label("Next episode");
    };
    let type_next = |ed: &mut Editor, from: &str, text: &str| {
        let field = |ed: &mut Editor| {
            ed.harness()
                .get_all_by_role(egui::accesskit::Role::TextInput)
                .find(|n| n.value().as_deref() == Some(from))
                .expect("the Next episode field")
                .focus();
        };
        field(ed);
        ed.frames(1);
        ed.press_mod(egui::Modifiers::COMMAND, Key::A);
        ed.harness()
            .get_all_by_role(egui::accesskit::Role::TextInput)
            .find(|n| n.value().as_deref() == Some(from))
            .unwrap()
            .type_text(text);
        ed.frames(2);
    };

    open_edit(&mut ed);
    type_next(&mut ed, "3", "2");
    assert!(ed.has_label("#2 already exists, so the next one is #3"));
    type_next(&mut ed, "2", "50");
    ed.click("Save");
    wait_for_scan(&mut ed);
    ed.wait_for_label("New episode #50");
    let last = SeriesList::load_from(&root)
        .unwrap()
        .get("brightvale")
        .unwrap()
        .last_episode;
    assert_eq!(last, 49);

    // Not a number: the window says so and stays open.
    open_edit(&mut ed);
    type_next(&mut ed, "50", "x");
    ed.click("Save");
    assert!(ed.has_label("the next episode must be a whole number from 1"));
    assert!(ed.app_mut().gallery_mut().dialog_mut().is_some());
}

/// A short clip chosen as the outro in the New series window is copied into
/// the series' video assets and set as its outro on save.
#[test]
fn new_series_dialog_takes_an_outro_clip() {
    let Some(clip) = super::fixture("hevc.mkv") else {
        return;
    };
    let (mut ed, _t, root) = on_library();
    ed.click("New series…");
    ed.wait_for_label("Create series");
    assert!(
        ed.has_label("Outro"),
        "the outro row is offered for a new series"
    );
    ed.app_mut()
        .gallery_mut()
        .dialog_mut()
        .expect("dialog is open")
        .set_clip_for_test(true, clip);
    ed.frames(2);
    assert!(
        ed.harness().query_by_label_contains("hevc.mkv").is_some()
            || ed
                .harness()
                .query_all_by_role(egui::accesskit::Role::ComboBox)
                .any(|n| n.value().as_deref() == Some("hevc.mkv")),
        "the chosen clip is shown"
    );
    let name = ed
        .harness()
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .nth(1)
        .unwrap();
    name.focus();
    name.type_text("Clip Show");
    ed.frames(2);
    ed.click("Create series");
    // The clip is probed and copied on a worker; the window closes when the
    // save is done.
    ed.settle("the save finished", |a| a.gallery().dialog().is_none());
    wait_for_scan(&mut ed);
    let list = SeriesList::load_from(&root).unwrap();
    let s = list.get("clip_show").expect("the series was created");
    assert_eq!(s.outro.as_deref(), Some("hevc.mkv"));
    assert_eq!(s.intro, None);
    assert!(
        list.dir_of("clip_show")
            .unwrap()
            .join("assets/video/hevc.mkv")
            .is_file()
    );
}

/// An episode waiting in the render queue says so on its card, with its
/// place; one rendering says that instead.
#[test]
fn a_queued_episode_shows_its_place_in_the_queue() {
    let (t, root) = library();
    let qdir = t.path().join("queue");
    let mut q = crate::render_queue::Queue::load(&qdir).unwrap();
    for n in [2, 1] {
        let dir = root.join(format!("brightvale/episodes/ep00{n}"));
        let project = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&dir)).unwrap();
        let req = crate::render_queue::request_for_episode(&project, &dir);
        q.add(&project, &dir, format!("Episode {n}"), req).unwrap();
    }
    let first = q.entries[0].id.clone();
    q.set_state(&first, crate::render_queue::State::Rendering)
        .unwrap();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().gallery_mut().use_queue_dir_for_test(qdir);
    ed.app_mut().use_library_for_test(root);
    wait_for_scan(&mut ed);
    ed.click(BRIGHTVALE);
    ed.wait_for_label("Queue unrendered");
    assert!(
        ed.has_label_containing("episode 2, ") && ed.has_label_containing(", rendering now"),
        "episode 2 renders"
    );
    assert!(
        ed.has_label_containing(", queued #1 to render"),
        "episode 1 waits first in line"
    );
}

/// From a series page, Queue unrendered puts the episodes not
/// exported since they changed in the render queue, and an episode card's
/// right-click menu adds that episode with its last export's settings.
#[test]
fn episodes_are_queued_from_the_series_page() {
    let (mut ed, t, root) = on_library();
    let qdir = t.path().join("queue");
    ed.app_mut()
        .render_queue_mut()
        .use_dir_for_test(qdir.clone());
    // Episode 2 was exported (CRF 15) at its current revision.
    let ep2 = root.join("brightvale/episodes/ep002");
    let rev = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&ep2))
        .unwrap()
        .revision;
    let crf = crate::export::builtin()
        .into_iter()
        .find(|p| p.crf.is_some())
        .unwrap();
    let last = crate::render_queue::LastExport {
        request: crate::render_queue::QueuedRequest {
            preset: crf.clone(),
            out: PathBuf::from("/old/place.mp4"),
            range: None,
            lufs: Some(-14.0),
            lufs_chosen: true,
            captions: false,
            thumbnails: false,
            encoder: "auto".into(),
        },
        revision: rev,
        at: 0,
    };
    std::fs::write(
        ep2.join(".vodsmith/last-export.json"),
        serde_json::to_vec(&last).unwrap(),
    )
    .unwrap();

    ed.click(BRIGHTVALE);
    ed.wait_for_label("Queue unrendered");
    ed.click("Queue unrendered");
    let entries = ed.app_mut().render_queue_mut().entries_for_test();
    assert_eq!(entries.len(), 1, "episode 2 is exported already");
    assert!(entries[0].project_dir.ends_with("ep001"), "{entries:?}");
    assert!(ed.app().render_queue_window_open(), "the queue shows");

    // Right-click episode 2's card > Add to render queue.
    ed.app_mut().render_queue_mut().close_window_for_test();
    ed.frames(2);
    let card = ed
        .harness()
        .get_all_by_label_contains("episode 2, edited")
        .last()
        .expect("episode 2's card")
        .rect();
    let at = card.center();
    ed.harness().event(egui::Event::PointerMoved(at));
    ed.frames(1);
    for pressed in [true, false] {
        ed.harness().event(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
    }
    ed.frames(2);
    ed.click("Add to render queue");
    let entries = ed.app_mut().render_queue_mut().entries_for_test();
    assert_eq!(entries.len(), 2);
    let e2 = entries
        .iter()
        .find(|e| e.project_dir.ends_with("ep002"))
        .unwrap();
    assert_eq!(e2.request.preset, crf, "its last export's preset");
    assert_eq!(e2.request.lufs, Some(-14.0));
    assert_ne!(
        e2.request.out,
        PathBuf::from("/old/place.mp4"),
        "the output follows the export folder"
    );
    assert_eq!(e2.state, crate::render_queue::State::Waiting);
}

/// An export of a range of episode 1 neither renders it nor becomes the
/// series' settings with its range: Queue unrendered puts both episodes in
/// the queue, and both render whole.
#[test]
fn a_range_export_leaves_the_series_unrendered() {
    use crate::render_queue as rq;
    use vodsmith_core::io::ProjectPaths;
    use vodsmith_core::time::{Ns, Range};
    // The series' settings go in the test config, as the editor's do.
    vodsmith_media::dirs::isolate_for_tests();
    let (t, root) = library();
    let qdir = t.path().join("queue");
    let ep = |n: u32| root.join(format!("brightvale/episodes/ep00{n}"));
    // Both in the series, edited when they were before.
    for (n, hours) in [(1, 50), (2, 30)] {
        let paths = ProjectPaths::new(ep(n));
        let mut p = vodsmith_core::io::load(&paths).unwrap();
        p.metadata.series = Some("brightvale".into());
        p.metadata.episode = Some(n);
        vodsmith_core::io::save(&p, &paths).unwrap();
        std::fs::File::options()
            .write(true)
            .open(paths.project_file())
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(hours * HOUR))
            .unwrap();
    }
    let a = vodsmith_core::io::load(&ProjectPaths::new(ep(1))).unwrap();
    let mut request = rq::request_for_episode(&a, &ep(1));
    request.range = Some(Range::new(Ns(0), Ns(1_000_000_000)));
    rq::record_export(&a, &ep(1), request);

    let mut ed = Editor::on_start_screen();
    ed.app_mut().render_queue_mut().use_dir_for_test(qdir);
    ed.app_mut().use_library_for_test(root.clone());
    wait_for_scan(&mut ed);
    ed.click(BRIGHTVALE);
    ed.wait_for_label("Queue unrendered");
    ed.click("Queue unrendered");
    let entries = ed.app_mut().render_queue_mut().entries_for_test();
    assert_eq!(entries.len(), 2, "neither episode is rendered: {entries:?}");
    for e in &entries {
        assert_eq!(e.request.range, None, "{:?} renders whole", e.project_dir);
    }
}

/// A rendered episode has a check on its card (green as rendered, grey
/// when it was edited after the render); the others have none.
#[test]
fn rendered_episodes_have_a_check() {
    let (_t, root) = library();
    let ep2 = root.join("brightvale/episodes/ep002");
    let rev = vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&ep2))
        .unwrap()
        .revision;
    std::fs::write(
        ep2.join(".vodsmith/last-export.json"),
        format!(r#"{{"revision": {rev}}}"#),
    )
    .unwrap();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    wait_for_scan(&mut ed);
    ed.click(BRIGHTVALE);
    ed.wait_for_label("Queue unrendered");
    ed.frames(2);
    let rendered: Vec<String> = ed
        .harness()
        .query_all_by_label_contains(", rendered")
        .map(|n| format!("{n:?}"))
        .collect();
    assert_eq!(rendered.len(), 1, "{rendered:?}");
    assert!(rendered[0].contains("episode 2,"), "{rendered:?}");
}

#[test]
fn a_linked_episode_shows_its_views_and_a_difference() {
    let (_t, root) = library();
    let ep2 = root.join("brightvale/episodes/ep002");
    std::fs::write(
        ep2.join(".vodsmith/youtube.json"),
        r#"{"video_id": "vid0000000a", "remote": {"id": "vid0000000a", "title": "Another title", "views": 1234}}"#,
    )
    .unwrap();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    wait_for_scan(&mut ed);
    // The linked episode is on YouTube, so only episode 1 is still a draft.
    ed.click("Spirit of Brightvale, episode 2, edited yesterday, 1 draft not on YouTube yet");
    ed.wait_for_label("Queue unrendered");
    ed.frames(2);
    let linked: Vec<String> = ed
        .harness()
        .query_all_by_label_contains(", on YouTube, 1.2K views")
        .map(|n| format!("{n:?}"))
        .collect();
    assert_eq!(linked.len(), 1, "{linked:?}");
    assert!(linked[0].contains("episode 2,"), "{linked:?}");
    assert!(
        linked[0].contains("title differs from YouTube"),
        "{linked:?}"
    );
}

#[test]
fn title_ideas_are_picked_and_dismissed_on_the_series_page() {
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::model::Author;
    use vodsmith_core::session::ProjectSession;
    let (t, root) = library();
    let list = SeriesList::load_from(&root).unwrap();
    name_episode(
        &list,
        "brightvale",
        1,
        "Old Name",
        "Spirit of Brightvale #1",
    );
    let dir = list.episode_dir("brightvale", 1).unwrap();
    ProjectSession::open(&dir)
        .unwrap()
        .execute(
            EditCommand::SetTitleOptions {
                options: vec!["Ogre Camp".into(), "The Gate".into()],
            },
            Author::Agent,
            None,
            None,
        )
        .unwrap();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root.clone());
    wait_for_scan(&mut ed);
    ed.app_mut().gallery_mut().show_series("brightvale");
    ed.frames(2);
    assert!(ed.has_label("TITLE IDEAS"));
    assert!(ed.has_label("#1"));

    // Picking one makes it the episode title of the (closed) project.
    ed.click("Ogre Camp");
    let load = || vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&dir)).unwrap();
    ed.settle("the pick is saved", |_| {
        load().metadata.subtitle.as_deref() == Some("Ogre Camp")
    });
    assert_eq!(load().metadata.title_options.len(), 2, "the ideas stay");

    // Dismiss clears them and the section goes.
    wait_for_scan(&mut ed);
    ed.click("Dismiss");
    ed.settle("the ideas are dismissed", |_| {
        load().metadata.title_options.is_empty()
    });
    wait_for_scan(&mut ed);
    ed.frames(2);
    assert!(!ed.has_label("TITLE IDEAS"));
    drop(t);
}

#[test]
fn linked_videos_show_their_numbers_on_the_library_and_series_pages() {
    let (_t, root) = library();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    for (n, views, published) in [
        (1, 300, "2026-11-01T10:00:00Z"),
        (2, 1200, "2026-11-08T10:00:00Z"),
    ] {
        let dir = root.join(format!("brightvale/episodes/ep00{n}"));
        let state = serde_json::json!({
            "video_id": format!("vid000000{n}"),
            "remote": {
                "id": format!("vid000000{n}"), "title": format!("Episode {n}"),
                "privacy": "public", "published_at": published,
                "views": views, "likes": views / 10, "comments": 3, "fetched_at": now,
            },
        });
        std::fs::write(dir.join(".vodsmith/youtube.json"), state.to_string()).unwrap();
        // Read once two days ago, too.
        std::fs::write(
            dir.join(".vodsmith/youtube-stats.jsonl"),
            format!("{{\"t\":{},\"views\":{}}}\n", now - 2 * 86_400, views / 2),
        )
        .unwrap();
    }
    // A short cut from episode 2, public too.
    let ep2 = root.join("brightvale/episodes/ep002");
    let mut list = vodsmith_media::videos::VideoList::load_from(&root).unwrap();
    let (_, short_dir) = list
        .add_short(
            "Highlight",
            vodsmith_media::videos::ShortSource {
                series: Some("brightvale".into()),
                episode: Some(2),
                project: ep2,
                short: vodsmith_core::model::ShortId(1),
                number: None,
            },
        )
        .unwrap();
    vodsmith_core::io::create(
        &short_dir,
        ProjectSettings::new(FrameRate::new(60, 1), 1080, 1920),
    )
    .unwrap();
    let state = serde_json::json!({
        "video_id": "short000001",
        "remote": {
            "id": "short000001", "title": "Highlight", "privacy": "public",
            "published_at": "2026-11-09T10:00:00Z",
            "views": 400, "likes": 40, "comments": 0, "fetched_at": now,
        },
    });
    std::fs::write(short_dir.join(".vodsmith/youtube.json"), state.to_string()).unwrap();

    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    wait_for_scan(&mut ed);
    // The channel: totals, views by series (only Brightvale has videos, its
    // short apart), the line.
    ed.wait_for_label("Views: 1,900");
    ed.wait_for_label("Likes: 190");
    ed.wait_for_label("Public videos: 3");
    assert!(
        ed.harness()
            .query_by_label_contains(
                "Views by series: Spirit of Brightvale: 1,900 (400 from shorts)"
            )
            .is_some()
    );
    assert!(ed.has_label("Shorts"), "the legend");
    assert!(
        ed.harness()
            .query_by_label_contains("Channel views over time: ")
            .is_some_and(
                |n| format!("{n:?}").contains(": 750,") && format!("{n:?}").contains(": 1,900")
            ),
        "two days, two points"
    );
    // Its page: per episode, oldest first, and the average.
    ed.harness()
        .query_all_by_label_contains("Spirit of Brightvale, episode 2, edited yesterday")
        .next()
        .expect("the series card")
        .click();
    ed.frames(2);
    ed.wait_for_label("Average per episode: 750");
    ed.wait_for_label("Shorts views: 400");
    assert!(
        ed.harness()
            .query_by_label_contains("Views per episode: #1: 300, #2: 1,200")
            .is_some()
    );
    assert!(
        ed.harness()
            .query_by_label_contains("Views a day since it went public: #1: ")
            .is_some()
    );
    assert!(
        ed.harness()
            .query_by_label_contains("Series views over time: ")
            .is_some()
    );
}

/// An outro's card says it is not rendered yet, and a click opens its page.
#[test]
fn an_outro_card_opens_its_page() {
    let (_t, root) = library();
    let mut outros = vodsmith_media::outros::OutroList::load_from(&root).unwrap();
    outros
        .add(vodsmith_media::outros::Outro {
            id: "eq".into(),
            name: "EverQuest members".into(),
            ..Default::default()
        })
        .unwrap();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    wait_for_scan(&mut ed);
    assert!(ed.has_label_containing("Outro EverQuest members, "));
    assert!(ed.has_label_containing("not rendered yet"));
    ed.harness()
        .get_by_label_contains("Outro EverQuest members, ")
        .click();
    ed.frames(2);
    assert_eq!(
        ed.app().gallery().view(),
        &crate::ui::gallery::View::Outro("eq".into())
    );
}

/// A short on its series page shows its place in the render queue, and a
/// click opens the short.
#[test]
fn a_queued_short_shows_its_place_and_opens() {
    let (t, root) = library();
    let ep2 = root.join("brightvale/episodes/ep002");
    let mut list = vodsmith_media::videos::VideoList::load_from(&root).unwrap();
    let (_, short_dir) = list
        .add_short(
            "Highlight",
            vodsmith_media::videos::ShortSource {
                series: Some("brightvale".into()),
                episode: Some(2),
                project: ep2,
                short: vodsmith_core::model::ShortId(1),
                number: None,
            },
        )
        .unwrap();
    vodsmith_core::io::create(
        &short_dir,
        ProjectSettings::new(FrameRate::new(60, 1), 1080, 1920),
    )
    .unwrap();
    let qdir = t.path().join("queue");
    let mut q = crate::render_queue::Queue::load(&qdir).unwrap();
    let project =
        vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&short_dir)).unwrap();
    let req = crate::render_queue::request_for_episode(&project, &short_dir);
    q.add(&project, &short_dir, "Highlight".to_string(), req)
        .unwrap();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().gallery_mut().use_queue_dir_for_test(qdir);
    ed.app_mut().use_library_for_test(root);
    wait_for_scan(&mut ed);
    ed.app_mut().gallery_mut().show_series("brightvale");
    ed.frames(3);
    assert!(ed.has_label_containing("Highlight, short of episode 2, "));
    assert!(ed.has_label_containing(", queued #1 to render"));
    ed.harness()
        .get_by_label_contains("Highlight, short of episode 2, ")
        .click();
    ed.settle("the short opens", |a| a.project().is_some());
    assert_eq!(
        ed.project_dir().canonicalize().unwrap(),
        short_dir.canonicalize().unwrap()
    );
}

/// An episode whose cover is deleted after the scan still draws its card,
/// and a click opens it.
#[test]
fn an_episode_with_a_missing_cover_still_opens() {
    let (_t, root) = library();
    let gate = root.join("gate/episodes/ep003");
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    wait_for_scan(&mut ed);
    std::fs::remove_file(gate.join(".vodsmith/cover.jpg")).unwrap();
    ed.app_mut().gallery_mut().show_series("gate");
    ed.frames(5);
    ed.harness()
        .get_by_label_contains("Gate Runners, episode 3, ")
        .click();
    ed.settle("the episode opens", |a| a.project().is_some());
}
