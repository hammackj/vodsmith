//! Editor tests: the Shorts panel (New short from In/Out, the
//! length limit, rename, captions, hide titles, remove, render, open
//! folder), the 9:16 crop frame over the preview, the key strip and
//! "Preview crop". Every change is one undo step.

use egui::{Event, Key, PointerButton, Pos2, vec2};
use egui_kittest::kittest::{NodeT, Queryable};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, Project, Short, TitlePreset, TitleStyle, TrackKind};
use vodsmith_core::time::{Ns, Range};
use vodsmith_media::jobs::{JobKind, JobState};

use super::Editor;
use super::timeline_transitions::{click, secs};
use crate::ui::shorts;

fn editor() -> Option<Editor> {
    let mut ed = Editor::with_recording()?;
    ed.frames(2);
    Some(ed)
}

fn set_marks(ed: &mut Editor, a: f64, b: f64) {
    ed.app_mut().set_playhead(secs(a));
    ed.press(Key::I);
    ed.app_mut().set_playhead(secs(b));
    ed.press(Key::O);
}

fn open_panel(ed: &mut Editor) {
    ed.click("Shorts");
    ed.settle("the panel opens", |a| a.shorts_ui().is_open());
}

/// A panel with one short from 1 s to 4 s.
fn with_short() -> Option<Editor> {
    let mut ed = editor()?;
    set_marks(&mut ed, 1.0, 4.0);
    open_panel(&mut ed);
    ed.click("New short from In/Out");
    ed.frames(3);
    Some(ed)
}

fn shorts_of(ed: &Editor) -> Vec<Short> {
    ed.project().shorts.clone()
}

fn steps(ed: &Editor) -> usize {
    ed.undo_log().len()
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

fn pointer(ed: &mut Editor, pos: Pos2, pressed: bool) {
    ed.harness().event(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    });
}

fn window_center(ed: &mut Editor) -> Pos2 {
    ed.frames(2);
    ed.app()
        .crop_state()
        .window_rect
        .expect("the crop frame is drawn")
        .center()
}

#[test]
fn the_button_opens_the_panel_and_new_short_is_one_undo_step() {
    let Some(mut ed) = editor() else { return };
    assert!(!ed.app().shorts_ui().is_open());
    set_marks(&mut ed, 1.0, 4.0);
    let before = steps(&ed);
    open_panel(&mut ed);
    ed.click("New short from In/Out");
    ed.frames(3);
    let s = shorts_of(&ed);
    assert_eq!(s.len(), 1, "{:?}", ed.app().toast_texts());
    assert_eq!(s[0].range, Range::new(secs(1.0), secs(4.0)));
    assert_eq!(s[0].name, "Short 1");
    assert_eq!(s[0].created_by, Author::User);
    assert_eq!(steps(&ed), before + 1);
    assert_eq!(ed.app().shorts_ui().selected(), Some(s[0].id), "selected");
    assert_eq!(
        ed.app().timeline_for_test().playhead,
        secs(1.0),
        "the playhead goes to its start"
    );
    ed.ctrl(Key::Z);
    assert!(shorts_of(&ed).is_empty());
    ed.ctrl_shift(Key::Z);
    assert_eq!(shorts_of(&ed).len(), 1);
}

#[test]
fn a_short_can_be_made_from_the_selected_clips() {
    let Some(mut ed) = editor() else { return };
    let clip = ed.clips_on(super::timeline_transitions::VIDEO)[0].id;
    ed.app_mut().select_clips(&[clip]);
    open_panel(&mut ed);
    // No In/Out marks: the label says what it uses.
    ed.click("New short from selection");
    ed.frames(3);
    let s = shorts_of(&ed);
    assert_eq!(s.len(), 1, "{:?}", ed.app().toast_texts());
    assert_eq!(s[0].range.start, Ns::ZERO);
}

#[test]
fn a_range_over_the_limit_is_refused_with_the_limit_shown() {
    let Some(mut ed) = editor() else { return };
    let ctx = ed.harness().ctx.clone();
    shorts::set_limit_secs(&ctx, 5);
    set_marks(&mut ed, 0.0, 6.0);
    open_panel(&mut ed);
    let before = steps(&ed);
    ed.click("New short from In/Out");
    ed.frames(3);
    assert!(shorts_of(&ed).is_empty());
    assert_eq!(steps(&ed), before, "no undo step");
    let e = ed
        .app()
        .shorts_ui()
        .error()
        .expect("an error is shown")
        .to_string();
    assert!(e.contains("limit") && e.contains("0:05"), "{e}");
    assert!(ed.has_label(&e), "and it is on screen");
    // A longer limit lets it through.
    shorts::set_limit_secs(&ctx, 10);
    ed.click("New short from In/Out");
    ed.frames(3);
    assert_eq!(shorts_of(&ed).len(), 1);
    assert!(ed.app().shorts_ui().error().is_none());
}

