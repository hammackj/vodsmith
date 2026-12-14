//! The YouTube board's rules, without any network: which card is
//! a video's, where a card may move, and the part of a card description
//! VODsmith owns.

pub use crate::hooks::Stage;

use super::settings::Names;

fn rank(stage: Stage) -> usize {
    stage as usize
}

/// Where in the workflow a column is: `Some(i)` for the `i`th stage
/// column, `None` before them (any other column), or past them for the
/// owner's columns.
fn rank_of(names: &Names, column: &str) -> Option<usize> {
    names
        .stages()
        .iter()
        .position(|s| s.eq_ignore_ascii_case(column.trim()))
}

fn is_owners(names: &Names, column: &str) -> bool {
    names
        .owner_columns
        .iter()
        .any(|c| c.eq_ignore_ascii_case(column.trim()))
}

/// Whether a card in `column` moves on `stage`: only forward, and never out
/// of the owner's columns.
pub fn should_move(names: &Names, column: &str, stage: Stage) -> bool {
    if is_owners(names, column) {
        return false;
    }
    rank_of(names, column).is_none_or(|r| r < rank(stage))
}

/// What an upload does to a card in `column`: `None` leaves it (one of the
/// owner's columns), else whether it also moves to the processing column
/// before it is labelled [`Names::waiting_label`].
pub fn after_upload(names: &Names, column: &str) -> Option<bool> {
    if is_owners(names, column) {
        return None;
    }
    Some(should_move(names, column, Stage::Processing))
}

/// A card as matching needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardTitle {
    pub id: String,
    /// `YT-1185`.
    pub reference: String,
    pub title: String,
}

/// How a video found its card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Match {
    One(CardTitle),
    None,
    /// More than one fits: the owner picks.
    Many(Vec<CardTitle>),
}

