//! The description draft (`description.md`): the project's description text,
//! the standing text of its series (or the global default), the chapter list
//! and a tags line. The same text is what a YouTube upload sends.

use crate::model::VideoMetadata;
use crate::series::{Series, expand_text};

use super::chapters::ChapterList;

/// The defaults every video gets on top of its own description and tags:
/// its series' (else the global) standing text, already expanded, and the
/// series' and global default tags.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Defaults {
    pub text: String,
    pub tags: Vec<String>,
}

impl Defaults {
    /// The defaults for `meta`: the series' default description when it has
    /// one, else `global_text`, with the placeholders filled; tags are the
    /// series' then the global ones.
    pub fn for_video(
        series: Option<&Series>,
        global_text: Option<&str>,
        global_tags: &[String],
        meta: &VideoMetadata,
    ) -> Defaults {
        let template = series
            .and_then(|s| s.default_description.as_deref())
            .filter(|t| !t.trim().is_empty())
            .or(global_text.filter(|t| !t.trim().is_empty()))
            .unwrap_or("");
        let text = expand_text(template, series, meta).trim().to_string();
        let own: &[String] = series.map_or(&[], |s| &s.default_tags);
        Defaults {
            text,
            tags: merge_tags([own, global_tags]),
        }
    }

    /// The default text when the episode's own description does not already
    /// hold it (pasted in by hand), else `None`.
    pub fn text_to_add(&self, own: &str) -> Option<&str> {
        let t = self.text.trim();
        (!t.is_empty() && !own.contains(t)).then_some(t)
    }
}

/// Tags in order without blanks or repeats (ignoring case).
pub fn merge_tags<'a>(lists: impl IntoIterator<Item = &'a [String]>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for list in lists {
        for t in list {
            let t = t.trim();
            if !t.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(t)) {
                out.push(t.to_string());
            }
        }
    }
    out
}

/// The video's tags: its own, then the defaults' that it lacks.
pub fn all_tags(meta: &VideoMetadata, defaults: &Defaults) -> Vec<String> {
    merge_tags([&meta.tags[..], &defaults.tags[..]])
}

/// [`description_with`] without defaults.
pub fn description(meta: &VideoMetadata, chapters: &ChapterList) -> String {
    description_with(meta, chapters, &Defaults::default())
}

/// The "Written guide:" line for `meta`'s guide link, unless there is no
/// link or `already` (the text above it) holds it.
pub fn guide_line(meta: &VideoMetadata, already: &str) -> Option<String> {
    let url = meta
        .guide_url
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())?;
    (!already.contains(url)).then(|| format!("Written guide: {url}"))
}

