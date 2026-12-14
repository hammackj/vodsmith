//! The library tools: `list_series`, `create_series`,
//! `list_episodes` and `create_episode`. They work on the series library
//! itself, not on the open episode, so they answer with no episode open and
//! even with no editor running; the editor's library page picks the changes
//! up on its next rescan.
//!
//! `create_episode` is the groundwork for a new video: the episode folder, a
//! project with the series and episode set, the recordings on the timeline
//! and the series' intro and outro. Editing copies and waveforms are made by
//! the editor when the episode is opened, as for any project whose copies are
//! missing.

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{AudioRole, Author, ProjectSettings};
use vodsmith_core::series::{Series, set_episode_command};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::time::FrameRate;
use vodsmith_media::MediaError;
use vodsmith_media::bookends::{self, Sides};
use vodsmith_media::ingest::{self, IngestOptions};
use vodsmith_media::outros::OutroList;
use vodsmith_media::roles::RoleDefaults;
use vodsmith_media::series::SeriesList;

use crate::recordings::AddedFile;
use crate::server::ApiError;

pub(crate) fn media(e: MediaError) -> ApiError {
    match e {
        MediaError::Invalid(m) => ApiError::BadRequest(m),
        e => ApiError::Internal(e.to_string()),
    }
}

pub(crate) fn library() -> Result<SeriesList, ApiError> {
    SeriesList::load_default().map_err(media)
}

pub(crate) fn unknown_series(list: &SeriesList, id: &str) -> ApiError {
    let known: Vec<&str> = list.series.iter().map(|s| s.id.as_str()).collect();
    ApiError::NotFound(format!(
        "no series {id:?} (known: {}); create it with create_series",
        if known.is_empty() {
            "none".to_string()
        } else {
            known.join(", ")
        }
    ))
}

/// A series as the tools report it.
#[derive(Clone, Debug, Serialize)]
pub struct SeriesOut {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_pattern: Option<String>,
    pub last_episode: u32,
    /// What `create_episode` numbers the next one without `number`.
    pub next_episode: u32,
    pub episodes: usize,
    pub dir: String,
    /// The outro new episodes get: a library outro (its name) or the
    /// series' own outro file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outro: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intro: Option<String>,
    /// The series logos, logo 1 first (an episode picks one with
    /// `set_episode` `series_logo`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub series_logos: Vec<String>,
}

fn series_out(list: &SeriesList, outros: Option<&OutroList>, s: &Series) -> SeriesOut {
    let linked = outros.and_then(|o| o.linked_for(s));
    SeriesOut {
        id: s.id.clone(),
        name: s.name.clone(),
        game: s.game.clone(),
        title_pattern: s.title_pattern.clone(),
        last_episode: s.last_episode,
        next_episode: list.next_episode(&s.id).unwrap_or(1),
        episodes: list.episode_numbers(&s.id).len(),
        dir: list
            .dir_of(&s.id)
            .map(|d| d.display().to_string())
            .unwrap_or_default(),
        outro: match linked {
            Some(l) if l.file.is_some() => Some(format!("library outro \"{}\"", l.name)),
            Some(l) => Some(format!("library outro \"{}\" (not rendered yet)", l.name)),
            None => s.outro.clone(),
        },
        intro: s.intro.clone(),
        series_logos: s.series_logos().into_iter().map(str::to_string).collect(),
    }
}

pub(crate) fn outros_of(list: &SeriesList) -> Option<OutroList> {
    OutroList::load_from(list.root()?).ok()
}

pub(crate) fn list_series_op() -> Result<Vec<SeriesOut>, ApiError> {
    let list = library()?;
    let outros = outros_of(&list);
    Ok(list
        .series
        .iter()
        .map(|s| series_out(&list, outros.as_ref(), s))
        .collect())
}

