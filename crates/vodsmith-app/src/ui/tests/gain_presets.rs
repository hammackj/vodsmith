//! Editor tests: the "Apply gain preset" entries on the track header
//! and clip menus (the built-in -45 % and +1 dB), and the Audio gain presets
//! window. The menus read the presets file in the isolated test config
//! folder (`vodsmith_media::dirs::isolate_for_tests`), never the user's.

use egui::Key;
use egui_kittest::kittest::Queryable;
use vodsmith_core::model::{AudioRole, Author};
use vodsmith_media::gain_presets::GainSettings;

use super::Editor;
use super::timeline_transitions::{VIDEO, at, click, right_click, secs};

const LOWER: &str = "Lower music: -5.19 dB / -45 %";

fn gain_of(ed: &Editor, track: &str) -> f64 {
    ed.track(track).gain
}

#[test]
fn the_track_menu_applies_lower_music_twice_one_undo_step_each() {
    let mut ed = Editor::new();
    ed.frames(3);
    let before = ed.undo_log().len();
    let name = ed
        .project()
        .tracks
        .iter()
        .find(|t| t.kind == vodsmith_core::model::TrackKind::Audio)
        .unwrap()
        .name
        .clone();
    for (i, want) in [0.55, 0.3025].into_iter().enumerate() {
        let p = ed.first_rect(&format!("Track {name}")).center();
        right_click(&mut ed, p);
        ed.click("Apply gain preset");
        ed.click(LOWER);
        ed.frames(2);
        assert!((gain_of(&ed, &name) - want).abs() < 1e-9, "step {i}");
        assert_eq!(ed.undo_log().len(), before + i + 1, "one undo step each");
    }
    assert_eq!(ed.undo_log().last().unwrap().0, Author::User);
    ed.ctrl(Key::Z);
    assert!((gain_of(&ed, &name) - 0.55).abs() < 1e-9);
}

#[test]
fn the_clip_menu_applies_voice_boost_to_the_audio_clip() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    ed.ctrl(Key::Num0);
    ed.frames(3);
    let audio = ed
        .project()
        .tracks
        .iter()
        .find(|t| t.kind == vodsmith_core::model::TrackKind::Audio)
        .unwrap()
        .name
        .clone();
    let clip = ed.clips_on(&audio)[0].id;
    let before = ed.undo_log().len();
    let p = ed.first_rect(&format!("Track {audio}")).center();
    // Click inside the audio lane, a little way along.
    let lane_y = p.y;
    let mut pos = at(&mut ed, secs(1.0), 0.0);
    pos.y = lane_y;
    click(&mut ed, pos);
    right_click(&mut ed, pos);
    ed.click("Apply gain preset");
    ed.click("Voice boost: +1.00 dB / +12.2 %");
    ed.frames(2);
    let g = ed.project().clip(clip).unwrap().gain;
    assert!((20.0 * g.log10() - 1.0).abs() < 1e-9, "gain {g}");
    assert_eq!(ed.undo_log().len(), before + 1);
    let _ = VIDEO;
}

#[test]
fn the_window_edits_presets_and_role_defaults_and_they_persist() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gain-presets.json");
    let mut ed = Editor::new();
    ed.app_mut()
        .gain_presets_window()
        .open_with(GainSettings::load(&path).unwrap());
    ed.frames(3);
    assert!(ed.has_label("Lower music"));
    assert!(ed.has_label("-5.19 dB / -45 %"));

    // The built-in defaults in one click.
    ed.click("Music -45 %, Mic +1 dB");
    let s = GainSettings::load(&path).unwrap();
    assert_eq!(s.role_gain(AudioRole::Music), Some(0.55));
    assert!(s.role_gain(AudioRole::Mic).unwrap() > 1.12);
    assert_eq!(s.role_gain(AudioRole::Game), None);

    // Edit a built-in preset: -50 % instead of -45 %.
    let text = egui::accesskit::Role::TextInput;
    ed.harness().get_all_by_role(text).next().unwrap().focus();
    ed.frames(1);
    ed.press_mod(egui::Modifiers::COMMAND, Key::A);
    ed.harness()
        .get_all_by_role(text)
        .next()
        .unwrap()
        .type_text("-50%");
    ed.frames(1);
    ed.press(Key::Enter);
    let s = GainSettings::load(&path).unwrap();
    assert!((s.find("Lower music").unwrap().gain - 0.5).abs() < 1e-9);
    assert!(ed.has_label("-6.02 dB / -50 %"));
    assert_eq!(
        ed.app_mut().gain_presets_window().presets()[0].gain,
        0.5,
        "the window shows the new value"
    );

    // Reset puts the built-in value back.
    ed.click("Reset");
    let s = GainSettings::load(&path).unwrap();
    assert_eq!(s.find("Lower music").unwrap().gain, 0.55);

    // A user preset persists across a reload.
    ed.app_mut()
        .gain_presets_window()
        .open_with(GainSettings::load(&path).unwrap());
    ed.frames(2);
    let text = egui::accesskit::Role::TextInput;
    ed.harness().get_all_by_role(text).nth(2).unwrap().focus();
    ed.frames(1);
    ed.harness()
        .get_all_by_role(text)
        .nth(2)
        .unwrap()
        .type_text("Quiet");
    ed.frames(1);
    ed.click("Add preset");
    let s = GainSettings::load(&path).unwrap();
    assert_eq!(s.find("Quiet").unwrap().gain, 10f64.powf(-3.0 / 20.0));
}
