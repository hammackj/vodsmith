//! File > YouTube uploads…: the library's rendered videos with their upload
//! plan, the sign-in state and today's quota, and linked videos with what
//! differs from YouTube. Nothing here talks to YouTube (the endpoints are a
//! closed local port).

use std::path::PathBuf;

use vodsmith_api::youtube::Files;
use vodsmith_api::youtube::oauth::{Token, save_token};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::ProjectSettings;
use vodsmith_core::series::Series;
use vodsmith_core::time::FrameRate;
use vodsmith_media::series::SeriesList;

use super::Editor;

/// A library with one rendered episode (its video and thumbnail in an
/// export folder) and an empty config folder.
fn setup() -> (tempfile::TempDir, PathBuf, Files) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("library");
    let mut list = SeriesList::load_from(&root).unwrap();
    list.add(Series {
        id: "brightvale".into(),
        name: "Spirit of Brightvale".into(),
        last_episode: 1,
        ..Default::default()
    })
    .unwrap();
    let dir = list.episode_dir("brightvale", 1).unwrap();
    let paths = ProjectPaths::new(&dir);
    let (mut p, _) = vodsmith_core::io::create(
        &dir,
        ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080),
    )
    .unwrap();
    p.metadata.title = "Merc Runs Away - Spirit of Brightvale - 1".into();
    vodsmith_core::io::save(&p, &paths).unwrap();
    let out = t.path().join("exports/brightvale-01");
    std::fs::create_dir_all(&out).unwrap();
    let video = out.join("brightvale-01.mp4");
    std::fs::write(&video, vec![0u8; 4096]).unwrap();
    std::fs::write(out.join("brightvale-01.jpg"), b"jpg").unwrap();
    std::fs::write(
        dir.join(".vodsmith/last-export.json"),
        serde_json::json!({"request": {"out": video}, "revision": 1, "at": 0}).to_string(),
    )
    .unwrap();
    let files = Files::in_dir(&t.path().join("config"));
    (t, root, files)
}

fn open(ed: &mut Editor) {
    ed.click("File");
    ed.click("YouTube uploads\u{2026}");
    ed.settle("the rendered video is listed", |a| a.youtube_rows() == 1);
    ed.frames(2);
}

#[test]
fn the_uploads_window_lists_rendered_videos_and_needs_a_sign_in() {
    let (_t, root, files) = setup();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().youtube_mut().use_for_test(files.clone(), root);
    open(&mut ed);
    assert!(ed.has_label("Merc Runs Away - Spirit of Brightvale - 1"));
    assert!(ed.has_label_containing("brightvale-01.mp4"));
    assert!(ed.has_label("Not connected."));
    assert!(ed.has_label_containing("youtube-client.json"));
    assert!(ed.has_label_containing("100 uploads left today"));
    assert!(ed.has_label("not uploaded"));

    // Signed in (the files a `vodsmith youtube connect` leaves).
    std::fs::create_dir_all(files.client.parent().unwrap()).unwrap();
    std::fs::write(
        &files.client,
        r#"{"installed":{"client_id":"id","client_secret":"s"}}"#,
    )
    .unwrap();
    save_token(
        &files.token,
        &Token {
            refresh_token: "rt".into(),
            channel_title: Some("Test Channel".into()),
            ..Token::default()
        },
    )
    .unwrap();
    ed.click("File");
    ed.click("YouTube uploads\u{2026}");
    ed.settle("the sign-in shows", |a| a.youtube_connected());
    ed.frames(2);
    assert!(ed.has_label("Connected to Test Channel"));
    assert!(ed.has_label("Upload"));
    assert!(
        ed.app().youtube_launched().is_empty(),
        "no browser in tests"
    );
}

#[test]
fn a_linked_video_shows_its_views_and_what_differs_even_after_its_render_moved() {
    let (t, root, files) = setup();
    let dir = root.join("brightvale/episodes/ep001");
    // The render went to the NAS: the file is gone, the link stays.
    std::fs::remove_file(t.path().join("exports/brightvale-01/brightvale-01.mp4")).unwrap();
    std::fs::write(
        dir.join(".vodsmith/youtube.json"),
        serde_json::json!({
            "video_id": "vid0000000a",
            "linked_at": 1,
            "remote": {
                "id": "vid0000000a",
                "title": "Merc Runs Away",
                "description": "",
                "privacy": "public",
                "views": 1234,
            },
        })
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(files.client.parent().unwrap()).unwrap();
    std::fs::write(
        &files.client,
        r#"{"installed":{"client_id":"id","client_secret":"s"}}"#,
    )
    .unwrap();
    save_token(
        &files.token,
        &Token {
            refresh_token: "rt".into(),
            channel_title: Some("Test Channel".into()),
            ..Token::default()
        },
    )
    .unwrap();
    let mut ed = Editor::on_start_screen();
    {
        let yt = ed.app_mut().youtube_mut();
        yt.use_for_test(files, root);
        // Nothing listens there: the automatic refresh fails at once.
        yt.endpoints = vodsmith_api::youtube::Endpoints {
            auth: "http://127.0.0.1:9/auth".into(),
            token: "http://127.0.0.1:9/token".into(),
            upload: "http://127.0.0.1:9/upload".into(),
            api: "http://127.0.0.1:9/api".into(),
        };
    }
    open(&mut ed);
    assert!(
        ed.has_label_containing("on YouTube https://youtu.be/vid0000000a (public, 1234 views)")
    );
    assert!(ed.has_label_containing("title differs from YouTube"));
    assert!(ed.has_label("Link published videos\u{2026}"));
    ed.click("Update on YouTube\u{2026}");
    ed.frames(2);
    assert!(ed.has_label_containing(
        "Title: \"Merc Runs Away\" \u{2192} \"Merc Runs Away - Spirit of Brightvale - 1\""
    ));
    assert!(ed.has_label("Send to YouTube"));
    ed.click("Cancel");
    ed.frames(2);
    assert!(!ed.has_label("Send to YouTube"));
}