/// Text for `description.md`. Parts that are empty are left out; the rest are
/// separated by a blank line: the video's own text, the written guide link,
/// the default text, the chapters and the tags. Ends with a newline unless
/// everything is empty.
pub fn description_with(
    meta: &VideoMetadata,
    chapters: &ChapterList,
    defaults: &Defaults,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    let text = meta.description.trim();
    if !text.is_empty() {
        parts.push(text.to_string());
    }
    if let Some(g) = guide_line(meta, &format!("{text}\n{}", defaults.text)) {
        parts.push(g);
    }
    if let Some(d) = defaults.text_to_add(text) {
        parts.push(d.to_string());
    }
    if !chapters.chapters.is_empty() {
        parts.push(chapters.to_text().trim_end().to_string());
    }
    let tags = all_tags(meta, defaults);
    if !tags.is_empty() {
        parts.push(format!("Tags: {}", tags.join(", ")));
    }
    if parts.is_empty() {
        return String::new();
    }
    let mut s = parts.join("\n\n");
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::outputs::chapters::Chapter;
    use crate::time::Ns;

    fn list() -> ChapterList {
        ChapterList {
            chapters: vec![
                Chapter {
                    at: Ns(0),
                    title: "Intro".into(),
                },
                Chapter {
                    at: Ns(75_000_000_000),
                    title: "Boss".into(),
                },
            ],
            warnings: Vec::new(),
        }
    }

    #[test]
    fn joins_description_chapters_and_tags() {
        let meta = VideoMetadata {
            title: "ignored".into(),
            description: "  A good run.\nSecond line.  ".into(),
            tags: vec!["wow".into(), " ".into(), "classic".into()],
            ..Default::default()
        };
        assert_eq!(
            description(&meta, &list()),
            "A good run.\nSecond line.\n\n0:00 Intro\n1:15 Boss\n\nTags: wow, classic\n"
        );
    }

    #[test]
    fn the_written_guide_link_follows_the_own_text() {
        let url = "https://example.com/guides/ep-9";
        let meta = VideoMetadata {
            description: "A good run.".into(),
            guide_url: Some(url.into()),
            ..Default::default()
        };
        let d = Defaults {
            text: "Standing text.".into(),
            tags: Vec::new(),
        };
        assert_eq!(
            description_with(&meta, &list(), &d),
            format!(
                "A good run.\n\nWritten guide: {url}\n\nStanding text.\n\n0:00 Intro\n1:15 Boss\n"
            )
        );
        // Already in the description by hand: not added again.
        let pasted = VideoMetadata {
            description: format!("Guide: {url}"),
            ..meta.clone()
        };
        assert_eq!(
            description(&pasted, &ChapterList::default()),
            format!("Guide: {url}\n")
        );
        // Without own text it still goes first.
        let bare = VideoMetadata {
            guide_url: Some(url.into()),
            ..Default::default()
        };
        assert_eq!(
            description(&bare, &ChapterList::default()),
            format!("Written guide: {url}\n")
        );
    }

    #[test]
    fn empty_parts_are_left_out() {
        let none = ChapterList::default();
        assert_eq!(description(&VideoMetadata::default(), &none), "");
        let meta = VideoMetadata {
            tags: vec!["a".into()],
            ..Default::default()
        };
        assert_eq!(description(&meta, &none), "Tags: a\n");
        assert_eq!(
            description(&VideoMetadata::default(), &list()),
            "0:00 Intro\n1:15 Boss\n"
        );
    }

    #[test]
    fn the_series_default_text_and_tags_are_added() {
        let series = Series {
            id: "soh".into(),
            name: "Example Series".into(),
            game: Some("eq".into()),
            default_description: Some(
                "{series} #{ep} ({game})\nPlaylist: https://example.com/{ep:03}".into(),
            ),
            default_tags: vec!["everquest".into(), "Shaman".into()],
            ..Default::default()
        };
        let meta = VideoMetadata {
            description: "A good run.".into(),
            tags: vec!["shaman".into()],
            episode: Some(7),
            ..Default::default()
        };
        let d = Defaults::for_video(Some(&series), Some("global text"), &["mmo".into()], &meta);
        assert_eq!(
            d.text,
            "Example Series #7 (EverQuest)\nPlaylist: https://example.com/007"
        );
        assert_eq!(
            description_with(&meta, &list(), &d),
            "A good run.\n\nExample Series #7 (EverQuest)\nPlaylist: https://example.com/007\n\n\
             0:00 Intro\n1:15 Boss\n\nTags: shaman, everquest, mmo\n"
        );
        // Pasted in by hand already: not added twice.
        let pasted = VideoMetadata {
            description: format!("Intro text.\n\n{}", d.text),
            ..meta.clone()
        };
        assert_eq!(d.text_to_add(&pasted.description), None);
    }

    #[test]
    fn without_a_series_default_the_global_one_is_used() {
        let series = Series {
            name: "Plain".into(),
            default_description: Some("  ".into()),
            ..Default::default()
        };
        let meta = VideoMetadata::default();
        let d = Defaults::for_video(
            Some(&series),
            Some("Thanks for watching {series}!"),
            &[],
            &meta,
        );
        assert_eq!(d.text, "Thanks for watching Plain!");
        let d = Defaults::for_video(None, Some("Thanks for watching!"), &[], &meta);
        assert_eq!(
            description_with(&meta, &ChapterList::default(), &d),
            "Thanks for watching!\n"
        );
        assert_eq!(
            Defaults::for_video(None, None, &[], &meta),
            Defaults::default()
        );
    }
}