/// Arguments of `create_series`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateSeriesParams {
    /// Stable key used in folder and file names: lowercase letters, digits,
    /// `_`, `-` (e.g. `nome`).
    pub id: String,
    /// Display name, e.g. "Testchar's Journey".
    pub name: String,
    /// Game: `eq`, `eql`, `wow`, `ff14`, ... (picks the log parser, and the
    /// library outro linked to that game).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game: Option<String>,
    /// Title pattern; placeholders {series}, {ep}, {ep:0N}, {subtitle}, {game}.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_pattern: Option<String>,
    /// Last finished episode: the next one is numbered one more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_episode: Option<u32>,
    /// Default character for log matching.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_character: Option<String>,
}

fn trimmed(v: Option<String>) -> Option<String> {
    v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

pub(crate) fn create_series_op(q: CreateSeriesParams) -> Result<SeriesOut, ApiError> {
    let mut list = library()?;
    let s = Series {
        id: q.id.trim().to_string(),
        name: q.name.trim().to_string(),
        game: trimmed(q.game),
        title_pattern: trimmed(q.title_pattern),
        last_episode: q.last_episode.unwrap_or(0),
        log_character: trimmed(q.log_character),
        ..Default::default()
    };
    list.add(s.clone()).map_err(media)?;
    Ok(series_out(&list, outros_of(&list).as_ref(), &s))
}

/// Arguments of `list_episodes`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListEpisodesParams {
    /// Series id (from list_series).
    pub series: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct EpisodeOut {
    pub episode: u32,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Recordings (assets) in the project.
    pub recordings: usize,
    /// Why the project could not be read, if it could not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Prepared, rendered and queued at a glance (episode_status has more).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<crate::agent_tools::ShortStatus>,
}

pub(crate) fn list_episodes_op(q: ListEpisodesParams) -> Result<Vec<EpisodeOut>, ApiError> {
    let list = library()?;
    if list.get(&q.series).is_none() {
        return Err(unknown_series(&list, &q.series));
    }
    let queue = crate::agent_tools::queue_now();
    let mut out: Vec<EpisodeOut> = list
        .episode_numbers(&q.series)
        .into_iter()
        .map(|(dir, episode)| {
            let mut e = EpisodeOut {
                episode,
                path: dir.display().to_string(),
                title: None,
                subtitle: None,
                recordings: 0,
                problem: None,
                status: None,
            };
            match vodsmith_core::io::load(&ProjectPaths::new(&dir)) {
                Ok(p) => {
                    e.title = Some(p.metadata.title.clone()).filter(|t| !t.is_empty());
                    e.subtitle = p.metadata.subtitle.clone();
                    e.recordings = p.assets.len();
                    e.status = Some(crate::agent_tools::short_status(&dir, &p, &queue));
                }
                Err(err) => e.problem = Some(err.to_string()),
            }
            e
        })
        .collect();
    out.sort_by(|a, b| a.episode.cmp(&b.episode).then(a.path.cmp(&b.path)));
    Ok(out)
}

/// Arguments of `create_episode`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateEpisodeParams {
    /// Series id (from list_series).
    pub series: String,
    /// Episode number; default the series' next one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number: Option<u32>,
    /// Episode subtitle (the title follows the series' pattern).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    /// Recordings to put on the timeline, in order (absolute paths).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recordings: Vec<String>,
    /// Role of each audio stream, the same for every recording, e.g.
    /// `["mix", "mic", "game"]` (mix, mic, game, music, other, unused).
    /// Default: the roles remembered for that stream layout, else a guess.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
    /// Put the series' intro and outro on it (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bookends: Option<bool>,
    /// Start making its editing copies in the background now (default
    /// true; see library_jobs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare: Option<bool>,
}

/// Arguments of `prepare_episodes`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PrepareParams {
    /// Episode folders (from list_episodes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<String>,
    /// Every episode of this series.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
}

