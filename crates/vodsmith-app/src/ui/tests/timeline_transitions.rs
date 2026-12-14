//! Editor tests: transitions and video fades. The menu on a cut,
//! Shift+D, dragging a transition's edge, Delete, the video fade handles
//! (with and without the linked audio) and one undo step for each.
//!
//! Pointer positions come from the timeline's own geometry (lane tops and
//! the time scale); nothing here depends on rendered pixels.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, vec2};
use egui_kittest::kittest::{NodeT, Queryable};
use vodsmith_core::model::{Project, TransitionKind};
use vodsmith_core::time::Ns;

use super::Editor;
use crate::ui::timeline::transitions::set_default_duration;

pub(super) const VIDEO: &str = "V1 Gameplay";

pub(super) fn secs(s: f64) -> Ns {
    Ns::from_secs_f64(s)
}

/// A recording split at 2 s: a cut with spare footage on both sides.
fn split_editor() -> Option<Editor> {
    let mut ed = Editor::with_recording()?;
    ed.ctrl(Key::Num0);
    ed.app_mut().set_playhead(secs(2.0));
    ed.frames(2);
    ed.press(Key::S);
    assert_eq!(ed.clips_on(VIDEO).len(), 2, "split in two");
    ed.ctrl(Key::Num0);
    ed.frames(3);
    Some(ed)
}

/// The timeline canvas origin (the track headers start at its left edge).
pub(super) fn origin(ed: &mut Editor) -> Pos2 {
    let r: Rect = ed.first_rect(&format!("Track {VIDEO}"));
    let lane = lane_top(ed);
    Pos2::new(r.left(), r.top() - lane - 1.0)
}

pub(super) fn lane_top(ed: &Editor) -> f32 {
    let id = ed.track(VIDEO).id;
    ed.app()
        .timeline_for_test()
        .view_for_test()
        .lane_for_track(id)
        .expect("lane")
        .top
}

pub(super) fn x_for(ed: &Editor, t: Ns) -> f32 {
    ed.app().timeline_for_test().view_for_test().x_for(t)
}

/// A point on the video lane at time `t`, `dy` below the lane's top.
pub(super) fn at(ed: &mut Editor, t: Ns, dy: f32) -> Pos2 {
    let o = origin(ed);
    Pos2::new(o.x + x_for(ed, t), o.y + lane_top(ed) + dy)
}

pub(super) fn button(
    ed: &mut Editor,
    pos: Pos2,
    button: PointerButton,
    pressed: bool,
    mods: Modifiers,
) {
    ed.harness().event(Event::ModifiersChanged(mods));
    ed.harness().event(Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: mods,
    });
}

pub(super) fn right_click(ed: &mut Editor, at: Pos2) {
    ed.harness().event(Event::PointerMoved(at));
    ed.frames(1);
    button(ed, at, PointerButton::Secondary, true, Modifiers::NONE);
    button(ed, at, PointerButton::Secondary, false, Modifiers::NONE);
    ed.frames(3);
}

pub(super) fn click(ed: &mut Editor, at: Pos2) {
    ed.harness().event(Event::PointerMoved(at));
    ed.frames(1);
    button(ed, at, PointerButton::Primary, true, Modifiers::NONE);
    button(ed, at, PointerButton::Primary, false, Modifiers::NONE);
    ed.frames(2);
}

fn drag(ed: &mut Editor, from: Pos2, to: Pos2, release_mods: Modifiers) {
    ed.harness().event(Event::PointerMoved(from));
    ed.frames(1);
    button(ed, from, PointerButton::Primary, true, Modifiers::NONE);
    ed.frames(1);
    for i in 1..=6 {
        ed.harness()
            .event(Event::PointerMoved(from + (to - from) * (i as f32 / 6.0)));
        ed.frames(1);
    }
    button(ed, to, PointerButton::Primary, false, release_mods);
    ed.frames(2);
    ed.harness().event(Event::ModifiersChanged(Modifiers::NONE));
    ed.frames(1);
}

fn cut_time(ed: &Editor) -> Ns {
    ed.clips_on(VIDEO)[1].timeline_start
}

fn transitions(ed: &Editor) -> Vec<vodsmith_core::model::Transition> {
    ed.project().transitions.clone()
}

fn add_dissolve_by_menu(ed: &mut Editor, item: &str) {
    let cut = cut_time(ed);
    let p = at(ed, cut, 26.0);
    right_click(ed, p);
    ed.click("Add dissolve");
    ed.click(item);
    ed.frames(3);
}

