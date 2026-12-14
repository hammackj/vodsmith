//! Series and episode: `GET/POST /v1/episode`, MCP `get_episode` and
//! `set_episode`.
//!
//! A write runs `SetEpisode` as the agent; when the series has a title
//! pattern and the title is empty or still the generated one, the title
//! follows in the same undo step (`vodsmith_core::series::set_episode_command`).

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::model::Project;
use vodsmith_core::series::{
    Series, default_render_name, generated_title, merge_episode_update, set_episode_command,
};
use vodsmith_media::series::SeriesList;

use crate::server::{AppState, OpResult, Reply, respond_op};
use crate::write::{WriteResult, handle, write_op};

/// What `get_episode` answers with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EpisodeInfo {
    /// Series id, or null.
    pub series: Option<String>,
    /// Display name of the series when it is in the user's list.
    pub series_name: Option<String>,
    pub episode: Option<u32>,
    pub subtitle: Option<String>,
    /// When it goes out, `YYYY-MM-DD` or `YYYY-MM-DD HH:MM`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    /// The video's summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Title ideas offered in the Episode panel.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub title_options: Vec<String>,
    /// Link to the video's written guide; the description gets a
    /// "Written guide:" line with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guide_url: Option<String>,
    /// The project title.
    pub title: String,
    /// The title the series' pattern gives for this episode, if any.
    pub generated_title: Option<String>,
    /// Default render file name (`<series>_ep<NN>.mp4`), if a series and
    /// episode are set.
    pub render_file_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetEpisodeParams {
    /// Series id (a key of the user's series list). Empty string clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    /// Episode number (1 or more). 0 clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode: Option<u32>,
    /// Episode subtitle. Empty string clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Which of the series' logos the episode uses on its thumbnail and
    /// shorts, from 1 (1 is the series logo; see `list_series`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_logo: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// The series the project can use: the library (the injected folder or the
/// user's setting) plus the series folder above the project. An unreadable
/// library counts as empty (logged).
fn series_list(st: &AppState) -> Vec<Series> {
    let dir = st.shared.read(|s| s.paths().root().to_path_buf());
    let list = match &st.library {
        Some(root) => SeriesList::for_project_in(root, &dir),
        None => SeriesList::for_project(&dir),
    };
    match list {
        Ok(l) => l.series,
        Err(e) => {
            tracing::warn!("ignoring the unreadable series library: {e}");
            Vec::new()
        }
    }
}

fn info(p: &Project, list: &[Series]) -> EpisodeInfo {
    let m = &p.metadata;
    EpisodeInfo {
        series: m.series.clone(),
        series_name: m
            .series
            .as_deref()
            .and_then(|id| list.iter().find(|s| s.id == id))
            .map(|s| s.name.clone()),
        episode: m.episode,
        subtitle: m.subtitle.clone(),
        release_date: m.release_date.clone(),
        summary: m.summary.clone(),
        title_options: m.title_options.clone(),
        guide_url: m.guide_url.clone(),
        title: m.title.clone(),
        generated_title: generated_title(list, m),
        render_file_name: default_render_name(m),
    }
}

pub(crate) async fn get_episode_op(st: AppState) -> OpResult<EpisodeInfo> {
    let snap = st.shared.snapshot();
    let for_list = st.clone();
    let data = tokio::task::spawn_blocking(move || info(&snap, &series_list(&for_list)))
        .await
        .map_err(|e| crate::server::ApiError::Internal(format!("read task failed: {e}")))?;
    Ok(Reply {
        revision: st.shared.revision(),
        data,
    })
}

pub(crate) async fn set_episode_op(st: AppState, q: SetEpisodeParams) -> OpResult<WriteResult> {
    let list = st.clone();
    write_op(&st, q.expected_revision, move |p| {
        let m = &p.metadata;
        let logo = q
            .series_logo
            .map(|n| vodsmith_core::edit::EditCommand::SetSeriesLogo { number: Some(n) });
        if q.series.is_none()
            && q.episode.is_none()
            && q.subtitle.is_none()
            && let Some(cmd) = logo.clone()
        {
            return Ok(cmd);
        }
        let (series, episode, subtitle) =
            merge_episode_update(m, q.series.as_deref(), q.episode, q.subtitle.as_deref());
        let set = set_episode_command(&series_list(&list), m, series, episode, subtitle);
        Ok(match logo {
            Some(cmd) => vodsmith_core::edit::EditCommand::Batch {
                commands: vec![set, cmd],
            },
            None => set,
        })
    })
    .await
}

/// `set_release_date`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseDateParams {
    /// `YYYY-MM-DD` or `YYYY-MM-DD HH:MM`; empty clears it.
    pub date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

pub(crate) async fn set_release_date_op(
    st: AppState,
    q: ReleaseDateParams,
) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |_| {
        let date = Some(q.date.trim().to_string()).filter(|d| !d.is_empty());
        Ok(vodsmith_core::edit::EditCommand::SetReleaseDate { date })
    })
    .await
}

/// `set_guide_url`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GuideUrlParams {
    /// The written guide's full address (`https://...`); empty clears it.
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

pub(crate) async fn set_guide_url_op(st: AppState, q: GuideUrlParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |_| {
        let url = Some(q.url.trim().to_string()).filter(|u| !u.is_empty());
        Ok(vodsmith_core::edit::EditCommand::SetGuideUrl { url })
    })
    .await
}

pub(crate) async fn set_guide_url(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, set_guide_url_op).await
}

/// `set_summary`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SummaryParams {
    /// A few sentences on what happens in the video; empty clears it.
    pub text: String,
    /// Also put it at the top of the YouTube description (replacing an
    /// earlier summary there). Default false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_description: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

pub(crate) async fn set_summary_op(st: AppState, q: SummaryParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        use vodsmith_core::edit::EditCommand;
        let text = Some(q.text.trim().to_string()).filter(|t| !t.is_empty());
        let set = EditCommand::SetSummary { text: text.clone() };
        match (text, q.to_description.unwrap_or(false)) {
            (Some(t), true) => {
                let m = &p.metadata;
                let description = vodsmith_core::edit::description_with_summary(
                    &m.description,
                    m.summary.as_deref(),
                    &t,
                );
                // A description that has this summary already stays as it
                // is: an unchanged SetMetadata would refuse the whole batch.
                if description == m.description {
                    return Ok(set);
                }
                Ok(EditCommand::Batch {
                    commands: vec![
                        set,
                        EditCommand::SetMetadata {
                            title: None,
                            description: Some(description),
                            tags: None,
                        },
                    ],
                })
            }
            _ => Ok(set),
        }
    })
    .await
}

/// `suggest_titles`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TitleOptionsParams {
    /// Three to five title ideas, best first. For an episode of a series,
    /// the episode title only (the subtitle, e.g. `Ogre`): the series'
    /// pattern adds the rest. Empty clears them.
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

pub(crate) async fn suggest_titles_op(
    st: AppState,
    q: TitleOptionsParams,
) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |_| {
        Ok(vodsmith_core::edit::EditCommand::SetTitleOptions {
            options: q.options.clone(),
        })
    })
    .await
}

pub(crate) async fn suggest_titles(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, suggest_titles_op).await
}

pub(crate) async fn set_release_date(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, set_release_date_op).await
}

pub(crate) async fn set_summary(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, set_summary_op).await
}

pub(crate) async fn get_episode(State(st): State<AppState>) -> Response {
    respond_op(&st, get_episode_op(st.clone()).await)
}

pub(crate) async fn set_episode(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, set_episode_op).await
}