#[test]
fn the_length_limit_is_a_persisted_per_user_setting() {
    let mut ed = Editor::new();
    let ctx = ed.harness().ctx.clone();
    assert_eq!(shorts::limit(&ctx), Ns(60_000_000_000), "60 s by default");
    shorts::set_limit_secs(&ctx, 90);
    ed.frames(1);
    let json = ed.memory_json();
    let mut again = Editor::with_memory(Some(json));
    let ctx = again.harness().ctx.clone();
    assert_eq!(shorts::limit(&ctx), Ns(90_000_000_000));
}

#[test]
fn dragging_the_frame_adds_a_key_at_the_playhead_and_undo_removes_it() {
    let Some(mut ed) = with_short() else { return };
    assert!(shorts_of(&ed)[0].crop.is_empty());
    let c = window_center(&mut ed);
    let before = steps(&ed);
    drag(&mut ed, c, vec2(60.0, 0.0));
    let s = &shorts_of(&ed)[0];
    assert_eq!(s.crop.len(), 1, "{:?}", ed.app().toast_texts());
    assert_eq!(s.crop[0].at, Ns::ZERO, "at the playhead, the short's start");
    assert!(s.crop[0].x > 0.5, "moved right: {}", s.crop[0].x);
    assert_eq!(steps(&ed), before + 1, "one undo step");
    // Another playhead position adds a second key.
    ed.app_mut().set_playhead(secs(2.5));
    let c = window_center(&mut ed);
    drag(&mut ed, c, vec2(-80.0, 0.0));
    let s = &shorts_of(&ed)[0];
    assert_eq!(s.crop.len(), 2);
    assert_eq!(s.crop[1].at, secs(1.5));
    assert!(s.crop[1].x < s.crop[0].x);
    // A drag at the same place moves that key, it does not add one.
    let c = window_center(&mut ed);
    drag(&mut ed, c, vec2(30.0, 0.0));
    assert_eq!(shorts_of(&ed)[0].crop.len(), 2);
    ed.ctrl(Key::Z);
    ed.ctrl(Key::Z);
    assert_eq!(shorts_of(&ed)[0].crop.len(), 1);
    ed.ctrl(Key::Z);
    assert!(shorts_of(&ed)[0].crop.is_empty());
}

#[test]
fn the_key_strip_jumps_selects_moves_and_deletes_keys() {
    let Some(mut ed) = with_short() else { return };
    let c = window_center(&mut ed);
    drag(&mut ed, c, vec2(60.0, 0.0));
    ed.app_mut().set_playhead(secs(3.0));
    let c = window_center(&mut ed);
    drag(&mut ed, c, vec2(-60.0, 0.0));
    assert_eq!(shorts_of(&ed)[0].crop.len(), 2);
    ed.frames(2);
    assert_eq!(ed.app().crop_state().key_rects.len(), 2, "two diamonds");

    // Click the first diamond: the playhead jumps to the key.
    let first = ed.app().crop_state().key_rects[0].center();
    click(&mut ed, first);
    assert_eq!(ed.app().timeline_for_test().playhead, secs(1.0));

    // Drag the second diamond earlier: it moves in time, one undo step.
    let second = ed.app().crop_state().key_rects[1].center();
    let before = steps(&ed);
    drag(&mut ed, second, vec2(-40.0, 0.0));
    let at = shorts_of(&ed)[0].crop[1].at;
    assert!(at > Ns::ZERO && at < secs(2.0), "moved earlier: {at:?}");
    assert_eq!(steps(&ed), before + 1);

    // Delete removes the selected key (and does not delete clips).
    let clips = ed.project().clips.len();
    let before = steps(&ed);
    ed.press(Key::Delete);
    assert_eq!(shorts_of(&ed)[0].crop.len(), 1, "the dragged key is gone");
    assert_eq!(ed.project().clips.len(), clips, "clips are untouched");
    assert_eq!(steps(&ed), before + 1);
    ed.ctrl(Key::Z);
    assert_eq!(shorts_of(&ed)[0].crop.len(), 2);
}