/// The project folders `prepare_episodes` asks for, checked.
pub(crate) fn prepare_dirs(q: PrepareParams) -> Result<Vec<PathBuf>, ApiError> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for e in &q.episodes {
        let dir = PathBuf::from(e);
        if !ProjectPaths::new(&dir).project_file().is_file() {
            return Err(ApiError::BadRequest(format!("{e} is not a project folder")));
        }
        dirs.push(dir);
    }
    if let Some(series) = &q.series {
        let list = library()?;
        if list.get(series).is_none() {
            return Err(unknown_series(&list, series));
        }
        let mut eps = list.episode_numbers(series);
        eps.sort_by_key(|(_, n)| *n);
        dirs.extend(eps.into_iter().map(|(d, _)| d));
    }
    if dirs.is_empty() {
        return Err(ApiError::BadRequest(
            "name `episodes` (folders) or a `series`".into(),
        ));
    }
    dirs.dedup();
    Ok(dirs)
}

#[derive(Clone, Debug, Serialize)]
pub struct CreatedEpisode {
    pub series: String,
    pub episode: u32,
    pub path: String,
    pub title: String,
    pub files: Vec<AddedFile>,
    /// What was said along the way (no intro or outro to place, ...).
    pub notes: Vec<String>,
}

pub(crate) fn parse_roles(names: &[String]) -> Result<Vec<AudioRole>, ApiError> {
    vodsmith_media::roles::parse_role_list(names.iter().map(String::as_str))
        .map_err(ApiError::BadRequest)
}

pub(crate) fn create_episode_op(q: CreateEpisodeParams) -> Result<CreatedEpisode, ApiError> {
    let list = library()?;
    let Some(series) = list.get(&q.series).cloned() else {
        return Err(unknown_series(&list, &q.series));
    };
    let explicit = q.roles.as_deref().map(parse_roles).transpose()?;
    let defaults = RoleDefaults::load_default().unwrap_or_else(|e| {
        tracing::warn!("cannot read the saved track roles: {e}");
        RoleDefaults::in_memory()
    });
    // Every file is probed before anything is made, so a bad path leaves no
    // half-made episode behind.
    let mut files = Vec::new();
    for path in &q.recordings {
        let prepared = ingest::prepare(Path::new(path))
            .map_err(|e| ApiError::BadRequest(format!("{path}: {e}")))?;
        let roles = match &explicit {
            Some(r) => ingest::check_roles(&prepared, r)
                .map_err(|e| ApiError::BadRequest(format!("{path}: {e}")))?,
            None => defaults.suggest(&prepared.probe),
        };
        files.push((prepared, roles));
    }
    let (episode, dir) = list.plan_episode(&q.series, q.number).map_err(media)?;
    let settings = ProjectSettings::new(FrameRate::new(60, 1), 2560, 1440);
    let mut session = ProjectSession::create(&dir, settings)
        .map_err(|e| ApiError::Internal(format!("cannot create {}: {e}", dir.display())))?;
    let cmd: EditCommand = set_episode_command(
        &list.series,
        &session.project().metadata,
        Some(q.series.clone()),
        Some(episode),
        trimmed(q.subtitle),
    );
    session
        .execute(cmd, Author::Agent, None, None)
        .map_err(ApiError::Session)?;
    let opts = IngestOptions {
        author: Author::Agent,
        ..Default::default()
    };
    let placed = ingest::place_all(&mut session, &files, &opts)
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let mut notes = Vec::new();
    if q.bookends.unwrap_or(true) {
        place_bookends(&mut session, &list, &series, &defaults, &mut notes);
    }
    let out = CreatedEpisode {
        series: q.series,
        episode,
        path: dir.display().to_string(),
        title: session.project().metadata.title.clone(),
        files: placed.iter().map(AddedFile::from).collect(),
        notes,
    };
    Ok(out)
}

