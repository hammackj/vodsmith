//! The episode in the editor: breadcrumb, Episode panel, switching
//! and Ctrl+W. Every test uses a temp library with a programmatic logo.

use std::path::PathBuf;

use egui::{Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use vodsmith_core::series::Series;
use vodsmith_media::logos::{self, LogoKind};
use vodsmith_media::series::SeriesList;

use super::Editor;
use crate::ui::gallery::View;

use egui::accesskit::Role::TextInput as TEXT;

/// The pattern-made title repeats the series name, so the bar leaves it out.
const CRUMB_1: &str = "Spirit of Brightvale › #1";

/// A library with one series, `brightvale`, and a logo.
fn library() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("library");
    let mut list = SeriesList::load_from(&root).unwrap();
    list.add(Series {
        id: "brightvale".into(),
        name: "Spirit of Brightvale".into(),
        game: Some("eq".into()),
        title_pattern: Some("{series} #{ep} {subtitle}".into()),
        ..Default::default()
    })
    .unwrap();
    let logo = t.path().join("series.png");
    image::RgbImage::from_pixel(120, 60, image::Rgb([200, 40, 40]))
        .save(&logo)
        .unwrap();
    logos::attach(&mut list, "brightvale", LogoKind::Series, &logo).unwrap();
    (t, root)
}

/// The start screen on the series page of a library with no episodes.
fn on_series_page() -> (Editor, tempfile::TempDir, PathBuf) {
    let (t, root) = library();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root.clone());
    ed.settle("the library is scanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some()
    });
    ed.click("Spirit of Brightvale, no episodes yet");
    (ed, t, root)
}

/// Creates the next episode from the series page and waits for the editor.
fn new_episode(ed: &mut Editor, n: u32) {
    ed.click(&format!("New episode #{n}"));
    ed.settle("the episode opens", |a| a.project().is_some());
    assert_eq!(ed.project().metadata.episode, Some(n));
}

fn back_to_series_page(ed: &mut Editor) {
    ed.ctrl(Key::W);
    ed.settle("the series page", |a| {
        a.project().is_none() && !a.gallery().scanning()
    });
    ed.frames(2);
}

/// Replaces the text of the idx-th text field with `text`, then
/// leaves the field with Enter.
fn replace_field(ed: &mut Editor, idx: usize, text: &str) {
    ed.harness().get_all_by_role(TEXT).nth(idx).unwrap().focus();
    ed.frames(1);
    ed.press_mod(Modifiers::COMMAND, Key::A);
    ed.harness()
        .get_all_by_role(TEXT)
        .nth(idx)
        .unwrap()
        .type_text(text);
    ed.frames(1);
    ed.press(Key::Enter);
}

#[test]
fn breadcrumb_shows_the_series_and_episode_and_opens_the_panel() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.wait_for_label(CRUMB_1);
    assert!(ed.has_label("Library"));
    assert!(!ed.app().episode_panel_open());
    ed.click(CRUMB_1);
    assert!(ed.app().episode_panel_open());
    assert!(ed.has_label("Follows the series pattern"));
    assert!(
        ed.has_label("Spirit of Brightvale · EverQuest"),
        "series line shows the game name"
    );
}

/// A series with more than one logo: the Episode panel picks this
/// episode's, as one undo step.
#[test]
fn the_episode_picks_one_of_the_series_logos() {
    let (t, root) = library();
    let mut list = SeriesList::load_from(&root).unwrap();
    let second = t.path().join("second.png");
    image::RgbImage::from_pixel(80, 80, image::Rgb([40, 40, 200]))
        .save(&second)
        .unwrap();
    logos::add_alt(&mut list, "brightvale", &second).unwrap();
    let mut ed = Editor::on_start_screen();
    ed.app_mut().use_library_for_test(root);
    ed.settle("the library is scanned", |a| {
        !a.gallery().scanning() && a.gallery().scan().is_some()
    });
    ed.click("Spirit of Brightvale, no episodes yet");
    new_episode(&mut ed, 1);
    ed.wait_for_label(CRUMB_1);
    ed.click(CRUMB_1);
    ed.wait_for_label("Logo 2");
    ed.click("Logo 2");
    ed.frames(2);
    assert_eq!(ed.project().metadata.series_logo, Some(2));
    ed.ctrl(Key::Z);
    ed.frames(2);
    assert_eq!(ed.project().metadata.series_logo, None);
}

