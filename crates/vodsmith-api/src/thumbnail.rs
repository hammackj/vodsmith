//! Frame grab and thumbnail from a Krita template:
//! `POST /v1/frame` (MCP `grab_frame`) and `POST /v1/thumbnail/make` (MCP
//! `make_thumbnail`).
//!
//! The decoding and the Krita work live in `vodsmith_media::{framegrab,
//! thumbmake}`; this turns a request into calls on them, adds the markers
//! (one `EditCommand`, so one undo step) and, for a made thumbnail, moves the
//! series counter and the previous-episode `.kra`.
//! Grabbing a frame only reads the project; `marker` is the one write.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, MarkerKind};
use vodsmith_core::series::{Series, merge_episode_update, set_episode_command};
use vodsmith_core::time::Ns;
use vodsmith_media::MediaError;
use vodsmith_media::framegrab::{self, GrabOptions, GrabbedFrame};
use vodsmith_media::series::SeriesList;
use vodsmith_media::thumbmake::{self, Made, MakeRequest, TemplateChoice};

use crate::read::parse_ns;
use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::write::{handle, written};

/// Name of the marker `grab_frame` adds.
pub const MARKER_NAME: &str = "Frame grab";

/// Who a write is recorded as (`user` is for the editor and the CLI).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthorParam {
    User,
    #[default]
    Agent,
}