fn norm(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// A series name to compare: letters and digits only, lowercase, so "Cat
/// With A Great Axe" on a card is "Dog With A Bigstick".
fn series_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// `title` as `<subtitle> - <series> - <ep>`, split from the right (a
/// subtitle may hold " - " itself).
fn parts(title: &str) -> Option<(&str, &str, &str)> {
    let (rest, ep) = title.rsplit_once(" - ")?;
    let (sub, series) = rest.rsplit_once(" - ")?;
    Some((sub.trim(), series.trim(), ep.trim()))
}

/// The card of an episode (any of the `series` names: its name and id, and
/// `episode` number) or, without a series, of a standalone video titled
/// `title`, among `cards`, leaving out the ones another project links
/// (`taken`). An episode's card is titled `<anything> - <series> - <ep>` or
/// `<series> - <ep>` (`MLA - 38`); a placeholder subtitle or the episode's
/// own subtitle both count, and the series may be spelled with other
/// spaces, case or punctuation. An episode with no such card takes a card
/// with its exact title (`How I Solo My 70 Wizard - Game Guide`).
pub fn find_card(
    cards: &[CardTitle],
    taken: &[String],
    series: &[&str],
    episode: Option<u32>,
    title: &str,
) -> Match {
    let free: Vec<&CardTitle> = cards
        .iter()
        .filter(|c| !taken.contains(&c.reference))
        .collect();
    let keys: Vec<String> = series
        .iter()
        .map(|s| series_key(s))
        .filter(|k| !k.is_empty())
        .collect();
    let mut found: Vec<CardTitle> = match episode {
        Some(ep) if !keys.is_empty() => free
            .iter()
            .filter(|c| {
                episode_parts(&c.title).is_some_and(|(s, e)| {
                    keys.contains(&series_key(s))
                        && e.trim_start_matches('#').parse::<u32>() == Ok(ep)
                })
            })
            .map(|c| (*c).clone())
            .collect(),
        _ => Vec::new(),
    };
    if found.is_empty() && !title.trim().is_empty() {
        found = free
            .iter()
            .filter(|c| norm(&c.title) == norm(title))
            .map(|c| (*c).clone())
            .collect();
    }
    match found.len() {
        0 => Match::None,
        1 => Match::One(found.into_iter().next().expect("one")),
        _ => Match::Many(found),
    }
}

/// The series and episode of a card titled `<sub> - <series> - <ep>` or
/// `<series> - <ep>`.
fn episode_parts(title: &str) -> Option<(&str, &str)> {
    if let Some((_, s, e)) = parts(title) {
        return Some((s, e));
    }
    let (s, e) = title.rsplit_once(" - ")?;
    Some((s.trim(), e.trim()))
}

/// The ways a card may write a start time of `secs` seconds: `0:30:29`,
/// `30:29` (and `04:25` for one under ten minutes).
pub fn clock_forms(secs: u64) -> Vec<String> {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let mins = secs / 60;
    let mut out = vec![format!("{h}:{m:02}:{s:02}"), format!("{mins}:{s:02}")];
    if mins < 10 {
        out.push(format!("{mins:02}:{s:02}"));
    }
    out
}

/// Whether `text` gives a range starting at one of `forms`
/// (`30:29–30:50`): the time, not inside a longer one, then a dash.
pub fn starts_range_at(text: &str, forms: &[String]) -> bool {
    forms.iter().any(|f| {
        text.match_indices(f.as_str()).any(|(i, _)| {
            let before = text[..i].chars().next_back();
            let after = text[i + f.len()..].trim_start_matches(' ').chars().next();
            before.is_none_or(|c| !c.is_ascii_digit() && c != ':')
                && matches!(after, Some('-' | '\u{2013}' | '\u{2014}'))
        })
    })
}

/// The card of a short among the cards that depend on its episode's card
/// (`cards`: title and description): the one whose description gives the
/// short's range (`start_forms`, see [`clock_forms`]), else the one titled
/// like the short's video. Cards another project links (`taken`) are left
/// out.
pub fn find_short_card(
    cards: &[(CardTitle, String)],
    taken: &[String],
    start_forms: &[String],
    title: &str,
) -> Match {
    let free: Vec<&(CardTitle, String)> = cards
        .iter()
        .filter(|(c, _)| !taken.contains(&c.reference))
        .collect();
    let mut found: Vec<CardTitle> = free
        .iter()
        .filter(|(_, d)| starts_range_at(d, start_forms))
        .map(|(c, _)| c.clone())
        .collect();
    if found.is_empty() && !title.trim().is_empty() {
        found = free
            .iter()
            .filter(|(c, _)| norm(&c.title) == norm(title))
            .map(|(c, _)| c.clone())
            .collect();
    }
    match found.len() {
        0 => Match::None,
        1 => Match::One(found.into_iter().next().expect("one")),
        _ => Match::Many(found),
    }
}

/// Whether a video title is still the one a short's video starts with
/// (`Highlight 0-30-29.000`), or empty.
pub fn is_placeholder_title(title: &str) -> bool {
    let t = title.trim();
    t.is_empty() || t.starts_with("Highlight ")
}

/// The subtitle on a card's title, unless it is a placeholder.
pub fn card_subtitle(names: &Names, card_title: &str) -> Option<String> {
    let (sub, _, _) = parts(card_title)?;
    (!has_placeholder(names, card_title) && !sub.is_empty()).then(|| sub.to_string())
}

/// Whether a card's subtitle is a placeholder ("XXX - Series - 8").
pub fn has_placeholder(names: &Names, card_title: &str) -> bool {
    parts(card_title).is_some_and(|(sub, _, _)| {
        sub.is_empty()
            || names
                .placeholders
                .iter()
                .any(|p| p.eq_ignore_ascii_case(sub))
    })
}

/// The title a card gets: the video's own, or for an episode without a
/// subtitle yet, the card's title kept (its placeholder stays until there is
/// a subtitle).
pub fn card_title(
    video_title: &str,
    subtitle: Option<&str>,
    series: bool,
    current: &str,
) -> String {
    let named = subtitle.is_some_and(|s| !s.trim().is_empty());
    if series && !named && !current.trim().is_empty() {
        return current.to_string();
    }
    video_title.trim().to_string()
}

const BEGIN: &str = "<!-- vodsmith -->";
const END: &str = "<!-- /vodsmith -->";
/// The markers cards were given before the rename (the app was called
/// Cutline): such a section is replaced by the new one, never doubled.
const LEGACY_MARKERS: (&str, &str) = ("<!-- cutline -->", "<!-- /cutline -->");

/// The first section in `text` under either marker pair: its start and the
/// end of its closing marker.
fn find_section(text: &str) -> Option<(usize, usize)> {
    [(BEGIN, END), LEGACY_MARKERS]
        .into_iter()
        .filter_map(|(begin, end)| {
            let a = text.find(begin)?;
            let b = text[a..].find(end)? + a;
            Some((a, b + end.len()))
        })
        .min()
}

/// The card description with VODsmith's section (`section`, empty to drop it)
/// in place: the text between the markers (new or legacy ones) is replaced,
/// the owner's text around it is kept; without markers the section is added
/// at the end.
pub fn with_section(description: &str, section: &str) -> String {
    let block = if section.trim().is_empty() {
        String::new()
    } else {
        format!("{BEGIN}\n{}\n{END}", section.trim())
    };
    // Take out every section (a card edited by both an older and a newer
    // build could have two), remembering where the first one was.
    let mut text = description.to_string();
    let mut at = None;
    while let Some((a, b)) = find_section(&text) {
        let before = text[..a].trim_end();
        let after = text[b..].trim_start();
        at.get_or_insert(before.len());
        text = if after.is_empty() {
            before.to_string()
        } else {
            format!("{before}\n\n{after}")
        };
    }
    if let Some(at) = at {
        let before = text[..at].trim_end();
        let after = text[at..].trim_start();
        let mut out = before.to_string();
        if !block.is_empty() {
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&block);
        }
        if !after.is_empty() {
            out.push_str("\n\n");
            out.push_str(after);
        }
        return out;
    }
    if block.is_empty() {
        return description.to_string();
    }
    let own = description.trim_end();
    if own.is_empty() {
        block
    } else {
        format!("{own}\n\n{block}")
    }
}

