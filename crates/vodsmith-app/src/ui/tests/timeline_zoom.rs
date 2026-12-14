//! Editor tests: wheel mappings, zoom keys, the slider, the zoom
//! scrollbar and the zoom kept per episode.

use egui::{Event, Modifiers, MouseWheelUnit, PointerButton, Pos2, Rect, Role, vec2};
use egui_kittest::kittest::Queryable;
use vodsmith_core::io::ProjectPaths;
use vodsmith_media::upgrade::UiState;

use super::Editor;
use crate::ui::timeline::zoombar::LABEL as BAR;

fn view(ed: &Editor) -> (f64, i64) {
    let v = ed.app().timeline_for_test().view_for_test();
    (v.ns_per_px, v.scroll_ns.0)
}

fn fraction(ed: &Editor) -> f32 {
    let dur = ed.project().timeline_duration();
    ed.app()
        .timeline_for_test()
        .view_for_test()
        .zoom_fraction(dur)
}

/// A point over the empty part of the video lane.
fn lane_point(ed: &mut Editor) -> Pos2 {
    let r = ed.first_rect("Track V1 Gameplay");
    Pos2::new(r.right() + 400.0, r.center().y)
}

fn wheel(ed: &mut Editor, at: Pos2, dy: f32, modifiers: Modifiers) {
    ed.harness().event(Event::PointerMoved(at));
    ed.frames(1);
    ed.harness().event(Event::MouseWheel {
        unit: MouseWheelUnit::Point,
        delta: vec2(0.0, dy),
        modifiers,
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
    });
    ed.frames(8);
}

