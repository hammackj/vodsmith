//! The tools for the episode's recordings: transcripts, adding recordings,
//! track roles, missing media and background jobs.

use axum::http::Method;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};

use super::params::{AddRecordingsArgs, TranscribeArgs, recordings_request};
use super::{Parameters, VodsmithMcp};
use crate::recordings;
use crate::relink::{self, RelinkParams};
use crate::server::ApiError;
use crate::track_roles::{self, TrackRolesParams};

#[tool_router(router = media_router, vis = "pub(super)")]
impl VodsmithMcp {
    #[tool(
        description = "Queue transcription of the Mic stream of the given recordings (`assets`: ids like `a1`; all when omitted) on the editor's job queue and return immediately with which assets were queued or skipped (e.g. no Mic stream). Poll `transcript` or `project_status` for the result. `force` re-runs a cached transcript; `model` overrides the default model. Needs the editor open."
    )]
    async fn transcribe(&self, Parameters(q): Parameters<TranscribeArgs>) -> CallToolResult {
        self.exec(Method::POST, "/v1/transcribe", q, |st, q| async move {
            if st.jobs.is_none() {
                return Err(ApiError::BadRequest(
                    "transcribe needs the VODsmith editor's job queue, which `vodsmith mcp` \
                     without a running editor does not have; open the editor, or run \
                     `vodsmith transcribe` from a terminal"
                        .into(),
                ));
            }
            recordings::transcribe_op(
                st,
                recordings::TranscribeParams {
                    assets: q.assets,
                    model: q.model,
                    force: q.force,
                    wait: false,
                },
            )
            .await
        })
        .await
    }

    #[tool(
        description = "List or change what each audio track of a recording is: mic, game, music, mix, other or unused. Without `set` it lists the roles of `asset` (or of every recording). `set` is a list of `{track, role}` with tracks counted from 1 as the editor shows them, e.g. `[{\"track\": 3, \"role\": \"mic\"}]`; the other tracks keep their role and no clip moves. It is one undo step. Transcription and trimming the ends use the track whose role is mic, so when the mic changes the answer has `mic_changed: true` and the recording's transcript is out of date: call `transcribe` with `force` again. `remember` also saves the roles as the default for recordings with the same audio layout. `asset` is required with `set` when the project has several recordings."
    )]
    async fn set_track_roles(&self, Parameters(q): Parameters<TrackRolesParams>) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/track_roles",
            q,
            track_roles::track_roles_op,
        )
        .await
    }

    #[tool(
        description = "Which recordings are online (original file present), offline (original missing, proxies present: playback and editing still work, render and proxy rebuild do not) or missing (neither).",
        annotations(read_only_hint = true)
    )]
    async fn media_status(&self) -> CallToolResult {
        self.exec(Method::GET, "/v1/media/status", Ok(()), |st, ()| {
            relink::media_status_op(st)
        })
        .await
    }

    #[tool(
        description = "The background jobs (proxies, waveforms, transcripts, analysis): queued, running, failed and recently finished, with progress. Unfinished jobs are saved with the project and resume when it is reopened. Read-only; the user cancels or retries them in the editor's jobs panel.",
        annotations(read_only_hint = true)
    )]
    async fn jobs(&self) -> CallToolResult {
        self.exec(Method::GET, "/v1/jobs", Ok(()), |st, ()| {
            crate::jobs::jobs_op(st)
        })
        .await
    }

    #[tool(
        description = "Relink offline recordings to files that moved. Give `asset` (`a1`) and `path` to relink one; give `search` folders to look for the others by file name and content key; with neither, the user's media folders are searched for every offline recording. A file whose content key differs is refused; `force` accepts it and you must only use it when the user said so. `dry_run` reports without changing anything. One undo step for the whole batch."
    )]
    async fn relink(&self, Parameters(q): Parameters<RelinkParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/relink", q, relink::relink_op)
            .await
    }

    #[tool(
        description = "Put recordings (absolute paths) at the end of the open episode's timeline, one undo step; the editor makes their editing copies and waveforms in the background (its jobs panel). `roles` gives each audio stream's role (mix, mic, game, music, other, unused); default the roles remembered for that stream layout. Needs the episode open in the editor."
    )]
    async fn add_recordings(&self, Parameters(q): Parameters<AddRecordingsArgs>) -> CallToolResult {
        let req = match q {
            Ok(a) => tokio::task::spawn_blocking(move || recordings_request(a))
                .await
                .unwrap_or_else(|e| Err(ApiError::Internal(e.to_string())))
                .map_err(|e| e.to_string()),
            Err(m) => Err(m),
        };
        self.exec(
            Method::POST,
            "/v1/add_recordings",
            req,
            recordings::add_recordings_op,
        )
        .await
    }
}
