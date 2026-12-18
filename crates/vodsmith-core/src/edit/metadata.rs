//! `SetMetadata`: the YouTube draft fields (title, description, tags).
//!
//! Fields left `None` are not touched. The inverse restores the previous
//! values of exactly the fields that were set.

use crate::model::Project;

use super::{EditCommand, EditError};

/// Generous limits (YouTube: title 100, description 5000, tags 500 chars in
/// total) so a typo cannot store a book, without second-guessing the user.
pub const MAX_TITLE: usize = 200;
pub const MAX_DESCRIPTION: usize = 20_000;
pub const MAX_TAGS: usize = 100;

/// What YouTube itself accepts. Going past these is allowed (a warning, not
/// an error); only the generous limits above are refused.
pub const YOUTUBE_TITLE: usize = 100;
pub const YOUTUBE_DESCRIPTION: usize = 5_000;
/// Characters in total over all tags, commas between them included.
pub const YOUTUBE_TAGS: usize = 500;

/// Longest summary kept.
pub const MAX_SUMMARY: usize = 5_000;

/// `date` as `YYYY-MM-DD` or `YYYY-MM-DD HH:MM` (trimmed), checked.
pub fn check_release_date(date: &str) -> Result<String, EditError> {
    let d = date.trim();
    let bad = || {
        EditError::Invalid(format!(
            "release date {d:?}: use YYYY-MM-DD or YYYY-MM-DD HH:MM"
        ))
    };
    let (day, time) = match d.split_once([' ', 'T']) {
        Some((a, b)) => (a, Some(b)),
        None => (d, None),
    };
    let parts: Vec<&str> = day.split('-').collect();
    let [y, m, dd] = parts.as_slice() else {
        return Err(bad());
    };
    let num = |s: &str, len: usize| {
        (s.len() == len && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
    };
    let (Some(y), Some(m), Some(dd)) = (num(y, 4), num(m, 2), num(dd, 2)) else {
        return Err(bad());
    };
    let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(bad()),
    };
    if !(1..=days).contains(&dd) {
        return Err(bad());
    }
    match time {
        None => Ok(format!("{y:04}-{m:02}-{dd:02}")),
        Some(t) => {
            let (h, min) = t.split_once(':').ok_or_else(bad)?;
            let (Some(h), Some(min)) = (num(h, 2), num(&min[..min.len().min(2)], 2)) else {
                return Err(bad());
            };
            if h > 23 || min > 59 {
                return Err(bad());
            }
            Ok(format!("{y:04}-{m:02}-{dd:02} {h:02}:{min:02}"))
        }
    }
}

/// `SetReleaseDate`.
pub fn set_release_date(p: &mut Project, date: Option<String>) -> Result<EditCommand, EditError> {
    let date = match date.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => Some(check_release_date(d)?),
        None => None,
    };
    let old = std::mem::replace(&mut p.metadata.release_date, date);
    Ok(EditCommand::SetReleaseDate { date: old })
}

/// Longest written-guide link kept.
pub const MAX_GUIDE_URL: usize = 2_000;

/// `url` trimmed and checked: an `http://` or `https://` link with a host
/// and no spaces.
pub fn check_guide_url(url: &str) -> Result<String, EditError> {
    let u = url.trim();
    let rest = u
        .strip_prefix("https://")
        .or_else(|| u.strip_prefix("http://"))
        .ok_or_else(|| {
            EditError::Invalid(format!(
                "written guide link {u:?}: use a full https:// address"
            ))
        })?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || u.chars().any(char::is_whitespace) {
        return Err(EditError::Invalid(format!(
            "written guide link {u:?}: not a web address"
        )));
    }
    if u.chars().count() > MAX_GUIDE_URL {
        return Err(EditError::Invalid(format!(
            "the written guide link is longer than {MAX_GUIDE_URL} characters"
        )));
    }
    Ok(u.to_string())
}

/// `SetGuideUrl`: empty clears it.
pub fn set_guide_url(p: &mut Project, url: Option<String>) -> Result<EditCommand, EditError> {
    let url = match url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
        Some(u) => Some(check_guide_url(u)?),
        None => None,
    };
    let old = std::mem::replace(&mut p.metadata.guide_url, url);
    Ok(EditCommand::SetGuideUrl { url: old })
}

/// `SetYoutubeChannel`: empty clears it (the series' or default channel).
pub fn set_youtube_channel(
    p: &mut Project,
    channel: Option<String>,
) -> Result<EditCommand, EditError> {
    let channel = channel
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    let old = std::mem::replace(&mut p.metadata.youtube_channel, channel);
    Ok(EditCommand::SetYoutubeChannel { channel: old })
}

