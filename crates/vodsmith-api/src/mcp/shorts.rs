//! The tools for vertical shorts cut from the episode.

use axum::http::Method;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};

use super::{Parameters, VodsmithMcp};
use crate::shorts::{
    self, AcceptShortSuggestionsParams, AddShortParams, EditShortParams,
    RejectShortSuggestionsParams, RemoveShortParams, RenderShortParams, SetCropKeysParams,
    SuggestShortsParams,
};

#[tool_router(router = shorts_router, vis = "pub(super)")]
impl VodsmithMcp {
    #[tool(
        description = "List the shorts (vertical 9:16 clips cut from the edited timeline for YouTube Shorts) and the open highlight suggestions. A short has an id (`h5`), `name`, timeline `start`/`end`, `crop` keys (where the 9:16 window sits: `x` is the window's centre as a fraction of the frame width, `at` is time into the short; no keys means centred), `captions` (burned in from the mic transcript, or null) and `hide_titles`. `suggestions` are from suggest_shorts (`g1`, ...).",
        annotations(read_only_hint = true)
    )]
    async fn list_shorts(&self) -> CallToolResult {
        self.exec(Method::GET, "/v1/shorts", Ok(()), |st, ()| {
            shorts::list_op(st)
        })
        .await
    }

    #[tool(
        description = "Add a short from timeline `start` to `end` (e.g. `10s`, `1:02:03.5`, `5400f`). It may be at most `max_len` long (default 60s; YouTube Shorts allow up to 3 minutes, so pass a larger `max_len` only when the user wants one). `name` becomes the output file name (no slashes; default `Short <start>`). `captions: true` burns captions in from the mic transcript (`caption_lines` 1-3, `caption_chars` 8-60, `caption_size` 16-200 px, `caption_style` `lines` or `words`: groups of 1-3 words with the spoken word highlighted). The new short is centred; use set_short_crop to follow the action. One undo step. The response summary names the new id (`h5`)."
    )]
    async fn add_short(&self, Parameters(q): Parameters<AddShortParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/add_short", q, shorts::add_short_op)
            .await
    }

    #[tool(
        description = "Change a short (`id` like `h5`): `name`, `start` and/or `end` on the timeline (crop keys past a shorter end are dropped), `captions` (true/false and the caption_* style) and `hide_titles` (leave the episode's title clips out of the render). Fields you leave out are unchanged. `max_len` (default 60s) is checked when the range changes."
    )]
    async fn edit_short(&self, Parameters(q): Parameters<EditShortParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/edit_short", q, shorts::edit_short_op)
            .await
    }

    #[tool(
        description = "Set where the 9:16 crop window sits over the 16:9 frame during a short (`id` like `h5`). `keys` is the complete list of `{at, x}`: `at` is time into the short (`0s`, `4.5s`), `x` the window's centre from 0.0 (left) to 1.0 (right), clamped so the window stays in the frame. The window moves in a straight line between keys and holds the first and last key outside them. An empty list centres it. This replaces all earlier keys."
    )]
    async fn set_short_crop(&self, Parameters(q): Parameters<SetCropKeysParams>) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/set_crop_keys",
            q,
            shorts::set_crop_keys_op,
        )
        .await
    }

    #[tool(description = "Remove a short (`id` like `h5`). Rendered files are left alone.")]
    async fn remove_short(&self, Parameters(q): Parameters<RemoveShortParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/remove_short", q, shorts::remove_short_op)
            .await
    }

    #[tool(
        description = "Render a short (`id` like `h5`) to a 1080x1920 MP4 and a cover JPG under `<exports>/<name>/shorts/`; the answer has their paths. With the editor open the render is queued in its Jobs panel and the call returns at once with `state: queued` (see the `jobs` tool, or pass `wait: true` to wait for `done`/`failed`); without it the call waits. A short with captions needs a transcript of the mic. `lufs` normalizes the loudness (e.g. -14)."
    )]
    async fn render_short(&self, Parameters(q): Parameters<RenderShortParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/render_short", q, shorts::render_short_op)
            .await
    }

    #[tool(
        description = "Propose highlight ranges for shorts from what is on the timeline: game log events (deaths, level ups, loot, fights, zone changes), transcript energy (lively talk, exclamations, laughter, reactions such as \"no way\" or \"let's go\") and video activity. Each suggestion (`g1`, ...) has a timeline range of at most `max_len` (default 60s; `target` is the length to aim for, default 30s), a `score` and a `reason`; `count` limits how many (default 10, at most 40) and `min_score` sets how much must happen (default 3; lower finds more, weaker ones). It needs a game log with analyzed events and/or transcripts; `warnings` say what was missing. Nothing changes in the project: suggestions replace the earlier ones and wait for the user (or accept_short_suggestions) to turn them into shorts."
    )]
    async fn suggest_shorts(
        &self,
        Parameters(q): Parameters<SuggestShortsParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/suggest_shorts",
            q,
            shorts::suggest_shorts_op,
        )
        .await
    }

    #[tool(
        description = "Turn suggestions from suggest_shorts into shorts (`ids` like `[\"g1\"]`, or `all: true`), named `Highlight <start>` (or `name` for one). One undo step. `captions: true` burns captions in. Stale suggestions (the timeline changed) are refused if the range no longer fits."
    )]
    async fn accept_short_suggestions(
        &self,
        Parameters(q): Parameters<AcceptShortSuggestionsParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/accept_short_suggestions",
            q,
            shorts::accept_short_suggestions_op,
        )
        .await
    }

    #[tool(description = "Throw away suggestions from suggest_shorts (`ids`, or `all: true`).")]
    async fn reject_short_suggestions(
        &self,
        Parameters(q): Parameters<RejectShortSuggestionsParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/reject_short_suggestions",
            q,
            shorts::reject_short_suggestions_op,
        )
        .await
    }
}
