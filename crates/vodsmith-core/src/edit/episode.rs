//! `SetEpisode`: the project's series, episode number and subtitle.
//!
//! The command carries all three values; `None` clears a field. The inverse
//! restores the previous values, so title edits (`SetMetadata`) and episode
//! edits undo independently.

use crate::model::Project;

use super::{EditCommand, EditError};

pub const MAX_SUBTITLE: usize = 200;
pub const MAX_EPISODE: u32 = 9999;

pub(super) fn set_episode(
    p: &mut Project,
    series: Option<String>,
    episode: Option<u32>,
    subtitle: Option<String>,
) -> Result<EditCommand, EditError> {
    let series = series
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let subtitle = subtitle
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(reason) = series.as_deref().and_then(crate::series::check_series_id) {
        return Err(EditError::Invalid(reason.to_string()));
    }
    if let Some(e) = episode.filter(|e| !(1..=MAX_EPISODE).contains(e)) {
        return Err(EditError::Invalid(format!(
            "episode {e} is out of range (1 to {MAX_EPISODE})"
        )));
    }
    if let Some(n) = subtitle
        .as_ref()
        .map(|s| s.chars().count())
        .filter(|n| *n > MAX_SUBTITLE)
    {
        return Err(EditError::Invalid(format!(
            "the subtitle is too long ({n} characters, the limit is {MAX_SUBTITLE})"
        )));
    }
    if subtitle
        .as_ref()
        .is_some_and(|s| s.chars().any(char::is_control))
    {
        return Err(EditError::InvalidArgument(
            "the subtitle must not contain control characters (newlines, tabs)",
        ));
    }
    let m = &mut p.metadata;
    if m.series == series && m.episode == episode && m.subtitle == subtitle {
        return Err(EditError::Nothing(
            "series, episode and subtitle are unchanged".to_string(),
        ));
    }
    let inverse = EditCommand::SetEpisode {
        series: m.series.take(),
        episode: m.episode.take(),
        subtitle: m.subtitle.take(),
    };
    m.series = series;
    m.episode = episode;
    m.subtitle = subtitle;
    Ok(inverse)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    fn set(series: Option<&str>, episode: Option<u32>, subtitle: Option<&str>) -> EditCommand {
        EditCommand::SetEpisode {
            series: series.map(String::from),
            episode,
            subtitle: subtitle.map(String::from),
        }
    }

    #[test]
    fn round_trip_restores_all_three() {
        let mut p = project_with_assets();
        p.metadata.series = Some("old".into());
        p.metadata.episode = Some(1);
        p.metadata.subtitle = Some("first".into());
        let after = assert_round_trip(&p, set(Some("nj"), Some(2), Some(" second ")));
        assert_eq!(after.metadata.series.as_deref(), Some("nj"));
        assert_eq!(after.metadata.episode, Some(2));
        assert_eq!(after.metadata.subtitle.as_deref(), Some("second"));
        // Undo from an empty start too (clearing is the inverse).
        assert_round_trip(&project_with_assets(), set(Some("nj"), Some(1), None));
    }

    #[test]
    fn none_clears_and_title_is_untouched() {
        let mut p = project_with_assets();
        p.metadata.title = "keep".into();
        p.metadata.series = Some("nj".into());
        p.metadata.episode = Some(4);
        let after = assert_round_trip(&p, set(None, None, None));
        assert_eq!(after.metadata.series, None);
        assert_eq!(after.metadata.episode, None);
        assert_eq!(after.metadata.title, "keep");
    }

    #[test]
    fn records_author() {
        use crate::edit::Executor;
        use crate::model::Author;
        let mut p = project_with_assets();
        let applied =
            Executor::execute(&mut p, set(Some("nj"), Some(1), None), Author::Agent).unwrap();
        assert_eq!(applied.author, Author::Agent);
    }

    #[test]
    fn validation() {
        let p = project_with_assets();
        let fails = |cmd: EditCommand| cmd.apply(&mut p.clone()).unwrap_err();
        assert!(matches!(
            fails(set(None, None, None)),
            EditError::Nothing(_)
        ));
        assert!(matches!(
            fails(set(Some("Bad Id"), Some(1), None)),
            EditError::Invalid(_)
        ));
        assert!(matches!(
            fails(set(Some("nj"), Some(0), None)),
            EditError::Invalid(_)
        ));
        assert!(matches!(
            fails(set(Some("nj"), Some(10_000), None)),
            EditError::Invalid(_)
        ));
        assert!(matches!(
            fails(set(Some("nj"), Some(1), Some("a\nb"))),
            EditError::InvalidArgument(_)
        ));
        assert!(matches!(
            fails(set(
                Some("nj"),
                Some(1),
                Some(&"x".repeat(MAX_SUBTITLE + 1))
            )),
            EditError::Invalid(_)
        ));
    }
}