#[test]
fn a_crop_outside_the_short_is_refused_with_a_hint() {
    let Some(mut ed) = with_short() else { return };
    ed.app_mut().set_playhead(secs(5.5));
    let c = window_center(&mut ed);
    let before = steps(&ed);
    drag(&mut ed, c, vec2(40.0, 0.0));
    assert!(shorts_of(&ed)[0].crop.is_empty());
    assert_eq!(steps(&ed), before);
    assert!(
        ed.app()
            .shorts_ui()
            .error()
            .is_some_and(|e| e.contains("playhead")),
        "{:?}",
        ed.app().shorts_ui().error()
    );
}

#[test]
fn preview_crop_toggles_and_done_cropping_hides_the_frame() {
    let Some(mut ed) = with_short() else { return };
    assert!(!ed.app().shorts_ui().preview_crop());
    ed.click("Preview crop");
    assert!(ed.app().shorts_ui().preview_crop());
    ed.click("Preview crop");
    assert!(!ed.app().shorts_ui().preview_crop());
    ed.click("Done cropping");
    assert_eq!(ed.app().shorts_ui().selected(), None);
    ed.click("Crop");
    assert!(ed.app().shorts_ui().selected().is_some());
}

#[test]
fn captions_rename_and_remove_are_undoable() {
    let Some(mut ed) = with_short() else { return };
    let before = steps(&ed);
    ed.click("Captions");
    assert!(shorts_of(&ed)[0].captions.is_some());
    ed.click("Captions");
    assert!(shorts_of(&ed)[0].captions.is_none());
    assert_eq!(steps(&ed), before + 2);

    // Rename: type in the name field, leave it.
    let name = ed
        .harness()
        .get_all_by_value("Short 1")
        .find(|n| n.accesskit_node().role() == egui::accesskit::Role::TextInput)
        .expect("name field")
        .rect();
    ed.harness().event(Event::PointerMoved(name.center()));
    click(&mut ed, name.center());
    ed.harness().event(Event::Key {
        key: Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    });
    ed.harness().event(Event::Text("Boss kill".into()));
    ed.frames(2);
    ed.press(Key::Enter);
    ed.frames(3);
    assert_eq!(shorts_of(&ed)[0].name, "Boss kill");

    ed.click("Remove");
    assert!(shorts_of(&ed).is_empty());
    ed.ctrl(Key::Z);
    assert_eq!(shorts_of(&ed).len(), 1, "remove is undone");
    assert_eq!(shorts_of(&ed)[0].name, "Boss kill");
}

fn add_title(ed: &mut Editor, at: f64) {
    let p: std::sync::Arc<Project> = ed.project();
    let track = p
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Overlay)
        .expect("an overlay track")
        .id;
    ed.app()
        .shared()
        .expect("open")
        .execute(
            EditCommand::AddTitle {
                track,
                range: Range::new(secs(at), secs(at + 1.0)),
                text: "Boss".into(),
                style: TitleStyle {
                    preset: TitlePreset::Center,
                    size: 80,
                    place: None,
                },
            },
            Author::User,
            None,
            None,
        )
        .expect("title added");
    ed.frames(3);
}

#[test]
fn a_title_in_the_range_warns_and_hide_titles_is_stored_on_the_short() {
    let Some(mut ed) = with_short() else { return };
    assert!(
        !ed.has_label("Hide titles in this short"),
        "no titles, no option"
    );
    add_title(&mut ed, 2.0);
    assert!(ed.has_label("This range has titles. They are not reframed and may be cut off."));
    let before = steps(&ed);
    ed.click("Hide titles in this short");
    assert!(shorts_of(&ed)[0].hide_titles);
    assert_eq!(steps(&ed), before + 1);
    assert!(
        !ed.has_label("This range has titles. They are not reframed and may be cut off."),
        "the warning goes once they are hidden"
    );
    ed.ctrl(Key::Z);
    assert!(!shorts_of(&ed)[0].hide_titles);
}

#[test]
fn use_in_out_changes_the_range_and_obeys_the_limit() {
    let Some(mut ed) = with_short() else { return };
    set_marks(&mut ed, 0.5, 2.5);
    ed.click("Use In/Out");
    assert_eq!(
        shorts_of(&ed)[0].range,
        Range::new(secs(0.5), secs(2.5)),
        "{:?}",
        ed.app().toast_texts()
    );
    let ctx = ed.harness().ctx.clone();
    shorts::set_limit_secs(&ctx, 5);
    set_marks(&mut ed, 0.0, 6.0);
    ed.click("Use In/Out");
    assert_eq!(shorts_of(&ed)[0].range, Range::new(secs(0.5), secs(2.5)));
    assert!(
        ed.app()
            .shorts_ui()
            .error()
            .is_some_and(|e| e.contains("limit"))
    );
}