fn drag(ed: &mut Editor, from: Pos2, to: Pos2) {
    ed.harness().event(Event::PointerMoved(from));
    ed.frames(1);
    ed.harness().event(Event::PointerButton {
        pos: from,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    ed.frames(1);
    for i in 1..=6 {
        ed.harness()
            .event(Event::PointerMoved(from + (to - from) * (i as f32 / 6.0)));
        ed.frames(1);
    }
    ed.harness().event(Event::PointerButton {
        pos: to,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    ed.frames(2);
}

/// A quick click (the harness's frames are 0.25 s long: pressing across
/// several of them is a long press, not a click).
fn click(ed: &mut Editor, at: Pos2) {
    ed.harness().event(Event::PointerMoved(at));
    ed.frames(1);
    for pressed in [true, false] {
        ed.harness().event(Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    ed.frames(2);
}

fn editor() -> Option<Editor> {
    let mut ed = Editor::with_recording()?;
    // The view was fitted to the empty project: fit it to the recording.
    ed.ctrl(egui::Key::Num0);
    ed.frames(3);
    Some(ed)
}

#[test]
fn default_wheel_zooms_and_ctrl_wheel_zooms_too() {
    let Some(mut ed) = editor() else { return };
    let at = lane_point(&mut ed);
    let (z0, s0) = view(&ed);
    wheel(&mut ed, at, 60.0, Modifiers::NONE);
    let (z1, s1) = view(&ed);
    assert!(z1 < z0, "plain wheel zooms in by default: {z0} -> {z1}");
    assert!(s1 >= s0);
    wheel(&mut ed, at, 60.0, Modifiers::COMMAND);
    let (z2, _) = view(&ed);
    assert!(z2 < z1, "Ctrl+wheel zooms: {z1} -> {z2}");
}

#[test]
fn kdenlive_wheel_scrolls_and_ctrl_wheel_zooms() {
    let Some(mut ed) = editor() else { return };
    crate::ui::timeline::set_kdenlive_wheel(&ed.harness().ctx, true);
    ed.ctrl(egui::Key::Equals);
    ed.ctrl(egui::Key::Equals);
    let at = lane_point(&mut ed);
    let (z0, s0) = view(&ed);
    wheel(&mut ed, at, -80.0, Modifiers::NONE);
    let (z1, s1) = view(&ed);
    assert_eq!(z1, z0, "the plain wheel does not zoom");
    assert!(s1 > s0, "it scrolls the timeline: {s0} -> {s1}");
    wheel(&mut ed, at, 60.0, Modifiers::COMMAND);
    assert!(view(&ed).0 < z1, "Ctrl+wheel zooms");
    // Back to the default mapping.
    crate::ui::timeline::set_kdenlive_wheel(&ed.harness().ctx, false);
    let z = view(&ed).0;
    wheel(&mut ed, at, 60.0, Modifiers::NONE);
    assert!(view(&ed).0 < z);
}

#[test]
fn zoom_keys_in_out_fit_and_selection() {
    let Some(mut ed) = editor() else { return };
    let fit = view(&ed).0;
    ed.ctrl(egui::Key::Equals);
    let zin = view(&ed).0;
    assert!(zin < fit);
    ed.ctrl_shift(egui::Key::Plus);
    let zin2 = view(&ed).0;
    assert!(zin2 < zin, "Ctrl++ (Ctrl+Shift+=) zooms in too");
    ed.ctrl(egui::Key::Minus);
    assert!(view(&ed).0 > zin2);
    ed.ctrl(egui::Key::Num0);
    assert!((view(&ed).0 - fit).abs() / fit < 0.02, "Ctrl+0 fits");
    assert_eq!(view(&ed).1, 0);
    // Ctrl+Shift+0: the selected clip fills the view.
    let first = ed.clips_on("V1 Gameplay")[0].id;
    ed.app_mut().select_clips(&[first]);
    ed.ctrl_shift(egui::Key::Num0);
    let zsel = view(&ed).0;
    let dur = ed.project().timeline_duration().0 as f64;
    let clip = ed.clips_on("V1 Gameplay")[0].duration.0 as f64;
    if (clip - dur).abs() > 1.0 {
        assert!(zsel < fit);
    }
    // The UI scale did not change with the keys.
    assert_eq!(ed.harness().ctx.zoom_factor(), 1.0);
}

#[test]
fn slider_buttons_and_keys_stay_in_sync() {
    let Some(mut ed) = editor() else { return };
    assert_eq!(fraction(&ed), 0.0);
    ed.click("+");
    let after_plus = fraction(&ed);
    assert!(after_plus > 0.0);
    ed.harness()
        .get_by_role(Role::Slider)
        .set_value_accesskit(0.6);
    ed.frames(3);
    assert!((fraction(&ed) - 0.6).abs() < 0.02, "{}", fraction(&ed));
    ed.click("\u{2212}");
    assert!(fraction(&ed) < 0.6);
    ed.click("Fit");
    assert_eq!(fraction(&ed), 0.0);
    ed.harness()
        .get_by_role(Role::Slider)
        .set_value_accesskit(0.0);
    ed.frames(3);
    assert_eq!(fraction(&ed), 0.0);
}

#[test]
fn zoom_scrollbar_pans_zooms_and_pages() {
    let Some(mut ed) = editor() else { return };
    ed.ctrl(egui::Key::Equals);
    ed.ctrl(egui::Key::Equals);
    ed.ctrl(egui::Key::Equals);
    ed.frames(2);
    let dur = ed.project().timeline_duration();
    let track: Rect = ed.first_rect(BAR);
    let thumb = |ed: &Editor| {
        ed.app()
            .timeline_for_test()
            .view_for_test()
            .scrollbar_thumb(track.width(), dur)
    };
    let y = track.center().y;
    let th = thumb(&ed);
    assert!(th.width() < track.width());

    // Dragging the middle pans.
    let (z0, s0) = view(&ed);
    let mid = track.min.x + (th.x0 + th.x1) / 2.0;
    drag(&mut ed, Pos2::new(mid, y), Pos2::new(mid + 20.0, y));
    let (z1, s1) = view(&ed);
    assert!(s1 > s0, "pan: {s0} -> {s1}");
    assert_eq!(z1, z0);

    // Dragging the right end out zooms out, the left edge staying put.
    let th = thumb(&ed);
    let end = track.min.x + th.x1 - 2.0;
    drag(&mut ed, Pos2::new(end, y), Pos2::new(end + 15.0, y));
    let (z2, s2) = view(&ed);
    assert!(z2 > z1, "end drag zooms out: {z1} -> {z2}");
    assert_eq!(s2, s1, "the start stays fixed");

    // Dragging the left end in zooms in, the right edge staying put.
    let th = thumb(&ed);
    let right_before = {
        let v = ed.app().timeline_for_test().view_for_test();
        v.visible_range().end.0
    };
    let start = track.min.x + th.x0 + 2.0;
    drag(&mut ed, Pos2::new(start, y), Pos2::new(start + 10.0, y));
    let (z3, _) = view(&ed);
    assert!(z3 < z2);
    let right_after = ed
        .app()
        .timeline_for_test()
        .view_for_test()
        .visible_range()
        .end
        .0;
    assert!(
        (right_after - right_before).abs() as f64 <= 2.0 * z3 * 2.0,
        "{right_before} vs {right_after}"
    );

    // Clicking the track beside the thumb pages. (Left of x = 1000: the toast
    // from adding the recording covers the bottom right.)
    ed.ctrl(egui::Key::Num0);
    ed.ctrl(egui::Key::Equals);
    ed.ctrl(egui::Key::Equals);
    ed.frames(2);
    let s_before = view(&ed).1;
    let th = thumb(&ed);
    let after = Pos2::new(track.min.x + th.x1 + 60.0, y);
    click(&mut ed, after);
    assert!(view(&ed).1 > s_before, "page forward");
}

#[test]
fn zoom_and_scroll_are_saved_per_episode_and_restored() {
    let Some(mut ed) = editor() else { return };
    ed.ctrl(egui::Key::Equals);
    ed.ctrl(egui::Key::Equals);
    let at = lane_point(&mut ed);
    crate::ui::timeline::set_kdenlive_wheel(&ed.harness().ctx, true);
    wheel(&mut ed, at, -60.0, Modifiers::NONE);
    let want = view(&ed);
    let paths = ProjectPaths::new(ed.project_dir());
    let deadline = std::time::Instant::now() + super::TIMEOUT;
    loop {
        ed.frames(1);
        let s = UiState::load(&paths);
        if s.zoom_ns_per_px.is_some() && s.scroll_ns == Some(view(&ed).1) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "zoom never saved");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let saved = UiState::load(&paths);
    assert_eq!(saved.zoom_ns_per_px, Some(view(&ed).0));
    // Not in the project file.
    let json = std::fs::read_to_string(paths.project_file()).unwrap();
    assert!(!json.contains("zoom_ns_per_px"));

    let dir = ed.project_dir();
    ed.app_mut().open_other_for_test(dir);
    ed.frames(5);
    let got = view(&ed);
    assert!(
        (got.0 - want.0).abs() / want.0 < 1e-6,
        "{got:?} vs {want:?}"
    );
    assert_eq!(got.1, want.1);
}
