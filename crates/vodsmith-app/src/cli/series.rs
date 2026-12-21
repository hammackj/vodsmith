//! `vodsmith series list|add|edit`: the series library, one
//! `series.vodsmith.json` per series folder under the library root. This is
//! user data, not project state, so it never goes through the editor.

use anyhow::Result;
use clap::{Args, Subcommand};
use vodsmith_core::series::Series;
use vodsmith_media::logos::{self, LogoKind};
use vodsmith_media::series::{PatternUpdate, SeriesList, apply_pattern_updates, pattern_updates};

use super::{Common, bad_request, print_json};

#[derive(Subcommand)]
pub enum SeriesCmd {
    /// List the series.
    List,
    /// Add a series.
    Add {
        /// Stable key used in file names: lowercase letters, digits, `_`, `-`.
        id: String,
        /// Display name, e.g. "Testchar's Journey".
        #[arg(long)]
        name: String,
        #[command(flatten)]
        fields: SeriesFields,
    },
    /// Change a series. An empty value clears an optional field.
    Edit {
        id: String,
        /// New display name.
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        fields: SeriesFields,
        /// After changing the title pattern, also retitle the episodes whose
        /// title still equals the old pattern's output (one undoable
        /// `SetMetadata` each). Without it they are only listed. Episodes
        /// open in an editor are skipped.
        #[arg(long)]
        apply: bool,
    },
    /// Retitle the episodes whose title equals what `--old-pattern` gives
    /// to what the series' current pattern gives (the follow-up to
    /// `series edit --title-pattern` without `--apply`). Lists them unless
    /// `--apply`.
    Retitle {
        id: String,
        /// The pattern the episodes were titled with.
        #[arg(long)]
        old_pattern: String,
        #[arg(long)]
        apply: bool,
    },
    /// Set or clear the series logo and the game logo (PNG, JPG or WebP).
    /// The file is copied into the series folder.
    Logo {
        id: String,
        /// Image to use as the series logo.
        #[arg(long, value_name = "FILE")]
        series_logo: Option<std::path::PathBuf>,
        /// Image to use as the game logo.
        #[arg(long, value_name = "FILE")]
        game_logo: Option<std::path::PathBuf>,
        /// Remove a logo: `series` or `game` (repeatable).
        #[arg(long, value_name = "series|game", value_parser = ["series", "game"])]
        clear: Vec<String>,
        /// Add another series logo (repeatable): episodes pick one with
        /// `vodsmith episode --series-logo N` (logo 1 is the series logo).
        #[arg(long, value_name = "FILE")]
        add_series_logo: Vec<std::path::PathBuf>,
        /// Remove series logo N (2 or more); the ones after it move up.
        #[arg(long, value_name = "N")]
        remove_series_logo: Option<u32>,
    },
}

#[derive(Args, Default)]
pub struct SeriesFields {
    /// Game: `eq`, `eql`, `wow`, ... (picks the log parser and folder).
    #[arg(long)]
    pub game: Option<String>,
    /// Thumbnail file that episode 1 starts from.
    #[arg(long)]
    pub thumbnail_template: Option<String>,
    /// Title pattern. Placeholders: {series}, {ep}, {ep:0N}, {subtitle}
    /// (also {ep_title}, {title}) and {game}. Unknown ones are refused.
    #[arg(long)]
    pub title_pattern: Option<String>,
    /// Last finished episode (the next project defaults to this + 1).
    #[arg(long)]
    pub last_episode: Option<u32>,
    /// Default character for log matching.
    #[arg(long)]
    pub log_character: Option<String>,
    /// Text added under every episode's own description (playlist,
    /// members and social links), with the title pattern's placeholders.
    /// `\n` starts a new line; an empty value clears it (then the global
    /// default from Settings is used).
    #[arg(long)]
    pub default_description: Option<String>,
    /// Tags every episode gets on top of its own, comma separated; empty
    /// clears them.
    #[arg(long)]
    pub default_tags: Option<String>,
    /// The YouTube playlist uploads of its episodes go in: its id or link
    /// (`vodsmith youtube playlists` lists them); empty clears it.
    #[arg(long, value_parser = playlist_arg)]
    pub playlist: Option<String>,
    /// The playlist for its shorts, like --playlist.
    #[arg(long, value_parser = playlist_arg)]
    pub shorts_playlist: Option<String>,
    /// The YouTube channel its videos upload to: its id from `vodsmith
    /// youtube channels`; empty uses the default channel.
    #[arg(long, value_parser = channel_arg, value_name = "ID")]
    pub youtube_channel: Option<String>,
}