#[test]
fn editing_the_title_updates_the_bar_and_undoes() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    let before = ed.undo_log().len();
    replace_field(&mut ed, 0, "The Long Night");
    assert_eq!(ed.project().metadata.title, "The Long Night");
    assert!(ed.has_label("Spirit of Brightvale › #1 The Long Night"));
    let log = ed.undo_log();
    assert_eq!(log.len(), before + 1);
    assert_eq!(log.last().unwrap().0, vodsmith_core::model::Author::User);
    assert!(ed.has_label("Edited by hand \u{b7}"));

    ed.ctrl(Key::Z);
    assert_eq!(ed.project().metadata.title, "Spirit of Brightvale #1");
    assert!(ed.has_label(CRUMB_1));
    // The field shows the restored title again.
    assert!(
        ed.harness()
            .get_all_by_value("Spirit of Brightvale #1")
            .next()
            .is_some()
    );
    assert!(ed.has_label("Follows the series pattern"));
}

#[test]
fn use_pattern_restores_the_generated_title_and_undoes() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    replace_field(&mut ed, 0, "Custom");
    assert_eq!(ed.project().metadata.title, "Custom");
    ed.click("Use pattern");
    assert_eq!(ed.project().metadata.title, "Spirit of Brightvale #1");
    assert!(!ed.has_label("Use pattern"));
    ed.ctrl(Key::Z);
    assert_eq!(ed.project().metadata.title, "Custom");
}

#[test]
fn subtitle_and_number_edits_set_the_episode_and_the_title_follows() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    // Subtitle is the field after the number; it is empty, so find it by
    // role order: title, number, subtitle (and the tags).
    let fields: Vec<_> = ed
        .harness()
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .map(|n| n.rect().min)
        .collect();
    assert!(fields.len() >= 4, "{fields:?}");
    let sub = ed
        .harness()
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .nth(2)
        .unwrap();
    sub.focus();
    sub.type_text("Part A");
    ed.frames(1);
    ed.press(Key::Enter);
    let m = ed.project().metadata.clone();
    assert_eq!(m.subtitle.as_deref(), Some("Part A"));
    assert_eq!(m.title, "Spirit of Brightvale #1 Part A");

    replace_field(&mut ed, 1, "7");
    let m = ed.project().metadata.clone();
    assert_eq!(m.episode, Some(7));
    assert_eq!(m.title, "Spirit of Brightvale #7 Part A");
    ed.ctrl(Key::Z);
    assert_eq!(ed.project().metadata.episode, Some(1));
}

