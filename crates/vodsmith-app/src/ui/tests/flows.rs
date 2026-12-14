//! Editor flows, driven through the UI like a user (keys, clicks) and checked
//! against the project model.

use egui::{Key, Modifiers};
use egui_kittest::kittest::Queryable;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{AudioRole, Author, ClipContent, TrackKind};
use vodsmith_core::time::Ns;

use super::Editor;

fn secs(s: f64) -> Ns {
    Ns((s * 1e9) as i64)
}

#[test]
fn opens_an_empty_project() {
    let ed = Editor::new();
    assert!(ed.project().clips.is_empty());
    assert!(ed.project_dir().ends_with("project"));
}

/// a: add a recording through the Media panel's path and the role dialog.
#[test]
fn add_recording_makes_a_video_track_and_a_track_per_audio_stream() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let p = ed.project();
    let video: Vec<_> = p
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Video)
        .collect();
    let audio: Vec<_> = p
        .tracks
        .iter()
        .filter(|t| t.kind == TrackKind::Audio)
        .collect();
    assert_eq!(video.len(), 1, "{:?}", ed.track_names());
    assert_eq!(
        audio.len(),
        3,
        "Mix, Game and Voice: {:?}",
        ed.track_names()
    );
    let mix = audio
        .iter()
        .find(|t| t.role == Some(AudioRole::Mix))
        .expect("a Mix track");
    assert!(mix.muted, "the Mix track is added muted");
    assert!(
        audio
            .iter()
            .filter(|t| t.role != Some(AudioRole::Mix))
            .all(|t| !t.muted)
    );
    for t in &audio {
        assert_eq!(
            p.clips.iter().filter(|c| c.track == t.id).count(),
            1,
            "one clip on {}",
            t.name
        );
    }
    // Track headers are on screen, each with its name and M / S toggles.
    ed.frames(3);
    for t in &p.tracks {
        assert!(
            ed.has_label(&format!("Track {}", t.name)),
            "header of {}",
            t.name
        );
    }
    for t in &audio {
        assert!(ed.has_label(&format!("Mute {}", t.name)));
        assert!(ed.has_label(&format!("Solo {}", t.name)));
    }
    // One undo step took the whole recording in: Ctrl+Z takes it out.
    ed.ctrl(Key::Z);
    assert!(ed.project().clips.is_empty(), "ingest is one undo step");
    ed.ctrl_shift(Key::Z);
    assert_eq!(ed.project().clips.len(), p.clips.len());
}

/// b: header toggles and the volume drag are user EditCommands, undoable.
#[test]
fn track_header_mute_solo_volume_are_user_edits_and_undo() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let base = ed.undo_log().len();
    assert!(!ed.track("A2 Game").muted);

    ed.click("Mute A2 Game");
    assert!(ed.track("A2 Game").muted);
    ed.click("Solo A1 Mic");
    assert!(ed.track("A1 Mic").solo);
    assert!(!ed.track("A2 Game").solo);

    // Volume: drag the dB field left (0.2 dB per pixel).
    ed.drag_label("Volume A2 Game", -30.0);
    let gain = ed.track("A2 Game").gain;
    assert!(gain < 0.9 && gain > 0.3, "about -6 dB, got {gain}");

    let log = ed.undo_log();
    assert_eq!(log.len(), base + 3, "{log:?}");
    assert!(log[base..].iter().all(|(a, _)| *a == Author::User));

    // Ctrl+Z walks them back one by one.
    ed.ctrl(Key::Z);
    assert!(
        (ed.track("A2 Game").gain - 1.0).abs() < 1e-9,
        "volume undone"
    );
    ed.ctrl(Key::Z);
    assert!(!ed.track("A1 Mic").solo, "solo undone");
    ed.ctrl(Key::Z);
    assert!(!ed.track("A2 Game").muted, "mute undone");
    // The toggles show their state in the accessibility tree.
    ed.ctrl_shift(Key::Z);
    assert!(ed.track("A2 Game").muted, "redo");
}

