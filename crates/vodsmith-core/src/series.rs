//! Series and episode helpers: the series record stored in the
//! user's `series.json`, title-pattern expansion and file names.
//!
//! The list itself is user config (the media crate reads and writes the
//! file); this module is pure so the title rules are testable here.

use serde::{Deserialize, Serialize};

use crate::edit::EditCommand;
use crate::model::VideoMetadata;

/// One entry of `series.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Series {
    /// Stable key, used in file names: lowercase letters, digits, `_`, `-`.
    pub id: String,
    /// Display name.
    pub name: String,
    /// `eq`, `eql`, `wow`, ... picks the log parser and folder.
    pub game: Option<String>,
    /// Base thumbnail file for episode 1.
    pub thumbnail_template: Option<String>,
    /// Title pattern, see [`TITLE_PLACEHOLDERS`].
    pub title_pattern: Option<String>,
    /// Highest episode rendered or exported so far; the next default is +1.
    pub last_episode: u32,
    /// Thumbnail file of the last exported episode.
    pub last_episode_kra: Option<String>,
    /// Default character for log matching.
    pub log_character: Option<String>,
    /// Series logo file, relative to the series folder (`logos/series.png`).
    /// Set by attaching a logo, not by hand.
    pub series_logo: Option<String>,
    /// More series logos (`logos/series-2.png`, ...), so episodes can
    /// alternate: an episode picks one with `VideoMetadata::series_logo`
    /// (logo 1 is `series_logo`, logo 2 the first of these).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub series_logo_alts: Vec<String>,
    /// Game logo file, relative to the series folder (`logos/game.png`).
    pub game_logo: Option<String>,
    /// The thumbnail template; `None` until one is chosen.
    pub thumbnail_layout: Option<crate::thumblayout::ThumbLayout>,
    /// Intro clip: a file name in the series' `assets/video/`.
    pub intro: Option<String>,
    /// Outro clip, like `intro`.
    pub outro: Option<String>,
    /// The library outro (its id) this series chose.
    /// Exclusive with `outro`: setting one clears the other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outro_link: Option<String>,
    /// The transition between the intro or outro and the footage.
    pub intro_transition: Option<crate::model::BookendTransition>,
    /// Transcript keywords tagged in this series' episodes, on
    /// top of the global list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// Where the logo and captions go in this series' short videos, saved
    /// from one the user arranged; `None` is the built-in layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_layout: Option<ShortLayout>,
    /// Standing text added under each episode's own description (playlist,
    /// members and social links), with the title pattern's placeholders.
    /// `None` uses the global default description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_description: Option<String>,
    /// Tags every episode gets on top of its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub default_tags: Vec<String>,
    /// The YouTube playlist (its id, `PL...`) an upload of an episode is
    /// added to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist: Option<String>,
    /// The playlist for the series' shorts; `None` leaves shorts out of
    /// playlists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shorts_playlist: Option<String>,
    /// The YouTube channel (its id in VODsmith's channel list) the series'
    /// videos upload to; `None` is the default channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub youtube_channel: Option<String>,
}

/// The layout of a short video (`crate::shortvideo`): the logo's place and
/// the captions' style. A part left out keeps the built-in one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ShortLayout {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logo: Option<crate::model::OverlayPlace>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caption: Option<crate::model::TitleStyle>,
}

impl Series {
    /// Every series logo, logo 1 (`series_logo`) first. Empty without one.
    pub fn series_logos(&self) -> Vec<&str> {
        self.series_logo
            .iter()
            .chain(&self.series_logo_alts)
            .map(String::as_str)
            .collect()
    }

    /// This series as an episode that chose series logo `number` (from 1)
    /// sees it: that logo as `series_logo`. Logo 1, `None` or a number with
    /// no logo leave it as it is.
    pub fn with_series_logo(&self, number: Option<u32>) -> Series {
        let mut s = self.clone();
        let pick = number
            .filter(|n| *n >= 2)
            .and_then(|n| self.series_logo_alts.get(n as usize - 2));
        if let Some(file) = pick {
            s.series_logo = Some(file.clone());
        }
        s
    }