#[test]
fn renumbering_an_episode_shows_in_the_library_without_restarting() {
    let (mut ed, _t, root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    replace_field(&mut ed, 1, "35");
    assert_eq!(ed.project().metadata.episode, Some(35));
    ed.app_mut().gallery_mut().show_library();
    back_to_series_page(&mut ed);
    ed.wait_for_label("Spirit of Brightvale, episode 35, edited just now, media online");
    ed.wait_for_label("New episode #36");
    // The folder keeps its name.
    assert!(root.join("brightvale/episodes/ep001").is_dir());
    let scan = ed.app().gallery().scan().unwrap().clone();
    assert_eq!(scan.series[0].latest_episode(), Some(35));
}

#[test]
fn ctrl_w_returns_to_the_series_page() {
    let (mut ed, _t, _root) = on_series_page();
    // Away from the series page first, so the test proves it comes back.
    ed.press(Key::Escape);
    assert_eq!(ed.app().gallery().view(), &View::Library);
    ed.click("Spirit of Brightvale, no episodes yet");
    new_episode(&mut ed, 1);
    ed.app_mut().gallery_mut().show_library();
    back_to_series_page(&mut ed);
    assert_eq!(
        ed.app().gallery().view(),
        &View::Series("brightvale".into())
    );
    assert!(ed.has_label("← Library"));
    // The episode is on its page, with the title it was given.
    ed.wait_for_label("Spirit of Brightvale, episode 1, edited just now, media online");
}

#[test]
fn library_button_and_close_episode_menu_go_to_the_series_page() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    // The top bar's button is the only "Library" (the left tab is "Assets").
    ed.wait_for_label("Library");
    assert_eq!(ed.harness().get_all_by_label("Library").count(), 1);
    ed.harness().get_by_label("Library").click();
    ed.frames(2);
    ed.settle("closed", |a| a.project().is_none());
    ed.frames(2);
    assert_eq!(
        ed.app().gallery().view(),
        &View::Series("brightvale".into())
    );

    new_episode(&mut ed, 2);
    ed.click("File");
    ed.frames(2);
    ed.harness().get_by_label_contains("Close episode").click();
    ed.frames(2);
    ed.settle("closed", |a| a.project().is_none());
    ed.frames(2);
    assert_eq!(
        ed.app().gallery().view(),
        &View::Series("brightvale".into())
    );
}

#[test]
fn switching_episode_opens_the_other_one_without_the_library() {
    let (mut ed, _t, root) = on_series_page();
    new_episode(&mut ed, 1);
    back_to_series_page(&mut ed);
    new_episode(&mut ed, 2);
    let ep1 = root
        .join("brightvale/episodes/ep001")
        .canonicalize()
        .unwrap();
    ed.click("File");
    ed.click("Switch episode");
    ed.wait_for_label("#1 Spirit of Brightvale #1");
    ed.click("#1 Spirit of Brightvale #1");
    ed.settle("episode 1 opens", |a| {
        a.project_dir()
            .is_some_and(|d| d.canonicalize().unwrap() == ep1)
    });
    assert_eq!(ed.project().metadata.episode, Some(1));
    ed.wait_for_label(CRUMB_1);
}

#[test]
fn a_loose_project_shows_its_name_and_can_be_added_to_a_series() {
    let (_t, root) = library();
    let mut ed = Editor::new();
    ed.app_mut().use_library_for_test(root);
    // No series: the bar shows the project alone, and cannot switch.
    ed.wait_for_label("project");
    ed.click("project");
    ed.wait_for_label("ADD TO SERIES…");
    ed.click("Spirit of Brightvale");
    ed.click("Add to series");
    let m = ed.project().metadata.clone();
    assert_eq!(m.series.as_deref(), Some("brightvale"));
    assert_eq!(m.episode, Some(1));
    assert_eq!(m.title, "Spirit of Brightvale #1");
    ed.wait_for_label(CRUMB_1);
    ed.ctrl(Key::Z);
    assert_eq!(ed.project().metadata.series, None);
}

#[test]
fn ctrl_w_on_a_loose_project_shows_the_library() {
    let mut ed = Editor::new();
    ed.ctrl(Key::W);
    ed.settle("closed", |a| a.project().is_none());
    ed.frames(2);
    assert_eq!(ed.app().gallery().view(), &View::Library);
}

#[test]
fn breadcrumb_shows_the_subtitle_and_omits_the_pattern_title() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.wait_for_label(CRUMB_1);
    assert!(!ed.has_label("Spirit of Brightvale › #1 Spirit of Brightvale #1"));
    ed.click(CRUMB_1);
    let sub = ed.harness().get_all_by_role(TEXT).nth(2).unwrap();
    sub.focus();
    sub.type_text("Part A");
    ed.frames(1);
    ed.press(Key::Enter);
    assert_eq!(
        ed.project().metadata.title,
        "Spirit of Brightvale #1 Part A"
    );
    ed.wait_for_label("Spirit of Brightvale › #1 Part A");
}