#[test]
fn render_makes_the_file_and_the_cover_and_open_folder_opens_it() {
    let Some(mut ed) = with_short() else { return };
    ed.click("Render");
    ed.settle("the render finishes", |a| {
        a.jobs_for_test().is_some_and(|q| {
            q.statuses()
                .iter()
                .any(|s| s.kind == JobKind::Short && s.state.is_finished())
        })
    });
    let jobs = ed.app().jobs_for_test().expect("queue").statuses();
    let job = jobs.iter().find(|s| s.kind == JobKind::Short).unwrap();
    assert_eq!(job.state, JobState::Done, "{:?}", job.state);
    let p = ed.project();
    let paths = vodsmith_core::io::ProjectPaths::new(ed.project_dir());
    let dir = crate::export::export_dir(&paths, &p.metadata);
    let out = vodsmith_media::shorts::short_outputs(&dir, &p, &p.shorts[0]);
    assert!(
        std::fs::metadata(&out.video).is_ok_and(|m| m.len() > 1000),
        "{}",
        out.video.display()
    );
    assert!(out.cover.exists(), "{}", out.cover.display());
    ed.frames(3);
    ed.click("Open folder");
    let launched = ed.app().launched_programs().to_vec();
    assert_eq!(launched.len(), 1);
    assert_eq!(launched[0].program, "xdg-open");
    assert_eq!(launched[0].path, vodsmith_media::shorts::shorts_dir(&dir));
}

// ------------------------------------------------- suggestions

/// A panel over a project with a game log attached and its events and a
/// transcript cached (fixture data, not a real log), so Suggest has signals.
fn with_signals() -> Option<Editor> {
    use vodsmith_media::cache::{Artifact, ArtifactKind};
    use vodsmith_media::gamelog::{GameEvent, GameEventKind, LogTime};
    use vodsmith_media::logevents::{
        CachedEvents, anchor_for_asset, events_params_hash, select_for_asset,
    };
    use vodsmith_media::transcript::{Segment, Transcript};
    let mut ed = editor()?;
    let asset = ed.project().assets[0].clone();
    let log = ed.project_dir().join("eqlog_Fixture_srv.txt");
    std::fs::write(&log, "x").unwrap();
    let shared = ed.app().shared().expect("open");
    shared
        .execute(
            EditCommand::AttachLog {
                path: log.clone(),
                parser_id: "eq".into(),
                character: None,
                offset: Ns::ZERO,
                applies_to: vec![asset.id],
            },
            Author::User,
            None,
            None,
        )
        .expect("log attached");
    let db = ed.app().db_for_test().expect("cache");
    let seg = |a: i64, b: i64, t: &str| Segment {
        start: a * 1_000_000_000,
        end: b * 1_000_000_000,
        text: format!(" {t}"),
        words: vec![],
    };
    let tr = Transcript {
        model: "tiny".into(),
        language: "en".into(),
        segments: vec![seg(2, 4, "we did it!!! haha")],
    };
    db.put_artifact(&Artifact::ready(
        &asset.cache_key,
        ArtifactKind::Transcript,
        "h",
        None,
        Some(tr.to_json().unwrap()),
    ))
    .unwrap();
    let anchor = anchor_for_asset(&asset).expect("an anchor");
    let ev = |at: i64, kind| GameEvent {
        kind,
        start: LogTime(anchor.local_secs + at),
        end: None,
        label: "fixture".into(),
        // A real line has its time, so two events never share a key.
        raw: format!("[t+{at}] fixture"),
    };
    let cached: CachedEvents = select_for_asset(
        vec![
            ev(2, GameEventKind::Death),
            ev(3, GameEventKind::Death),
            ev(3, GameEventKind::Loot),
        ],
        anchor,
        asset.duration,
    );
    let hash = events_params_hash("eq", &log, anchor).unwrap();
    db.put_artifact(&Artifact::ready(
        &asset.cache_key,
        ArtifactKind::Events,
        &hash,
        None,
        Some(serde_json::to_vec(&cached).unwrap()),
    ))
    .unwrap();
    open_panel(&mut ed);
    Some(ed)
}