    /// The episode a new project in this series defaults to.
    pub fn next_episode(&self) -> u32 {
        self.last_episode.saturating_add(1)
    }
}

/// Built-in display names for short game ids, matched case-insensitively.
///
/// `eq` and `eql` are also the ids the game log support uses (see
/// `vodsmith_media::logfind`), so a series whose game is one of them gets log
/// matching and a readable name. Any other game is shown exactly as typed in
/// the series' Game field, so a series can simply use the full name (e.g.
/// `Diablo IV`) and needs no entry here.
pub const KNOWN_GAMES: &[(&str, &str)] = &[
    ("eq", "EverQuest"),
    ("eql", "EverQuest Legends"),
    ("wow", "World of Warcraft"),
];

/// The name to show for a game id: the [`KNOWN_GAMES`] name of a short id
/// (`eq` is "EverQuest"), else the id as it is (trimmed).
pub fn game_display_name(id: &str) -> String {
    let id = id.trim();
    KNOWN_GAMES
        .iter()
        .find(|(short, _)| short.eq_ignore_ascii_case(id))
        .map_or_else(|| id.to_string(), |(_, name)| (*name).to_string())
}

/// Why a series id is unusable, or `None` when it is fine.
pub fn check_series_id(id: &str) -> Option<&'static str> {
    if id.is_empty() {
        Some("the series id is empty")
    } else if id.len() > 64 {
        Some("the series id is longer than 64 characters")
    } else if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        Some("the series id may only use lowercase letters, digits, '_' and '-'")
    } else {
        None
    }
}

/// The placeholders a title pattern may use, for messages and the dialog.
pub const TITLE_PLACEHOLDERS: &str = "{ep_title} (the episode title; also {title}, {subtitle}), {series}, {ep}, {ep:0N} (zero-padded to N digits), {game}";

/// Separators dropped next to a placeholder that expands to nothing.
const SEPARATORS: [&str; 5] = [" - ", " \u{2013} ", " | ", ": ", " #"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ph {
    Series,
    Ep(usize),
    Subtitle,
    Game,
}

enum Tok<'a> {
    Lit(&'a str),
    Ph(Ph),
    /// A `{...}` that is not a placeholder (kept as text when expanding).
    Unknown(&'a str),
}

fn placeholder(name: &str) -> Option<Ph> {
    match name {
        "series" => Some(Ph::Series),
        "ep" => Some(Ph::Ep(0)),
        "subtitle" | "ep_title" | "title" => Some(Ph::Subtitle),
        "game" => Some(Ph::Game),
        _ => {
            let width = name.strip_prefix("ep:0")?;
            let n: usize = width.parse().ok().filter(|n| (1..=9).contains(n))?;
            Some(Ph::Ep(n))
        }
    }
}

fn tokens(pattern: &str) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        let Some(len) = rest[open..].find('}') else {
            break;
        };
        if open > 0 {
            out.push(Tok::Lit(&rest[..open]));
        }
        let body = &rest[open + 1..open + len];
        out.push(match placeholder(body) {
            Some(p) => Tok::Ph(p),
            None => Tok::Unknown(&rest[open..=open + len]),
        });
        rest = &rest[open + len + 1..];
    }
    if !rest.is_empty() {
        out.push(Tok::Lit(rest));
    }
    out
}

/// Why `pattern` cannot be saved: it uses a `{...}` that is not a
/// placeholder. The message lists the valid ones.
pub fn check_title_pattern(pattern: &str) -> Result<(), String> {
    let bad: Vec<&str> = tokens(pattern)
        .into_iter()
        .filter_map(|t| match t {
            Tok::Unknown(u) => Some(u),
            _ => None,
        })
        .collect();
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "unknown placeholder {} in the title pattern; use {}",
            bad.join(", "),
            TITLE_PLACEHOLDERS
        ))
    }
}

