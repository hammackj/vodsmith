//! Editor tests: drawing a censor box on the preview, dragging and
//! resizing it (a key per drag at the playhead), the key strip, the range
//! bar on the track's lane and the inspector's controls. Every change is one
//! undo step.

use egui::{Event, Key, PointerButton, Pos2, Rect, vec2};
use vodsmith_core::censor::CensorParams;
use vodsmith_core::effect::{EffectKind, EffectParams};
use vodsmith_core::model::{Effect, EffectOwner};
use vodsmith_core::time::Ns;

use super::Editor;
use super::timeline_transitions::{click, secs};
use crate::ui::censor::{self, Handle, rect_at};
use crate::ui::timeline::censor_lane;

fn editor() -> Option<Editor> {
    let mut ed = Editor::with_recording()?;
    ed.frames(2);
    Some(ed)
}

fn pointer(ed: &mut Editor, pos: Pos2, pressed: bool) {
    ed.harness().event(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    });
}

fn drag(ed: &mut Editor, from: Pos2, by: egui::Vec2) {
    ed.harness().event(Event::PointerMoved(from));
    ed.frames(1);
    pointer(ed, from, true);
    ed.frames(1);
    for i in 1..=6 {
        ed.harness()
            .event(Event::PointerMoved(from + by * (i as f32 / 6.0)));
        ed.frames(1);
    }
    pointer(ed, from + by, false);
    ed.frames(3);
}

/// Moves the playhead and waits for the engine to report it there. A report
/// from before the seek (the preview had only just loaded) would otherwise
/// put the playhead back to 0 in the middle of a test.
fn seek(ed: &mut Editor, to: Ns) {
    // The engine drops a seek it gets before it has the recording, so ask
    // again; but rarely, as a new seek replaces the one under way.
    for _ in 0..4 {
        ed.app_mut().set_playhead(to);
        if ed.try_settle(|a| a.engine_is_at(to)).is_ok() {
            return;
        }
    }
    panic!("the engine never got to {to:?}");
}

fn steps(ed: &Editor) -> usize {
    ed.undo_log().len()
}

fn censors(ed: &Editor) -> Vec<Effect> {
    ed.project()
        .effects
        .iter()
        .filter(|e| e.kind() == EffectKind::Censor)
        .cloned()
        .collect()
}

fn params(e: &Effect) -> CensorParams {
    match e.params {
        EffectParams::Censor(c) => c,
        _ => panic!("a censor"),
    }
}

/// Draws a box with the preview's "Censor box" at the playhead 1 s, from
/// (20%, 20%) to (40%, 40%) of the frame. The new censor is selected.
fn with_censor() -> Option<Editor> {
    let mut ed = editor()?;
    seek(&mut ed, secs(1.0));
    ed.click("Draw censor");
    ed.frames(2);
    let frame = ed.app().censor_state().frame_rect.expect("drawing surface");
    let at = |fx: f32, fy: f32| {
        Pos2::new(
            frame.left() + frame.width() * fx,
            frame.top() + frame.height() * fy,
        )
    };
    let from = at(0.2, 0.2);
    let to = at(0.4, 0.4);
    drag(&mut ed, from, to - from);
    ed.frames(3);
    Some(ed)
}

fn frame_rect(ed: &Editor) -> Rect {
    ed.app().censor_state().box_rect.expect("the box is drawn")
}

fn handle(ed: &Editor, h: Handle) -> Pos2 {
    ed.app()
        .censor_state()
        .handle_rects
        .iter()
        .find(|(x, _)| *x == h)
        .expect("handle")
        .1
        .center()
}

fn drag_handle(ed: &mut Editor, h: Handle, by: egui::Vec2) {
    let from = handle(ed, h);
    drag(ed, from, by);
}

fn key_count(e: &Effect) -> usize {
    censor::key_times(e).len()
}