/// The series' intro and outro, as the editor places them on a new episode;
/// what could not be placed becomes a note.
fn place_bookends(
    session: &mut ProjectSession,
    list: &SeriesList,
    series: &Series,
    defaults: &RoleDefaults,
    notes: &mut Vec<String>,
) {
    let linked = outros_of(list).and_then(|o| o.linked_for(series));
    let linked_file: Option<PathBuf> = linked.as_ref().and_then(|l| l.file.clone());
    if let Some(l) = &linked
        && l.file.is_none()
    {
        notes.push(format!(
            "the outro \"{}\" is not rendered yet, so there is no outro: render it on its \
             page, then Append outro in the episode",
            l.name
        ));
    }
    let sides = Sides {
        intro: series.intro.is_some(),
        outro: series.outro.is_some() || linked_file.is_some(),
    };
    if sides == Sides::default() {
        return;
    }
    let Some(dir) = list.dir_of(&series.id) else {
        return;
    };
    match bookends::apply(
        session,
        dir,
        series,
        linked_file.as_deref(),
        sides,
        defaults,
        Author::Agent,
    ) {
        Ok(_) => {
            if sides.intro {
                notes.push("intro placed".into());
            }
            if sides.outro {
                notes.push(match &linked {
                    Some(l) => format!("outro placed (library outro \"{}\")", l.name),
                    None => "outro placed".into(),
                });
            }
        }
        Err(e) => notes.push(format!("intro/outro not placed: {e}")),
    }
}

/// What `update_outro` did to one episode.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutroUpdate {
    pub path: String,
    /// `replaced`, `added`, `current` (already the current render),
    /// `no_outro` (the series has none rendered) or `skipped`.
    pub result: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl OutroUpdate {
    fn new(path: &Path, result: &str, detail: Option<String>) -> OutroUpdate {
        OutroUpdate {
            path: path.display().to_string(),
            result: result.into(),
            detail,
        }
    }
}

/// Puts the series' current outro on the episode in `session`, unless it
/// has it already; the recordings placed (their editing copies are wanted)
/// and the result. One undo step when something changes.
pub(crate) fn refresh_outro(
    session: &mut ProjectSession,
) -> Result<(OutroUpdate, Vec<ingest::Ingested>), ApiError> {
    let dir = session.paths().root().to_path_buf();
    let list = SeriesList::for_project(&dir).map_err(media)?;
    let Some(id) = session.project().metadata.series.clone() else {
        return Ok((
            OutroUpdate::new(&dir, "skipped", Some("not in a series".into())),
            Vec::new(),
        ));
    };
    let Some(series) = list.get(&id).cloned() else {
        return Ok((
            OutroUpdate::new(
                &dir,
                "skipped",
                Some(format!("series {id:?} is not in the library")),
            ),
            Vec::new(),
        ));
    };
    let linked = outros_of(&list).and_then(|o| o.linked_for(&series));
    let linked_file = linked.as_ref().and_then(|l| l.file.clone());
    let file = match outro_file(&list, &series)? {
        Ok(f) => f,
        Err(why) => return Ok((OutroUpdate::new(&dir, "no_outro", Some(why)), Vec::new())),
    };
    let p = session.project();
    let had = !bookends::current(p).1.is_empty();
    if outro_is_current(p, &file)? == Some(true) {
        return Ok((OutroUpdate::new(&dir, "current", None), Vec::new()));
    }
    let defaults = RoleDefaults::load_default().unwrap_or_else(|_| RoleDefaults::in_memory());
    let sdir = list
        .dir_of(&id)
        .ok_or_else(|| ApiError::Internal(format!("series {id:?} has no folder")))?
        .to_path_buf();
    let placed = bookends::apply(
        session,
        &sdir,
        &series,
        linked_file.as_deref(),
        Sides {
            intro: false,
            outro: true,
        },
        &defaults,
        Author::Agent,
    )
    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let what = if had { "replaced" } else { "added" };
    let detail = linked.map(|l| format!("library outro \"{}\"", l.name));
    Ok((OutroUpdate::new(&dir, what, detail), placed.ingested))
}