/// Fills the placeholders in `pattern`: `{series}`, `{ep}` (`{ep:03}` pads
/// to 3 digits), `{subtitle}` (aliases `{ep_title}`, `{title}`) and `{game}`
/// (the game's display name). Surrounding whitespace is trimmed.
///
/// A placeholder that expands to nothing (no episode, no subtitle) takes the
/// separator next to it along: the one before it (` - `, ` – `, ` | `,
/// `: `, or ` #` before `{ep}`); when nothing but empty values precede it,
/// the one after it instead. `{subtitle} - {series} - {ep}` without a
/// subtitle is `Series - 35`. An unknown `{...}` is left as typed.
pub fn expand_title_pattern(
    pattern: &str,
    series_name: &str,
    game: Option<&str>,
    episode: Option<u32>,
    subtitle: Option<&str>,
) -> String {
    let mut out = String::new();
    // Nothing real written yet, so a separator after an empty value goes.
    let mut strip_next = false;
    for t in tokens(pattern) {
        let value = match t {
            Tok::Lit(l) | Tok::Unknown(l) => {
                let mut l = l;
                if strip_next {
                    if let Some(sep) = SEPARATORS.iter().find(|s| l.starts_with(**s)) {
                        l = &l[sep.len()..];
                    }
                    strip_next = false;
                }
                out.push_str(l);
                continue;
            }
            Tok::Ph(Ph::Series) => series_name.trim().to_string(),
            Tok::Ph(Ph::Ep(w)) => episode.map(|e| format!("{e:0w$}")).unwrap_or_default(),
            Tok::Ph(Ph::Subtitle) => subtitle.unwrap_or_default().trim().to_string(),
            Tok::Ph(Ph::Game) => game.map(game_display_name).unwrap_or_default(),
        };
        if !value.is_empty() {
            out.push_str(&value);
            strip_next = false;
        } else if out.trim().is_empty() {
            out.clear();
            strip_next = true;
        } else {
            let is_ep = matches!(t, Tok::Ph(Ph::Ep(_)));
            if let Some(sep) = SEPARATORS
                .iter()
                .find(|s| out.ends_with(**s) && (**s != " #" || is_ep))
            {
                out.truncate(out.len() - sep.len());
            }
        }
    }
    out.trim().to_string()
}

/// Fills the title pattern's placeholders in a longer text (a default
/// description): plain substitution, line breaks and separators kept, so an
/// empty value leaves nothing. An unknown `{...}` is left as typed.
pub fn expand_text(template: &str, series: Option<&Series>, meta: &VideoMetadata) -> String {
    let mut out = String::new();
    for t in tokens(template) {
        match t {
            Tok::Lit(l) | Tok::Unknown(l) => out.push_str(l),
            Tok::Ph(Ph::Series) => out.push_str(series.map_or("", |s| s.name.trim())),
            Tok::Ph(Ph::Ep(w)) => {
                if let Some(e) = meta.episode {
                    out.push_str(&format!("{e:0w$}"));
                }
            }
            Tok::Ph(Ph::Subtitle) => out.push_str(meta.subtitle.as_deref().unwrap_or("").trim()),
            Tok::Ph(Ph::Game) => {
                if let Some(g) = series.and_then(|s| s.game.as_deref()) {
                    out.push_str(&game_display_name(g));
                }
            }
        }
    }
    out
}

/// The title the pattern gives for this project's series, episode and
/// subtitle. `None` when no series is set, the series is unknown or it has no
/// pattern.
pub fn generated_title(series: &[Series], meta: &VideoMetadata) -> Option<String> {
    let id = meta.series.as_deref()?;
    let s = series.iter().find(|s| s.id == id)?;
    series_title(s, meta)
}

