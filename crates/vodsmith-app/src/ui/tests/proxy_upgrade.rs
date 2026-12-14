//! Editor tests: the old-proxy notice, Rebuild and Not now.

use egui_kittest::kittest::Queryable;
use vodsmith_core::io::ProjectPaths;
use vodsmith_media::proxy::proxy_dir;
use vodsmith_media::upgrade;

use super::Editor;

/// An editor with `a.mov` added, its proxies built, and the video proxy then
/// turned into a legacy MJPEG one (`video.mov`, 200 MB sparse placeholder).
fn with_legacy_proxy() -> Option<(Editor, std::path::PathBuf)> {
    let mut ed = Editor::with_recording()?;
    let key = ed.project().assets[0].cache_key.clone();
    let paths = ProjectPaths::new(ed.project_dir());
    let dir = proxy_dir(&paths, &key);
    let jobs = ed.app().jobs_for_test().expect("a project is open");
    ed.settle("the proxies are built", |_| {
        dir.join("video.mp4").is_file() && jobs.statuses().iter().all(|s| s.state.is_finished())
    });
    std::fs::remove_file(dir.join("video.mp4")).unwrap();
    let old = dir.join("video.mov");
    std::fs::File::create(&old)
        .unwrap()
        .set_len(200_000_000)
        .unwrap();
    Some((ed, dir))
}

fn notice(ed: &Editor) -> String {
    let project = ed.project();
    let paths = ProjectPaths::new(ed.project_dir());
    upgrade::notice_text(&upgrade::scan(&project, &paths))
}

#[test]
fn notice_rebuild_swaps_the_proxy_and_the_notice_goes() {
    let Some((mut ed, dir)) = with_legacy_proxy() else {
        return;
    };
    let text = notice(&ed);
    assert!(text.starts_with("1 old proxy uses 0.2 GB."), "{text}");
    ed.wait_for_label(&text);
    ed.click("Rebuild");
    ed.settle("the new proxy replaces the old one", |_| {
        dir.join("video.mp4").is_file() && !dir.join("video.mov").exists()
    });
    let deadline = std::time::Instant::now() + super::TIMEOUT;
    while ed.has_label("Rebuild") {
        assert!(std::time::Instant::now() < deadline, "notice still showing");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !ed.h.query_all_by_label(&text).any(|_| true),
        "the notice text is gone"
    );
}

#[test]
fn not_now_hides_the_notice_and_is_kept_in_the_episode_state() {
    let Some((mut ed, dir)) = with_legacy_proxy() else {
        return;
    };
    ed.wait_for_label("Not now");
    ed.click("Not now");
    ed.frames(3);
    assert!(!ed.has_label("Rebuild"));
    let paths = ProjectPaths::new(ed.project_dir());
    assert!(upgrade::UiState::load(&paths).proxy_upgrade_dismissed);
    assert!(paths.ui_state_file().starts_with(paths.state_dir()));
    // The project file does not know about it, and the old proxy is intact.
    let project_json = std::fs::read_to_string(paths.project_file()).unwrap();
    assert!(!project_json.contains("proxy_upgrade"));
    assert!(dir.join("video.mov").is_file());
    ed.frames(60);
    assert!(!ed.has_label("Rebuild"), "stays hidden");
}