#[test]
fn right_click_a_cut_adds_a_dissolve_and_undo_removes_it_in_one_step() {
    let Some(mut ed) = split_editor() else { return };
    let before = ed.undo_log().len();
    add_dissolve_by_menu(&mut ed, "2 s");
    let ts = transitions(&ed);
    assert_eq!(ts.len(), 1, "toasts: {:?}", ed.app().toast_texts());
    assert_eq!(ts[0].kind, TransitionKind::Dissolve);
    assert_eq!(ts[0].duration, secs(2.0));
    assert_eq!(ed.undo_log().len(), before + 1, "one undo step");
    assert_eq!(
        ed.app().timeline_for_test().selection.transition,
        None,
        "the new transition is not selected until clicked"
    );

    ed.ctrl(Key::Z);
    assert!(transitions(&ed).is_empty(), "one undo removes it");
    assert_eq!(ed.undo_log().len(), before);
    ed.ctrl_shift(Key::Z);
    assert_eq!(transitions(&ed).len(), 1, "redo puts it back");
}

#[test]
fn the_menu_offers_the_default_duration_and_can_change_it() {
    let Some(mut ed) = split_editor() else { return };
    let ctx = ed.harness().ctx.clone();
    set_default_duration(&ctx, secs(1.5));
    add_dissolve_by_menu(&mut ed, "Default (1.5s)");
    assert_eq!(transitions(&ed)[0].duration, secs(1.5));

    let edits = ed.undo_log().len();
    // The default itself is set from the same menu (a click on the box).
    let cut = cut_time(&ed);
    let p = at(&mut ed, cut, 26.0);
    right_click(&mut ed, p);
    ed.click("Default duration (1.5s)");
    ed.click("2 s");
    assert_eq!(
        crate::ui::timeline::transitions::default_duration(&ctx),
        secs(2.0)
    );
    assert_eq!(ed.undo_log().len(), edits, "a setting is not an edit");
}

#[test]
fn shift_d_adds_the_default_transition_at_the_nearest_cut() {
    let Some(mut ed) = split_editor() else { return };
    let ctx = ed.harness().ctx.clone();
    set_default_duration(&ctx, secs(1.0));
    let cut = cut_time(&ed);
    ed.app_mut().set_playhead(cut + secs(0.5));
    ed.frames(2);
    let before = ed.undo_log().len();
    ed.press_mod(Modifiers::SHIFT, Key::D);
    let ts = transitions(&ed);
    assert_eq!(ts.len(), 1, "toasts: {:?}", ed.app().toast_texts());
    assert_eq!(ts[0].duration, secs(1.0));
    assert_eq!(ts[0].kind, TransitionKind::Dissolve);
    assert_eq!(ed.undo_log().len(), before + 1);
    // A second press has nothing to do: the cut has its transition.
    ed.press_mod(Modifiers::SHIFT, Key::D);
    assert_eq!(transitions(&ed).len(), 1);
    assert!(!ed.app().toast_texts().is_empty());
    // Plain D still does nothing.
    ed.press(Key::D);
    assert_eq!(transitions(&ed).len(), 1);
}

#[test]
fn dragging_an_edge_changes_the_duration_and_clamps_at_the_handles() {
    let Some(mut ed) = split_editor() else { return };
    add_dissolve_by_menu(&mut ed, "1 s");
    let t = transitions(&ed)[0].clone();
    assert_eq!(t.duration, secs(1.0));
    let cut = cut_time(&ed);
    let before = ed.undo_log().len();

    // The right edge is half a second after the cut.
    let from = at(&mut ed, cut + secs(0.5), 26.0);
    let to = at(&mut ed, cut + secs(0.75), 26.0);
    drag(&mut ed, from, to, Modifiers::NONE);
    let d = transitions(&ed)[0].duration;
    assert!(
        (d.0 - secs(1.5).0).abs() <= secs(0.1).0,
        "grew symmetrically to about 1.5 s, got {}",
        d.0 as f64 / 1e9
    );
    assert_eq!(ed.undo_log().len(), before + 1, "one step for the drag");

    // Far past the handles: clamped to what fits.
    let p = ed.project();
    let max = p
        .max_transition_duration(t.kind, t.left, t.right)
        .expect("clips exist");
    let edge = at(&mut ed, cut + Ns(d.0 / 2), 26.0);
    let far = Pos2::new(edge.x + 400.0, edge.y);
    drag(&mut ed, edge, far, Modifiers::NONE);
    assert_eq!(transitions(&ed)[0].duration, max);
    assert!(max > d);

    ed.ctrl(Key::Z);
    ed.ctrl(Key::Z);
    assert_eq!(transitions(&ed)[0].duration, secs(1.0));
}

#[test]
fn clicking_a_transition_selects_it_and_delete_removes_it() {
    let Some(mut ed) = split_editor() else { return };
    add_dissolve_by_menu(&mut ed, "2 s");
    let total = ed.project().timeline_duration();
    let cut = cut_time(&ed);

    let p = at(&mut ed, cut + secs(0.5), 26.0);
    click(&mut ed, p);
    let id = transitions(&ed)[0].id;
    assert_eq!(ed.app().timeline_for_test().selection.transition, Some(id));
    ed.press(Key::Delete);
    assert!(transitions(&ed).is_empty());
    assert_eq!(ed.project().timeline_duration(), total, "no ripple");
    assert_eq!(
        ed.app().timeline_for_test().selection.transition,
        None,
        "the selection follows"
    );
    ed.ctrl(Key::Z);
    assert_eq!(transitions(&ed).len(), 1, "undo restores it");
}