/// The title `s`'s pattern gives for `meta`'s episode and subtitle. `None`
/// when the series has no pattern or the result is empty.
pub fn series_title(s: &Series, meta: &VideoMetadata) -> Option<String> {
    let pattern = s
        .title_pattern
        .as_deref()
        .filter(|p| !p.trim().is_empty())?;
    let t = expand_title_pattern(
        pattern,
        &s.name,
        s.game.as_deref(),
        meta.episode,
        meta.subtitle.as_deref(),
    );
    (!t.is_empty()).then_some(t)
}

/// The title an episode should get when its series' pattern changes from
/// `old` to `new`: the new pattern's output, but only when the title still
/// equals what the old pattern gave (a hand-edited title stays) and differs
/// from the new one.
pub fn retitle_for_new_pattern(old: &Series, new: &Series, meta: &VideoMetadata) -> Option<String> {
    let before = series_title(old, meta)?;
    let after = series_title(new, meta)?;
    (meta.title == before && after != before).then_some(after)
}

/// The title to set after the series, episode or subtitle changed from `old`
/// to `new`, or `None` to leave the title alone. The title follows the
/// pattern only while it is empty or still equals the title generated for
/// `old`; a hand-edited title stays.
pub fn follow_title(
    series: &[Series],
    current_title: &str,
    old: &VideoMetadata,
    new: &VideoMetadata,
) -> Option<String> {
    let generated = generated_title(series, new)?;
    let follows = current_title.is_empty()
        || generated_title(series, old).is_some_and(|g| g == current_title);
    (follows && generated != current_title).then_some(generated)
}

/// Default render file name: `<series_id>-<NN>.mp4` (at least two digits).
pub fn render_file_name(series_id: &str, episode: u32) -> String {
    format!("{series_id}-{episode:02}.mp4")
}

/// Default render name of an episode's short video, without
/// `.mp4`: `<series_id>-<NN>-short<MM>`.
pub fn short_render_name(series_id: &str, episode: u32, short: u32) -> String {
    format!("{series_id}-{episode:02}-short{short:02}")
}

/// The default render name for a project, when it has a series.
pub fn default_render_name(meta: &VideoMetadata) -> Option<String> {
    let id = meta.series.as_deref()?;
    Some(render_file_name(id, meta.episode?))
}

/// The counter after a completed render or thumbnail export:
/// `max(last, episode)`. It never moves down.
pub fn bumped_last_episode(last: u32, episode: u32) -> u32 {
    last.max(episode)
}

/// The new `(series, episode, subtitle)` after a partial update. `None`
/// leaves a field as it is; an empty string (or episode `0`) clears it.
pub fn merge_episode_update(
    meta: &VideoMetadata,
    series: Option<&str>,
    episode: Option<u32>,
    subtitle: Option<&str>,
) -> (Option<String>, Option<u32>, Option<String>) {
    let text = |new: Option<&str>, old: &Option<String>| match new {
        Some(t) => Some(t.trim().to_string()).filter(|t| !t.is_empty()),
        None => old.clone(),
    };
    (
        text(series, &meta.series),
        match episode {
            Some(0) => None,
            Some(e) => Some(e),
            None => meta.episode,
        },
        text(subtitle, &meta.subtitle),
    )
}

