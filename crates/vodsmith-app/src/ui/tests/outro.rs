//! Editor tests: outros are cards on the library page. "New
//! outro…" makes one from a members export (with its credit roll) and shows
//! its page; the page's "Render…" renders it to its current `outro.mp4`
//! (with a copy to a folder) and a cover for its card, which the series of
//! its game then use; "Open in editor" opens its project. Made-up names;
//! drawn small.

use vodsmith_core::model::ClipContent;
use vodsmith_media::outros::OutroList;
use vodsmith_media::series::SeriesList;

use super::Editor;

#[test]
fn a_new_outro_gets_a_card_and_page_and_renders_for_its_game() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("library");
    let mut list = SeriesList::load_from(&root).unwrap();
    let nome = vodsmith_core::series::Series {
        id: "nome".into(),
        name: "Testchar's Journey".into(),
        game: Some("eq".into()),
        ..Default::default()
    };
    list.add(nome.clone()).unwrap();
    let csv = t.path().join("Your members.csv");
    std::fs::write(
        &csv,
        "Member,Current level,Price\nAmy Example,Member,$4.99\nBo Example,Small,$0.99\n",
    )
    .unwrap();

    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root.clone());
    ed.app_mut().outro_ui_mut().use_small_size();
    ed.settle("the library is scanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some()
    });
    assert!(ed.has_label("New outro\u{2026}"), "on the library page");
    // The card asks for a name, then for the export with a file dialog;
    // feed both directly.
    let ctx = ed.harness().ctx.clone();
    ed.app_mut().outro_ui_mut().create_for_test(
        &ctx,
        &root,
        "EQ members",
        vec!["eq".into()],
        csv.clone(),
    );
    ed.settle_media("the outro is made and its page shown", |a| {
        !a.outro_busy()
            && !a.gallery().scanning()
            && a.gallery()
                .scan()
                .is_some_and(|s| s.outros.iter().any(|o| o.outro.id == "eq_members"))
    });
    ed.frames(3);
    assert!(ed.has_label("Open in editor"), "the outro's page");
    let dir = root.join("outros/eq_members");
    assert!(
        dir.join("members/Your members.csv").is_file(),
        "export kept"
    );

    // Render from the page, with a copy to a masters folder.
    let masters = t.path().join("Rendered Outros");
    ed.click("Render\u{2026}");
    ed.frames(3);
    ed.app_mut()
        .outro_ui_mut()
        .set_copy_to_for_test(&masters.to_string_lossy());
    ed.frames(2);
    ed.click("Render");
    let current = dir.join("outro.mp4");
    let mut waited = 0;
    while let Err(e) = ed.try_settle(|a| !a.outro_busy() && current.is_file()) {
        waited += 1;
        assert!(waited < 6, "the outro was not rendered: {e}");
    }
    assert!(dir.join("cover.jpg").is_file(), "the card's picture");
    assert_eq!(std::fs::read_dir(dir.join("renders")).unwrap().count(), 1);
    assert_eq!(std::fs::read_dir(&masters).unwrap().count(), 1);
    let linked = OutroList::load_from(&root)
        .unwrap()
        .linked_for(&nome)
        .expect("the series of its game use it");
    assert_eq!(linked.file, Some(current));

    // Music put on outside the editor (as the page's Use as music does)
    // has no editing copy yet; opening the project builds it, so it plays.
    let song = t.path().join("song.wav");
    let made = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("sine=frequency=440:duration=3")
        .arg(&song)
        .status()
        .is_ok_and(|s| s.success());
    let project_dir = dir.join("project");
    if made {
        vodsmith_media::outro::use_take(&project_dir, &song, vodsmith_media::outro::Take::Music)
            .unwrap();
        let p =
            vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(&project_dir)).unwrap();
        let paths = vodsmith_core::io::ProjectPaths::new(&project_dir);
        assert!(
            vodsmith_media::ingest::missing_media(&p, &paths)
                .iter()
                .any(|m| m.audio),
            "no WAV before opening"
        );
    }

    // Open in editor: its project, with the credit roll.
    ed.click("Open in editor");
    ed.settle("the outro project is open", |a| a.project().is_some());
    if made {
        let paths = vodsmith_core::io::ProjectPaths::new(&project_dir);
        let mut waited = 0;
        while let Err(e) = ed.try_settle(|a| {
            a.project().is_some_and(|p| {
                !vodsmith_media::ingest::missing_media(&p, &paths)
                    .iter()
                    .any(|m| m.audio)
            })
        }) {
            waited += 1;
            assert!(waited < 6, "the music's WAV was not built on open: {e}");
        }
    }
    assert_eq!(ed.project_dir(), dir.join("project"));
    let p = ed.project();
    let roll = p
        .clips
        .iter()
        .find_map(|c| match &c.content {
            ClipContent::Image { roll: Some(r), .. } => Some(r.clone()),
            _ => None,
        })
        .expect("the credit roll is there, not only the thank-you");
    assert!(roll.block.lines.iter().any(|l| l.text == "Bo Example"));
}