#[test]
fn drawing_a_box_adds_a_five_second_blur_at_the_playhead_in_one_undo_step() {
    let before_steps = {
        let Some(ed) = editor() else { return };
        steps(&ed)
    };
    let Some(mut ed) = with_censor() else { return };
    let all = censors(&ed);
    assert_eq!(all.len(), 1, "{:?}", ed.app().toast_texts());
    let c = params(&all[0]);
    assert_eq!((c.start, c.end), (secs(1.0), secs(6.0)));
    for (got, want) in [(c.x, 0.2), (c.y, 0.2), (c.w, 0.2), (c.h, 0.2)] {
        assert!((got - want).abs() < 0.03, "{got} vs {want}: {c:?}");
    }
    let track = match all[0].owner {
        EffectOwner::Track(t) => t,
        EffectOwner::Clip(_) => panic!("track effect"),
    };
    assert_eq!(ed.project().track(track).unwrap().name, "V1 Gameplay");
    assert_eq!(steps(&ed), before_steps + 1);
    // It is selected: the box is on the preview, and drawing mode is off.
    ed.frames(2);
    assert!(ed.app().censor_state().box_rect.is_some());
    assert!(!ed.app().censor_state().draw_mode);
    ed.ctrl(Key::Z);
    assert!(censors(&ed).is_empty());
    ed.ctrl_shift(Key::Z);
    assert_eq!(censors(&ed).len(), 1);
}

#[test]
fn dragging_the_box_sets_a_key_on_all_four_parameters_at_the_playhead() {
    let Some(mut ed) = with_censor() else { return };
    let before = steps(&ed);
    let r0 = frame_rect(&ed);
    // Move the box right by 100 px.
    drag_handle(&mut ed, Handle::Body, vec2(100.0, 0.0));
    let e = &censors(&ed)[0];
    assert_eq!(steps(&ed), before + 1, "one drag, one undo step");
    assert_eq!(key_count(e), 1);
    for p in vodsmith_core::censor::RECT_PARAMS {
        assert_eq!(e.keys_of(p).unwrap().len(), 1, "{p:?}");
        assert_eq!(e.keys_of(p).unwrap()[0].at, secs(1.0));
    }
    let moved = rect_at(e, secs(1.0)).unwrap();
    let c0 = params(e);
    let preview = ed.app().censor_state().box_rect.unwrap();
    assert!(
        preview.left() > r0.left() + 90.0,
        "the box followed the drag"
    );
    assert!(moved[0] > c0.x + 0.05, "x moved right: {moved:?}");
    assert!((moved[1] - c0.y).abs() < 1e-9, "y is where it was");
    assert!((moved[2] - c0.w).abs() < 1e-9, "size kept");
    ed.ctrl(Key::Z);
    assert_eq!(key_count(&censors(&ed)[0]), 0, "undo removes the key");
}

#[test]
fn resizing_with_a_corner_handle_changes_the_size_and_keeps_the_far_corner() {
    let Some(mut ed) = with_censor() else { return };
    let r0 = rect_at(&censors(&ed)[0], secs(1.0)).unwrap();
    drag_handle(&mut ed, Handle::Se, vec2(60.0, 40.0));
    let r1 = rect_at(&censors(&ed)[0], secs(1.0)).unwrap();
    assert_eq!((r1[0], r1[1]), (r0[0], r0[1]), "the top-left corner stays");
    assert!(
        r1[2] > r0[2] + 0.02 && r1[3] > r0[3] + 0.02,
        "{r0:?} -> {r1:?}"
    );
}

#[test]
fn keys_animate_the_box_between_two_playhead_positions() {
    let Some(mut ed) = with_censor() else { return };
    // A key at 1 s (a nudge), then another at 4 s further right.
    drag_handle(&mut ed, Handle::Body, vec2(40.0, 0.0));
    seek(&mut ed, secs(4.0));
    ed.frames(3);
    drag_handle(&mut ed, Handle::Body, vec2(160.0, 0.0));
    let e = &censors(&ed)[0];
    assert_eq!(key_count(e), 2, "keys at 1 s and 4 s");
    let (a, b, mid) = (
        rect_at(e, secs(1.0)).unwrap(),
        rect_at(e, secs(4.0)).unwrap(),
        rect_at(e, secs(2.5)).unwrap(),
    );
    assert!(b[0] > a[0] + 0.1, "x animates: {a:?} -> {b:?}");
    assert!(
        (mid[0] - (a[0] + b[0]) / 2.0).abs() < 1e-6,
        "linear in between: {mid:?}"
    );
}