/// The outro `series` uses now: the linked library outro's render, else
/// the series' own outro file; `Err` says why there is none.
pub(crate) fn outro_file(
    list: &SeriesList,
    series: &Series,
) -> Result<Result<PathBuf, String>, ApiError> {
    let linked = outros_of(list).and_then(|o| o.linked_for(series));
    let linked_file = linked.as_ref().and_then(|l| l.file.clone());
    Ok(
        match (linked_file, &series.outro, list.dir_of(&series.id)) {
            (Some(f), _, _) => Ok(f),
            (None, Some(name), Some(sdir)) => Ok(bookends::asset_path(sdir, name).map_err(media)?),
            _ => Err(match &linked {
                Some(l) => format!("the outro \"{}\" is not rendered yet", l.name),
                None => format!("{} has no outro", series.name),
            }),
        },
    )
}

/// Whether the outro clip of `p` is the file `file` (by content): `None`
/// when it has no outro clip.
pub(crate) fn outro_is_current(
    p: &vodsmith_core::model::Project,
    file: &Path,
) -> Result<Option<bool>, ApiError> {
    let (_, outro_clips) = bookends::current(p);
    let Some(asset) = outro_clips
        .first()
        .and_then(|c| p.clip(*c))
        .and_then(|c| p.assets.iter().find(|a| a.id == c.asset))
    else {
        return Ok(None);
    };
    let now = ingest::prepare(file).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok(Some(
        asset.content_key.is_some() && asset.content_key.as_deref() == Some(&now.content_key),
    ))
}

/// `update_outro` on an episode nobody has open: edits it here. Refused
/// (skipped) while it is open elsewhere.
pub(crate) fn refresh_outro_closed(dir: &Path) -> OutroUpdate {
    let mut session = match ProjectSession::open(dir) {
        Ok(s) => s,
        Err(e) => {
            return OutroUpdate::new(dir, "skipped", Some(format!("cannot open it: {e}")));
        }
    };
    match refresh_outro(&mut session) {
        Ok((u, _)) => u,
        Err(e) => OutroUpdate::new(dir, "skipped", Some(e.to_string())),
    }
}

/// Arguments of `update_outro`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateOutroParams {
    /// Episode folders (from list_episodes).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub episodes: Vec<String>,
    /// Every episode of this series.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series: Option<String>,
    /// Every episode of every series.
    #[serde(default)]
    pub all: bool,
}

/// The episode folders `update_outro` asks for.
pub(crate) fn outro_dirs(q: UpdateOutroParams) -> Result<Vec<PathBuf>, ApiError> {
    if q.all {
        let list = library()?;
        let mut dirs = Vec::new();
        for s in &list.series {
            let mut eps = list.episode_numbers(&s.id);
            eps.sort_by_key(|(_, n)| *n);
            dirs.extend(eps.into_iter().map(|(d, _)| d));
        }
        return Ok(dirs);
    }
    prepare_dirs(PrepareParams {
        episodes: q.episodes,
        series: q.series,
    })
}

/// `POST /v1/update_outro`: no arguments (the open episode).
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenOutroParams {}

/// `update_outro` on the episode open here (the editor's, or the MCP's own
/// session): through the shared session, so the editor shows it and can undo
/// it, and the new outro's editing copies go on its job queue.
pub(crate) async fn update_open_outro_op(
    st: crate::server::AppState,
    _q: OpenOutroParams,
) -> crate::server::OpResult<OutroUpdate> {
    let shared = st.shared.clone();
    let (update, ingested) =
        tokio::task::spawn_blocking(move || shared.write(Author::Agent, refresh_outro))
            .await
            .map_err(|e| ApiError::Internal(format!("outro task failed: {e}")))??;
    if ingested.iter().any(|it| it.asset_added) {
        let (queue, db, rt) = crate::recordings::jobs(&st)?;
        for it in ingested.iter().filter(|it| it.asset_added) {
            drop(
                st.shared
                    .read(|s| ingest::spawn_derived_jobs(&queue, &rt, &db, s, it)),
            );
        }
    }
    Ok(crate::server::Reply {
        revision: st.shared.revision(),
        data: update,
    })
}

