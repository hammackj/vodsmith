//! The thumbnail tools: frames, made and rendered thumbnails, the series logo.

use axum::http::Method;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};

use super::{Parameters, VodsmithMcp};
use crate::series_logo::{self, SetSeriesLogoParams};
use crate::thumbnail::{self, FrameParams, MakeThumbnailParams};
use crate::thumbtemplate::{self, RenderThumbnailParams};

#[tool_router(router = thumbnails_router, vis = "pub(super)")]
impl VodsmithMcp {
    #[tool(
        description = "Save the video frame at one or more timeline times (`at`: `1:02:03.5`, `90s`, `5400f`) as a full-resolution JPG (quality 95) from the original recording, video only (no titles or overlays), with a JSON sidecar (timeline time, source file and time, size, project revision). Files go to `<project>/thumbnails/frames/<project>_<HH-MM-SS-FF>.jpg` (or `out`: a .jpg file for one time, or a folder); an existing file is never overwritten. `marker: true` also adds a Thumbnail marker at each time as one undo step. Fails when the original recording is offline or nothing is on the video track at that time. Returns the paths; use one as `image` or let `make_thumbnail` grab it with `from_frame`."
    )]
    async fn grab_frame(&self, Parameters(q): Parameters<FrameParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/frame", q, thumbnail::frame_op)
            .await
    }

    #[tool(
        description = "Make the episode's YouTube thumbnail from the series' Krita template, headless (takes several seconds). The background is the frame at timeline time `from_frame` (grabbed first) or an existing `image` (a grabbed frame, or a game screenshot such as EQ000053.jpg). It is added as a new layer directly above the top background layer, scaled to cover and centred, the episode number layer is set to the project's episode, the .kra is saved as `<project>/thumbnails/<series>_ep<NN>.kra` (a copy; the series file is never modified; it starts from the previous episode's .kra when there is one, else the series template, or `template`) and a JPG of at most 2 MB is exported next to it, and copied (with its PNG) beside the episode's rendered video as `<exports>/<series>-<NN>/<series>-<NN>.jpg` (`beside_video`). If the episode .kra exists this fails with already_exists unless `replace` is true (only when the user said to). Without an episode number in the project the template's number plus one is used and `episode_assumed` is true; `save_episode: true` stores it in the project. The user can fine-tune the .kra in Krita afterwards."
    )]
    async fn make_thumbnail(
        &self,
        Parameters(q): Parameters<MakeThumbnailParams>,
    ) -> CallToolResult {
        self.exec(Method::POST, "/v1/thumbnail/make", q, thumbnail::make_op)
            .await
    }

    #[tool(
        description = "Render the episode's YouTube thumbnail. When `route` is `layout`, or `auto` (default) and the project's series has a thumbnail layout but no Krita template (when it has both, `auto` is Krita, as in the editor), this draws the layout (the user designs it in the editor): the `frame` image in the layout's frame slot, the logos, fonts and text slots (`{ep}`, `{ep_title}`...), and writes `<project>/thumbnails/<series>_ep<NN>.jpg` (at most 2 MB) plus a `.thumb.json` with the choices, copies the JPG (and PNG) beside the episode's rendered video as `<exports>/<series>-<NN>/<series>-<NN>.jpg` (`beside_video`), exactly as the editor's template window does; the series' episode counter moves. `frame` is an image file (from `grab_frame`, or a game screenshot); without it the frame of the episode's last thumbnail is reused. `title` replaces `{ep_title}` on the thumbnail only; without it the saved override, else the project's subtitle. The frame's zoom and pan are whatever the user last set in the editor for that frame. Otherwise it makes the Krita thumbnail instead (same as `make_thumbnail` with `image` = `frame`; also takes `template`, `replace`, `save_episode`). `route` forces `layout` or `krita`. Needs the project to have a series and an episode number (`set_episode`). Call `get_thumbnail_layout` first to see what it will show. The layout itself can only be edited by the user."
    )]
    async fn render_thumbnail(
        &self,
        Parameters(q): Parameters<RenderThumbnailParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/thumbnail/render",
            q,
            thumbtemplate::render_op,
        )
        .await
    }

    #[tool(
        description = "Describe the project's series thumbnail layout so you can say what the thumbnail will show: the canvas size, the preset it started from (corner_badge, big_title, split, clean, title_game) when the slots still match one, and every slot (frame, image, text, panel) with its position, visibility, text pattern and the text it expands to for this episode, and the assets (logos, images, fonts) it references with the series-relative path and whether the file exists. Also the episode's rendered JPG and saved frame/title when there is one. `has_layout` is false when the series has no layout; `render_thumbnail` then uses the Krita template. Read only."
    )]
    async fn get_thumbnail_layout(&self) -> CallToolResult {
        self.exec(Method::GET, "/v1/thumbnail/layout", Ok(()), |st, ()| {
            thumbtemplate::layout_op(st)
        })
        .await
    }

    #[tool(
        description = "Set or clear a series' logos. `series` is the series id; `series_logo` and `game_logo` are image files (PNG, JPG or WebP; SVG is refused) that are copied into the series folder; `clear` lists `series` and/or `game` logos to remove. `add_series_logos` adds more series logos (logo 2, 3, ...) so episodes can alternate between them; `remove_series_logo` removes logo N (2 or more). An episode picks its logo with `set_episode` `series_logo`. This changes the user's series library, not the project, and is not undoable."
    )]
    async fn set_series_logo(
        &self,
        Parameters(q): Parameters<SetSeriesLogoParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/series/logo",
            q,
            series_logo::set_series_logo_op,
        )
        .await
    }
}