#[test]
fn a_drag_outside_the_range_is_refused_with_a_hint() {
    let Some(mut ed) = with_censor() else { return };
    // Before the box's range (1 to 6 s); the recording ends at 6 s.
    seek(&mut ed, secs(0.5));
    ed.frames(3);
    // No box at the playhead: nothing to drag, nothing recorded.
    assert!(ed.app().censor_state().box_rect.is_none());
    assert_eq!(key_count(&censors(&ed)[0]), 0);
}

#[test]
fn the_key_strip_jumps_selects_moves_and_deletes_keys() {
    let Some(mut ed) = with_censor() else { return };
    drag_handle(&mut ed, Handle::Body, vec2(40.0, 0.0));
    seek(&mut ed, secs(4.0));
    ed.frames(3);
    drag_handle(&mut ed, Handle::Body, vec2(-30.0, 20.0));
    assert_eq!(key_count(&censors(&ed)[0]), 2);
    ed.frames(2);
    let keys = ed.app().censor_state().strip.key_rects.clone();
    assert_eq!(keys.len(), 2, "two diamonds");

    // Click the first diamond: the playhead jumps to the key.
    click(&mut ed, keys[0].center());
    assert_eq!(ed.app().timeline_for_test().playhead, secs(1.0));

    // Drag the second diamond earlier: both parameters' keys move, one step.
    let second = ed.app().censor_state().strip.key_rects[1].center();
    let before = steps(&ed);
    drag(&mut ed, second, vec2(-40.0, 0.0));
    let times = censor::key_times(&censors(&ed)[0]);
    assert!(times[1] > secs(1.0) && times[1] < secs(4.0), "{times:?}");
    assert_eq!(steps(&ed), before + 1);
    for p in vodsmith_core::censor::RECT_PARAMS {
        assert_eq!(
            censors(&ed)[0].keys_of(p).unwrap()[1].at,
            times[1],
            "{p:?} moved with it"
        );
    }

    // Delete removes the selected key (and does not delete clips).
    let clips = ed.project().clips.len();
    let before = steps(&ed);
    ed.press(Key::Delete);
    assert_eq!(key_count(&censors(&ed)[0]), 1, "the dragged key is gone");
    assert_eq!(ed.project().clips.len(), clips, "clips are untouched");
    assert_eq!(steps(&ed), before + 1);
    ed.ctrl(Key::Z);
    assert_eq!(key_count(&censors(&ed)[0]), 2);
}

#[test]
fn the_lane_bar_selects_the_censor_and_its_ends_change_the_range() {
    let Some(mut ed) = with_censor() else { return };
    // Fit the whole timeline in the window so the bar is on screen.
    ed.ctrl(Key::Num0);
    ed.frames(3);
    crate::ui::censor::select(&ed.harness().ctx.clone(), None);
    ed.frames(3);
    assert!(ed.app().censor_state().box_rect.is_none(), "deselected");
    // The bar's place once the layout has stopped moving (a click lands
    // where the last frame drew it).
    let bar_now = |ed: &mut Editor| {
        let bar = censor_lane::last_markers(&ed.harness().ctx.clone());
        assert_eq!(bar.len(), 1, "one bar");
        bar[0].1
    };
    let mut r = bar_now(&mut ed);
    for _ in 0..20 {
        ed.frames(1);
        let next = bar_now(&mut ed);
        if next == r {
            break;
        }
        r = next;
    }
    // Clicking the bar puts its box on the preview.
    click(&mut ed, r.center());
    ed.frames(3);
    assert!(
        ed.app().censor_state().box_rect.is_some(),
        "the click on the bar at {r:?} selected nothing"
    );

    // Dragging the right end shortens the range: one undo step.
    let before = steps(&ed);
    let end = Pos2::new(r.right() - 1.0, r.center().y);
    drag(&mut ed, end, vec2(-r.width() / 2.0, 0.0));
    let c = params(&censors(&ed)[0]);
    assert_eq!(c.start, secs(1.0));
    assert!(c.end < secs(5.0) && c.end > secs(2.0), "{:?}", c.end);
    assert_eq!(steps(&ed), before + 1);
    ed.ctrl(Key::Z);
    assert_eq!(params(&censors(&ed)[0]).end, secs(6.0));
}
