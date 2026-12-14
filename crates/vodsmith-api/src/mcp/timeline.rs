//! The tools that read the open episode and edit its timeline: cuts, clips,
//! transitions, audio, markers, titles, overlays and undo groups.

use axum::http::Method;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};

use super::{Parameters, VodsmithMcp};
use crate::gain_preset::{self, GainPresetParams};
use crate::jlcut::{self, SetAudioCutParams};
use crate::overlay::{self, AddOverlayParams, EditOverlayParams};
use crate::read::{self, CutsQuery, EventsQuery, FindQuery, RangeQuery, TimelineQuery};
use crate::speed::{self, SetSpeedParams};
use crate::transitions::{
    self, AddTransitionParams, RemoveTransitionParams, SetClipFadesParams, SetTransitionParams,
};
use crate::trim_ends::{self, TrimEndsParams};
use crate::write::{
    self, AddTitleParams, ApplyCutsParams, BeginGroupParams, EditTitleParams, EndGroupParams,
    MarkerParams, MoveClipParams, ProposeCutsParams, RippleDeleteParams, SetVolumeParams,
    SplitParams, TrimParams,
};

#[tool_router(router = timeline_router, vis = "pub(super)")]
impl VodsmithMcp {
    #[tool(
        description = "Overview of the project: duration, frame rate, tracks (ids, kinds, clip counts), clip/asset/marker counts, number of pending suggested cuts, undo depth and per-recording analysis state (transcript, silence, activity, events: ready, failed or missing). Call this first.",
        annotations(read_only_hint = true)
    )]
    async fn project_status(&self) -> CallToolResult {
        self.exec(Method::GET, "/v1/status", Ok(()), |st, ()| {
            read::status_op(st)
        })
        .await
    }

    #[tool(
        description = "The clips on the timeline: id, track, source asset, start/end (`t`/`end` as H:MM:SS.mmm plus exact `t_ns`/`end_ns`), label and link group. Optionally limited to one track (`t3`) or a time window (`start`/`end`). Paginated: pass `next_cursor` back as `cursor` for the next page.",
        annotations(read_only_hint = true)
    )]
    async fn timeline_summary(&self, Parameters(q): Parameters<TimelineQuery>) -> CallToolResult {
        self.exec(Method::GET, "/v1/timeline", q, read::timeline_op)
            .await
    }

    #[tool(
        description = "Transcript lines of what is on the timeline, with timeline timestamps; optionally only lines overlapping a window (`start`/`end`). Text that has been cut is not included. Recordings without a transcript contribute nothing (see project_status). Paginated.",
        annotations(read_only_hint = true)
    )]
    async fn transcript(&self, Parameters(q): Parameters<RangeQuery>) -> CallToolResult {
        self.exec(Method::GET, "/v1/transcript", q, read::transcript_op)
            .await
    }

    #[tool(
        description = "Game log events (fights, deaths, level ups, loot, zone changes) that are on the timeline, with timeline timestamps. Filter by `kind` and/or a window (`start`/`end`). Paginated.",
        annotations(read_only_hint = true)
    )]
    async fn events(&self, Parameters(q): Parameters<EventsQuery>) -> CallToolResult {
        self.exec(Method::GET, "/v1/events", q, read::events_op)
            .await
    }

    #[tool(
        description = "Suggested cuts (from the user, detectors or you) with reason, confidence, status (pending, accepted, rejected) and where they land on the timeline. A cut marked `stale` no longer has any of its footage on the timeline. Filter by `status` and `min_confidence`. Paginated.",
        annotations(read_only_hint = true)
    )]
    async fn suggested_cuts(&self, Parameters(q): Parameters<CutsQuery>) -> CallToolResult {
        self.exec(
            Method::GET,
            "/v1/suggested_cuts",
            q,
            read::suggested_cuts_op,
        )
        .await
    }

    #[tool(
        description = "Search transcript text and event labels (case-insensitive) for `q`. Hits carry timeline timestamps. Paginated.",
        annotations(read_only_hint = true)
    )]
    async fn find(&self, Parameters(q): Parameters<FindQuery>) -> CallToolResult {
        self.exec(Method::GET, "/v1/find", q, read::find_op).await
    }

    #[tool(
        description = "Suggest cuts for the user to review; the timeline does not change. Each range is a span to remove, either timeline times (default) or, with `asset`, times in that recording. Give a `reason` the user will read and optionally a `confidence` (0.0 to 1.0). This is the preferred way to propose removals."
    )]
    async fn propose_cuts(&self, Parameters(q): Parameters<ProposeCutsParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/propose_cuts", q, write::propose_cuts_op)
            .await
    }

    #[tool(
        description = "Accept suggested cuts: ripple-deletes what they cover. ONLY use this when the user has asked you to apply cuts; otherwise use propose_cuts and let them decide. Give `ids` (suggested cut ids like `s9`) or `ranges` (accepts every pending suggestion touching those timeline spans). One undo step."
    )]
    async fn apply_cuts(&self, Parameters(q): Parameters<ApplyCutsParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/apply_cuts", q, write::apply_cuts_op)
            .await
    }

    #[tool(
        description = "Split clips at a timeline time (`at`), all clips under it or only the given `clips` (ids like `c12`). Linked clips (a video clip and its audio) are split together."
    )]
    async fn split(&self, Parameters(q): Parameters<SplitParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/split", q, write::split_op)
            .await
    }

    #[tool(
        description = "Remove the span `start` to `end` from every track and close the gap, moving later material (and markers) earlier. Timeline times."
    )]
    async fn ripple_delete(&self, Parameters(q): Parameters<RippleDeleteParams>) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/ripple_delete",
            q,
            write::ripple_delete_op,
        )
        .await
    }

    #[tool(
        description = "Move one edge of a clip (`edge`: `in` = start, `out` = end) to the timeline time `to`. Linked clips follow. With `ripple` true the gap that opens is closed. The edge is limited to the source footage; the response notes say if it was clamped."
    )]
    async fn trim(&self, Parameters(q): Parameters<TrimParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/trim", q, write::trim_op).await
    }

    #[tool(
        description = "Move clips (and their linked clips) by a time delta `by` (negative = earlier), optionally onto another track (`to_track`). Whatever they land on is overwritten."
    )]
    async fn move_clip(&self, Parameters(q): Parameters<MoveClipParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/move_clip", q, write::move_clip_op)
            .await
    }

    #[tool(
        description = "Set the volume of a track (`t3`) or an audio clip (`c12`). `gain` is linear (`0.5` = half, `1.0` = unchanged, max `4.0`) or in decibels (`-6db`)."
    )]
    async fn set_volume(&self, Parameters(q): Parameters<SetVolumeParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/set_volume", q, write::set_volume_op)
            .await
    }

    #[tool(
        description = "Add a transition at a cut between two adjacent clips on a video track. `at` is the cut's timeline time (the cut nearest to it, within one frame, is used; the error lists the nearest cuts if there is none). `kind`: `dissolve` (default; the outgoing picture blends into the incoming one) or `dip_to_black` (the outgoing clip fades to black, the incoming one fades up from black). `duration` (default `1s`) is centred on the cut and never changes the timeline length; it is shortened, with a note, if the clips are shorter. A dissolve needs HANDLES: unused source footage past the left clip's end and before the right clip's start, each at least half the duration (timeline_summary shows them per transition as `left_handle_ns`/`right_handle_ns`). A clip trimmed right at the end of its recording has none; then the dissolve is refused, so use `dip_to_black`, which needs no handles. Linked audio crossfades with it. Later edits that break the cut remove the transition (the response notes say so). The response summary gives the new transition id (`x3`)."
    )]
    async fn add_transition(
        &self,
        Parameters(q): Parameters<AddTransitionParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/add_transition",
            q,
            transitions::add_transition_op,
        )
        .await
    }

    #[tool(
        description = "Change the `kind` (`dissolve` or `dip_to_black`) and/or `duration` of a transition (`id` like `x3`, listed by timeline_summary). Switching to a dissolve is refused if a side has no handle (unused source footage); keep or switch to `dip_to_black` then."
    )]
    async fn set_transition(
        &self,
        Parameters(q): Parameters<SetTransitionParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/set_transition",
            q,
            transitions::set_transition_op,
        )
        .await
    }

    #[tool(description = "Remove a transition (`id` like `x3`); the cut stays a plain cut.")]
    async fn remove_transition(
        &self,
        Parameters(q): Parameters<RemoveTransitionParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/remove_transition",
            q,
            transitions::remove_transition_op,
        )
        .await
    }

    #[tool(
        description = "Set the video fades of a video or overlay (title) clip (`clip` like `c12`): `fade_in` from black (from transparent on overlay tracks) and/or `fade_out` to black, e.g. `1s`; `0s` removes a fade, a field left out is kept. The clip's linked audio fades the same way in the same undo step unless `video_only` is true. Fades longer than the clip are shortened, with a note. Audio clips are refused."
    )]
    async fn set_clip_fades(
        &self,
        Parameters(q): Parameters<SetClipFadesParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/set_clip_fades",
            q,
            transitions::set_clip_fades_op,
        )
        .await
    }

    #[tool(
        description = "Remove the dead air before the first thing said and after the last thing said, on every track (one undo step). Speech is found on the Mic stream only (the transcript when there is one, else the Mic silence, computed on demand; Discord and game audio are ignored) and mapped to the edited timeline. The head cut ends `lead_in` (default 0.5s) before the first word and the tail cut starts `tail_out` (default 1s) after the last, on frame boundaries. Use `dry_run` first to show the user the two ranges and the speech times; nothing changes. The answer has `nothing_to_do: true` when both ends are already tight."
    )]
    async fn trim_ends(&self, Parameters(q): Parameters<TrimEndsParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/trim_ends", q, trim_ends::trim_ends_op)
            .await
    }

    #[tool(
        description = "List the gain presets, or apply one to audio clips or to a track. Built in: `Lower music` (-45 %, i.e. the volume x0.55, -5.19 dB) and `Voice boost` (+1 dB); the user may have edited them or added their own, so list first when unsure (no `preset`). Give `preset` and either `clips` (audio clip ids like `c12`) or one `track` (`t3` or its name, e.g. `Music`). A preset multiplies the gain that is already there (Lower music twice gives x0.3025) and refuses a result above +12 dB. Several clips are still one undo step. The answer lists each changed gain."
    )]
    async fn apply_gain_preset(
        &self,
        Parameters(q): Parameters<GainPresetParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/gain_preset",
            q,
            gain_preset::gain_preset_op,
        )
        .await
    }

    #[tool(
        description = "Play clips at a constant speed, from 0.25x to 16x (`speed`: `4x`, `2`, `0.5x`, `1/2` or `normal`). The clip keeps the same source, so at 4x a 10 s clip lasts 2.5 s on the timeline and the clips after it move up (one undo step); transcript, events and captions follow. Give exactly one target: `clips` (ids like `c12`; their linked clips change with them), a timeline range (`start` and `end`, the clips are split at its edges), or `cuts` (pending suggested cuts such as dead air: they are played fast instead of cut, and marked rejected). `audio`: `auto` (default: silent above 2x, pitch-corrected up to 2x), `keep` (pitch-corrected up to 10x) or `mute`. `normal` restores the original speed. The answer lists each changed clip and the timeline length before and after."
    )]
    async fn set_speed(&self, Parameters(q): Parameters<SetSpeedParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/set_speed", q, speed::set_speed_op)
            .await
    }

    #[tool(
        description = "J and L cuts: let the audio of a cut start before its video (`lead`, a J cut) or run on past it (`tail`, an L cut), e.g. `lead: \"1s\"` so the next scene's sound begins a second early, or `tail: \"12f\"`. `clips` are ids like `c12`: a video clip stands for the audio clips linked to it (all of its recording's streams), an audio clip for itself; they must be linked. The values are absolute (`0` takes the audio back to its video's edge; a negative value makes the audio shorter) and are limited by the recording's own audio around the clip, with a note when clamped. The audio next to it on the same track is trimmed underneath (it stays linked to its own video), and moving, trimming or rippling the video keeps the offset. One undo step. The answer lists each audio clip's lead and tail."
    )]
    async fn set_audio_cut(&self, Parameters(q): Parameters<SetAudioCutParams>) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/set_audio_cut",
            q,
            jlcut::set_audio_cut_op,
        )
        .await
    }

    #[tool(description = "Add a note marker with a name at a timeline time.")]
    async fn add_marker(&self, Parameters(q): Parameters<MarkerParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/add_marker", q, write::add_marker_op)
            .await
    }

    #[tool(
        description = "Add a chapter at a timeline time; `name` is the chapter title in the YouTube description."
    )]
    async fn add_chapter(&self, Parameters(q): Parameters<MarkerParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/add_chapter", q, write::add_chapter_op)
            .await
    }

    #[tool(
        description = "Add a text title over the video for a time span. Give `start` and either `end` or `duration` (timeline times, e.g. `10s`, `0:01:05.5`, `90f`), and the `text` (1-500 characters). `style` is the placement: `lower_third` (default, bottom left), `center` or `top`; `size` is the font size in pixels at 1080p (8-400, default 64). `track` is an overlay track id (`t2`); by default the first overlay track. It fails if the span overlaps another clip on that track. The response's `clip` field is the new clip id (`c12`) for edit_title, move_clip, trim or split."
    )]
    async fn add_title(&self, Parameters(q): Parameters<AddTitleParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/add_title", q, write::add_title_op)
            .await
    }

    #[tool(
        description = "Change the `text`, placement (`style`: `lower_third`, `center`, `top`) and/or font `size` (pixels at 1080p, 8-400) of an existing title clip (`clip`, like `c12`). Fields you leave out are unchanged. To change when it shows, use trim or move_clip."
    )]
    async fn edit_title(&self, Parameters(q): Parameters<EditTitleParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/edit_title", q, write::edit_title_op)
            .await
    }

    #[tool(
        description = "Put a still image over the picture: a watermark, a sliding corner card or a subscribe card. `preset`: `watermark` (small, faint, in a corner, for the whole episode unless you give `start`/`end`), `corner_card` (slides in from the side, holds, slides out; needs `start`, lasts `duration`, default 6 s, `slide` is the time each slide takes, default 0.5 s), `subscribe_card` (a corner card from a series image asset, bigger by default) or `custom` (a static image at `x`, `y`, `width`, `opacity`). `image` is an absolute file path (PNG, JPEG or WebP) or the name of an image asset of the episode's series (`subscribe.png`). `corner`: `top-left`, `top-right`, `bottom-left`, `bottom-right`. `width` is a fraction of the frame width (the picture keeps its shape), `opacity` 0 to 1, `x` and `y` are the left and top edge as fractions of the frame. The overlay goes on the first overlay track that is free over its range; it fails if none is (add an overlay track first) or if you name a `track` that is busy. The response's `clip` field is the new clip id for edit_overlay, move_clip, trim, split or set_clip_fades (fade a watermark in and out with that). One undo step."
    )]
    async fn add_overlay(&self, Parameters(q): Parameters<AddOverlayParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/add_overlay", q, overlay::add_overlay_op)
            .await
    }

    #[tool(
        description = "Change an image overlay (`clip`, like `c12`): its `image`, position (`x`, `y`: left and top edge as fractions of the frame), `width` (a fraction of the frame width), `opacity` (0 to 1) and/or its position `keys` (a list of `{at, x, y, width}`, `at` relative to the clip start; linear between keys, held before the first and after the last; an empty list removes them). Fields you leave out are unchanged. To change when it shows, use trim or move_clip."
    )]
    async fn edit_overlay(&self, Parameters(q): Parameters<EditOverlayParams>) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/edit_overlay",
            q,
            overlay::edit_overlay_op,
        )
        .await
    }

    #[tool(
        description = "Start an undo group: every edit you make until end_group is one undo step for the user, shown under `label`. Auto-closes after 60 seconds without an edit. Without a group, each edit call is its own step. Fails with `group_already_open` (naming the open group) if you already have one open: call end_group first."
    )]
    async fn begin_group(&self, Parameters(q): Parameters<BeginGroupParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/groups/begin", q, write::begin_group_op)
            .await
    }

    #[tool(description = "Close the undo group opened by begin_group.")]
    async fn end_group(&self, Parameters(q): Parameters<EndGroupParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/groups/end", q, write::end_group_op)
            .await
    }
}