/// VODsmith's section: the video on YouTube (`youtube`: its line), the
/// summary and the YouTube description.
pub fn section(summary: Option<&str>, description: &str, youtube: Option<&str>) -> String {
    let mut out = Vec::new();
    if let Some(y) = youtube.map(str::trim).filter(|s| !s.is_empty()) {
        out.push(format!("**YouTube** {y}"));
    }
    if let Some(s) = summary.map(str::trim).filter(|s| !s.is_empty()) {
        out.push(format!("**Summary**\n{s}"));
    }
    if !description.trim().is_empty() {
        out.push(format!("**YouTube description**\n{}", description.trim()));
    }
    out.join("\n\n")
}

/// A card's due date for a release date (`YYYY-MM-DD` or `YYYY-MM-DD
/// HH:MM`): the day, or `YYYY-MM-DDTHH:MM`.
pub fn due_date(release: &str) -> String {
    release.trim().replacen(' ', "T", 1)
}

/// The release date from a card's due date (`2026-10-29`, or an ISO time):
/// the day, plus the time when it is not midnight.
pub fn release_from_due(due: &str) -> Option<String> {
    let due = due.trim();
    let day = due.get(..10)?;
    let date = vodsmith_core::edit::check_release_date(day).ok()?;
    match due.get(11..16) {
        Some(t) if t != "00:00" => {
            vodsmith_core::edit::check_release_date(&format!("{day} {t}")).ok()
        }
        _ => Some(date),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n() -> Names {
        Names::default()
    }

    fn card(r: &str, t: &str) -> CardTitle {
        CardTitle {
            id: r.to_lowercase(),
            reference: r.into(),
            title: t.into(),
        }
    }

    #[test]
    fn an_uploaded_card_goes_to_processing_waiting_for_scheduling() {
        let n = n();
        assert_eq!(after_upload(&n, "Editing"), Some(true));
        assert_eq!(after_upload(&n, "Ready To Edit"), Some(true));
        assert_eq!(after_upload(&n, "Some Game"), Some(true));
        assert_eq!(after_upload(&n, "processing"), Some(false));
        assert_eq!(after_upload(&n, "Scheduled"), None, "the owner's column");
        assert!(!n.before_upload_labels().contains(&n.waiting_label.as_str()));
    }

    #[test]
    fn episodes_find_their_card_by_series_and_number() {
        let cards = vec![
            card("YT-1184", "XXX - Testchar's Journey - 7"),
            card("YT-1185", "XXX - Testchar's Journey - 8"),
            card("YT-1204", "Rocks - Made Up Quest - 2"),
            card("YT-1", "The Start - Testchar's Journey - 1"),
        ];
        let m = find_card(&cards, &[], &["Testchar's Journey"], Some(8), "");
        assert_eq!(m, Match::One(cards[1].clone()));
        let m = find_card(&cards, &[], &["made up  quest"], Some(2), "");
        assert_eq!(m, Match::One(cards[2].clone()));
        // The card spells the series its own way (YT-1221).
        let axe = vec![card("YT-1221", "??? - Dog With A Big Stick - 6")];
        let m = find_card(&axe, &[], &["Dog With a Bigstick", "dogstick"], Some(6), "");
        assert_eq!(m, Match::One(axe[0].clone()));
        // A card with no subtitle, by the series id (YT-1187).
        let mla = vec![card("YT-1187", "MLA - 38"), card("YT-1223", "MLA - 39")];
        let names = ["My Long Adventures", "mla"];
        assert_eq!(
            find_card(&mla, &[], &names, Some(38), "x"),
            Match::One(mla[0].clone())
        );
        // A series whose cards carry the video's whole title (YT-1241).
        let solo = vec![card("YT-1241", "How I Solo My 70 Wizard - Game Guide")];
        assert_eq!(
            find_card(
                &solo,
                &[],
                &["How I Solo My Level X Wizard", "solo_wizard"],
                Some(2),
                "How I Solo My 70 Wizard - Game Guide"
            ),
            Match::One(solo[0].clone())
        );
        assert_eq!(
            find_card(
                &cards,
                &["YT-1185".into()],
                &["Testchar's Journey"],
                Some(8),
                ""
            ),
            Match::None,
            "linked elsewhere"
        );
        let two = vec![
            cards[1].clone(),
            card("YT-9", "??? - Testchar's Journey - 8"),
        ];
        assert!(matches!(
            find_card(&two, &[], &["Testchar's Journey"], Some(8), ""),
            Match::Many(_)
        ));
        // A standalone video: by its exact title.
        let solo = vec![card("YT-1215", "Holiday Special")];
        assert_eq!(
            find_card(&solo, &[], &[], None, "holiday special"),
            Match::One(solo[0].clone())
        );
    }

    #[test]
    fn cards_only_move_forward_and_never_out_of_scheduled() {
        let n = n();
        assert!(should_move(&n, "Backlog", Stage::ReadyToEdit));
        assert!(should_move(&n, "Some Game", Stage::Editing));
        assert!(should_move(&n, "Ready To Edit", Stage::Editing));
        assert!(!should_move(&n, "Processing", Stage::Editing));
        assert!(!should_move(&n, "Editing", Stage::Editing));
        assert!(!should_move(&n, "Scheduled", Stage::Processing));
        // Other names from the settings.
        let mine = Names {
            editing_column: "Cutting".into(),
            owner_columns: vec!["Done".into()],
            ..Names::default()
        };
        assert!(should_move(&mine, "Ready To Edit", Stage::Editing));
        assert!(!should_move(&mine, "Cutting", Stage::Editing));
        assert!(should_move(&mine, "Scheduled", Stage::Processing));
        assert!(!should_move(&mine, "Done", Stage::Processing));
    }

    #[test]
    fn titles_keep_the_placeholder_until_there_is_a_subtitle() {
        let cur = "XXX - Testchar's Journey - 8";
        assert!(has_placeholder(&n(), cur));
        assert!(!has_placeholder(&n(), "Rocks - Made Up Quest - 2"));
        assert_eq!(card_title("Testchar's Journey - 8", None, true, cur), cur);
        assert_eq!(
            card_title(
                "The Hole - Testchar's Journey - 8",
                Some("The Hole"),
                true,
                cur
            ),
            "The Hole - Testchar's Journey - 8"
        );
        assert_eq!(card_title("Raid Night", None, false, "x"), "Raid Night");
    }

    #[test]
    fn a_legacy_cutline_section_is_replaced_not_doubled() {
        let own = "Way of Testing";
        let old =
            format!("{own}\n\n<!-- cutline -->\nOld summary\n<!-- /cutline -->\n\nLater note");
        let got = with_section(&old, "New summary");
        assert_eq!(
            got,
            "Way of Testing\n\n<!-- vodsmith -->\nNew summary\n<!-- /vodsmith -->\n\nLater note"
        );
        // Syncing again keeps one section.
        assert_eq!(with_section(&got, "New summary"), got);
        // A card with both (an older build wrote after a newer one) ends up
        // with one section, where the first one was.
        let both = format!("{got}\n\n<!-- cutline -->\nStale\n<!-- /cutline -->");
        assert_eq!(with_section(&both, "New summary"), got);
        assert_eq!(with_section(&old, ""), "Way of Testing\n\nLater note");
    }

    #[test]
    fn the_section_is_replaced_and_the_owners_text_kept() {
        let own = "Way of Testing\n- https://example.invalid/q1";
        let one = with_section(own, "**Summary**\nWe hunt.");
        assert!(one.starts_with(own) && one.contains("We hunt."), "{one}");
        let two = with_section(&format!("{one}\n\nLater note"), "**Summary**\nWe win.");
        assert!(
            two.contains("We win.") && !two.contains("We hunt."),
            "{two}"
        );
        assert!(two.starts_with(own) && two.ends_with("Later note"), "{two}");
        assert_eq!(with_section(&one, ""), own);
        assert_eq!(
            section(Some(" We hunt. "), "Desc", None),
            "**Summary**\nWe hunt.\n\n**YouTube description**\nDesc"
        );
    }

    #[test]
    fn release_dates_and_due_dates_convert() {
        assert_eq!(due_date("2026-11-01 18:00"), "2026-11-01T18:00");
        assert_eq!(
            release_from_due("2026-10-29").as_deref(),
            Some("2026-10-29")
        );
        assert_eq!(
            release_from_due("2026-10-29T18:30:00.000Z").as_deref(),
            Some("2026-10-29 18:30")
        );
        assert_eq!(
            release_from_due("2026-10-29T00:00:00Z").as_deref(),
            Some("2026-10-29")
        );
        assert_eq!(release_from_due("soon"), None);
    }

    #[test]
    fn a_short_finds_the_card_giving_its_start_among_its_episodes_shorts() {
        let cards = vec![
            (
                card("YT-11", "Big Pull - Made Up Series #Shorts"),
                "Short from MUS 4 (YT-10), 10:30:29\u{2013}10:31:00: no.".to_string(),
            ),
            (
                card("YT-12", "Running Away - Made Up Series #Shorts"),
                "Short from MUS 4 (YT-10), 19:32\u{2013}20:06: the merc runs.".to_string(),
            ),
            (
                card("YT-13", "A Trap - Made Up Series #Shorts"),
                "Short from MUS 4 (YT-10), 4:25 - 4:50.".to_string(),
            ),
        ];
        let at = |secs| clock_forms(secs);
        assert_eq!(
            find_short_card(&cards, &[], &at(19 * 60 + 32), "Highlight 0-19-32.000"),
            Match::One(cards[1].0.clone())
        );
        assert_eq!(
            find_short_card(&cards, &[], &at(4 * 60 + 25), ""),
            Match::One(cards[2].0.clone()),
            "a space before the dash"
        );
        // 0:30:29 is not inside 10:30:29, and an end time is not a start.
        assert_eq!(
            find_short_card(&cards, &[], &at(30 * 60 + 29), ""),
            Match::None
        );
        assert_eq!(
            find_short_card(&cards, &[], &at(20 * 60 + 6), ""),
            Match::None
        );
        // Taken by another project: not again.
        assert_eq!(
            find_short_card(&cards, &["YT-12".into()], &at(19 * 60 + 32), ""),
            Match::None
        );
        // No time on the card: its title.
        assert_eq!(
            find_short_card(&cards, &[], &[], "a trap - made up series #shorts"),
            Match::One(cards[2].0.clone())
        );
        assert!(is_placeholder_title("Highlight 0-19-32.000"));
        assert!(!is_placeholder_title("A Trap - Made Up Series #Shorts"));
    }

    #[test]
    fn the_section_starts_with_the_youtube_line() {
        assert_eq!(
            section(None, "Desc", Some("https://youtu.be/x (public)")),
            "**YouTube** https://youtu.be/x (public)\n\n**YouTube description**\nDesc"
        );
    }
}