/// The command that sets the series, episode and subtitle to the given
/// values and lets the title follow the series' pattern (see
/// [`follow_title`]). One `SetEpisode`, plus a `SetMetadata` in a `Batch`
/// when the title changes, so it is one undo step.
pub fn set_episode_command(
    list: &[Series],
    meta: &VideoMetadata,
    series: Option<String>,
    episode: Option<u32>,
    subtitle: Option<String>,
) -> EditCommand {
    let clean = |s: Option<String>| s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let (series, subtitle) = (clean(series), clean(subtitle));
    let mut new = meta.clone();
    new.series = series.clone();
    new.episode = episode;
    new.subtitle = subtitle.clone();
    let set = EditCommand::SetEpisode {
        series,
        episode,
        subtitle,
    };
    match follow_title(list, &meta.title, meta, &new) {
        Some(title) => EditCommand::Batch {
            commands: vec![
                set,
                EditCommand::SetMetadata {
                    title: Some(title),
                    description: None,
                    tags: None,
                },
            ],
        },
        None => set,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series() -> Vec<Series> {
        vec![Series {
            id: "nj".into(),
            name: "Testchar's Journey".into(),
            title_pattern: Some("{series} #{ep}: {subtitle}".into()),
            ..Default::default()
        }]
    }

    fn meta(ep: u32, sub: Option<&str>) -> VideoMetadata {
        VideoMetadata {
            series: Some("nj".into()),
            episode: Some(ep),
            subtitle: sub.map(String::from),
            ..Default::default()
        }
    }

    #[test]
    fn game_names_are_friendly_and_unknown_ids_pass_through() {
        assert_eq!(game_display_name("eq"), "EverQuest");
        assert_eq!(game_display_name("EQL"), "EverQuest Legends");
        assert_eq!(game_display_name("wow"), "World of Warcraft");
        assert_eq!(game_display_name("diablo4"), "diablo4");
    }

    #[test]
    fn pattern_expands_placeholders() {
        assert_eq!(
            expand_title_pattern("{series} #{ep} {subtitle}", "S", None, Some(4), Some("Hi")),
            "S #4 Hi"
        );
        assert_eq!(
            expand_title_pattern("Ep {ep} {subtitle}", "S", None, Some(4), None),
            "Ep 4"
        );
    }

    fn x(p: &str, ep: Option<u32>, sub: Option<&str>) -> String {
        expand_title_pattern(p, "Adventures of Testchar", Some("eq"), ep, sub)
    }

    #[test]
    fn the_default_pattern_and_aliases_expand_like_subtitle() {
        let want = "Dead End - Adventures of Testchar - 35";
        for alias in ["ep_title", "subtitle", "title"] {
            let p = format!("{{{alias}}} - {{series}} - {{ep}}");
            assert_eq!(x(&p, Some(35), Some("Dead End")), want);
        }
        assert_eq!(x("{game}: {ep:03}", Some(35), None), "EverQuest: 035");
        assert_eq!(x("{ep:03}", Some(1234), None), "1234");
        assert_eq!(x("{ep:02}", None, None), "");
    }

    #[test]
    fn empty_values_drop_their_separator() {
        let p = "{subtitle} - {series} - {ep}";
        let s = "Adventures of Testchar";
        assert_eq!(x(p, Some(35), None), format!("{s} - 35"));
        assert_eq!(x(p, None, None), s);
        assert_eq!(
            x("{series} - {subtitle} - {ep}", Some(3), None),
            format!("{s} - 3")
        );
        assert_eq!(x("{series} \u{2013} {subtitle}", None, None), s);
        assert_eq!(x("{series} | {subtitle}", None, None), s);
        assert_eq!(
            x("{series} #{ep}: {subtitle}", Some(4), None),
            format!("{s} #4")
        );
        assert_eq!(
            x("{series} #{ep}: {subtitle}", None, Some("Hi")),
            format!("{s}: Hi")
        );
        assert_eq!(x("{subtitle}: {series}", None, None), s);
        // " #" only goes with an empty {ep}.
        assert_eq!(x("{series} #{subtitle}", None, None), format!("{s} #"));
        assert_eq!(x("{subtitle} - {ep} - {series}", None, None), s);
    }

    #[test]
    fn unknown_placeholders_are_refused_but_still_expand() {
        assert!(check_title_pattern("{ep_title} - {series} - {ep:03} {game}").is_ok());
        let e = check_title_pattern("{foo} - {series} {ep:x}").unwrap_err();
        assert!(
            e.contains("{foo}") && e.contains("{ep:x}") && e.contains("{ep_title}"),
            "{e}"
        );
        assert!(check_title_pattern("{ep:00}").is_err());
        assert!(check_title_pattern("no braces { open").is_ok());
        assert_eq!(x("{foo} {ep}", Some(2), None), "{foo} 2");
    }

    #[test]
    fn pattern_change_retitles_only_followers() {
        let old = Series {
            title_pattern: Some("{series} #{ep}".into()),
            ..series()[0].clone()
        };
        let new = Series {
            title_pattern: Some("{subtitle} - {series} - {ep}".into()),
            ..old.clone()
        };
        let mut m = meta(2, Some("Hi"));
        m.title = "Testchar's Journey #2".into();
        assert_eq!(
            retitle_for_new_pattern(&old, &new, &m).as_deref(),
            Some("Hi - Testchar's Journey - 2")
        );
        m.title = "By hand".into();
        assert_eq!(retitle_for_new_pattern(&old, &new, &m), None);
        m.title = "Testchar's Journey #2".into();
        assert_eq!(retitle_for_new_pattern(&old, &old, &m), None);
    }

    #[test]
    fn title_follows_only_while_empty_or_generated() {
        let s = series();
        let old = meta(1, Some("A"));
        let new = meta(2, Some("A"));
        assert_eq!(
            follow_title(&s, "", &old, &new).as_deref(),
            Some("Testchar's Journey #2: A")
        );
        assert_eq!(
            follow_title(&s, "Testchar's Journey #1: A", &old, &new).as_deref(),
            Some("Testchar's Journey #2: A")
        );
        assert_eq!(follow_title(&s, "My own title", &old, &new), None);
        // Already up to date, unknown series, no pattern.
        assert_eq!(
            follow_title(&s, "Testchar's Journey #2: A", &old, &new),
            None
        );
        let mut other = new.clone();
        other.series = Some("zz".into());
        assert_eq!(follow_title(&s, "", &old, &other), None);
    }

    #[test]
    fn file_names_and_counter() {
        assert_eq!(render_file_name("nj", 3), "nj-03.mp4");
        assert_eq!(render_file_name("nj", 123), "nj-123.mp4");
        assert_eq!(short_render_name("nj", 2, 1), "nj-02-short01");
        assert_eq!(
            default_render_name(&meta(7, None)).as_deref(),
            Some("nj-07.mp4")
        );
        assert_eq!(default_render_name(&VideoMetadata::default()), None);
        assert_eq!(bumped_last_episode(5, 3), 5);
        assert_eq!(bumped_last_episode(2, 3), 3);
    }

    #[test]
    fn partial_update_merges() {
        let m = meta(2, Some("A"));
        assert_eq!(
            merge_episode_update(&m, None, Some(5), None),
            (Some("nj".into()), Some(5), Some("A".into()))
        );
        assert_eq!(
            merge_episode_update(&m, Some(""), Some(0), Some(" ")),
            (None, None, None)
        );
    }

    #[test]
    fn command_sets_title_in_the_same_step() {
        use crate::testutil::*;
        let s = series();
        let mut p = project_with_assets();
        // Empty title: the pattern fills it.
        let cmd = set_episode_command(
            &s,
            &p.metadata,
            Some("nj".into()),
            Some(1),
            Some("Hi".into()),
        );
        let after = assert_round_trip(&p, cmd);
        assert_eq!(after.metadata.title, "Testchar's Journey #1: Hi");
        assert_eq!(after.metadata.episode, Some(1));
        // A hand-edited title is kept.
        p.metadata.title = "My title".into();
        let cmd = set_episode_command(&s, &p.metadata, Some("nj".into()), Some(1), None);
        let after = assert_round_trip(&p, cmd);
        assert_eq!(after.metadata.title, "My title");
    }

    #[test]
    fn ids() {
        assert_eq!(check_series_id("testchars_journey"), None);
        assert!(check_series_id("Bad Id").is_some());
        assert!(check_series_id("").is_some());
    }
}