/// A screen reader's SetValue on the volume field is one user edit at once.
#[test]
fn volume_set_by_accesskit_commits_one_undo_step() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let base = ed.undo_log().len();
    ed.set_value_accesskit("Volume A2 Game", -6.0);
    let gain = ed.track("A2 Game").gain;
    assert!((gain - 0.501).abs() < 0.01, "about -6 dB, got {gain}");
    let log = ed.undo_log();
    assert_eq!(log.len(), base + 1, "{log:?}");
    assert_eq!(log[base].0, Author::User);
}

/// c: S splits at the playhead, Delete ripple-deletes the selection, and
/// Ctrl+Z / Ctrl+Shift+Z move through both.
#[test]
fn split_delete_undo_redo_by_keyboard() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let video_before = ed.clips_on("V1 Gameplay");
    assert_eq!(video_before.len(), 1);
    let total = ed.project().timeline_duration();
    let n_clips = ed.project().clips.len();

    ed.app_mut().set_playhead(secs(2.0));
    ed.frames(2);
    ed.press(Key::S);
    let video = ed.clips_on("V1 Gameplay");
    assert_eq!(video.len(), 2, "video split in two");
    assert_eq!(video[1].timeline_start, secs(2.0));
    assert!(
        ed.project().clips.len() > n_clips,
        "linked audio is split with it"
    );
    assert_eq!(ed.undo_log().last().map(|l| l.0), Some(Author::User));

    // Select the first half (its linked audio comes along) and ripple-delete
    // it with Shift+Delete.
    let first = video[0].id;
    ed.app_mut().select_clips(&[first]);
    ed.press_mod(Modifiers::SHIFT, Key::Delete);
    let video = ed.clips_on("V1 Gameplay");
    assert_eq!(video.len(), 1, "first half deleted");
    assert_eq!(video[0].timeline_start, Ns::ZERO, "ripple closes the gap");
    assert!(ed.project().timeline_duration() < total);

    ed.ctrl(Key::Z);
    assert_eq!(ed.clips_on("V1 Gameplay").len(), 2, "delete undone");
    ed.ctrl(Key::Z);
    assert_eq!(ed.clips_on("V1 Gameplay").len(), 1, "split undone");
    assert_eq!(ed.project().clips.len(), n_clips);
    ed.ctrl_shift(Key::Z);
    assert_eq!(ed.clips_on("V1 Gameplay").len(), 2, "split redone");
    ed.ctrl_shift(Key::Z);
    assert_eq!(ed.clips_on("V1 Gameplay").len(), 1, "delete redone");
}

/// d: I / O set the marks, they persist in .vodsmith/view.json, and the
/// Export dialog offers them.
#[test]
fn in_out_marks_persist_and_the_export_dialog_offers_them() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.app_mut().set_playhead(secs(1.0));
    ed.press(Key::I);
    ed.app_mut().set_playhead(secs(3.0));
    ed.press(Key::O);
    let marks = ed.app().marks();
    assert_eq!(
        marks.range().map(|r| (r.start, r.end)),
        Some((secs(1.0), secs(3.0)))
    );

    let file = ed.project_dir().join(".vodsmith/view.json");
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).expect("view.json written")).unwrap();
    let text = json.to_string();
    assert!(
        text.contains("1000000000") && text.contains("3000000000"),
        "{text}"
    );

    ed.click("Export");
    ed.settle("the export dialog opens", |a| a.export_dialog_open());
    assert!(ed.has_label("Marked In / Out"));
}