/// A channel id; "" (the default channel) stays "".
pub(super) fn channel_arg(s: &str) -> std::result::Result<String, String> {
    let s = s.trim();
    if s.is_empty() || vodsmith_api::youtube::channels::valid_id(s) {
        Ok(s.to_string())
    } else {
        Err(format!(
            "{s:?} is not a channel id (`vodsmith youtube channels` lists them)"
        ))
    }
}

/// A playlist id or link; "" (clear) stays "".
fn playlist_arg(s: &str) -> std::result::Result<String, String> {
    if s.trim().is_empty() {
        return Ok(String::new());
    }
    vodsmith_api::youtube::channel::playlist_id_of(s)
        .ok_or_else(|| format!("{s:?} is not a playlist id or link"))
}

impl SeriesFields {
    fn apply(self, s: &mut Series) {
        let opt = |v: Option<String>, old: &mut Option<String>| {
            if let Some(v) = v {
                *old = Some(v.trim().to_string()).filter(|v| !v.is_empty());
            }
        };
        opt(self.game, &mut s.game);
        // Stored absolute: the editor and the CLI run in different folders.
        let template = self.thumbnail_template.map(|t| {
            let t = t.trim();
            if t.is_empty() {
                String::new()
            } else {
                std::path::absolute(t).map_or_else(|_| t.to_string(), |p| p.display().to_string())
            }
        });
        opt(template, &mut s.thumbnail_template);
        opt(self.title_pattern, &mut s.title_pattern);
        opt(self.log_character, &mut s.log_character);
        opt(self.playlist, &mut s.playlist);
        opt(self.shorts_playlist, &mut s.shorts_playlist);
        opt(self.youtube_channel, &mut s.youtube_channel);
        if let Some(n) = self.last_episode {
            s.last_episode = n;
        }
        if let Some(d) = self.default_description {
            let d = d.replace("\\n", "\n");
            s.default_description = Some(d.trim().to_string()).filter(|d| !d.is_empty());
        }
        if let Some(t) = self.default_tags {
            let list: Vec<String> = t.split(',').map(String::from).collect();
            s.default_tags = vodsmith_core::outputs::description::merge_tags([&list[..]]);
        }
    }
}

fn media_err(e: vodsmith_media::MediaError) -> anyhow::Error {
    match e {
        vodsmith_media::MediaError::Invalid(m) => bad_request(m),
        e => e.into(),
    }
}