/// The fade-in handle of the second video piece, just right of the cut.
fn video_in_handle(ed: &mut Editor) -> Pos2 {
    let start = ed.clips_on(VIDEO)[1].timeline_start;
    // Handle centre: 5.5 px in from the corner, 8.5 px below the lane top.
    let o = origin(ed);
    Pos2::new(o.x + x_for(ed, start) + 5.5, o.y + lane_top(ed) + 8.5)
}

fn video_fade_state(ed: &Editor) -> (Project, Vec<(bool, Ns)>) {
    let p = (*ed.project()).clone();
    let clip = ed.clips_on(VIDEO)[1].clone();
    let fades = p
        .clips
        .iter()
        .filter(|c| p.linked(clip.id).contains(&c.id))
        .map(|c| {
            (
                p.track(c.track)
                    .is_some_and(|t| t.kind == vodsmith_core::model::TrackKind::Video),
                c.fade_in,
            )
        })
        .collect();
    (p, fades)
}

#[test]
fn dragging_a_video_fade_handle_fades_picture_and_linked_audio() {
    let Some(mut ed) = split_editor() else { return };
    let before = ed.undo_log().len();
    let h = video_in_handle(&mut ed);
    drag(&mut ed, h, h + vec2(120.0, 0.0), Modifiers::NONE);
    let (_, fades) = video_fade_state(&ed);
    assert!(fades.len() >= 2, "the clip has linked audio: {fades:?}");
    let video = fades.iter().find(|(v, _)| *v).unwrap().1;
    assert!(video > Ns::ZERO, "picture fades in");
    for (is_video, f) in &fades {
        assert_eq!(*f, video, "video={is_video}: the audio fades the same");
    }
    assert_eq!(ed.undo_log().len(), before + 1, "one undo step");
    ed.ctrl(Key::Z);
    let (_, fades) = video_fade_state(&ed);
    assert!(fades.iter().all(|(_, f)| *f == Ns::ZERO), "{fades:?}");
}

#[test]
fn alt_while_dragging_a_video_fade_leaves_the_audio_alone() {
    let Some(mut ed) = split_editor() else { return };
    let h = video_in_handle(&mut ed);
    drag(&mut ed, h, h + vec2(120.0, 0.0), Modifiers::ALT);
    let (_, fades) = video_fade_state(&ed);
    let video = fades.iter().find(|(v, _)| *v).unwrap().1;
    assert!(video > Ns::ZERO, "picture fades in");
    for (is_video, f) in &fades {
        if !*is_video {
            assert_eq!(*f, Ns::ZERO, "audio untouched with Alt");
        }
    }
}

#[test]
fn a_cut_without_handles_refuses_a_dissolve_but_offers_dip_to_black() {
    let Some(mut ed) = Editor::with_recording() else {
        return;
    };
    let Some(b) = super::fixture("b.mov") else {
        return;
    };
    ed.add_media(b);
    ed.ctrl(Key::Num0);
    ed.frames(3);
    let clips = ed.clips_on(VIDEO);
    assert_eq!(clips.len(), 2, "two recordings back to back");
    let cut = clips[1].timeline_start;

    let p = at(&mut ed, cut, 26.0);
    right_click(&mut ed, p);
    ed.wait_for_label("Add dissolve");
    let node = ed.harness().get_by_label("Add dissolve");
    assert!(node.accesskit_node().is_disabled(), "dissolve is disabled");
    assert!(ed.has_label("Add dip to black"));
    ed.click("Add dip to black");
    ed.click("1 s");
    let ts = transitions(&ed);
    assert_eq!(ts.len(), 1, "toasts: {:?}", ed.app().toast_texts());
    assert_eq!(ts[0].kind, TransitionKind::DipToBlack);
}

#[test]
fn properties_opens_the_inspector_and_the_kind_button_switches_the_kind() {
    let Some(mut ed) = split_editor() else { return };
    add_dissolve_by_menu(&mut ed, "2 s");
    let cut = cut_time(&ed);
    let p = at(&mut ed, cut + secs(0.5), 26.0);
    right_click(&mut ed, p);
    // The menu shows what is selected and can remove it.
    assert!(ed.has_label("Dissolve 2.0s"));
    ed.click("Properties\u{2026}");
    assert!(ed.app().transition_inspector_open());
    let before = ed.undo_log().len();
    ed.click("Dip to black");
    assert_eq!(transitions(&ed)[0].kind, TransitionKind::DipToBlack);
    assert_eq!(ed.undo_log().len(), before + 1);
    // Removing from the inspector is one step too, and closes nothing else.
    ed.click("Remove");
    assert!(transitions(&ed).is_empty());
    ed.ctrl(Key::Z);
    assert_eq!(transitions(&ed).len(), 1);
}
