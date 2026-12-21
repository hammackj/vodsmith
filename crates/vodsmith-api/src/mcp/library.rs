//! The library tools: series, episodes, videos, outros, presets and the render
//! queue. They need no episode open (the render queue tools apart).

use axum::http::Method;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};

use super::params::{OpenInEditorParams, SetDefaultPresetParams};
use super::{Parameters, VodsmithMcp, library_reply};
use crate::credit_roll;
use crate::library::{
    self, CreateEpisodeParams, CreateSeriesParams, ListEpisodesParams, run_library,
};
use crate::server::ApiError;

#[tool_router(router = library_router, vis = "pub(super)")]
impl VodsmithMcp {
    #[tool(
        description = "The user's render queue: the videos waiting to be rendered one after another (from any series), each with `id`, `label` (\"Series #7\"), the project folder, the export request (preset, output path, range, loudness), the project revision it was queued at and its state (waiting, rendering, done with seconds, failed with the reason, cancelled). Read-only.",
        annotations(read_only_hint = true)
    )]
    async fn list_render_queue(&self) -> CallToolResult {
        self.exec(Method::GET, "/v1/render_queue", Ok(()), |st, ()| {
            crate::render_queue::list_op(st)
        })
        .await
    }

    #[tool(
        description = "Put an episode in the user's render queue: the open project as it is now, or a saved one by `episode` (its folder from list_episodes or list_videos) or `series` + `number`, as last saved (later edits are not in it until the user updates the entry). Options as `vodsmith render`: `preset` (e.g. `2160p60-h264-crf15`), `from`/`to`, loudness normalised to `lufs` (default -14; `normalize: false` keeps the mix as is), `srt` for captions, `thumbnails` for the 12 candidates, `upload: true` to upload it to YouTube once it rendered (private, with its thumbnail and metadata, no publish time; only when the user asked for the upload). The output goes to the user's export folder. The same project queued again replaces its entry. It does not start rendering: start_render_queue asks the editor to, when the user wants it to run now."
    )]
    async fn add_to_render_queue(
        &self,
        Parameters(q): Parameters<crate::render_queue::AddToQueueParams>,
    ) -> CallToolResult {
        // A saved episode is queued here, from its folder, editor or not.
        if let Ok(params) = &q
            && let Some(target) = params.target()
        {
            let Some(hook) = self.queue_hook() else {
                return library_reply::<()>(Err(ApiError::BadRequest(
                    "the render queue is not available here".into(),
                )));
            };
            let params = params.clone();
            return library_reply(
                run_library(Ok(()), move |()| {
                    crate::render_queue::add_saved(&hook, &target, &params)
                })
                .await,
            );
        }
        self.exec(
            Method::POST,
            "/v1/render_queue",
            q,
            crate::render_queue::add_op,
        )
        .await
    }

    #[tool(
        description = "The library's outros (each its own project, `<library>/outros/<id>/`): id, name, the games and series it is linked to, its project folder, its current render (null until rendered) and whether it is the project open here. A series uses its own choice first (an outro or a video file), else the outro linked to its game (the most recently linked wins). Read-only; `vodsmith outro link|unlink|members|render <id>` changes them.",
        annotations(read_only_hint = true)
    )]
    async fn list_outros(&self) -> CallToolResult {
        self.exec(Method::GET, "/v1/outros", Ok(()), |st, ()| {
            credit_roll::list_outros_op(st)
        })
        .await
    }

    #[tool(
        description = "YouTube uploads: whether VODsmith is signed in to a channel (and which), every connected channel (`channels`: VODsmith's id, name, whether it is the default, whether it has its own OAuth client, and its client's quota; channels sharing a client share one quota; a series or episode picks its channel, else the default), and today's API quota of the default channel as VODsmith counted it: the two daily allowances, video inserts (100 unless raised; one per upload) and the units the other calls share (10,000 unless raised), used and left of each, how many uploads with a thumbnail still fit (one insert and 50 units each) and when it resets (midnight Pacific). Works with no episode open. Read-only; the user uploads with `vodsmith youtube upload -p DIR` or from the editor.",
        annotations(read_only_hint = true)
    )]
    async fn youtube_status(&self) -> CallToolResult {
        self.library(Ok(()), |()| crate::youtube::overview_op())
            .await
    }

    #[tool(
        description = "The series in the library: id, name, game, title pattern, last and next episode number, episode count, folder, and the intro/outro new episodes get. Works with no episode open.",
        annotations(read_only_hint = true)
    )]
    async fn list_series(&self) -> CallToolResult {
        self.library(Ok(()), |()| library::list_series_op()).await
    }

    #[tool(
        description = "Create a series in the library: `id` (lowercase letters, digits, `_`, `-`; used in folder and file names) and display `name`; optionally `game` (eq, eql, wow, ff14, ...: picks the log parser and the outro linked to that game), `title_pattern` ({series}, {ep}, {ep:0N}, {subtitle}, {game}), `last_episode` (the next one is numbered one more) and `log_character`. Works with no episode open."
    )]
    async fn create_series(&self, Parameters(q): Parameters<CreateSeriesParams>) -> CallToolResult {
        self.library(q, library::create_series_op).await
    }

    #[tool(
        description = "The episodes of a series (`series` id): number, folder, title, subtitle and how many recordings each has. Works with no episode open.",
        annotations(read_only_hint = true)
    )]
    async fn list_episodes(&self, Parameters(q): Parameters<ListEpisodesParams>) -> CallToolResult {
        self.library(q, library::list_episodes_op).await
    }

    #[tool(
        description = "Create the next episode of a series (or `number`): its folder in the library, a project with the series, episode and `subtitle` set (the title follows the series' pattern), the `recordings` (absolute paths, in order) on the timeline and the series' intro and outro (`bookends: false` to skip). `roles` gives each audio stream's role for every recording; default the remembered ones. Every file is checked before anything is made. Editing copies are made when the user opens the episode in the editor. Works with no episode open."
    )]
    async fn create_episode(
        &self,
        Parameters(q): Parameters<CreateEpisodeParams>,
    ) -> CallToolResult {
        let prepare = q.as_ref().map_or(true, |q| q.prepare.unwrap_or(true));
        let mut result = run_library(q, library::create_episode_op).await;
        if let Ok(e) = &mut result
            && prepare
            && !e.files.is_empty()
        {
            self.preparer.enqueue(std::path::PathBuf::from(&e.path));
            e.notes.push(
                "its editing copies and waveforms are being made in the background \
                 (library_jobs shows progress)"
                    .into(),
            );
        }
        if let Ok(x) = &result {
            // Its card on the Nox board.
            crate::hooks::stage(
                std::path::Path::new(&x.path),
                crate::hooks::Stage::ReadyToEdit,
            );
        }
        library_reply(result)
    }

    #[tool(
        description = "Make the editing copies, waveforms and other background work of episodes (`episodes`: folders from list_episodes, and/or every episode of `series`) now, one at a time, while you are connected, so they are ready when the user opens them. An episode open in the editor is left to the editor. Returns library_jobs. Works with no episode open."
    )]
    async fn prepare_episodes(
        &self,
        Parameters(q): Parameters<library::PrepareParams>,
    ) -> CallToolResult {
        let dirs = run_library(q, library::prepare_dirs).await;
        if let Ok(dirs) = &dirs {
            for d in dirs {
                self.preparer.enqueue(d.clone());
            }
        }
        library_reply(dirs.map(|_| self.preparer.entries()))
    }

    #[tool(
        description = "Put the series' current outro (the library outro's latest render, or the series' outro file) on episodes (`episodes` folders, every episode of `series`, or `all: true`), replacing an older outro clip: what the editor's Append outro does, one undo step per episode. Per episode: replaced, added, current (already up to date), no_outro or skipped (and why: open elsewhere, not in a series). The episode open in the editor is changed through the editor; closed ones are edited directly and their new outro's editing copies made in the background. Works with no episode open."
    )]
    async fn update_outro(
        &self,
        Parameters(q): Parameters<library::UpdateOutroParams>,
    ) -> CallToolResult {
        library_reply(library::update_outro_op(self.open_at(), &self.preparer, q).await)
    }

    #[tool(
        description = "Render a library outro (`id`, from list_outros) the way its page's Render… does and make it the current outro.mp4 the episodes use. Runs in the background (a few minutes for a 30 s 4K outro): follow it in library_jobs, then call update_outro to put it on the episodes. Works with no episode open."
    )]
    async fn render_outro(
        &self,
        Parameters(q): Parameters<library::RenderOutroParams>,
    ) -> CallToolResult {
        let Some(hook) = self.outro_render.clone() else {
            return library_reply::<()>(Err(ApiError::BadRequest(
                "outros cannot be rendered from here".into(),
            )));
        };
        let dir = match run_library(q, library::outro_project_dir).await {
            Ok(d) => d,
            Err(e) => return library_reply::<()>(Err(e)),
        };
        let d = dir.clone();
        let started = self
            .preparer
            .run_job(&dir, "rendering the outro", move |progress, stop| {
                hook(&d, progress, stop).map(|_| 1)
            });
        if let Err(why) = started {
            return library_reply::<()>(Err(ApiError::Refused(format!(
                "not rendering the outro: {why}; follow it in library_jobs"
            ))));
        }
        library_reply(Ok::<_, ApiError>(self.preparer.entries()))
    }

    #[tool(
        description = "The standalone videos in the library (videos in no series, opened like a plain editor project): id, name, folder and how many recordings each has. Works with no episode open.",
        annotations(read_only_hint = true)
    )]
    async fn list_videos(&self) -> CallToolResult {
        self.library(Ok(()), |()| library::list_videos_op()).await
    }

    #[tool(
        description = "Create a standalone video (no series, no episode number, intro or outro): `name` (its title; the folder and export name come from it), the `recordings` (absolute paths, in order) on its timeline, `roles` per audio stream (default the remembered ones). Every file is checked first. Its editing copies are made in the background (`prepare: false` skips that). The user opens it from the library page's Videos. Works with no episode open."
    )]
    async fn create_video(
        &self,
        Parameters(q): Parameters<library::CreateVideoParams>,
    ) -> CallToolResult {
        let prepare = q.as_ref().map_or(true, |q| q.prepare.unwrap_or(true));
        let mut result = run_library(q, library::create_video_op).await;
        if let Ok(v) = &mut result
            && prepare
            && !v.files.is_empty()
        {
            self.preparer.enqueue(std::path::PathBuf::from(&v.path));
            v.notes
                .push("its editing copies are being made in the background (library_jobs)".into());
        }
        if let Ok(x) = &result {
            // Its card on the Nox board.
            crate::hooks::stage(
                std::path::Path::new(&x.path),
                crate::hooks::Stage::ReadyToEdit,
            );
        }
        library_reply(result)
    }

    #[tool(
        description = "Ask the running editor to render the waiting entries of the render queue now, one after another, as its Render all does (the queue window opens and shows the run; the editor owns the run). Refused while a render is running, when nothing is waiting, or with no editor running (the user can run `vodsmith queue run` instead); this never renders without the editor. Follow it with render_status. Only when the user asked for the renders to start."
    )]
    async fn start_render_queue(&self) -> CallToolResult {
        self.ask_editor(crate::editor::Request::StartRenderQueue)
            .await
    }

    #[tool(
        description = "Ask the running editor to open a project for the user: `episode` (a folder from list_episodes or list_videos, or an outro's project) or `series` + `number`. Refused when the editor has another project open, unless `replace: true` (only when the user asked to switch; their open project is saved and closed). Works with no episode open."
    )]
    async fn open_in_editor(
        &self,
        Parameters(q): Parameters<OpenInEditorParams>,
    ) -> CallToolResult {
        let q = match q {
            Ok(q) => q,
            Err(m) => return library_reply::<()>(Err(ApiError::BadRequest(m))),
        };
        let replace = q.replace;
        let target = crate::agent_tools::EpisodeRef {
            episode: q.episode,
            series: q.series,
            number: q.number,
        };
        let dir = match run_library(Ok(()), move |()| crate::agent_tools::resolve(&target)).await {
            Ok(d) => d,
            Err(e) => return library_reply::<()>(Err(e)),
        };
        self.ask_editor(crate::editor::Request::Open { dir, replace })
            .await
    }

    #[tool(
        description = "Where an episode stands (`episode` folder, or `series` + `number`): open in the editor or not, recordings and offline ones, prepared (editing copies and waveforms; how many are missing; whether something is preparing it now), transcripts (ready, failed, missing), pending suggested cuts, outro (current, outdated, none, no_outro, not_in_series), rendered (current, changed_since, never), the last export (preset, output, when), its render queue entry and its YouTube video. Read-only; works with no episode open.",
        annotations(read_only_hint = true)
    )]
    async fn episode_status(
        &self,
        Parameters(q): Parameters<crate::agent_tools::EpisodeRef>,
    ) -> CallToolResult {
        self.library(q, crate::agent_tools::episode_status_op).await
    }

    #[tool(
        description = "Recordings in a folder (`folder`, not its subfolders; default the folder the newest episode's recordings came from) that no project in the library uses yet, with size, length and date, grouped by name with their parts in order (`EQ SOH 3-1`, `EQ SOH 3-2` are one group, `EQ SOH 3`), and the series and episode number the name suggests. Pass a group's files in order to create_episode. Read-only; works with no episode open.",
        annotations(read_only_hint = true)
    )]
    async fn find_new_recordings(
        &self,
        Parameters(q): Parameters<crate::agent_tools::FindRecordingsParams>,
    ) -> CallToolResult {
        self.library(q, crate::agent_tools::find_new_recordings_op)
            .await
    }

    #[tool(
        description = "Set an episode's info by its folder (`episode`, from list_episodes) whether or not it is open: any of `subtitle`, `number`, `title`, `description`, `tags` (replaces the list) and `summary` (also put at the top of the description), as the Episode panel does, in one undo step. The episode open in the editor is changed through the editor (the user sees it); a closed one is edited directly; one open in another VODsmith process is refused. Returns its episode info afterwards. Works with no episode open."
    )]
    async fn set_episode_info(
        &self,
        Parameters(q): Parameters<crate::agent_tools::SetEpisodeInfoParams>,
    ) -> CallToolResult {
        library_reply(crate::agent_tools::set_episode_info_op(self.open_at(), q).await)
    }

    #[tool(
        description = "The export presets (name, size, codec, bitrate or quality, audio bitrate) and which one is the default for new exports and queue entries. Read-only; works with no episode open.",
        annotations(read_only_hint = true)
    )]
    async fn list_presets(&self) -> CallToolResult {
        let Some(hook) = self.queue_hook() else {
            return library_reply::<()>(Err(ApiError::BadRequest(
                "the presets are not available here".into(),
            )));
        };
        library_reply(Ok::<_, ApiError>((hook.presets)()))
    }

    #[tool(
        description = "Make `preset` (a name from list_presets) the default export preset, as the editor's Settings does: new exports and render queue entries use it. Only when the user asked. Works with no episode open."
    )]
    async fn set_default_preset(
        &self,
        Parameters(q): Parameters<SetDefaultPresetParams>,
    ) -> CallToolResult {
        let Some(hook) = self.queue_hook() else {
            return library_reply::<()>(Err(ApiError::BadRequest(
                "the presets are not available here".into(),
            )));
        };
        self.library(q, move |q: SetDefaultPresetParams| {
            let all = (hook.presets)();
            let known: Vec<String> = all["presets"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|p| p["name"].as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            if !known.contains(&q.preset) {
                return Err(ApiError::BadRequest(format!(
                    "unknown preset `{}` (known: {})",
                    q.preset,
                    known.join(", ")
                )));
            }
            vodsmith_media::library::set_default_preset(Some(&q.preset))
                .map_err(|e| ApiError::Internal(e.to_string()))?;
            Ok((hook.presets)())
        })
        .await
    }

    #[tool(
        description = "The background preparation started this session (by create_episode or prepare_episodes): per episode folder, waiting, running (jobs done of total, percent, what runs now), ready, failed (with errors), skipped (and why) or stopped. Works with no episode open.",
        annotations(read_only_hint = true)
    )]
    async fn library_jobs(&self) -> CallToolResult {
        library_reply(Ok::<_, ApiError>(self.preparer.entries()))
    }

    #[tool(
        description = "What is rendering right now and the render queue: `rendering` lists each render in progress (the editor's Export, a queue entry, `vodsmith render` / `queue run`) with its stage, `percent`, `elapsed_secs`, `eta_secs` and `written_bytes`; `queue` lists the entries in order with their state (waiting, rendering, done with `seconds`, failed with `reason`, cancelled), preset, output path and `out_bytes` once written. Works with no episode open. Poll it to know when a render is done.",
        annotations(read_only_hint = true)
    )]
    async fn render_status(&self) -> CallToolResult {
        let hook = self.queue_hook();
        let v = tokio::task::spawn_blocking(move || crate::render_queue::status(hook.as_ref()))
            .await
            .map_err(|e| ApiError::Internal(e.to_string()));
        library_reply(v)
    }
}
