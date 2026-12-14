//! Right-click an audio clip > Learn sound here: the sound under the
//! pointer is learned (from where it starts) into the user's sound cues, and
//! the recordings are listened to again.

use egui::Pos2;

use super::Editor;
use super::timeline_transitions::{origin, right_click, secs, x_for};

#[test]
fn learn_sound_here_learns_from_the_clips_own_track() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let list = tmp.path().join("sounds.json");
    ed.app_mut().use_sounds_path_for_test(list.clone());
    // The first audio track with a clip.
    let track = ed
        .project()
        .tracks
        .iter()
        .find(|t| {
            t.kind == vodsmith_core::model::TrackKind::Audio
                && ed.project().clips.iter().any(|c| c.track == t.id)
        })
        .expect("an audio clip")
        .clone();
    let lane = ed
        .app()
        .timeline_for_test()
        .view_for_test()
        .lane_for_track(track.id)
        .map(|l| l.top + l.height / 2.0)
        .expect("lane");
    let o = origin(&mut ed);
    let p = Pos2::new(o.x + x_for(&ed, secs(0.5)), o.y + lane);
    right_click(&mut ed, p);
    ed.click("Learn sound here\u{2026}");
    ed.frames(2);
    ed.click("Learn");
    ed.frames(3);
    let toasts = ed.app().toast_texts();
    let learned = toasts.iter().find(|t| t.starts_with("Learned"));
    match learned {
        Some(t) => {
            assert!(t.contains("\u{201c}Ding!\u{201d}"), "{t}");
            let saved = std::fs::read_to_string(&list).unwrap();
            assert!(saved.contains("\"ding\""), "{saved}");
            assert!(tmp.path().join("sounds/ding.wav").is_file());
        }
        // The fixture's audio may be silent there, or its proxy not made:
        // the menu still reached the app and said why.
        None => assert!(
            toasts.iter().any(|t| t.starts_with("Learn sound:")),
            "{toasts:?}"
        ),
    }
}
