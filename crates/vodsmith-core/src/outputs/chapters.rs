//! YouTube chapters from the project's chapter markers.
//!
//! Chapter markers live on the edited timeline (edits move them), so the list
//! is just the markers in timeline order. For an export of a range, only the
//! markers inside it count and times are relative to its start, like the
//! exported video.
//!
//! YouTube only turns a list into chapters if it starts at 0:00, has at least
//! three entries and every chapter is at least ten seconds long. A list that
//! breaks the last two rules is still produced, with a warning for each
//! violation; nothing is moved or dropped to hide it. The one thing that is
//! added is an "Intro" at 0:00 when the first marker is later than that.

use crate::model::{MarkerKind, Project};
use crate::time::{Ns, Range};

/// Title of the chapter added at 0:00 when the first marker is later.
pub const INTRO: &str = "Intro";
/// YouTube needs at least this many chapters.
pub const MIN_CHAPTERS: usize = 3;
/// ... each at least this long.
pub const MIN_LENGTH: Ns = Ns(10_000_000_000);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chapter {
    /// Time in the exported video.
    pub at: Ns,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ChapterList {
    /// In time order, the first at 0:00. Empty if there are no chapter markers.
    pub chapters: Vec<Chapter>,
    /// Which YouTube rules the list breaks (and other things worth knowing).
    pub warnings: Vec<String>,
}

/// `M:SS`, or `H:MM:SS` from one hour on. Fractions of a second are dropped.
pub fn format_time(t: Ns) -> String {
    let secs = t.0.max(0) / 1_000_000_000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Builds the chapter list of `project`, or of `range` of its timeline.
pub fn chapters(project: &Project, range: Option<Range>) -> ChapterList {
    let end = range.map_or_else(|| project.timeline_duration(), |r| r.end);
    let start = range.map_or(Ns::ZERO, |r| r.start);
    // The chapter in progress at the start of a range carries in at 0:00.
    let carried = range.and_then(|r| {
        let chapters = || {
            project
                .markers
                .iter()
                .filter(|m| m.kind == MarkerKind::Chapter)
        };
        if chapters().any(|m| m.at == r.start) {
            return None;
        }
        let latest = chapters().filter(|m| m.at < r.start).map(|m| m.at).max()?;
        chapters().find(|m| m.at == latest).map(|m| m.id)
    });
    let mut found: Vec<(Ns, String)> = project
        .markers
        .iter()
        .filter(|m| m.kind == MarkerKind::Chapter)
        .filter(|m| range.is_none_or(|r| r.contains(m.at)) || Some(m.id) == carried)
        .map(|m| {
            // A control character would start a fake line in chapters.txt.
            let name: String = m
                .name
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            let name = name.trim();
            let name = if name.is_empty() { "Untitled" } else { name };
            ((m.at - start).max(Ns::ZERO), name.to_string())
        })
        .collect();
    // Stable: markers at the same time keep their id order.
    found.sort_by_key(|(at, _)| *at);

    let mut warnings = Vec::new();
    // Chapters can end up past the end (a ripple delete shortens the
    // timeline) and several can share a time; YouTube wants neither.
    let length = end - start;
    let mut kept: Vec<(Ns, String)> = Vec::with_capacity(found.len());
    for (at, title) in found {
        if at > Ns::ZERO && at >= length {
            warnings.push(format!(
                "chapter \"{title}\" at {} is past the end of the video ({}) and was skipped",
                format_time(at),
                format_time(length)
            ));
        } else if let Some((_, first)) = kept
            .last()
            .filter(|(prev, _)| prev.0 / 1_000_000_000 == at.0 / 1_000_000_000)
        {
            warnings.push(format!(
                "chapter \"{title}\" at {} prints the same time as \"{first}\" and was skipped",
                format_time(at)
            ));
        } else {
            kept.push((at, title));
        }
    }
    let mut found = kept;
    if found.is_empty() {
        warnings.push("no chapter markers: add some with `vodsmith chapter add`".to_string());
        return ChapterList {
            chapters: Vec::new(),
            warnings,
        };
    }
    if found[0].0 > Ns::ZERO && found[0].0 < Ns(1_000_000_000) {
        // Prints as 0:00 anyway; moving it avoids a second "0:00" line.
        found[0].0 = Ns::ZERO;
    } else if found[0].0 > Ns::ZERO {
        found.insert(0, (Ns::ZERO, INTRO.to_string()));
        warnings.push(format!(
            "added \"{INTRO}\" at 0:00: YouTube needs the first chapter at 0:00"
        ));
    }
    let chapters: Vec<Chapter> = found
        .into_iter()
        .map(|(at, title)| Chapter { at, title })
        .collect();

    if chapters.len() < MIN_CHAPTERS {
        warnings.push(format!(
            "YouTube needs at least {MIN_CHAPTERS} chapters, there are {}",
            chapters.len()
        ));
    }
    for (i, c) in chapters.iter().enumerate() {
        let next = chapters.get(i + 1).map_or(end - start, |n| n.at);
        if next - c.at < MIN_LENGTH {
            warnings.push(format!(
                "chapter \"{}\" at {} is shorter than {} s",
                c.title,
                format_time(c.at),
                MIN_LENGTH.0 / 1_000_000_000
            ));
        }
    }
    ChapterList { chapters, warnings }
}

impl ChapterList {
    /// The `chapters.txt` text: one `0:00 Title` per line.
    pub fn to_text(&self) -> String {
        self.chapters
            .iter()
            .map(|c| format!("{} {}\n", format_time(c.at), c.title))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    fn with_markers(markers: &[(i64, &str, MarkerKind)]) -> Project {
        let mut p = project_with_assets();
        // Pure function of the model: no need to respect the source's length.
        p.clips.push(clip(10, V1, secs(0), secs(7200)));
        for (i, (at, name, kind)) in markers.iter().enumerate() {
            p.markers.push(crate::model::Marker {
                id: crate::model::MarkerId(100 + i as u64),
                at: secs(*at),
                name: name.to_string(),
                kind: *kind,
            });
        }
        p
    }

    #[test]
    fn formats_minutes_and_hours() {
        assert_eq!(format_time(Ns(0)), "0:00");
        assert_eq!(format_time(secs(65)), "1:05");
        assert_eq!(format_time(Ns(65_999_000_000)), "1:05");
        assert_eq!(format_time(secs(3599)), "59:59");
        assert_eq!(format_time(secs(3600)), "1:00:00");
        assert_eq!(format_time(secs(3600 + 125)), "1:02:05");
    }

    #[test]
    fn lists_chapter_markers_in_time_order_and_ignores_other_kinds() {
        use MarkerKind::*;
        let p = with_markers(&[
            (600, "Boss", Chapter),
            (0, "Start", Chapter),
            (30, "just a note", Note),
            (90, "thumb", Thumbnail),
            (3700, "Endgame", Chapter),
        ]);
        let l = chapters(&p, None);
        assert_eq!(l.to_text(), "0:00 Start\n10:00 Boss\n1:01:40 Endgame\n");
        assert!(l.warnings.is_empty(), "{:?}", l.warnings);
    }

    #[test]
    fn an_intro_is_added_when_the_first_chapter_is_later() {
        use MarkerKind::*;
        let p = with_markers(&[(60, "A", Chapter), (120, "B", Chapter)]);
        let l = chapters(&p, None);
        assert_eq!(l.to_text(), "0:00 Intro\n1:00 A\n2:00 B\n");
    }

    #[test]
    fn no_chapter_markers_gives_an_empty_list_and_a_warning() {
        let p = with_markers(&[(5, "n", MarkerKind::Note)]);
        let l = chapters(&p, None);
        assert!(l.chapters.is_empty());
        assert_eq!(l.to_text(), "");
        assert_eq!(l.warnings.len(), 1);
    }

    #[test]
    fn rule_violations_are_reported_not_fixed() {
        use MarkerKind::*;
        // Two chapters only, the second 5 s after the first.
        let p = with_markers(&[(0, "A", Chapter), (5, "B", Chapter)]);
        let l = chapters(&p, None);
        assert_eq!(l.chapters.len(), 2, "nothing is dropped or moved");
        assert_eq!(l.chapters[1].at, secs(5));
        assert!(l.warnings.iter().any(|w| w.contains("at least 3")));
        assert!(
            l.warnings
                .iter()
                .any(|w| w.contains("\"A\" at 0:00 is shorter"))
        );
        assert!(!l.warnings.iter().any(|w| w.contains("\"B\"")));

        // A last chapter shorter than 10 s before the end.
        let mut p = with_markers(&[(0, "A", Chapter), (100, "B", Chapter), (200, "C", Chapter)]);
        p.clips.clear();
        p.clips.push(clip(10, V1, secs(0), secs(205)));
        let l = chapters(&p, None);
        assert_eq!(l.warnings.len(), 1);
        assert!(l.warnings[0].contains("\"C\" at 3:20"));
    }

    #[test]
    fn a_range_keeps_its_chapters_relative_to_its_start() {
        use MarkerKind::*;
        let p = with_markers(&[
            (10, "Before", Chapter),
            (100, "A", Chapter),
            (160, "B", Chapter),
            (300, "After", Chapter),
        ]);
        let l = chapters(&p, Some(Range::new(secs(90), secs(200))));
        assert_eq!(l.to_text(), "0:00 Before\n0:10 A\n1:10 B\n");
    }

    #[test]
    fn t14_a_range_inside_one_chapter_yields_that_chapter() {
        use MarkerKind::*;
        let p = with_markers(&[(20, "One", Chapter), (500, "Two", Chapter)]);
        let l = chapters(&p, Some(Range::new(secs(100), secs(150))));
        assert_eq!(l.to_text(), "0:00 One\n");
        assert!(l.warnings.iter().all(|w| !w.contains("no chapter markers")));
        assert!(l.warnings.iter().any(|w| w.contains("at least")));
    }

    #[test]
    fn blank_titles_become_untitled() {
        use MarkerKind::*;
        let p = with_markers(&[(0, "  ", Chapter)]);
        assert_eq!(chapters(&p, None).to_text(), "0:00 Untitled\n");
    }

    #[test]
    fn control_characters_cannot_inject_lines() {
        use MarkerKind::*;
        let p = with_markers(&[(0, "A", Chapter), (10, "Line1\n0:05 Fake", Chapter)]);
        let text = chapters(&p, None).to_text();
        assert_eq!(text.lines().count(), 2, "{text:?}");
    }

    #[test]
    fn duplicates_and_late_chapters_are_skipped_with_warnings() {
        use MarkerKind::*;
        let mut p = with_markers(&[
            (0, "Intro", Chapter),
            (4, "Boss", Chapter),
            (4, "Dup", Chapter),
            (99999, "Late", Chapter),
        ]);
        p.clips.clear();
        p.clips.push(clip(10, V1, secs(0), secs(12)));
        let l = chapters(&p, None);
        assert_eq!(l.to_text(), "0:00 Intro\n0:04 Boss\n");
        assert!(
            l.warnings
                .iter()
                .any(|w| w.contains("Dup") && w.contains("same time"))
        );
        assert!(
            l.warnings
                .iter()
                .any(|w| w.contains("Late") && w.contains("past the end"))
        );
    }

    #[test]
    fn u09_chapters_printing_the_same_second_keep_the_first() {
        let mut p = with_markers(&[
            (0, "A", MarkerKind::Chapter),
            (8, "Three", MarkerKind::Chapter),
        ]);
        p.markers.push(crate::model::Marker {
            id: crate::model::MarkerId(200),
            at: Ns(8_500_000_000),
            name: "Half".into(),
            kind: MarkerKind::Chapter,
        });
        let l = chapters(&p, None);
        assert_eq!(l.to_text(), "0:00 A\n0:08 Three\n");
        assert!(
            l.warnings
                .iter()
                .any(|w| w.contains("Half") && w.contains("same time"))
        );
    }

    #[test]
    fn r22_the_inserted_intro_is_announced() {
        use MarkerKind::*;
        let p = with_markers(&[(60, "A", Chapter), (120, "B", Chapter)]);
        let l = chapters(&p, None);
        assert!(
            l.warnings
                .iter()
                .any(|w| w.contains("Intro") && w.contains("0:00")),
            "{:?}",
            l.warnings
        );
    }

    #[test]
    fn a_sub_second_first_chapter_moves_to_zero_instead_of_an_intro() {
        use MarkerKind::*;
        let mut p = with_markers(&[(4, "Mid", Chapter), (8, "End", Chapter)]);
        p.markers.push(crate::model::Marker {
            id: crate::model::MarkerId(200),
            at: Ns(500_000_000),
            name: "Early".into(),
            kind: Chapter,
        });
        let l = chapters(&p, None);
        assert_eq!(l.to_text(), "0:00 Early\n0:04 Mid\n0:08 End\n");
    }
}