pub fn run(cmd: SeriesCmd, common: &Common) -> Result<()> {
    let mut list = SeriesList::load_default().map_err(media_err)?;
    match cmd {
        SeriesCmd::List => {
            if common.json {
                return print_json(&list.series);
            }
            if list.series.is_empty() {
                println!("no series yet; add one with `vodsmith series add <id> --name <name>`");
            }
            for s in &list.series {
                println!(
                    "{:<24} {}  (last episode {}{})",
                    s.id,
                    s.name,
                    s.last_episode,
                    s.game
                        .as_deref()
                        .map(|g| format!(", game {g}"))
                        .unwrap_or_default()
                );
            }
            Ok(())
        }
        SeriesCmd::Add { id, name, fields } => {
            let mut s = Series {
                id,
                name,
                ..Default::default()
            };
            fields.apply(&mut s);
            list.add(s.clone()).map_err(media_err)?;
            // A second series of a game starts with the game's logo.
            if let Err(e) = logos::inherit_game_logo(&mut list, &s.id) {
                tracing::warn!("could not copy the game logo: {e}");
            }
            let s = list.get(&s.id).expect("just added").clone();
            show(&s, common, "added")
        }
        SeriesCmd::Edit {
            id,
            name,
            fields,
            apply,
        } => {
            let before = list.get(&id).cloned();
            list.edit(&id, |s| {
                if let Some(n) = name {
                    s.name = n;
                }
                fields.apply(s);
            })
            .map_err(media_err)?;
            let s = list.get(&id).expect("just edited").clone();
            let updates = match &before {
                Some(old) if old.title_pattern != s.title_pattern => {
                    pattern_updates(&list, old, &s)
                }
                _ => Vec::new(),
            };
            if apply && !updates.is_empty() {
                let results = apply_pattern_updates(&updates);
                show_retitled("updated", &s, &updates, Some(&results), common)
            } else {
                show_retitled("updated", &s, &updates, None, common)
            }
        }
        SeriesCmd::Retitle {
            id,
            old_pattern,
            apply,
        } => {
            let s = list
                .get(&id)
                .cloned()
                .ok_or_else(|| bad_request(format!("no series {id:?}")))?;
            let old = Series {
                title_pattern: Some(old_pattern).filter(|p| !p.trim().is_empty()),
                ..s.clone()
            };
            let updates = pattern_updates(&list, &old, &s);
            let results = (apply && !updates.is_empty()).then(|| apply_pattern_updates(&updates));
            show_retitled("checked", &s, &updates, results.as_deref(), common)
        }
        SeriesCmd::Logo {
            id,
            series_logo,
            game_logo,
            clear,
            add_series_logo,
            remove_series_logo,
        } => {
            let kinds: Vec<LogoKind> = clear.iter().filter_map(|k| LogoKind::parse(k)).collect();
            let more = !add_series_logo.is_empty() || remove_series_logo.is_some();
            if series_logo.is_some() || game_logo.is_some() || !kinds.is_empty() || !more {
                logos::apply(
                    &mut list,
                    &id,
                    series_logo.as_deref(),
                    game_logo.as_deref(),
                    &kinds,
                )
                .map_err(media_err)?;
            }
            if let Some(n) = remove_series_logo {
                logos::remove_alt(&mut list, &id, n).map_err(media_err)?;
            }
            for src in &add_series_logo {
                logos::add_alt(&mut list, &id, src).map_err(media_err)?;
            }
            let s = list
                .get(&id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("no series {id:?}"))?;
            show(&s, common, "updated")
        }
    }
}

fn show(s: &Series, common: &Common, verb: &str) -> Result<()> {
    if common.json {
        return print_json(s);
    }
    println!("{verb} series {} ({})", s.id, s.name);
    playlist_lines(s);
    Ok(())
}

fn playlist_lines(s: &Series) {
    if let Some(l) = &s.playlist {
        println!("  playlist:        {l}");
    }
    if let Some(l) = &s.shorts_playlist {
        println!("  shorts playlist: {l}");
    }
}

/// Prints the edited series, then the episodes that follow the old pattern
/// and what happened to them. In `--json` mode the series stays the only
/// output when nothing is affected.
fn show_retitled(
    verb: &str,
    s: &Series,
    updates: &[PatternUpdate],
    results: Option<&[vodsmith_media::Result<()>]>,
    common: &Common,
) -> Result<()> {
    if common.json {
        if updates.is_empty() {
            return print_json(s);
        }
        let episodes: Vec<_> = updates
            .iter()
            .enumerate()
            .map(|(i, u)| {
                let state = match results.map(|r| &r[i]) {
                    None => "pending".to_string(),
                    Some(Ok(())) => "updated".to_string(),
                    Some(Err(e)) => format!("skipped: {e}"),
                };
                serde_json::json!({
                    "episode": u.episode, "from": u.from, "to": u.to, "state": state,
                })
            })
            .collect();
        return print_json(&serde_json::json!({"series": s, "episodes": episodes}));
    }
    println!("{verb} series {} ({})", s.id, s.name);
    playlist_lines(s);
    for (i, u) in updates.iter().enumerate() {
        let note = match results.map(|r| &r[i]) {
            None => String::new(),
            Some(Ok(())) => " [updated]".to_string(),
            Some(Err(e)) => format!(" [skipped: {e}]"),
        };
        println!("  episode {}: {:?} -> {:?}{note}", u.episode, u.from, u.to);
    }
    if results.is_none() && !updates.is_empty() {
        println!(
            "not retitled yet: vodsmith series retitle {} --old-pattern '<the old pattern>' --apply",
            s.id
        );
    }
    Ok(())
}