impl From<AuthorParam> for Author {
    fn from(a: AuthorParam) -> Author {
        match a {
            AuthorParam::User => Author::User,
            AuthorParam::Agent => Author::Agent,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrameParams {
    /// Timeline times to grab (`1:02:03.5`, `90s`, `5400f`). One frame each.
    pub at: Vec<String>,
    /// A `.jpg` file name (one time only) or a folder to write to. Default
    /// `<project>/thumbnails/frames`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    /// Also add a `Thumbnail` marker at each time (one undo step).
    #[serde(default)]
    pub marker: bool,
    /// Who the marker is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// What `grab_frame` answers with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrameResult {
    pub frames: Vec<GrabbedFrame>,
    /// The marker write, when `marker` was set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<MarkerAdded>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarkerAdded {
    pub summary: String,
}

fn internal(e: tokio::task::JoinError) -> ApiError {
    ApiError::Internal(format!("task failed: {e}"))
}

pub(crate) fn media_error(e: MediaError) -> ApiError {
    match e {
        MediaError::Invalid(m) => ApiError::BadRequest(m),
        e @ MediaError::AlreadyExists(_) => ApiError::Conflict(e.to_string()),
        e => ApiError::Internal(e.to_string()),
    }
}

pub(crate) async fn frame_op(st: AppState, q: FrameParams) -> OpResult<FrameResult> {
    if q.at.is_empty() {
        return Err(ApiError::BadRequest("`at` needs at least one time".into()));
    }
    let shared = st.shared.clone();
    tokio::task::spawn_blocking(move || {
        let (project, paths) = shared.read(|s| (s.project().clone(), s.paths().clone()));
        let ats: Vec<Ns> =
            q.at.iter()
                .map(|t| parse_ns(&project, "at", t))
                .collect::<Result<_, _>>()?;
        if let Some(bad) = ats.iter().find(|t| **t < Ns::ZERO) {
            return Err(ApiError::BadRequest(format!(
                "`at` {} is before the start of the timeline",
                bad.to_clock()
            )));
        }
        let opts = GrabOptions {
            out: q.out.as_deref().map(Into::into),
        };
        let frames = framegrab::grab_frames(&project, &paths, &ats, &opts).map_err(media_error)?;
        let mut revision = shared.revision();
        let mut marker = None;
        if q.marker {
            let markers: Vec<EditCommand> = frames
                .iter()
                .map(|f| EditCommand::AddMarker {
                    at: Ns(f.info.timeline_ns),
                    name: MARKER_NAME.to_string(),
                    kind: MarkerKind::Thumbnail,
                })
                .collect();
            let cmd = match <[EditCommand; 1]>::try_from(markers) {
                Ok([one]) => one,
                Err(many) => EditCommand::Batch { commands: many },
            };
            let out = match q.author.unwrap_or_default().into() {
                Author::Agent => shared.execute_as_agent(cmd, q.expected_revision),
                Author::User => shared.execute(cmd, Author::User, None, q.expected_revision),
            }
            .map_err(ApiError::Session)?;
            revision = out.revision;
            marker = Some(MarkerAdded {
                summary: written(out).data.summary,
            });
        }
        Ok(Reply {
            revision,
            data: FrameResult { frames, marker },
        })
    })
    .await
    .map_err(internal)?
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MakeThumbnailParams {
    /// Timeline time to take the background frame from (grabs it first, as
    /// `grab_frame` does). Give this or `image`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_frame: Option<String>,
    /// An existing image file for the background (a frame from
    /// `grab_frame`, or an `EQ0000NN.jpg` game screenshot). Give this or
    /// `from_frame`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// A `.kra` to start from instead of the previous episode's or the
    /// series' template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// Replace the episode's `.kra` when it already exists (otherwise that
    /// is an error).
    #[serde(default)]
    pub replace: bool,
    /// When the project has no episode number, the number used is the
    /// template's plus one; this saves it to the project.
    #[serde(default)]
    pub save_episode: bool,
    /// Who the episode write is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// What `make_thumbnail` answers with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MakeResult {
    #[serde(flatten)]
    pub made: Made,
    /// The grabbed frame, when `from_frame` was used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<GrabbedFrame>,
    /// The series counter and previous-episode `.kra` were updated.
    pub series_recorded: bool,
    /// The assumed episode number was saved to the project.
    pub episode_saved: bool,
}

/// The series library as seen from the project (the injected folder or the
/// user's setting, plus the series folder above the project).
pub(crate) fn series_list(st: &AppState, dir: &std::path::Path) -> SeriesList {
    let list = match &st.library {
        Some(root) => SeriesList::for_project_in(root, dir),
        None => SeriesList::for_project(dir),
    };
    list.unwrap_or_else(|e| {
        tracing::warn!("ignoring the unreadable series library: {e}");
        SeriesList::default()
    })
}

pub(crate) async fn make_op(st: AppState, q: MakeThumbnailParams) -> OpResult<MakeResult> {
    let bad = |m: &str| ApiError::BadRequest(m.to_string());
    match (&q.from_frame, &q.image) {
        (None, None) => return Err(bad("give `from_frame` or `image`")),
        (Some(_), Some(_)) => return Err(bad("give `from_frame` or `image`, not both")),
        _ => {}
    }
    let st2 = st.clone();
    tokio::task::spawn_blocking(move || {
        let st = st2;
        let (project, paths) = st.shared.read(|s| (s.project().clone(), s.paths().clone()));
        let paths = vodsmith_core::io::ProjectPaths::new(
            std::path::absolute(paths.root()).unwrap_or_else(|_| paths.root().to_path_buf()),
        );
        let meta = &project.metadata;
        let mut list = series_list(&st, paths.root());
        let series: Option<Series> = meta.series.as_deref().and_then(|id| list.get(id).cloned());
        let series_dir: Option<std::path::PathBuf> = meta
            .series
            .as_deref()
            .and_then(|id| list.dir_of(id).map(std::path::Path::to_path_buf));
        let name = meta.series.clone().unwrap_or_else(|| {
            paths
                .root()
                .file_name()
                .map_or_else(|| "project".into(), |n| n.to_string_lossy().into_owned())
        });

        // The background picture.
        let (image, frame) = match (&q.from_frame, &q.image) {
            (Some(at), _) => {
                let at = parse_ns(&project, "from_frame", at)?;
                let mut got =
                    framegrab::grab_frames(&project, &paths, &[at], &GrabOptions::default())
                        .map_err(media_error)?;
                let f = got.remove(0);
                (f.path.clone(), Some(f))
            }
            (None, Some(p)) => {
                let p = std::path::PathBuf::from(p);
                if !p.is_file() {
                    return Err(ApiError::BadRequest(format!(
                        "`image` {} does not exist",
                        p.display()
                    )));
                }
                (p, None)
            }
            (None, None) => unreachable!("checked above"),
        };

        // The template.
        let (target, _) = thumbmake::episode_files(&paths, &name, meta.episode.unwrap_or(0));
        let chosen = q.template.as_deref().map(std::path::Path::new);
        let template: TemplateChoice =
            thumbmake::resolve_template(series.as_ref(), series_dir.as_deref(), &target, chosen)
                .map_err(media_error)?;

        let made = thumbmake::make(&MakeRequest {
            paths: &paths,
            name,
            episode: meta.episode,
            image,
            template,
            replace: q.replace,
        })
        .map_err(media_error)?;

        let mut revision = st.shared.revision();
        let mut episode_saved = false;
        if made.episode_assumed && q.save_episode {
            let cmd = {
                let (s, e, sub) = merge_episode_update(meta, None, Some(made.episode), None);
                set_episode_command(&list.series, meta, s, e, sub)
            };
            let out = match q.author.unwrap_or_default().into() {
                Author::Agent => st.shared.execute_as_agent(cmd, q.expected_revision),
                Author::User => st
                    .shared
                    .execute(cmd, Author::User, None, q.expected_revision),
            }
            .map_err(ApiError::Session)?;
            revision = out.revision;
            episode_saved = true;
        }

        // The next episode starts from this `.kra` and the counter moves, as
        // long as the number is the project's (not just a guess).
        let mut series_recorded = false;
        if let (Some(id), true) = (
            series.as_ref().map(|s| s.id.clone()),
            !made.episode_assumed || episode_saved,
        ) {
            let kra = made.kra.display().to_string();
            match list.record_completed(&id, made.episode, Some(&kra)) {
                Ok(changed) => series_recorded = changed,
                Err(e) => tracing::warn!("could not update the series record: {e}"),
            }
        }
        Ok(Reply {
            revision,
            data: MakeResult {
                made,
                frame,
                series_recorded,
                episode_saved,
            },
        })
    })
    .await
    .map_err(internal)?
}

pub(crate) async fn frame(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, frame_op).await
}

pub(crate) async fn make(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, make_op).await
}