/// `SetSeriesLogo`: logo 1 is stored as `None`.
pub fn set_series_logo(p: &mut Project, number: Option<u32>) -> Result<EditCommand, EditError> {
    if number == Some(0) {
        return Err(EditError::Invalid(
            "series logos are numbered from 1".into(),
        ));
    }
    let old = std::mem::replace(&mut p.metadata.series_logo, number.filter(|n| *n > 1));
    Ok(EditCommand::SetSeriesLogo { number: old })
}

/// Most title ideas kept.
pub const MAX_TITLE_OPTIONS: usize = 10;

/// `SetTitleOptions`: trimmed, empty and repeated ones dropped,
/// each at most a title long.
pub fn set_title_options(p: &mut Project, options: Vec<String>) -> Result<EditCommand, EditError> {
    let mut clean: Vec<String> = Vec::new();
    for o in options {
        let o = o.trim().to_string();
        if o.is_empty() || clean.iter().any(|c| c.eq_ignore_ascii_case(&o)) {
            continue;
        }
        if o.chars().count() > MAX_TITLE {
            return Err(EditError::Invalid(format!(
                "a title idea is longer than {MAX_TITLE} characters: {o:?}"
            )));
        }
        clean.push(o);
    }
    if clean.len() > MAX_TITLE_OPTIONS {
        return Err(EditError::Invalid(format!(
            "at most {MAX_TITLE_OPTIONS} title ideas"
        )));
    }
    let old = std::mem::replace(&mut p.metadata.title_options, clean);
    Ok(EditCommand::SetTitleOptions { options: old })
}

/// `description` with `summary` as its first paragraph: an earlier summary
/// (`old`) at its start is replaced, else the summary goes above the rest.
pub fn description_with_summary(description: &str, old: Option<&str>, summary: &str) -> String {
    let summary = summary.trim();
    let rest = match old.map(str::trim).filter(|o| !o.is_empty()) {
        Some(o) if description.trim_start().starts_with(o) => {
            description.trim_start()[o.len()..].trim_start()
        }
        _ => description.trim_start(),
    };
    let rest = rest.strip_prefix(summary).map_or(rest, str::trim_start);
    if rest.is_empty() {
        summary.to_string()
    } else {
        format!("{summary}\n\n{rest}")
    }
}

/// `SetSummary`.
pub fn set_summary(p: &mut Project, text: Option<String>) -> Result<EditCommand, EditError> {
    let text = text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    if text
        .as_ref()
        .is_some_and(|t| t.chars().count() > MAX_SUMMARY)
    {
        return Err(EditError::Invalid(format!(
            "the summary is longer than {MAX_SUMMARY} characters"
        )));
    }
    let old = std::mem::replace(&mut p.metadata.summary, text);
    Ok(EditCommand::SetSummary { text: old })
}

/// Characters in the tag list as YouTube counts them (joined by commas).
pub fn tags_chars(tags: &[String]) -> usize {
    tags.iter().map(|t| t.chars().count()).sum::<usize>() + tags.len().saturating_sub(1)
}

/// Warnings for metadata YouTube would reject or cut, one sentence each.
pub fn youtube_warnings(m: &crate::model::VideoMetadata) -> Vec<String> {
    let mut w = Vec::new();
    let t = m.title.trim().chars().count();
    if t > YOUTUBE_TITLE {
        w.push(format!(
            "the title is {t} characters; YouTube allows {YOUTUBE_TITLE}"
        ));
    }
    let d = m.description.chars().count();
    if d > YOUTUBE_DESCRIPTION {
        w.push(format!(
            "the description is {d} characters; YouTube allows {YOUTUBE_DESCRIPTION}"
        ));
    }
    let g = tags_chars(&m.tags);
    if g > YOUTUBE_TAGS {
        w.push(format!(
            "the tags are {g} characters in total; YouTube allows {YOUTUBE_TAGS}"
        ));
    }
    w
}

