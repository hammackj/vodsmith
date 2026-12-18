//! `vodsmith episode [--series ID] [--number N] [--subtitle S]`: show or set
//! the project's series, episode and subtitle, and `vodsmith episode
//! new --series ID`: create the next episode folder in the series library.
//!
//! Setting runs `SetEpisode` (through the running editor when there is one).
//! The title follows the series' pattern while it is empty or still the
//! generated one. An empty `--series`/`--subtitle` (or `--number 0`) clears
//! the field.

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use serde::Serialize;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ProjectSettings};
use vodsmith_core::series::{
    default_render_name, generated_title, merge_episode_update, set_episode_command,
};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::time::FrameRate;
use vodsmith_media::series::SeriesList;

use super::{Common, WriteOpts, bad_request, execute, print_json, project, snapshot};

#[derive(Subcommand)]
pub enum EpisodeSub {
    /// Create the next episode of a series: the folder
    /// `<library>/<series>/episodes/ep<NNN>`, a project in it with the series,
    /// episode and subtitle set, and print its path.
    New {
        /// Series id (see `vodsmith series list`).
        #[arg(long)]
        series: String,
        /// Episode number. Default: one more than the series' last episode
        /// and its highest existing episode folder.
        #[arg(long)]
        number: Option<u32>,
        /// Episode subtitle.
        #[arg(long)]
        subtitle: Option<String>,
    },
}

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct EpisodeArgs {
    #[command(subcommand)]
    pub sub: Option<EpisodeSub>,
    /// Series id (see `vodsmith series list`). Empty clears it.
    #[arg(long)]
    pub series: Option<String>,
    /// Episode number. 0 clears it.
    #[arg(long)]
    pub number: Option<u32>,
    /// Episode subtitle. Empty clears it.
    #[arg(long)]
    pub subtitle: Option<String>,
    /// Which of the series' logos the episode uses (thumbnail and shorts),
    /// from 1; 1 is the series logo.
    #[arg(long, value_name = "N")]
    pub series_logo: Option<u32>,
    /// Link to the video's written guide (`https://...`); the description
    /// gets a "Written guide:" line with it. Empty clears it.
    #[arg(long, value_name = "URL")]
    pub guide_url: Option<String>,
    /// The YouTube channel the video uploads to (its id from `vodsmith
    /// youtube channels`) instead of its series' or the default one. Empty
    /// clears it.
    #[arg(long, value_name = "ID", value_parser = super::series::channel_arg)]
    pub youtube_channel: Option<String>,
    /// A title idea for the user to pick on the series page or in the
    /// Episode panel; repeat it, best first. For an episode of a
    /// series give only the episode title (the subtitle). Replaces the ideas
    /// already there.
    #[arg(long, value_name = "TITLE")]
    pub title_idea: Vec<String>,
    /// Clear the episode's title ideas.
    #[arg(long, conflicts_with = "title_idea")]
    pub clear_title_ideas: bool,
    #[command(flatten)]
    pub write: WriteOpts,
}

#[derive(Serialize)]
struct EpisodeOut {
    series: Option<String>,
    series_name: Option<String>,
    episode: Option<u32>,
    subtitle: Option<String>,
    title: String,
    generated_title: Option<String>,
    render_file_name: Option<String>,
    /// The series logo the episode uses, from 1.
    series_logo: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    guide_url: Option<String>,
    /// The YouTube channel it chose (else its series' or the default).
    #[serde(skip_serializing_if = "Option::is_none")]
    youtube_channel: Option<String>,
    /// Title ideas waiting for the user to pick one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    title_ideas: Vec<String>,
}