#[test]
fn breadcrumb_truncates_a_long_hand_edited_title_with_an_ellipsis() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    let long = "A very long hand written title ".repeat(4);
    replace_field(&mut ed, 0, &long);
    assert_eq!(ed.project().metadata.title, long.trim());
    let full = format!("Spirit of Brightvale › #1 {}", long.trim());
    ed.frames(3);
    assert!(!ed.has_label(&full), "the bar shortens it");
    let shown = ed
        .harness()
        .get_all_by_label_contains("Spirit of Brightvale › #1 A very long")
        .map(|n| n.accesskit_node().label().unwrap_or_default().to_string())
        .find(|l| l.ends_with('…'))
        .expect("a truncated breadcrumb");
    assert!(full.starts_with(shown.trim_end_matches('…')));
}

#[test]
fn the_left_panel_tab_is_assets_not_library() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    assert!(ed.has_label("Assets"));
    assert!(ed.has_label("Media"));
    assert_eq!(ed.harness().get_all_by_label("Library").count(), 1);
    ed.click("Assets");
    // The tab shows the series' assets.
    assert!(ed.has_label("Add system font…"));
    assert!(!ed.has_label("Coming later"));
}

#[test]
fn reopening_the_same_episode_right_after_closing_it_works() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    let dir = ed.project_dir();
    // Ctrl+W, then straight back in: the lock must already be free.
    ed.ctrl(Key::W);
    ed.app_mut().open_other_for_test(dir.clone());
    assert_eq!(ed.app().project_dir().as_deref(), Some(dir.as_path()));
    // Again, with no frame in between.
    for _ in 0..5 {
        ed.app_mut().open_other_for_test(dir.clone());
        assert_eq!(ed.app().project_dir().as_deref(), Some(dir.as_path()));
    }
}

#[test]
fn switching_episode_a_to_b_to_a_works() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    let a = ed.project_dir();
    back_to_series_page(&mut ed);
    new_episode(&mut ed, 2);
    let b = ed.project_dir();
    ed.app_mut().open_other_for_test(a.clone());
    assert_eq!(ed.app().project_dir().as_deref(), Some(a.as_path()));
    ed.app_mut().open_other_for_test(b.clone());
    assert_eq!(ed.app().project_dir().as_deref(), Some(b.as_path()));
    ed.app_mut().open_other_for_test(a.clone());
    assert_eq!(ed.app().project_dir().as_deref(), Some(a.as_path()));
}

#[test]
fn a_too_long_title_shows_the_error_counter_and_keeps_the_text() {
    use vodsmith_core::edit::MAX_TITLE;
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    let before = ed.project().metadata.title.clone();
    let log = ed.undo_log().len();
    let long = "x".repeat(370);
    replace_field(&mut ed, 0, &long);
    ed.frames(2);
    // Refused: nothing changed, but the typed text is still in the field.
    assert_eq!(ed.project().metadata.title, before);
    assert_eq!(ed.undo_log().len(), log);
    assert!(
        ed.harness()
            .get_all_by_value(long.as_str())
            .next()
            .is_some()
    );
    ed.wait_for_label(&format!(
        "the title is too long (370 characters, the limit is {MAX_TITLE})"
    ));
    ed.wait_for_label("370/100");
    assert!(ed.app().toast_texts().is_empty(), "inline, not a toast");

    // Typing again clears the message; a valid title goes through.
    replace_field(&mut ed, 0, "Short");
    ed.frames(2);
    assert_eq!(ed.project().metadata.title, "Short");
    assert!(!ed.has_label(&format!(
        "the title is too long (370 characters, the limit is {MAX_TITLE})"
    )));
    ed.wait_for_label("5/100");
}