/// The Edit menu clears the marks (the Alt keys alone were hard to find),
/// and Alt+X clears both.
#[test]
fn in_out_marks_clear_from_the_edit_menu_and_alt_x() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let set = |ed: &mut Editor| {
        ed.app_mut().set_playhead(secs(1.0));
        ed.press(Key::I);
        ed.app_mut().set_playhead(secs(3.0));
        ed.press(Key::O);
        assert!(ed.app().marks().range().is_some());
    };
    // Menu items carry their shortcut in the label ("Clear Out Alt+O").
    let menu = |ed: &mut Editor, item: &str| {
        ed.click("Edit");
        ed.harness().get_by_label_contains(item).click();
        ed.frames(2);
    };
    set(&mut ed);
    menu(&mut ed, "Clear Out");
    assert_eq!(ed.app().marks().start, Some(secs(1.0)));
    assert_eq!(ed.app().marks().end, None);

    set(&mut ed);
    menu(&mut ed, "Clear In and Out");
    assert_eq!(ed.app().marks(), Default::default());

    set(&mut ed);
    ed.press_mod(egui::Modifiers::ALT, Key::X);
    assert_eq!(ed.app().marks(), Default::default());
}

/// e: the timeline panel's height is egui memory, which eframe persists.
#[test]
fn timeline_panel_resize_persists() {
    let mut ed = Editor::new();
    let top = |ed: &mut Editor| {
        ed.frames(2);
        // The first splitter belongs to the timeline panel.
        ed.first_rect("Resize panel").center().y
    };
    let before = top(&mut ed);
    ed.drag_label_by("Resize panel", egui::vec2(0.0, -80.0));
    let after = top(&mut ed);
    assert!(
        (before - after - 80.0).abs() < 4.0,
        "the panel grew by the drag: {before} -> {after}"
    );
    let saved = ed.memory_json();
    drop(ed);

    let mut restored = Editor::with_memory(Some(saved));
    let again = top(&mut restored);
    assert!(
        (again - after).abs() < 2.0,
        "restored {again}, saved {after}"
    );
}

/// f: T adds a title, the editor opens on it, typing + Done commits one edit.
#[test]
fn add_title_and_edit_its_text() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.app_mut().set_playhead(secs(1.0));
    ed.press(Key::T);
    let title = |ed: &Editor| {
        ed.project()
            .clips
            .iter()
            .find(|c| c.is_title())
            .cloned()
            .expect("a title clip")
    };
    let first = title(&ed);
    assert_eq!(first.timeline_start, secs(1.0));
    assert!(ed.has_label("Done"), "the title editor opened");
    let edits_before = ed.undo_log().len();
    ed.harness().event(egui::Event::Text("Boss fight".into()));
    ed.frames(2);
    ed.click("Done");
    match title(&ed).content {
        ClipContent::Title { text, .. } => assert_eq!(text, "Boss fight"),
        other => panic!("{other:?}"),
    }
    assert_eq!(ed.undo_log().len(), edits_before + 1, "one undo step");
    assert!(!ed.has_label("Done"), "the editor closed");
    ed.ctrl(Key::Z);
    match title(&ed).content {
        ClipContent::Title { text, .. } => assert_eq!(text, "Title"),
        other => panic!("{other:?}"),
    }
}

/// g: the agent edits through the shared session (as the API does); the UI
/// picks it up and "Undo last agent group" reverts it.
#[test]
fn agent_edit_shows_up_and_can_be_undone() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let before = ed.project().clips.len();
    let shared = ed.app().shared().unwrap();
    shared
        .execute_as_agent(
            EditCommand::Split {
                at: secs(2.0),
                clips: None,
            },
            None,
        )
        .expect("agent split");
    ed.settle("the UI sees the agent's edit", |a| {
        a.project().is_some_and(|p| p.clips.len() > before)
            && a.toast_texts().iter().any(|t| t.starts_with("Agent:"))
    });
    assert!(ed.has_label("AGENT ACTIVITY (1)"));
    assert_eq!(ed.undo_log().last().map(|l| l.0), Some(Author::Agent));

    ed.click("Undo last agent group");
    ed.settle("the UI sees the undo", |a| {
        a.project().is_some_and(|p| p.clips.len() == before)
    });
    assert_eq!(ed.project().revision, shared.snapshot().revision);
}