fn open_suggestions(ed: &Editor) -> Vec<vodsmith_api::ShortSuggestion> {
    ed.app().shared().expect("open").short_suggestions()
}

fn suggest(ed: &mut Editor) {
    ed.click("Suggest highlights");
    ed.settle("suggestions arrive", |a| {
        !a.shared().expect("open").short_suggestions().is_empty()
    });
    ed.frames(3);
}

#[test]
fn suggest_lists_reasons_accept_is_one_undo_step_and_reject_drops_it() {
    let Some(mut ed) = with_signals() else { return };
    assert!(open_suggestions(&ed).is_empty());
    suggest(&mut ed);
    let found = open_suggestions(&ed);
    assert!(!found.is_empty());
    assert!(found[0].reason.contains("death"), "{}", found[0].reason);
    assert!(ed.has_label(&found[0].reason), "the reason is on screen");
    assert!(!ed.has_label("stale"));

    // Accept: a short of that range, one undo step by the user.
    let before = steps(&ed);
    ed.click("Accept");
    ed.frames(3);
    let s = shorts_of(&ed);
    assert_eq!(s.len(), 1, "{:?}", ed.app().toast_texts());
    assert_eq!(s[0].range, found[0].range);
    assert_eq!(s[0].created_by, Author::User);
    assert_eq!(steps(&ed), before + 1);
    assert!(open_suggestions(&ed).is_empty(), "it left the list");
    ed.ctrl(Key::Z);
    assert!(shorts_of(&ed).is_empty(), "accept is undone in one step");

    // Reject: gone from the list, nothing on the undo stack.
    suggest(&mut ed);
    let before = steps(&ed);
    ed.click("Reject");
    ed.frames(2);
    assert!(open_suggestions(&ed).is_empty());
    assert!(shorts_of(&ed).is_empty());
    assert_eq!(steps(&ed), before);
}

#[test]
fn suggest_uses_the_panels_length_limit() {
    let Some(mut ed) = with_signals() else { return };
    let ctx = ed.harness().ctx.clone();
    shorts::set_limit_secs(&ctx, 5);
    suggest(&mut ed);
    let found = open_suggestions(&ed);
    assert!(
        found.iter().all(|s| s.range.len() <= secs(5.0)),
        "{found:?}"
    );
}

#[test]
fn suggest_says_why_when_there_is_nothing() {
    let Some(mut ed) = editor() else { return };
    open_panel(&mut ed);
    ed.click("Suggest highlights");
    ed.settle("the run ends", |a| a.shorts_ui().suggest_note().is_some());
    ed.frames(2);
    assert!(open_suggestions(&ed).is_empty());
    let note = ed.app().shorts_ui().suggest_note().unwrap().to_string();
    assert!(note.starts_with("No highlights found"), "{note}");
}

fn highlight(a: f64, b: f64, reason: &str) -> vodsmith_media::highlights::Highlight {
    vodsmith_media::highlights::Highlight {
        range: Range::new(secs(a), secs(b)),
        score: 3.0,
        reason: reason.into(),
    }
}

#[test]
fn an_agents_suggestions_appear_and_accept_all_is_one_undo_step() {
    let Some(mut ed) = editor() else { return };
    open_panel(&mut ed);
    assert!(!ed.has_label("1 death from the agent"));
    // What `suggest_shorts` over the API does to the shared session.
    let shared = ed.app().shared().expect("open");
    let rev = shared.snapshot().revision;
    shared.replace_short_suggestions(
        vec![
            highlight(0.0, 2.0, "1 death from the agent"),
            highlight(3.0, 5.0, "2 fights from the agent"),
        ],
        rev,
    );
    ed.settle("the panel shows them", |_| true);
    ed.frames(3);
    assert!(ed.has_label("1 death from the agent"));
    assert!(ed.has_label("2 fights from the agent"));

    let before = steps(&ed);
    ed.click("Accept all");
    ed.frames(3);
    assert_eq!(shorts_of(&ed).len(), 2, "{:?}", ed.app().toast_texts());
    assert_eq!(steps(&ed), before + 1, "both in one step");
    assert!(open_suggestions(&ed).is_empty());
    ed.ctrl(Key::Z);
    assert!(shorts_of(&ed).is_empty());
}

