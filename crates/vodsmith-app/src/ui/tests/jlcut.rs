//! Editor tests: Ctrl-drag of a linked audio clip's edge makes a J
//! or L cut for the recording's audio, as one undo step, with the video and
//! the links untouched. Positions come from the timeline's own geometry.

use egui::{Event, Key, Modifiers, PointerButton, Pos2};
use vodsmith_core::model::{Clip, ClipId};
use vodsmith_core::time::Ns;

use super::Editor;
use super::timeline_transitions::{button, secs};

const VIDEO: &str = "V1 Gameplay";
const AUDIO: &str = "A2 Game";

/// A recording split at 2 s, fitted to the window.
fn split_editor() -> Option<Editor> {
    let mut ed = Editor::with_recording()?;
    ed.ctrl(Key::Num0);
    ed.app_mut().set_playhead(secs(2.0));
    ed.frames(2);
    ed.press(Key::S);
    assert_eq!(ed.clips_on(VIDEO).len(), 2, "split in two");
    assert_eq!(ed.clips_on(AUDIO).len(), 2, "the audio split with it");
    ed.ctrl(Key::Num0);
    ed.frames(3);
    Some(ed)
}

/// A point on `track`'s lane at time `t` plus `dx` pixels.
fn point(ed: &mut Editor, track: &str, t: Ns, dx: f32) -> Pos2 {
    let header: egui::Rect = ed.first_rect(&format!("Track {VIDEO}"));
    let id = ed.track(track).id;
    let view = ed.app().timeline_for_test().view_for_test();
    let lane_top = view.lane_for_track(id).expect("lane").top;
    let video_top = view.lane_for_track(ed.track(VIDEO).id).expect("lane").top;
    let x = view.x_for(t);
    Pos2::new(
        header.left() + x + dx,
        header.top() - video_top - 1.0 + lane_top + 26.0,
    )
}

fn ctrl_drag(ed: &mut Editor, from: Pos2, to: Pos2) {
    let mods = Modifiers::COMMAND;
    ed.harness().event(Event::PointerMoved(from));
    ed.frames(1);
    ed.harness().event(Event::ModifiersChanged(mods));
    button(ed, from, PointerButton::Primary, true, mods);
    ed.frames(1);
    for i in 1..=6 {
        ed.harness()
            .event(Event::PointerMoved(from + (to - from) * (i as f32 / 6.0)));
        ed.frames(1);
    }
    button(ed, to, PointerButton::Primary, false, mods);
    ed.frames(2);
    ed.harness().event(Event::ModifiersChanged(Modifiers::NONE));
    ed.frames(1);
}

fn clip(ed: &Editor, id: ClipId) -> Clip {
    ed.project().clip(id).expect("clip").clone()
}

#[test]
fn ctrl_dragging_the_audio_end_makes_an_l_cut_in_one_undo_step() {
    let Some(mut ed) = split_editor() else { return };
    let video = ed.clips_on(VIDEO);
    let audio = ed.clips_on(AUDIO);
    let (v0, a0, a1) = (video[0].clone(), audio[0].clone(), audio[1].clone());
    assert_eq!(a0.timeline_end(), a1.timeline_start);
    let before_log = ed.undo_log().len();

    let from = point(&mut ed, AUDIO, a0.timeline_end(), -2.0);
    let to = point(&mut ed, AUDIO, a0.timeline_end() + secs(1.0), 0.0);
    ctrl_drag(&mut ed, from, to);

    let after = clip(&ed, a0.id);
    assert!(
        after.jl.tail > secs(0.5),
        "an L cut of about 1 s: {:?} (toasts {:?})",
        after.jl,
        ed.app().toast_texts()
    );
    assert_eq!(after.core_end(), v0.timeline_end(), "the shared edge stays");
    assert_eq!(after.timeline_start, a0.timeline_start);
    // The video did not move and the link is intact.
    let v_after = clip(&ed, v0.id);
    assert_eq!(
        (v_after.timeline_start, v_after.duration),
        (v0.timeline_start, v0.duration)
    );
    assert!(after.link_group.is_some() && after.link_group == v_after.link_group);
    // The next clip's audio was trimmed underneath and kept its link.
    let next = clip(&ed, a1.id);
    assert_eq!(next.timeline_start, after.timeline_end());
    assert!(next.link_group.is_some());
    assert_eq!(ed.undo_log().len(), before_log + 1, "one undo step");

    ed.ctrl(Key::Z);
    ed.frames(2);
    assert_eq!(clip(&ed, a0.id), a0, "undo restores the shared edge");
    assert_eq!(clip(&ed, a1.id), a1);
}

#[test]
fn a_plain_drag_still_trims_the_whole_group() {
    let Some(mut ed) = split_editor() else { return };
    let a0 = ed.clips_on(AUDIO)[0].clone();
    let from = point(&mut ed, AUDIO, a0.timeline_end(), -2.0);
    let to = point(&mut ed, AUDIO, a0.timeline_end() - secs(0.5), 0.0);
    ed.harness().event(Event::PointerMoved(from));
    ed.frames(1);
    button(&mut ed, from, PointerButton::Primary, true, Modifiers::NONE);
    ed.frames(1);
    for i in 1..=6 {
        ed.harness()
            .event(Event::PointerMoved(from + (to - from) * (i as f32 / 6.0)));
        ed.frames(1);
    }
    button(&mut ed, to, PointerButton::Primary, false, Modifiers::NONE);
    ed.frames(2);
    let after = clip(&ed, a0.id);
    assert!(after.duration < a0.duration, "trimmed");
    assert!(after.jl.is_zero(), "no offset without Ctrl");
    assert_eq!(clip(&ed, ed.clips_on(VIDEO)[0].id).duration, after.duration);
}
