//! Editor tests: Add to queue in the Export dialog, then the
//! Render queue window renders the entries one after another. A broken
//! entry (its recording is gone) is marked failed and the next one still
//! renders. The queue lives in a temp folder; nothing starts by itself.

use std::path::PathBuf;

use crate::render_queue::{Queue, QueuedRequest, State};

use egui_kittest::kittest::Queryable;

use super::Editor;

/// Lets the queue's worker finish what the clicks asked, then shows it.
fn flush(ed: &mut Editor) {
    ed.frames(1);
    ed.app_mut().render_queue_mut().flush_for_test();
    ed.frames(2);
}

#[test]
fn queued_videos_render_one_after_another_and_a_broken_one_is_skipped() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let qdir = t.path().join("queue");
    ed.app_mut()
        .render_queue_mut()
        .use_dir_for_test(qdir.clone());

    // Add to queue from the Export dialog, into a temp folder.
    ed.click("Export");
    ed.settle("the export dialog opens", |a| a.export_dialog_open());
    let out_dir = t.path().join("out");
    ed.app_mut().set_export_folder_for_test(&out_dir);
    ed.frames(2);
    ed.click("Add to queue");
    ed.frames(2);
    assert!(!ed.app().export_dialog_open(), "the dialog closes");
    let entries = ed.app_mut().render_queue_mut().entries_for_test();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].state, State::Waiting, "nothing starts by itself");
    let good = entries[0].request.out.clone();
    assert!(good.starts_with(&out_dir), "{good:?}");

    // A broken entry ahead of it: its recording is not there.
    let mut broken = (*ed.project()).clone();
    for a in &mut broken.assets {
        a.path = PathBuf::from("/nonexistent/gone.mov");
    }
    let mut q = Queue::load(&qdir).unwrap();
    let mut req: QueuedRequest = entries[0].request.clone();
    req.out = t.path().join("broken/broken.mp4");
    let bad = q
        .add(&broken, &t.path().join("elsewhere"), "Broken".into(), req)
        .unwrap();
    q.shift(&bad, -1).unwrap();

    // File > Render queue…, Render all.
    ed.click("File");
    ed.click("Render queue\u{2026}");
    ed.settle("the queue window opens", |a| a.render_queue_window_open());
    flush(&mut ed);
    assert!(ed.has_label("Broken"));
    ed.click("Render all");
    let mut waited = 0;
    while let Err(e) = ed.try_settle(|_| good.is_file()) {
        waited += 1;
        assert!(waited < 10, "the good entry was not rendered: {e}");
    }
    // The loudness step finishes after the file is there: wait for the
    // queue to see the end.
    let mut waited = 0;
    loop {
        ed.frames(5);
        let busy = ed
            .app_mut()
            .render_queue_mut()
            .entries_for_test()
            .iter()
            .any(|e| e.state == State::Rendering);
        if !busy {
            break;
        }
        waited += 1;
        assert!(waited < 400, "the render did not finish");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let entries = ed.app_mut().render_queue_mut().entries_for_test();
    let state = |label: &str| {
        entries
            .iter()
            .find(|e| e.label == label)
            .map(|e| e.state.clone())
            .unwrap()
    };
    assert!(
        matches!(state("Broken"), State::Failed { .. }),
        "{:?}",
        state("Broken")
    );
    // The good one finished, so it left the queue (the default);
    // the failed one stays.
    assert_eq!(entries.len(), 1, "{entries:?}");
    // The run is over: the lock is free for `vodsmith queue run`. The
    // editor lets it go on the frame it finds nothing left to render, which
    // can come a few frames after the last entry stops rendering.
    let mut tries = 0;
    while Queue::load(&qdir).unwrap().take_runner_lock().is_err() {
        tries += 1;
        assert!(tries < 100, "the editor kept the runner lock");
        ed.frames(5);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// Next moves a waiting entry before the others; the order is
/// saved.
#[test]
fn next_moves_an_entry_before_the_other_waiting_ones() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let qdir = t.path().join("queue");
    ed.app_mut()
        .render_queue_mut()
        .use_dir_for_test(qdir.clone());
    let project = (*ed.project()).clone();
    let mut q = Queue::load(&qdir).unwrap();
    let ids: Vec<String> = ["First", "Second", "Third"]
        .iter()
        .map(|n| {
            let req = QueuedRequest {
                preset: crate::export::builtin()[0].clone(),
                out: t.path().join(format!("out/{n}.mp4")),
                range: None,
                lufs: None,
                lufs_chosen: true,
                captions: false,
                thumbnails: false,
                encoder: "auto".into(),
            };
            q.add(&project, &t.path().join(n), n.to_string(), req)
                .unwrap()
        })
        .collect();
    ed.click("File");
    ed.click("Render queue\u{2026}");
    ed.settle("the queue window opens", |a| a.render_queue_window_open());
    flush(&mut ed);
    // The Next buttons of Second and Third (First's is off: it is first).
    ed.harness()
        .get_all_by_label("Next")
        .last()
        .expect("a Next button")
        .click();
    flush(&mut ed);
    let order: Vec<String> = Queue::load(&qdir)
        .unwrap()
        .entries
        .iter()
        .map(|e| e.id.clone())
        .collect();
    assert_eq!(order, [ids[2].clone(), ids[0].clone(), ids[1].clone()]);
}

#[test]
fn a_render_of_vodsmith_queue_run_shows_its_percent() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let qdir = t.path().join("queue");
    let project = (*ed.project()).clone();
    let mut q = Queue::load(&qdir).unwrap();
    let req = QueuedRequest {
        preset: crate::export::builtin()[0].clone(),
        out: t.path().join("out/Long.mp4"),
        range: None,
        lufs: None,
        lufs_chosen: true,
        captions: false,
        thumbnails: false,
        encoder: "auto".into(),
    };
    let id = q
        .add(&project, &t.path().join("long"), "Long".into(), req.clone())
        .unwrap();
    q.set_state(&id, State::Rendering).unwrap();
    // Another live process (the test runner's parent) renders it.
    let status = vodsmith_media::render_status::StatusFile {
        pid: std::os::unix::process::parent_id(),
        updated: vodsmith_media::render_status::now(),
        renders: vec![vodsmith_media::render_status::ActiveRender {
            kind: "queue".into(),
            entry: Some(id),
            label: "Long".into(),
            out: req.out,
            stage: "encoding".into(),
            fraction: 0.63,
            started: vodsmith_media::render_status::now(),
        }],
    };
    let active = qdir.join("active");
    std::fs::create_dir_all(&active).unwrap();
    std::fs::write(
        active.join(format!("{}.json", status.pid)),
        serde_json::to_vec(&status).unwrap(),
    )
    .unwrap();
    ed.app_mut()
        .render_queue_mut()
        .use_dir_for_test(qdir.clone());
    ed.click("File");
    ed.click("Render queue\u{2026}");
    ed.settle("the queue window opens", |a| a.render_queue_window_open());
    flush(&mut ed);
    eprintln!("CHIP {:?}", ed.app_mut().render_queue_mut().chip());
    eprintln!(
        "ENTRIES {:?}",
        Queue::load(&qdir)
            .unwrap()
            .entries
            .iter()
            .map(|e| format!("{:?}", e.state))
            .collect::<Vec<_>>()
    );
    eprintln!(
        "FILES {:?}",
        std::fs::read_dir(qdir.join("active"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>()
    );
    eprintln!(
        "READ {:?}",
        vodsmith_media::render_status::read_with_pid_in(&qdir.join("active"))
    );
    assert!(ed.has_label("rendering 63 % (vodsmith queue run)"));
    assert_eq!(
        ed.app_mut().render_queue_mut().chip().as_deref(),
        Some("Queue: Long 63 %")
    );
}

/// Edit… on a waiting entry: a new file name and captions, saved into the
/// queue without queuing it again.
#[test]
fn a_queued_render_is_edited_before_it_renders() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let qdir = t.path().join("queue");
    ed.app_mut()
        .render_queue_mut()
        .use_dir_for_test(qdir.clone());
    let project = (*ed.project()).clone();
    let req = QueuedRequest {
        preset: crate::export::builtin()[0].clone(),
        out: t.path().join("out/soh-04.mp4"),
        range: None,
        lufs: None,
        lufs_chosen: true,
        captions: false,
        thumbnails: false,
        encoder: "auto".into(),
    };
    let id = Queue::load(&qdir)
        .unwrap()
        .add(&project, &t.path().join("ep"), "SOH 4".into(), req)
        .unwrap();
    ed.click("File");
    ed.click("Render queue\u{2026}");
    ed.settle("the queue window opens", |a| a.render_queue_window_open());
    flush(&mut ed);
    ed.click("Edit\u{2026}");
    ed.frames(2);
    assert!(ed.has_label("Edit queued render"));
    let name = ed
        .harness()
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .find(|n| n.value().as_deref() == Some("soh-04"))
        .expect("the file name field");
    name.focus();
    ed.frames(1);
    ed.press_mod(egui::Modifiers::COMMAND, egui::Key::A);
    ed.harness()
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .find(|n| n.value().as_deref() == Some("soh-04"))
        .unwrap()
        .type_text("soh-04-fixed");
    ed.frames(1);
    ed.click("Captions");
    ed.click("Save");
    flush(&mut ed);
    let e = Queue::load(&qdir).unwrap().get(&id).cloned().unwrap();
    assert_eq!(e.request.out, t.path().join("out/soh-04-fixed.mp4"));
    assert!(e.request.captions);
    assert_eq!(e.state, State::Waiting);
    assert!(!ed.has_label("Edit queued render"), "the form closes");
}

/// "Upload when done": ticked in the queue window, saved in the entry;
/// once the render finished the YouTube worker takes it. Not signed in
/// here (and the endpoints are a closed port), so it stops before sending
/// anything and says why.
#[test]
fn upload_when_done_hands_the_finished_render_to_the_youtube_worker() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let qdir = t.path().join("queue");
    ed.app_mut()
        .render_queue_mut()
        .use_dir_for_test(qdir.clone());
    let config = t.path().join("config");
    {
        let yt = ed.app_mut().youtube_mut();
        yt.use_for_test(
            vodsmith_api::youtube::Files::in_dir(&config),
            t.path().join("lib"),
        );
        yt.endpoints = vodsmith_api::youtube::Endpoints {
            auth: "http://127.0.0.1:9/auth".into(),
            token: "http://127.0.0.1:9/token".into(),
            upload: "http://127.0.0.1:9/upload".into(),
            api: "http://127.0.0.1:9/api".into(),
        };
    }
    ed.click("Export");
    ed.settle("the export dialog opens", |a| a.export_dialog_open());
    ed.app_mut()
        .set_export_folder_for_test(&t.path().join("out"));
    ed.frames(2);
    ed.click("Add to queue");
    ed.frames(2);
    let entries = ed.app_mut().render_queue_mut().entries_for_test();
    let (id, out) = (entries[0].id.clone(), entries[0].request.out.clone());
    assert!(!entries[0].upload, "off unless ticked");

    ed.click("File");
    ed.click("Render queue\u{2026}");
    ed.settle("the queue window opens", |a| a.render_queue_window_open());
    flush(&mut ed);
    // "Upload all when done" ticks every entry still to render, and then
    // offers "Upload none".
    ed.click("Upload all when done");
    flush(&mut ed);
    assert!(Queue::load(&qdir).unwrap().get(&id).unwrap().upload);
    ed.click("Upload none");
    flush(&mut ed);
    assert!(!Queue::load(&qdir).unwrap().get(&id).unwrap().upload);
    ed.click("Upload when done");
    flush(&mut ed);
    assert!(Queue::load(&qdir).unwrap().get(&id).unwrap().upload);
    ed.click("Render all");
    let mut waited = 0;
    while let Err(e) = ed.try_settle(|_| out.is_file()) {
        waited += 1;
        assert!(waited < 10, "it was not rendered: {e}");
    }
    let mut waited = 0;
    loop {
        ed.frames(5);
        let toasts = ed.app().toast_texts();
        if toasts.iter().any(|t| t.contains("uploading to YouTube")) {
            break;
        }
        waited += 1;
        assert!(waited < 400, "no upload started: {toasts:?}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Not signed in: refused before anything was sent, and said so.
    let mut waited = 0;
    while ed.app_mut().youtube_mut().uploads_for_test().0.is_some() {
        ed.frames(2);
        waited += 1;
        assert!(waited < 400, "the upload did not end");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    ed.frames(2);
    let toasts = ed.app().toast_texts();
    assert!(
        toasts.iter().filter(|t| t.contains("uploading")).count() == 1,
        "{toasts:?}"
    );
    assert!(toasts.len() >= 2, "the refusal is shown: {toasts:?}");
}

/// Asks the editor through its request box while the test runs frames;
/// the answer once it comes.
fn ask(
    ed: &mut Editor,
    boxdir: &std::path::Path,
    request: vodsmith_api::editor::Request,
) -> vodsmith_api::editor::Answer {
    let ch = vodsmith_api::editor::Channel::at(boxdir.to_path_buf());
    let asker = std::thread::spawn(move || ch.ask(request, std::time::Duration::from_secs(20)));
    while !asker.is_finished() {
        ed.frames(1);
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    asker.join().unwrap().expect("the editor answers")
}

/// The agent asks the editor to start the render queue
/// and to open a project; it says no when that is not its to do.
#[test]
fn the_agent_starts_the_queue_and_opens_projects_through_the_editor() {
    use vodsmith_api::editor::Request;
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let t = tempfile::tempdir().unwrap();
    let qdir = t.path().join("queue");
    let boxdir = t.path().join("box");
    ed.app_mut()
        .render_queue_mut()
        .use_dir_for_test(qdir.clone());
    ed.app_mut().use_editor_box_for_test(boxdir.clone());

    let a = ask(&mut ed, &boxdir, Request::StartRenderQueue);
    assert!(!a.ok);
    assert!(a.message.contains("nothing is waiting"), "{}", a.message);

    // One entry whose recording is gone: it starts and fails at once.
    let mut broken = (*ed.project()).clone();
    for x in &mut broken.assets {
        x.path = PathBuf::from("/nonexistent/gone.mov");
    }
    let req = QueuedRequest {
        preset: crate::export::builtin()[0].clone(),
        out: t.path().join("out/broken.mp4"),
        range: None,
        lufs: None,
        lufs_chosen: true,
        captions: false,
        thumbnails: false,
        encoder: "auto".into(),
    };
    Queue::load(&qdir)
        .unwrap()
        .add(&broken, &t.path().join("b"), "Broken".into(), req)
        .unwrap();
    let a = ask(&mut ed, &boxdir, Request::StartRenderQueue);
    assert!(a.ok, "{}", a.message);
    assert!(a.message.contains("1 waiting"), "{}", a.message);
    assert!(ed.app().render_queue_window_open(), "the run shows");
    ed.settle("the entry fails", |_| {
        Queue::load(&qdir)
            .unwrap()
            .entries
            .iter()
            .all(|e| matches!(e.state, State::Failed { .. }))
    });

    // Another project: refused while this one is open, unless replace.
    let other = t.path().join("other");
    vodsmith_core::io::create(
        &other,
        vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(60, 1),
            1920,
            1080,
        ),
    )
    .unwrap();
    let open = |dir: &std::path::Path, replace| Request::Open {
        dir: dir.to_path_buf(),
        replace,
    };
    let a = ask(&mut ed, &boxdir, open(&other, false));
    assert!(!a.ok);
    assert!(a.message.contains("ask the user first"), "{}", a.message);
    let a = ask(&mut ed, &boxdir, open(&t.path().join("nothing"), true));
    assert!(!a.ok, "not a project");
    let a = ask(&mut ed, &boxdir, open(&other, true));
    assert!(a.ok, "{}", a.message);
    assert_eq!(
        ed.app().open_dir_for_test().as_deref(),
        Some(other.as_path())
    );
    let a = ask(&mut ed, &boxdir, open(&other, false));
    assert!(a.ok && a.message.contains("already open"), "{}", a.message);
}