#[test]
fn the_title_counter_is_live_while_typing() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    let n = "Spirit of Brightvale #1".chars().count();
    ed.wait_for_label(&format!("{n}/100"));
    let f = ed.harness().get_all_by_role(TEXT).next().unwrap();
    f.focus();
    ed.frames(1);
    ed.harness()
        .get_all_by_role(TEXT)
        .next()
        .unwrap()
        .type_text("abc");
    ed.frames(2);
    ed.wait_for_label(&format!("{}/100", n + 3));
}

#[test]
fn a_too_long_subtitle_and_a_bad_number_show_errors_inline() {
    use vodsmith_core::edit::MAX_SUBTITLE;
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    let long = "s".repeat(MAX_SUBTITLE + 1);
    replace_field(&mut ed, 2, &long);
    ed.frames(2);
    assert_eq!(ed.project().metadata.subtitle, None);
    assert!(
        ed.harness()
            .get_all_by_value(long.as_str())
            .next()
            .is_some()
    );
    ed.wait_for_label(&format!(
        "the subtitle is too long ({} characters, the limit is {MAX_SUBTITLE})",
        MAX_SUBTITLE + 1
    ));

    replace_field(&mut ed, 1, "abc");
    ed.frames(2);
    assert_eq!(ed.project().metadata.episode, Some(1));
    assert!(ed.harness().get_all_by_value("abc").next().is_some());
    ed.wait_for_label("the episode number must be a whole number");
}

#[test]
fn too_many_tags_show_an_error_inline() {
    use vodsmith_core::edit::MAX_TAGS;
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    let tags: Vec<String> = (0..=MAX_TAGS).map(|i| format!("t{i}")).collect();
    let text = tags.join(", ");
    let last = ed.harness().get_all_by_role(TEXT).count() - 1;
    replace_field(&mut ed, last, &text);
    ed.frames(2);
    assert!(ed.project().metadata.tags.is_empty());
    ed.wait_for_label(&format!(
        "too many tags ({}, the limit is {MAX_TAGS})",
        MAX_TAGS + 1
    ));
}

#[test]
fn a_title_past_youtubes_limit_warns_in_amber_text_but_saves() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    assert!(!ed.has_label("Longer than YouTube allows (100)"));
    let t100 = "y".repeat(100);
    replace_field(&mut ed, 0, &t100);
    ed.frames(2);
    assert_eq!(ed.project().metadata.title, t100);
    assert!(!ed.has_label("Longer than YouTube allows (100)"));
    let t101 = "y".repeat(101);
    replace_field(&mut ed, 0, &t101);
    ed.frames(2);
    assert_eq!(ed.project().metadata.title, t101, "saved");
    ed.wait_for_label("Longer than YouTube allows (100)");
    ed.wait_for_label("101/100");
}

#[test]
fn a_title_past_the_storage_limit_is_the_red_error_not_the_hint() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    let before = ed.project().metadata.title.clone();
    replace_field(&mut ed, 0, &"z".repeat(201));
    ed.frames(2);
    assert_eq!(ed.project().metadata.title, before, "not saved");
    ed.wait_for_label("the title is too long (201 characters, the limit is 200)");
    assert!(!ed.has_label("Longer than YouTube allows (100)"));
}

#[test]
fn use_pattern_with_the_owners_ep_title_pattern_follows_again_and_undoes() {
    let (mut ed, _t, root) = on_series_page();
    SeriesList::load_from(&root)
        .unwrap()
        .edit("brightvale", |s| {
            s.title_pattern = Some("{ep_title} - {series} - {ep}".into());
        })
        .unwrap();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    // No subtitle yet: no dangling separator.
    assert_eq!(ed.project().metadata.title, "Spirit of Brightvale - 1");
    // Fields: title, number, subtitle.
    replace_field(&mut ed, 2, "Dead End");
    assert_eq!(
        ed.project().metadata.title,
        "Dead End - Spirit of Brightvale - 1"
    );
    replace_field(&mut ed, 0, "Custom");
    assert_eq!(ed.project().metadata.title, "Custom");
    assert!(ed.has_label("Edited by hand \u{b7}"));
    ed.click("Use pattern");
    assert_eq!(
        ed.project().metadata.title,
        "Dead End - Spirit of Brightvale - 1"
    );
    assert!(ed.has_label("Follows the series pattern"));
    // Following again: a later subtitle change updates the title.
    replace_field(&mut ed, 2, "Other");
    assert_eq!(
        ed.project().metadata.title,
        "Other - Spirit of Brightvale - 1"
    );
    ed.ctrl(Key::Z);
    ed.ctrl(Key::Z);
    assert_eq!(ed.project().metadata.title, "Custom");
}