pub(crate) async fn update_open_outro(
    axum::extract::State(st): axum::extract::State<crate::server::AppState>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    crate::write::handle(st, body, update_open_outro_op).await
}

/// Where a tool server has an episode open: a session in this process (the
/// MCP server's own), or the running editor, through its API.
pub(crate) enum OpenAt<'a> {
    Here(&'a crate::server::AppState),
    Editor(&'a crate::remote::Remote),
}

impl OpenAt<'_> {
    /// The episode open there.
    pub(crate) async fn episode(&self) -> Option<PathBuf> {
        match self {
            OpenAt::Here(st) => Some(st.shared.read(|s| s.paths().root().to_path_buf())),
            OpenAt::Editor(r) => r.followed_episode().await,
        }
    }
}

/// `update_outro`: the episode open at `open` is changed through its
/// session, closed ones here (their new outro's editing copies are queued on
/// `preparer`).
pub(crate) async fn update_outro_op(
    open: OpenAt<'_>,
    preparer: &crate::preparer::Preparer,
    q: Result<UpdateOutroParams, String>,
) -> Result<Vec<OutroUpdate>, ApiError> {
    let dirs = run_library(q, outro_dirs).await?;
    let open_dir = open.episode().await;
    let same = vodsmith_core::io::same_dir;
    let mut out = Vec::new();
    for dir in dirs {
        if open_dir.as_deref().is_some_and(|o| same(o, &dir)) {
            out.push(update_outro_at(&open, &dir).await);
            continue;
        }
        let d = dir.clone();
        let u = tokio::task::spawn_blocking(move || refresh_outro_closed(&d))
            .await
            .unwrap_or_else(|e| OutroUpdate {
                path: dir.display().to_string(),
                result: "skipped".into(),
                detail: Some(e.to_string()),
            });
        if matches!(u.result.as_str(), "replaced" | "added") {
            preparer.enqueue(dir);
        }
        out.push(u);
    }
    Ok(out)
}

/// `update_outro` on the episode open at `open`, through its session.
async fn update_outro_at(open: &OpenAt<'_>, dir: &Path) -> OutroUpdate {
    let skipped = |why: String| OutroUpdate {
        path: dir.display().to_string(),
        result: "skipped".into(),
        detail: Some(why),
    };
    match open {
        OpenAt::Here(st) => match update_open_outro_op((*st).clone(), OpenOutroParams {}).await {
            Ok(r) => r.data,
            Err(e) => skipped(e.to_string()),
        },
        OpenAt::Editor(r) => {
            match r
                .call(
                    axum::http::Method::POST,
                    "/v1/update_outro",
                    &serde_json::json!({}),
                )
                .await
            {
                Ok((status, body)) if status.is_success() => {
                    serde_json::from_value(body["data"].clone())
                        .unwrap_or_else(|e| skipped(e.to_string()))
                }
                Ok((_, body)) => skipped(
                    body["error"]["message"]
                        .as_str()
                        .unwrap_or("the editor refused it")
                        .to_string(),
                ),
                Err(e) => skipped(e),
            }
        }
    }
}

/// Runs a library operation off the async runtime.
pub(crate) async fn run_library<P, T>(
    params: Result<P, String>,
    op: impl FnOnce(P) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError>
where
    P: Send + 'static,
    T: Send + 'static,
{
    match params {
        Ok(p) => tokio::task::spawn_blocking(move || op(p))
            .await
            .unwrap_or_else(|e| Err(ApiError::Internal(format!("library task failed: {e}")))),
        Err(m) => Err(ApiError::BadRequest(m)),
    }
}

/// Arguments of `render_outro`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RenderOutroParams {
    /// Outro id (from list_outros), e.g. `members`.
    pub id: String,
}

