//! The effect tools, and punch-ins (zoom effects).

use axum::http::Method;
use rmcp::model::CallToolResult;
use rmcp::{tool, tool_router};

use super::{Parameters, VodsmithMcp};
use crate::effects::{
    self, AddEffectParams, EditEffectParams, EffectsQuery, MoveEffectParams, RemoveEffectParams,
    SetEffectKeysParams,
};
use crate::zoom::{
    self, AcceptPunchInsParams, PunchInRequest, RejectPunchInsParams, SuggestPunchInsParams,
};

#[tool_router(router = effects_router, vis = "pub(super)")]
impl VodsmithMcp {
    #[tool(
        description = "Punch in: zoom a video clip in around a point for a few seconds, easing in and out (one undo step). `at` is the timeline time it starts; `clip` defaults to the video clip there. `scale` is the zoom factor (default 1.3, up to 4), `duration` the whole length with the eases (default 3s; shortened to end with the clip), `cx`/`cy` the point to look at as fractions of the frame (default 0.5, 0.5; the window stops at the frame's edge). A clip's punch-ins are keys on its one `zoom` effect (parameters `zoom_scale`, `zoom_cx`, `zoom_cy`), created if missing; punch-ins on a clip must not overlap. Use suggest_punch_ins to find moments."
    )]
    async fn punch_in(&self, Parameters(q): Parameters<PunchInRequest>) -> CallToolResult {
        self.exec(Method::POST, "/v1/punch_in", q, zoom::punch_in_op)
            .await
    }

    #[tool(
        description = "Propose punch-in moments from the peaks of what is on the timeline: game log events (deaths, level ups, loot) and lively talk (exclamations, laughter). Each suggestion (`z1`, ...) has `at` (the zoom's start, a second before the peak), `duration`, a `score`, a `reason` and the `clip` it would go on; `count` limits how many (default 6). It needs a game log with analyzed events and/or transcripts; `warnings` say what was missing. Nothing changes in the project: suggestions replace the earlier ones and wait for the user (or accept_punch_in_suggestions)."
    )]
    async fn suggest_punch_ins(
        &self,
        Parameters(q): Parameters<SuggestPunchInsParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/suggest_punch_ins",
            q,
            zoom::suggest_punch_ins_op,
        )
        .await
    }

    #[tool(
        description = "Turn suggestions from suggest_punch_ins into punch-ins (1.3x around the middle of the frame, `ids` like `[\"z1\"]` or `all: true`). One undo step. Change the centre or scale afterwards with set_effect_keys on the clip's zoom effect. ONLY use this when the user asked you to apply them."
    )]
    async fn accept_punch_in_suggestions(
        &self,
        Parameters(q): Parameters<AcceptPunchInsParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/accept_punch_in_suggestions",
            q,
            zoom::accept_punch_in_suggestions_op,
        )
        .await
    }

    #[tool(description = "Throw away suggestions from suggest_punch_ins (`ids`, or `all: true`).")]
    async fn reject_punch_in_suggestions(
        &self,
        Parameters(q): Parameters<RejectPunchInsParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/reject_punch_in_suggestions",
            q,
            zoom::reject_punch_in_suggestions_op,
        )
        .await
    }

    #[tool(
        description = "List the effect kinds there are, with each kind's parameters (name, limits, neutral value), whether it works on audio and/or video, and `defaults`, the JSON shape of its whole parameters. Call this before add_effect so you know what can be set; new kinds appear here automatically. Effects can sit on a clip or on a whole track; they are applied in list order.",
        annotations(read_only_hint = true)
    )]
    async fn list_effect_kinds(&self) -> CallToolResult {
        self.exec(Method::GET, "/v1/effect_kinds", Ok(()), |st, ()| {
            effects::kinds_op(st)
        })
        .await
    }

    #[tool(
        description = "List the effects in the project (`id` like `e6`, `kind`, the `owner` clip or track, `index` = order among the owner's effects, `enabled`, the static `params` and any `keys`), optionally only those of one `clip` (`c12`) or `track` (`t3`). Key times are relative to the clip's start for a clip effect and timeline times for a track effect.",
        annotations(read_only_hint = true)
    )]
    async fn list_effects(&self, Parameters(q): Parameters<EffectsQuery>) -> CallToolResult {
        self.exec(Method::GET, "/v1/effects", q, effects::list_op)
            .await
    }

    #[tool(
        description = "Add an effect of `kind` (see list_effect_kinds) to a `clip` (`c12`) or a `track` (`t3`). It starts neutral; give `set` (parameter name to number, e.g. `{\"gain\": 0.5}`) or the whole `params` JSON to configure it, and `index` to place it among the owner's effects (default last). Unknown kinds, unknown parameters and values out of range are refused with the kind's schema in the message. One undo step; the answer's `effect` is the new id (`e6`). Animate a parameter with set_effect_keys."
    )]
    async fn add_effect(&self, Parameters(q): Parameters<AddEffectParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/add_effect", q, effects::add_effect_op)
            .await
    }

    #[tool(
        description = "Change an effect (`id` like `e6`): `enabled` true/false (a disabled effect does nothing but keeps its settings) and/or its static parameters with `set` (e.g. `{\"gain\": 0.5}`) or a whole `params` JSON of its own kind. A parameter that has keys follows its keys; the static value is used where there are none. The kind cannot change. Bad values are refused with the kind's schema."
    )]
    async fn edit_effect(&self, Parameters(q): Parameters<EditEffectParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/edit_effect", q, effects::edit_effect_op)
            .await
    }

    #[tool(
        description = "Animate effect parameters. `keys` is a list of `{param, at, value}`; for each parameter named, these keys replace its old ones (linear between keys, held before the first and after the last). `at` is relative to the clip's start for a clip effect and timeline time for a track effect (`2.5s`, `1:02.5`, `90f`, or nanoseconds). `clear` is a list of parameters whose keys to remove. Example: fade a clip's volume out: `{\"id\": \"e6\", \"keys\": [{\"param\": \"gain\", \"at\": \"8s\", \"value\": 1}, {\"param\": \"gain\", \"at\": \"10s\", \"value\": 0}]}`. Keys must lie inside the clip and the values within the parameter's limits."
    )]
    async fn set_effect_keys(
        &self,
        Parameters(q): Parameters<SetEffectKeysParams>,
    ) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/set_effect_keys",
            q,
            effects::set_effect_keys_op,
        )
        .await
    }

    #[tool(description = "Remove an effect (`id` like `e6`, from list_effects). One undo step.")]
    async fn remove_effect(&self, Parameters(q): Parameters<RemoveEffectParams>) -> CallToolResult {
        self.exec(
            Method::POST,
            "/v1/remove_effect",
            q,
            effects::remove_effect_op,
        )
        .await
    }

    #[tool(
        description = "Move an effect to position `index` among its owner's effects (0 is applied first). Order matters for effects that do not commute."
    )]
    async fn move_effect(&self, Parameters(q): Parameters<MoveEffectParams>) -> CallToolResult {
        self.exec(Method::POST, "/v1/move_effect", q, effects::move_effect_op)
            .await
    }
}