/// A recording whose original moved. The banner says so, the
/// project keeps its clips (they play from proxies), and the Relink dialog's
/// folder search points the asset at the moved file as one user step that
/// undoes. The search folders are injected: the real media folders are never
/// searched.
#[test]
fn moved_original_shows_banner_and_relinks_from_the_dialog() {
    let Some(a) = super::fixture("a.mov") else {
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let orig = scratch.path().join("orig/a.mov");
    let moved = scratch.path().join("moved/a.mov");
    std::fs::create_dir_all(orig.parent().unwrap()).unwrap();
    std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
    std::fs::copy(a, &orig).unwrap();

    let mut ed = Editor::new();
    ed.add_media(orig.clone());
    let asset = ed.project().assets[0].clone();
    let clips = ed.project().clips.len();
    assert!(!ed.has_label("1 recording is offline"));
    // Wait for the proxy: offline means "original gone, proxies present".
    let proxy = vodsmith_media::proxy::video_path(&vodsmith_media::proxy::proxy_dir(
        &vodsmith_core::io::ProjectPaths::new(ed.project_dir()),
        &asset.cache_key,
    ));
    ed.settle("the video proxy is built", |_| proxy.is_file());

    // The file moves; the window regains focus and the check runs.
    std::fs::rename(&orig, &moved).unwrap();
    ed.app_mut().relink_ui().search_dirs = Some(vec![scratch.path().join("moved")]);
    ed.harness().event(egui::Event::WindowFocused(false));
    ed.harness().event(egui::Event::WindowFocused(true));
    ed.wait_for_label("1 recording is offline");
    assert_eq!(ed.project().clips.len(), clips, "the timeline is untouched");

    // The dialog lists it; the folder search relinks it.
    ed.click("Relink…");
    ed.wait_for_label("Relink media");
    ed.click("Search folders");
    ed.settle("the relink is applied", |a| {
        a.project().is_some_and(|p| p.assets[0].path != orig)
    });
    let after = ed.project().assets[0].clone();
    assert_eq!(after.path, std::fs::canonicalize(&moved).unwrap());
    assert_eq!(
        (&after.cache_key, &after.content_key, after.recorded_start),
        (&asset.cache_key, &asset.content_key, asset.recorded_start),
        "only the path changes"
    );
    ed.settle("the banner goes", |a| {
        a.toast_texts().iter().any(|t| t == "Relinked 1 recording")
    });
    ed.frames(3);
    assert!(!ed.has_label("1 recording is offline"));
    let last = ed.undo_log().pop().unwrap();
    assert_eq!(last.0, Author::User);
    assert!(last.1.starts_with("Relink asset"), "{}", last.1);

    // Undo puts the old path back and the banner returns.
    ed.ctrl(Key::Z);
    ed.settle("undone", |a| {
        a.project().is_some_and(|p| p.assets[0].path == orig)
    });
    ed.wait_for_label("1 recording is offline");
}

/// The Series section of the settings dialog shows a preview of an
/// attached logo (temp library; the picker itself is a native dialog).
#[test]
fn settings_series_section_previews_the_logo() {
    use crate::ui::analysis_settings::SettingsDialog;
    use egui_kittest::kittest::Queryable;
    use vodsmith_core::series::Series;
    use vodsmith_media::logos::{self, LogoKind};
    use vodsmith_media::series::SeriesList;
    use vodsmith_media::settings::AnalysisSettings;

    let t = tempfile::tempdir().unwrap();
    let lib = t.path().join("lib");
    let mut list = SeriesList::load_from(&lib).unwrap();
    list.add(Series {
        id: "nj".into(),
        name: "Testchar's Journey".into(),
        ..Default::default()
    })
    .unwrap();
    let png = t.path().join("logo.png");
    image::RgbaImage::from_pixel(64, 32, image::Rgba([200, 40, 40, 255]))
        .save(&png)
        .unwrap();
    logos::attach(&mut list, "nj", LogoKind::Series, &png).unwrap();

    let mut dialog = SettingsDialog::default();
    dialog.open_in(AnalysisSettings::default(), &lib);
    let mut h = egui_kittest::Harness::builder()
        .with_size(egui::vec2(900.0, 900.0))
        // The analysis rows (drag values, model combo) predate the check.
        .with_accessibility_check(false)
        .with_context_setup(crate::ui::theme::apply)
        .build_ui(move |ui| {
            dialog.show(ui.ctx(), |_| Ok(()));
        });
    h.run();
    h.get_by_label("Series").click();
    h.run();
    h.get_by_label("Testchar's Journey").click();
    h.run();
    h.get_by_label("Series logo preview");
    assert!(h.query_by_label("Game logo preview").is_none());
}

/// A recording plays from the original before its video proxy exists.
#[test]
fn clip_plays_from_the_original_without_a_video_proxy() {
    let Some(a) = super::fixture("a.mov") else {
        return;
    };
    let mut ed = Editor::new();
    ed.add_media(a);
    let project = ed.project();
    let asset = project.assets[0].clone();
    let proxy_dir = vodsmith_media::proxy::proxy_dir(
        &vodsmith_core::io::ProjectPaths::new(ed.project_dir()),
        &asset.cache_key,
    );
    // Let the proxy jobs finish, then take the video proxy away again.
    let video = vodsmith_media::proxy::video_path(&proxy_dir);
    ed.settle("the video proxy is built", |_| video.is_file());
    ed.frames(5);
    std::fs::remove_file(&video).unwrap();
    assert!(
        ed.app().original_label_for_test().is_some(),
        "the preview says it plays the original"
    );
    let seq0 = ed.app().frame_seq_for_test();
    ed.app().reload_engine_for_test();
    ed.settle("a frame from the original is shown", |a| {
        a.frame_seq_for_test() > seq0
    });
}

/// `E` and the timeline button cut the dead air before the first and
/// after the last word as one user undo step; Ctrl+Z restores the project.
#[test]
fn trim_dead_ends_by_key_and_button_is_one_undo_step() {
    use vodsmith_media::cache::{Artifact, ArtifactKind};
    use vodsmith_media::settings::AnalysisSettings;
    use vodsmith_media::silence::SilenceResult;

    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    // The Mic stream (Voice) is silent for 0-2 s and 4.5-6 s: the speech is
    // 2.0 - 4.5 s. Seeded, so no analysis has to run.
    let p = ed.project();
    let asset = p.assets[0].clone();
    let mic = asset
        .audio
        .iter()
        .find(|a| a.role == AudioRole::Mic)
        .expect("a Mic stream")
        .index;
    let silence = SilenceResult {
        window: Ns(50_000_000),
        ranges: vec![
            vodsmith_core::time::Range::new(Ns::ZERO, secs(2.0)),
            vodsmith_core::time::Range::new(secs(4.5), secs(6.0)),
        ],
        rms_db: vec![],
    };
    ed.app()
        .db_for_test()
        .unwrap()
        .put_artifact(&Artifact::ready(
            &asset.cache_key,
            ArtifactKind::Silence,
            &AnalysisSettings::default().mic_params().hash(mic),
            None,
            Some(silence.encode()),
        ))
        .unwrap();
    let before = ed.project();
    let base = ed.undo_log().len();
    let full = before.timeline_duration();

    for by_key in [true, false] {
        if by_key {
            ed.press(Key::E);
        } else {
            ed.click("Trim dead ends");
        }
        ed.settle("the trim is applied", |a| {
            a.project().is_some_and(|p| p.timeline_duration() < full)
        });
        // 1.5 s from the start (0.5 s lead-in before 2.0 s), 0.5 s from the
        // end (1 s tail-out after 4.5 s).
        let after = ed.project();
        assert_eq!(after.timeline_duration(), full - secs(2.0));
        let log = ed.undo_log();
        assert_eq!(log.len(), base + 1, "one undo step: {log:?}");
        assert_eq!(log[base].0, Author::User);
        assert!(
            ed.app()
                .trim_ends_card()
                .is_some_and(|t| t.starts_with("Trimmed 1.5 s from the start and 0.5 s")),
            "{:?}",
            ed.app().trim_ends_card()
        );
        assert!(!ed.app().trim_ends_busy());

        ed.ctrl(Key::Z);
        let undone = ed.project();
        assert_eq!(undone.timeline_duration(), full);
        assert_eq!(undone.clips, before.clips, "undo restores the clips");
        assert_eq!(ed.undo_log().len(), base);
    }
}

/// The Export dialog's Folder: the project's own folder by default; another
/// folder gets a subfolder per video, and "Use as default" is offered to
/// keep it for every export.
#[test]
fn the_export_folder_can_be_changed_and_offered_as_the_default() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.click("Export");
    ed.settle("the export dialog opens", |a| a.export_dialog_open());
    assert!(ed.has_label("Folder"));
    let folder = ed.project_dir().join("Rendered");
    ed.app_mut().set_export_folder_for_test(&folder);
    ed.frames(2);
    assert!(
        ed.harness()
            .query_by_label_contains(&format!("Writes {}/", folder.display()))
            .is_some(),
        "the export goes into the chosen folder"
    );
    // Saving it is `vodsmith library --exports` (tests/cli_series.rs): the
    // tests here share one config dir, so none of them writes the setting.
    assert!(ed.has_label("Use as default"));
}