pub(super) fn set_metadata(
    p: &mut Project,
    title: Option<String>,
    description: Option<String>,
    tags: Option<Vec<String>>,
) -> Result<EditCommand, EditError> {
    if title.is_none() && description.is_none() && tags.is_none() {
        return Err(EditError::Nothing(
            "no fields given (set a title, description or tags)".to_string(),
        ));
    }
    if let Some(n) = title
        .as_ref()
        .map(|t| t.chars().count())
        .filter(|n| *n > MAX_TITLE)
    {
        return Err(EditError::Invalid(format!(
            "the title is too long ({n} characters, the limit is {MAX_TITLE})"
        )));
    }
    if title
        .as_ref()
        .is_some_and(|t| t.chars().any(char::is_control))
    {
        return Err(EditError::InvalidArgument(
            "the title must not contain control characters (newlines, tabs)",
        ));
    }
    if let Some(n) = description
        .as_ref()
        .map(|d| d.chars().count())
        .filter(|n| *n > MAX_DESCRIPTION)
    {
        return Err(EditError::Invalid(format!(
            "the description is too long ({n} characters, the limit is {MAX_DESCRIPTION})"
        )));
    }
    if let Some(n) = tags.as_ref().map(Vec::len).filter(|n| *n > MAX_TAGS) {
        return Err(EditError::Invalid(format!(
            "too many tags ({n}, the limit is {MAX_TAGS})"
        )));
    }
    if tags
        .iter()
        .flatten()
        .any(|t| t.chars().any(char::is_control))
    {
        return Err(EditError::InvalidArgument(
            "tags must not contain control characters (newlines, tabs)",
        ));
    }
    let tags = tags.map(|t| {
        t.into_iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
    });
    let inverse = EditCommand::SetMetadata {
        title: title.as_ref().map(|_| p.metadata.title.clone()),
        description: description.as_ref().map(|_| p.metadata.description.clone()),
        tags: tags.as_ref().map(|_| p.metadata.tags.clone()),
    };
    if title.as_ref().is_none_or(|t| *t == p.metadata.title)
        && description
            .as_ref()
            .is_none_or(|d| *d == p.metadata.description)
        && tags.as_ref().is_none_or(|t| *t == p.metadata.tags)
    {
        return Err(EditError::Nothing(
            "title, description and tags are unchanged".to_string(),
        ));
    }
    if let Some(t) = title {
        p.metadata.title = t;
    }
    if let Some(d) = description {
        p.metadata.description = d;
    }
    if let Some(t) = tags {
        p.metadata.tags = t;
    }
    Ok(inverse)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The release date is checked and normalised, undoable.
    #[test]
    fn the_release_date_is_checked_and_undone() {
        assert_eq!(check_release_date("2026-11-01").unwrap(), "2026-11-01");
        assert_eq!(
            check_release_date(" 2026-11-01T18:30 ").unwrap(),
            "2026-11-01 18:30"
        );
        assert_eq!(check_release_date("2028-02-29").unwrap(), "2028-02-29");
        for bad in [
            "2026-02-29",
            "2026-13-01",
            "26-11-01",
            "2026-11-01 25:00",
            "soon",
        ] {
            assert!(check_release_date(bad).is_err(), "{bad}");
        }
        let mut p = crate::model::Project::new(crate::model::ProjectSettings::new(
            crate::time::FrameRate::new(60, 1),
            1920,
            1080,
        ));
        let inv = set_release_date(&mut p, Some("2026-11-01".into())).unwrap();
        assert_eq!(p.metadata.release_date.as_deref(), Some("2026-11-01"));
        assert_eq!(inv, EditCommand::SetReleaseDate { date: None });
        let inv = set_series_logo(&mut p, Some(2)).unwrap();
        assert_eq!(p.metadata.series_logo, Some(2));
        assert_eq!(inv, EditCommand::SetSeriesLogo { number: None });
        set_series_logo(&mut p, Some(1)).unwrap();
        assert_eq!(p.metadata.series_logo, None, "logo 1 is the default");
        assert!(set_series_logo(&mut p, Some(0)).is_err());
        set_summary(&mut p, Some("  We hunt.  ".into())).unwrap();
        assert_eq!(p.metadata.summary.as_deref(), Some("We hunt."));
        assert!(set_summary(&mut p, Some("x".repeat(MAX_SUMMARY + 1))).is_err());
    }

    #[test]
    fn the_written_guide_link_is_checked_and_undone() {
        assert_eq!(
            check_guide_url(" https://example.com/guides/ep-9 ").unwrap(),
            "https://example.com/guides/ep-9"
        );
        assert!(check_guide_url("http://example.com").is_ok());
        for bad in [
            "example.com/x",
            "https://",
            "https:///x",
            "https://a b",
            "ftp://x",
        ] {
            assert!(check_guide_url(bad).is_err(), "{bad}");
        }
        let mut p = crate::model::Project::new(crate::model::ProjectSettings::new(
            crate::time::FrameRate::new(60, 1),
            1920,
            1080,
        ));
        let url = "https://example.com/guides/ep-9";
        let inv = set_guide_url(&mut p, Some(url.into())).unwrap();
        assert_eq!(p.metadata.guide_url.as_deref(), Some(url));
        assert_eq!(inv, EditCommand::SetGuideUrl { url: None });
        assert!(set_guide_url(&mut p, Some("nope".into())).is_err());
        assert_eq!(
            p.metadata.guide_url.as_deref(),
            Some(url),
            "a refusal keeps it"
        );
        let inv = set_guide_url(&mut p, Some("  ".into())).unwrap();
        assert_eq!(p.metadata.guide_url, None);
        assert_eq!(
            inv,
            EditCommand::SetGuideUrl {
                url: Some(url.into())
            }
        );
    }

    #[test]
    fn the_youtube_channel_is_set_and_cleared() {
        let mut p = crate::model::Project::new(crate::model::ProjectSettings::new(
            crate::time::FrameRate::new(60, 1),
            1920,
            1080,
        ));
        let inv = set_youtube_channel(&mut p, Some(" second ".into())).unwrap();
        assert_eq!(p.metadata.youtube_channel.as_deref(), Some("second"));
        assert_eq!(inv, EditCommand::SetYoutubeChannel { channel: None });
        let inv = set_youtube_channel(&mut p, Some(String::new())).unwrap();
        assert_eq!(p.metadata.youtube_channel, None);
        assert_eq!(
            inv,
            EditCommand::SetYoutubeChannel {
                channel: Some("second".into())
            }
        );
    }

    #[test]
    fn youtube_warnings_cover_title_description_and_tags() {
        let mut m = crate::model::VideoMetadata::default();
        assert!(youtube_warnings(&m).is_empty());
        m.title = "a".repeat(YOUTUBE_TITLE + 1);
        m.description = "b".repeat(YOUTUBE_DESCRIPTION + 1);
        m.tags = vec!["c".repeat(YOUTUBE_TAGS)];
        assert_eq!(youtube_warnings(&m).len(), 2);
        m.tags.push("d".into());
        assert_eq!(youtube_warnings(&m).len(), 3);
    }
    use crate::testutil::*;

    fn set(title: Option<&str>, description: Option<&str>, tags: Option<&[&str]>) -> EditCommand {
        EditCommand::SetMetadata {
            title: title.map(String::from),
            description: description.map(String::from),
            tags: tags.map(|t| t.iter().map(|s| s.to_string()).collect()),
        }
    }

    #[test]
    fn round_trip_all_fields() {
        let mut p = project_with_assets();
        p.metadata.title = "old".into();
        p.metadata.tags = vec!["a".into()];
        let after = assert_round_trip(
            &p,
            set(Some("New"), Some("About it"), Some(&["eq", " raid ", ""])),
        );
        assert_eq!(after.metadata.title, "New");
        assert_eq!(after.metadata.description, "About it");
        assert_eq!(after.metadata.tags, ["eq", "raid"]);
    }

    #[test]
    fn only_given_fields_change() {
        let mut p = project_with_assets();
        p.metadata.title = "keep".into();
        let after = assert_round_trip(&p, set(None, Some("d"), None));
        assert_eq!(after.metadata.title, "keep");
        assert_eq!(after.metadata.description, "d");
    }

    #[test]
    fn validation() {
        let p = project_with_assets();
        let fails = |cmd: EditCommand| cmd.apply(&mut p.clone()).unwrap_err();
        assert!(matches!(
            fails(set(None, None, None)),
            EditError::Nothing(_)
        ));
        assert_eq!(
            fails(set(Some(""), None, None)),
            EditError::Nothing("title, description and tags are unchanged".into())
        );
        assert_eq!(
            fails(set(Some(&"x".repeat(MAX_TITLE + 1)), None, None)),
            EditError::Invalid(format!(
                "the title is too long ({} characters, the limit is {MAX_TITLE})",
                MAX_TITLE + 1
            ))
        );
        // T27: control characters are rejected in the title and tags, but a
        // description may span lines.
        assert!(matches!(
            fails(set(Some("a\nb"), None, None)),
            EditError::InvalidArgument(_)
        ));
        let mut q = p.clone();
        set(None, Some("a\nb"), None).apply(&mut q).unwrap();
    }

    #[test]
    fn title_ideas_are_cleaned_and_undo() {
        let mut p = crate::model::Project::new(crate::model::ProjectSettings::new(
            crate::time::FrameRate::new(60, 1),
            1920,
            1080,
        ));
        let inv = set_title_options(
            &mut p,
            vec![" Ogre ".into(), "".into(), "ogre".into(), "The Hole".into()],
        )
        .unwrap();
        assert_eq!(p.metadata.title_options, ["Ogre", "The Hole"]);
        assert_eq!(inv, EditCommand::SetTitleOptions { options: vec![] });
        assert!(set_title_options(&mut p, vec!["x".repeat(MAX_TITLE + 1)]).is_err());
        assert!(set_title_options(&mut p, (0..11).map(|i| i.to_string()).collect()).is_err());
    }

    #[test]
    fn the_summary_goes_on_top_of_the_description_once() {
        let d = description_with_summary("Links below.", None, "We hunt orcs.");
        assert_eq!(d, "We hunt orcs.\n\nLinks below.");
        // Again with a new summary: the old one is replaced, not stacked.
        let d2 = description_with_summary(&d, Some("We hunt orcs."), "We hunt gnolls.");
        assert_eq!(d2, "We hunt gnolls.\n\nLinks below.");
        assert_eq!(description_with_summary(&d2, None, "We hunt gnolls."), d2);
        assert_eq!(description_with_summary("", None, " Hi. "), "Hi.");
    }
}