/// The project folder of the library outro `id`.
pub(crate) fn outro_project_dir(q: RenderOutroParams) -> Result<PathBuf, ApiError> {
    let root = vodsmith_media::library::library_root().map_err(media)?;
    let list = OutroList::load_from(&root).map_err(media)?;
    if list.get(&q.id).is_none() {
        let known: Vec<&str> = list.outros.iter().map(|o| o.id.as_str()).collect();
        return Err(ApiError::NotFound(format!(
            "no outro {:?} (known: {})",
            q.id,
            known.join(", ")
        )));
    }
    Ok(vodsmith_media::outro::project_of(&list.dir_of(&q.id)))
}

// ----- standalone videos -----

#[derive(Clone, Debug, Serialize)]
pub struct VideoOut {
    pub id: String,
    pub name: String,
    pub path: String,
    /// Recordings in the project.
    pub recordings: usize,
}

pub(crate) fn list_videos_op() -> Result<Vec<VideoOut>, ApiError> {
    let list = vodsmith_media::videos::VideoList::load_default().map_err(media)?;
    Ok(list
        .videos
        .iter()
        .map(|v| {
            let dir = list.dir_of(&v.id);
            let recordings =
                vodsmith_core::io::load(&ProjectPaths::new(&dir)).map_or(0, |p| p.assets.len());
            VideoOut {
                id: v.id.clone(),
                name: v.name.clone(),
                path: dir.display().to_string(),
                recordings,
            }
        })
        .collect())
}

/// Arguments of `create_video`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateVideoParams {
    /// The video's name (its title to start with; the folder and export
    /// name come from it).
    pub name: String,
    /// Recordings to put on the timeline, in order (absolute paths).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recordings: Vec<String>,
    /// Role of each audio stream, the same for every recording.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<Vec<String>>,
    /// Start making its editing copies in the background now (default true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepare: Option<bool>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CreatedVideo {
    pub id: String,
    pub name: String,
    pub path: String,
    pub files: Vec<AddedFile>,
    pub notes: Vec<String>,
}

/// Probes `recordings` and picks their roles; nothing is made.
fn prepared_files(
    recordings: &[String],
    roles: Option<&[String]>,
) -> Result<Vec<(ingest::Prepared, Vec<AudioRole>)>, ApiError> {
    let explicit = roles.map(parse_roles).transpose()?;
    let defaults = RoleDefaults::load_default().unwrap_or_else(|_| RoleDefaults::in_memory());
    let mut files = Vec::new();
    for path in recordings {
        let prepared = ingest::prepare(Path::new(path))
            .map_err(|e| ApiError::BadRequest(format!("{path}: {e}")))?;
        let roles = match &explicit {
            Some(r) => ingest::check_roles(&prepared, r)
                .map_err(|e| ApiError::BadRequest(format!("{path}: {e}")))?,
            None => defaults.suggest(&prepared.probe),
        };
        files.push((prepared, roles));
    }
    Ok(files)
}

pub(crate) fn create_video_op(q: CreateVideoParams) -> Result<CreatedVideo, ApiError> {
    let files = prepared_files(&q.recordings, q.roles.as_deref())?;
    let mut list = vodsmith_media::videos::VideoList::load_default().map_err(media)?;
    let (video, dir) = list.add(&q.name).map_err(media)?;
    let settings = ProjectSettings::new(FrameRate::new(60, 1), 2560, 1440);
    let mut session = ProjectSession::create(&dir, settings)
        .map_err(|e| ApiError::Internal(format!("cannot create {}: {e}", dir.display())))?;
    session
        .execute(
            EditCommand::SetMetadata {
                title: Some(video.name.clone()),
                description: None,
                tags: None,
            },
            Author::Agent,
            None,
            None,
        )
        .map_err(ApiError::Session)?;
    let opts = IngestOptions {
        author: Author::Agent,
        ..Default::default()
    };
    let placed = ingest::place_all(&mut session, &files, &opts)
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok(CreatedVideo {
        id: video.id,
        name: video.name,
        path: dir.display().to_string(),
        files: placed.iter().map(AddedFile::from).collect(),
        notes: Vec::new(),
    })
}