#[test]
fn the_release_date_is_picked_from_a_calendar_and_cleared() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    let today = crate::ui::date_picker::today().iso();
    ed.click("Pick\u{2026}");
    ed.click(&today);
    assert_eq!(
        ed.project().metadata.release_date.as_deref(),
        Some(today.as_str())
    );
    // The menu closed; open it again and clear the date.
    ed.click("Pick\u{2026}");
    ed.click("Clear");
    assert_eq!(ed.project().metadata.release_date, None);
}

/// The agent's title ideas show in the Episode panel; one click
/// makes one the episode title; the summary goes on top of the description.
#[test]
fn an_agent_title_idea_is_used_and_the_summary_added_to_the_description() {
    use vodsmith_core::edit::EditCommand;
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    let shared = ed.app().shared().unwrap();
    shared
        .execute_as_agent(
            EditCommand::Batch {
                commands: vec![
                    EditCommand::SetTitleOptions {
                        options: vec!["Ogre Hunt".into(), "The Long Night".into()],
                    },
                    EditCommand::SetSummary {
                        text: Some("We hunt the ogre.".into()),
                    },
                ],
            },
            None,
        )
        .expect("agent edit");
    ed.frames(3);
    ed.click(CRUMB_1);
    ed.wait_for_label("Episode title ideas from the agent");
    ed.click("The Long Night");
    assert_eq!(
        ed.project().metadata.subtitle.as_deref(),
        Some("The Long Night")
    );
    assert_eq!(
        ed.project().metadata.title,
        "Spirit of Brightvale #1 The Long Night"
    );
    ed.click("Add to description");
    assert_eq!(ed.project().metadata.description, "We hunt the ogre.");
    assert!(!ed.has_label("Add to description"), "only once");
}

/// The written guide link is typed in the Episode panel, checked, and goes
/// in the description as a "Written guide:" line.
#[test]
fn the_written_guide_link_is_typed_checked_and_cleared() {
    let (mut ed, _t, _root) = on_series_page();
    new_episode(&mut ed, 1);
    ed.click(CRUMB_1);
    assert!(ed.has_label("Written guide link"));
    let type_link = |ed: &mut Editor, text: &str| {
        let ctx = ed.harness().ctx.clone();
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique("episode-guide-url")));
        ed.frames(1);
        ed.press_mod(Modifiers::COMMAND, Key::A);
        ed.harness().event(egui::Event::Text(text.into()));
        ed.frames(1);
        ctx.memory_mut(|m| m.surrender_focus(egui::Id::unique("episode-guide-url")));
        ed.frames(2);
    };
    let url = "https://example.com/guides/ep-1";
    type_link(&mut ed, url);
    assert_eq!(ed.project().metadata.guide_url.as_deref(), Some(url));
    assert!(ed.has_label_containing(&format!("Written guide: {url}")));
    // Not a web address: refused under the field, the link stays.
    type_link(&mut ed, "example.com");
    assert_eq!(ed.project().metadata.guide_url.as_deref(), Some(url));
    assert!(ed.has_label_containing("use a full https:// address"));
    ed.ctrl(Key::Z);
    assert_eq!(ed.project().metadata.guide_url, None, "one undo step");
}