#[test]
fn a_suggestion_goes_stale_when_the_timeline_changes_and_click_jumps() {
    let Some(mut ed) = editor() else { return };
    open_panel(&mut ed);
    let shared = ed.app().shared().expect("open");
    let rev = shared.snapshot().revision;
    shared.replace_short_suggestions(vec![highlight(2.0, 4.0, "a fixture moment")], rev);
    ed.frames(3);
    assert!(!ed.has_label("stale"));
    // The jump: its range is a button.
    let range = Range::new(secs(2.0), secs(4.0));
    ed.click(&format!(
        "{} to {} ({})",
        range.start.to_clock(),
        range.end.to_clock(),
        range.len().to_clock()
    ));
    assert_eq!(ed.app().timeline_for_test().playhead, secs(2.0));
    // Another writer changes the project.
    ed.app()
        .shared()
        .expect("open")
        .execute(
            EditCommand::AddShort {
                name: "Other".into(),
                range: Range::new(secs(0.0), secs(1.0)),
                captions: None,
                max_len: None,
            },
            Author::Agent,
            None,
            None,
        )
        .expect("short added");
    ed.frames(3);
    assert!(ed.has_label("stale"));
}

/// Two suggestions put straight into the shared session (no Suggest run).
fn with_two_suggestions() -> Option<Editor> {
    use vodsmith_media::highlights::Highlight;
    let mut ed = editor()?;
    let revision = ed.project().revision;
    ed.app().shared().expect("open").replace_short_suggestions(
        vec![
            Highlight {
                range: Range::new(secs(0.5), secs(1.5)),
                score: 2.0,
                reason: "a fight".into(),
            },
            Highlight {
                range: Range::new(secs(3.0), secs(4.0)),
                score: 1.0,
                reason: "laughter".into(),
            },
        ],
        revision,
    );
    open_panel(&mut ed);
    Some(ed)
}

/// Each suggestion shows the frame from its middle, and Play plays just its
/// range: the playhead stops at the end.
#[test]
fn suggestions_have_thumbnails_and_play_just_their_range() {
    let Some(mut ed) = with_two_suggestions() else {
        return;
    };
    let found = open_suggestions(&ed);
    ed.settle("both thumbnails are decoded", |a| {
        found.iter().all(|s| a.shorts_ui().thumb_ready(s))
    });
    assert!(ed.has_label("1") && ed.has_label("2"), "rows are numbered");

    ed.harness()
        .get_all_by_label("\u{25b6} Play")
        .next()
        .expect("a Play button")
        .click();
    ed.frames(2);
    assert_eq!(ed.app().play_until(), Some(secs(1.5)));
    assert_eq!(ed.app().shorts_ui().selected_suggestion(), Some("g1"));
    assert!(ed.app().playing(), "Play starts playback");
    assert_eq!(
        ed.app().timeline.playhead,
        secs(0.5),
        "from the range's start"
    );
    // The engine's Position events drive the stop (fed here directly: the
    // test harness does not run the clock).
    ed.app_mut().position_for_test(secs(1.0));
    assert_eq!(ed.app().play_until(), Some(secs(1.5)));
    assert!(ed.app().playing());
    ed.app_mut().position_for_test(secs(1.5));
    assert_eq!(ed.app().play_until(), None);
    assert!(!ed.app().playing(), "paused at the end of the range");

    // Pausing by hand ends a range play too.
    ed.harness()
        .get_all_by_label("\u{25b6} Play")
        .nth(1)
        .unwrap()
        .click();
    ed.frames(2);
    assert_eq!(ed.app().play_until(), Some(secs(4.0)));
    ed.press(Key::Space);
    assert_eq!(ed.app().play_until(), None);
}

/// The suggestions are numbered bands on the timeline ruler; clicking a
/// number selects that suggestion in the panel and jumps to its start.
#[test]
fn clicking_a_suggestion_number_on_the_ruler_selects_it() {
    use super::timeline_transitions::{origin, x_for};
    let Some(mut ed) = with_two_suggestions() else {
        return;
    };
    // The panel window can cover the timeline; close it for the click, and
    // fit the timeline so both bands are on screen.
    ed.app_mut().shorts_ui_mut().toggle();
    ed.ctrl(Key::Num0);
    ed.frames(3);
    let o = origin(&mut ed);
    // The chip sits under the tick labels at the band's start.
    let chip = Pos2::new(o.x + x_for(&ed, secs(3.0)) + 9.0, o.y + 20.0);
    click(&mut ed, chip);
    ed.frames(2);
    assert!(ed.app().shorts_ui().is_open(), "the panel opens");
    assert_eq!(ed.app().shorts_ui().selected_suggestion(), Some("g2"));
    assert_eq!(ed.app().timeline.playhead, secs(3.0));
}