/// File > Settings… shows where exports go; choosing a folder
/// saves it (not clicked here: the tests share one config dir).
#[test]
fn file_settings_shows_the_export_folder() {
    let mut ed = Editor::on_start_screen();
    ed.click("File");
    ed.click("Settings\u{2026}");
    ed.settle("the settings window opens", |a| a.settings_open());
    ed.frames(2);
    assert!(ed.has_label("Export folder"));
    assert!(ed.has_label("Library folder"));
    assert!(ed.has_label("Choose\u{2026}"));
    assert!(ed.has_label("Default export preset"));
    assert!(ed.has_label("Default font"));
    assert!(!ed.has_label("This project's font"), "no project open");
    // Not an AppImage: the updater row is there, off, and says why.
    assert!(ed.has_label("Updates"));
    assert!(ed.has_label("Updates come from your build or package manager."));
}

/// The rough cut's review bar steps through the cuts: Next skips
/// one, Accept cuts it and moves on.
#[test]
fn the_review_bar_steps_through_the_cuts() {
    use vodsmith_core::model::{CutStatus, NewSuggestedCut, SourceRange};
    use vodsmith_core::time::Range;
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let asset = ed.project().assets[0].id;
    let shared = ed.app().shared().unwrap();
    let cut = |a: f64, b: f64| NewSuggestedCut {
        source: SourceRange {
            asset,
            range: Range::new(Ns::from_secs_f64(a), Ns::from_secs_f64(b)),
        },
        reason: "mic silent".into(),
        confidence: 0.9,
    };
    shared
        .execute_as_agent(
            EditCommand::ProposeCuts {
                cuts: vec![cut(0.5, 1.0), cut(1.5, 2.0), cut(2.5, 3.0)],
            },
            None,
        )
        .expect("propose");
    ed.frames(3);
    ed.click("Review cuts");
    ed.frames(2);
    assert!(ed.has_label_containing("Cut 1 of 3"));
    ed.click("Next \u{203a}");
    ed.frames(2);
    assert!(ed.has_label_containing("Cut 2 of 3"));
    // The bar's Accept is the card's first (each row has its own below).
    ed.harness()
        .get_all_by_label("Accept")
        .next()
        .expect("the bar's Accept")
        .click();
    ed.frames(3);
    let accepted: Vec<_> = ed
        .project()
        .suggested_cuts
        .iter()
        .map(|c| c.status)
        .collect();
    assert_eq!(
        accepted,
        [CutStatus::Pending, CutStatus::Accepted, CutStatus::Pending]
    );
    assert!(ed.has_label_containing("Cut 2 of 2"), "on to the last one");
}