pub fn run(args: EpisodeArgs, common: &Common) -> Result<()> {
    if let Some(EpisodeSub::New {
        series,
        number,
        subtitle,
    }) = args.sub
    {
        return new_episode(&series, number, subtitle, common);
    }
    let only_extras = args.series.is_none() && args.number.is_none() && args.subtitle.is_none();
    if !args.title_idea.is_empty() || args.clear_title_ideas {
        let options = args.title_idea.clone();
        execute(common, &args.write, move |_| {
            Ok(EditCommand::SetTitleOptions { options })
        })?;
        if only_extras
            && args.series_logo.is_none()
            && args.guide_url.is_none()
            && args.youtube_channel.is_none()
        {
            return Ok(());
        }
    }
    if let Some(c) = args.youtube_channel.as_deref() {
        let channel = Some(c.to_string()).filter(|c| !c.is_empty());
        execute(common, &args.write, move |_| {
            Ok(EditCommand::SetYoutubeChannel { channel })
        })?;
        if only_extras && args.series_logo.is_none() && args.guide_url.is_none() {
            return Ok(());
        }
    }
    if let Some(url) = args.guide_url.as_deref() {
        let url = Some(url.trim().to_string()).filter(|u| !u.is_empty());
        execute(common, &args.write, move |_| {
            Ok(vodsmith_core::edit::EditCommand::SetGuideUrl { url })
        })?;
        if only_extras && args.series_logo.is_none() {
            return Ok(());
        }
    }
    if let Some(n) = args.series_logo {
        execute(common, &args.write, |_| {
            Ok(vodsmith_core::edit::EditCommand::SetSeriesLogo { number: Some(n) })
        })?;
        if only_extras {
            return Ok(());
        }
    }
    if only_extras {
        if args.write.agent || args.write.expected_revision.is_some() {
            return Err(bad_request(
                "--agent and --expected-revision only apply when changing the episode",
            ));
        }
        return show(common);
    }
    let dir = project::find_dir(common.project.as_deref())?;
    let list = SeriesList::for_project(&dir)?.series;
    if let Some(id) = args
        .series
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && !list.iter().any(|s| s.id == id)
    {
        let known: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
        return Err(bad_request(format!(
            "unknown series {id:?} (known: {}); add it with `vodsmith series add`",
            if known.is_empty() {
                "none".to_string()
            } else {
                known.join(", ")
            }
        )));
    }
    execute(common, &args.write, |p| {
        let m = &p.metadata;
        let (series, episode, subtitle) = merge_episode_update(
            m,
            args.series.as_deref(),
            args.number,
            args.subtitle.as_deref(),
        );
        Ok(set_episode_command(&list, m, series, episode, subtitle))
    })
}

fn show(common: &Common) -> Result<()> {
    let v = snapshot(common)?;
    let m = &v.project.metadata;
    let list = SeriesList::for_project(std::path::Path::new(&v.path))?.series;
    let out = EpisodeOut {
        series: m.series.clone(),
        series_name: m
            .series
            .as_deref()
            .and_then(|id| list.iter().find(|s| s.id == id))
            .map(|s| s.name.clone()),
        episode: m.episode,
        subtitle: m.subtitle.clone(),
        title: m.title.clone(),
        generated_title: generated_title(&list, m),
        render_file_name: default_render_name(m),
        series_logo: m.series_logo.unwrap_or(1),
        guide_url: m.guide_url.clone(),
        youtube_channel: m.youtube_channel.clone(),
        title_ideas: m.title_options.clone(),
    };
    if common.json {
        return print_json(&out);
    }
    match (&out.series, out.episode) {
        (None, None) => println!("no series or episode set"),
        (s, e) => println!(
            "{} episode {}",
            s.as_deref().unwrap_or("(no series)"),
            e.map_or("-".to_string(), |e| e.to_string())
        ),
    }
    if let Some(n) = &out.series_name {
        println!("name      {n}");
    }
    if let Some(s) = &out.subtitle {
        println!("episode title  {s}");
    }
    println!("title     {}", out.title);
    if let Some(f) = &out.render_file_name {
        println!("render    {f}");
    }
    if let Some(u) = &out.guide_url {
        println!("guide     {u}");
    }
    if let Some(c) = &out.youtube_channel {
        println!("channel   {c} (YouTube)");
    }
    for (i, idea) in out.title_ideas.iter().enumerate() {
        println!("idea {}    {idea}", i + 1);
    }
    Ok(())
}

#[derive(Serialize)]
struct NewOut {
    series: String,
    episode: u32,
    path: String,
    title: String,
}

fn new_episode(
    series: &str,
    number: Option<u32>,
    subtitle: Option<String>,
    common: &Common,
) -> Result<()> {
    let list = SeriesList::load_default()?;
    if list.get(series).is_none() {
        return Err(bad_request(format!(
            "unknown series {series:?}; add it with `vodsmith series add`"
        )));
    }
    let (episode, dir) = list.plan_episode(series, number).map_err(|e| match e {
        vodsmith_media::MediaError::Invalid(m) => bad_request(m),
        e => e.into(),
    })?;
    let settings = ProjectSettings::new(FrameRate::new(60, 1), 2560, 1440);
    let mut session = ProjectSession::create(&dir, settings)
        .with_context(|| format!("cannot create a project in {}", dir.display()))?;
    let cmd: EditCommand = set_episode_command(
        &list.series,
        &session.project().metadata,
        Some(series.to_string()),
        Some(episode),
        subtitle,
    );
    session.execute(cmd, Author::User, None, None)?;
    let out = NewOut {
        series: series.to_string(),
        episode,
        path: std::path::absolute(&dir)
            .unwrap_or(dir)
            .display()
            .to_string(),
        title: session.project().metadata.title.clone(),
    };
    drop(session);
    if common.json {
        return print_json(&out);
    }
    println!("{}", out.path);
    Ok(())
}
