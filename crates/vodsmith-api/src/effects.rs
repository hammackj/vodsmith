//! Effects over the API: list the kinds
//! and the effects, add, edit, key, remove and reorder them.
//!
//! - `GET /v1/effect_kinds`, `GET /v1/effects`, `POST /v1/add_effect`,
//!   `edit_effect`, `set_effect_keys`, `remove_effect` and `move_effect`,
//!   with the MCP tools `list_effect_kinds`, `list_effects`, `add_effect`,
//!   `edit_effect`, `set_effect_keys`, `remove_effect` and `move_effect`.
//! - Everything is generic over the kind registry
//!   (`vodsmith_core::effect::EffectKind::ALL` and `info()`), so a new kind
//!   shows up in `list_effect_kinds` and works through these endpoints with
//!   no change here. Parameters are set by name (`set`: `{"gain": 0.5}`) for
//!   the registry's animatable parameters, or whole with `params` (the
//!   tagged JSON of the kind, `{"kind": "gain", "gain": 0.5}`) for anything
//!   else a kind has.
//! - The `build_*` functions are public so the command line builds the very
//!   same commands (and gives the same errors) in both of its modes.
//! - Unknown kinds, unknown parameters and values out of range are refused
//!   with the kind's schema in the message.

use std::collections::BTreeMap;
use std::str::FromStr;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{Effect, EffectKind, EffectOwner, EffectParam, EffectParams, Key};
use vodsmith_core::model::{ClipId, EffectId, Project, TrackId};
use vodsmith_core::time::Ns;

use crate::read::parse_ns;
use crate::server::{ApiError, AppState, OpResult, Reply, respond_op};
use crate::write::{WriteResult, handle, write_op};

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

// ------------------------------------------------------------------- kinds

/// One parameter of an effect kind.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ParamOut {
    /// The name to use in `set`, `keys` and `clear`.
    pub name: String,
    pub label: String,
    pub min: f64,
    pub max: f64,
    /// The value at which the effect does nothing.
    pub neutral: f64,
}

/// One effect kind, from the registry.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KindOut {
    /// The name to use as `kind`.
    pub name: String,
    pub label: String,
    /// Works on audio clips and tracks.
    pub audio: bool,
    /// Works on video and overlay clips and tracks.
    pub video: bool,
    /// The parameters that can be set by name and keyframed.
    pub params: Vec<ParamOut>,
    /// The params a new effect starts with (neutral), as the JSON `params`
    /// takes; shows every field of the kind, including any that is not in
    /// `params`.
    pub defaults: serde_json::Value,
    /// One line: `gain: gain 0..4 (neutral 1)`.
    pub schema: String,
}

fn num(v: f64) -> String {
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// `gain: gain 0..4 (neutral 1)`, the schema line of a kind.
pub fn schema_line(kind: EffectKind) -> String {
    let i = kind.info();
    let params: Vec<String> = i
        .params
        .iter()
        .map(|p| {
            format!(
                "{} {}..{} (neutral {})",
                p.param.name(),
                num(p.min),
                num(p.max),
                num(p.neutral)
            )
        })
        .collect();
    let on = match (i.audio, i.video) {
        (true, true) => "audio and video",
        (true, false) => "audio",
        _ => "video",
    };
    if params.is_empty() {
        format!("{}: on {on}; no parameters to set by name", i.name)
    } else {
        format!("{}: on {on}; {}", i.name, params.join(", "))
    }
}

pub fn kind_out(kind: EffectKind) -> KindOut {
    let i = kind.info();
    KindOut {
        name: i.name.to_string(),
        label: i.label.to_string(),
        audio: i.audio,
        video: i.video,
        params: i
            .params
            .iter()
            .map(|p| ParamOut {
                name: p.param.name().to_string(),
                label: p.label.to_string(),
                min: p.min,
                max: p.max,
                neutral: p.neutral,
            })
            .collect(),
        defaults: serde_json::to_value(kind.default_params()).unwrap_or_default(),
        schema: schema_line(kind),
    }
}

/// Every kind in the registry, in menu order.
pub fn kind_outs() -> Vec<KindOut> {
    EffectKind::ALL.iter().copied().map(kind_out).collect()
}

/// Every kind's schema line, for error messages.
fn all_schemas() -> String {
    EffectKind::ALL
        .iter()
        .map(|k| schema_line(*k))
        .collect::<Vec<_>>()
        .join("; ")
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EffectKindsResult {
    pub kinds: Vec<KindOut>,
}

pub(crate) async fn kinds_op(st: AppState) -> OpResult<EffectKindsResult> {
    Ok(Reply {
        revision: st.shared.revision(),
        data: EffectKindsResult { kinds: kind_outs() },
    })
}

pub(crate) async fn kinds(State(st): State<AppState>) -> Response {
    let r = kinds_op(st.clone()).await;
    respond_op(&st, r)
}

// ------------------------------------------------------------------- views

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct KeyOut {
    /// Relative to the clip (clip effects) or the timeline (track effects),
    /// `H:MM:SS.mmm`.
    pub at: String,
    pub at_ns: i64,
    pub value: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ParamKeysOut {
    pub param: String,
    pub keys: Vec<KeyOut>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EffectView {
    /// `e6`.
    pub id: String,
    pub kind: String,
    /// `clip` or `track`.
    pub owner_type: String,
    /// `c12` or `t3`.
    pub owner: String,
    /// Position among the owner's effects (0 is applied first).
    pub index: usize,
    pub enabled: bool,
    /// The static parameters, as the JSON `params` takes.
    pub params: serde_json::Value,
    /// Animated parameters.
    pub keys: Vec<ParamKeysOut>,
}

pub fn effect_view(p: &Project, e: &Effect) -> EffectView {
    let (owner_type, owner) = match e.owner {
        EffectOwner::Clip(c) => ("clip", c.to_string()),
        EffectOwner::Track(t) => ("track", t.to_string()),
    };
    let index = p
        .effects
        .iter()
        .filter(|o| o.owner == e.owner)
        .position(|o| o.id == e.id)
        .unwrap_or(0);
    EffectView {
        id: e.id.to_string(),
        kind: e.kind().name().to_string(),
        owner_type: owner_type.to_string(),
        owner,
        index,
        enabled: e.enabled,
        params: serde_json::to_value(e.params).unwrap_or_default(),
        keys: e
            .keys
            .iter()
            .map(|k| ParamKeysOut {
                param: k.param.name().to_string(),
                keys: k
                    .points
                    .iter()
                    .map(|k| KeyOut {
                        at: k.at.to_clock(),
                        at_ns: k.at.0,
                        value: k.value,
                    })
                    .collect(),
            })
            .collect(),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct EffectsQuery {
    /// Only the effects of this clip (`c12`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<String>,
    /// Only the effects of this track (`t3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EffectsList {
    pub effects: Vec<EffectView>,
}

/// The effects of `q`'s owner (all when none), as the API lists them.
pub fn list_effects(p: &Project, q: &EffectsQuery) -> Result<EffectsList, ApiError> {
    let owner = owner_opt(p, q.clip.as_deref(), q.track.as_deref())?;
    Ok(EffectsList {
        effects: p
            .effects
            .iter()
            .filter(|e| owner.is_none_or(|o| e.owner == o))
            .map(|e| effect_view(p, e))
            .collect(),
    })
}

pub(crate) async fn list_op(st: AppState, q: EffectsQuery) -> OpResult<EffectsList> {
    let snap = st.shared.snapshot();
    Ok(Reply {
        revision: snap.revision,
        data: list_effects(&snap, &q)?,
    })
}

pub(crate) async fn list(
    State(st): State<AppState>,
    q: Result<Query<EffectsQuery>, QueryRejection>,
) -> Response {
    let r = match q {
        Ok(Query(q)) => list_op(st.clone(), q).await,
        Err(e) => Err(bad(e.body_text())),
    };
    respond_op(&st, r)
}

// ----------------------------------------------------------------- builders

/// `c12` or `t3` text to an owner; at most one may be given.
pub fn owner_opt(
    p: &Project,
    clip: Option<&str>,
    track: Option<&str>,
) -> Result<Option<EffectOwner>, ApiError> {
    match (clip, track) {
        (None, None) => Ok(None),
        (Some(_), Some(_)) => Err(bad("give `clip` or `track`, not both")),
        (Some(c), None) => {
            let id: ClipId = c.parse().map_err(|e| bad(format!("`clip`: {e}")))?;
            p.clip(id)
                .map(|_| Some(EffectOwner::Clip(id)))
                .ok_or_else(|| ApiError::NotFound(format!("unknown clip {id}")))
        }
        (None, Some(t)) => {
            let id: TrackId = t.parse().map_err(|e| bad(format!("`track`: {e}")))?;
            p.track(id)
                .map(|_| Some(EffectOwner::Track(id)))
                .ok_or_else(|| ApiError::NotFound(format!("unknown track {id}")))
        }
    }
}

/// Like [`owner_opt`], but one is required.
pub fn owner_of(
    p: &Project,
    clip: Option<&str>,
    track: Option<&str>,
) -> Result<EffectOwner, ApiError> {
    owner_opt(p, clip, track)?
        .ok_or_else(|| bad("give the `clip` (c12) or the `track` (t3) the effect is on"))
}

pub fn effect_id(v: &str) -> Result<EffectId, ApiError> {
    v.parse().map_err(|e| bad(format!("`id`: {e}")))
}

fn known(p: &Project, id: EffectId) -> Result<&Effect, ApiError> {
    p.effect(id).ok_or_else(|| {
        let have: Vec<String> = p.effects.iter().map(|e| e.id.to_string()).collect();
        ApiError::NotFound(if have.is_empty() {
            format!("unknown effect {id}; the project has no effects")
        } else {
            format!("unknown effect {id}; the effects are: {}", have.join(", "))
        })
    })
}

/// A parameter by name, for a kind: the error lists the kind's parameters.
fn param_of(kind: EffectKind, name: &str) -> Result<EffectParam, ApiError> {
    let want = EffectParam::from_str(name).ok();
    match want {
        Some(p) if kind.info().param(p).is_some() => Ok(p),
        _ => Err(bad(format!(
            "the {} effect has no parameter {name:?}; its schema: {}",
            kind.name(),
            schema_line(kind)
        ))),
    }
}

/// Parses the tagged JSON of `params`.
fn parse_params(v: &serde_json::Value) -> Result<EffectParams, ApiError> {
    serde_json::from_value::<EffectParams>(v.clone()).map_err(|e| {
        bad(format!(
            "`params` is not valid ({e}); it is the kind's JSON, e.g. \
             {{\"kind\": \"gain\", \"gain\": 0.5}}. Kinds: {}",
            all_schemas()
        ))
    })
}

/// Applies `set` (parameter name to value) to `base`, then checks the limits.
fn apply_set(base: EffectParams, set: &BTreeMap<String, f64>) -> Result<EffectParams, ApiError> {
    let kind = base.kind();
    let mut params = base;
    for (name, value) in set {
        let p = param_of(kind, name)?;
        params = params.with_static_value(p, *value).ok_or_else(|| {
            bad(format!(
                "the {} effect has no parameter {name:?}; its schema: {}",
                kind.name(),
                schema_line(kind)
            ))
        })?;
    }
    params
        .validate()
        .map_err(|e| bad(format!("{e}; the schema: {}", schema_line(kind))))?;
    Ok(params)
}

/// `AddEffect`: `kind` by name, starting from the kind's defaults (or the
/// `params` JSON), with `set` applied on top.
pub fn build_add_effect(
    p: &Project,
    owner: EffectOwner,
    kind: &str,
    set: &BTreeMap<String, f64>,
    params: Option<&serde_json::Value>,
    index: Option<usize>,
) -> Result<EditCommand, ApiError> {
    let kind = EffectKind::from_str(kind).map_err(|e| {
        bad(format!(
            "{e}; use list_effect_kinds. Kinds: {}",
            all_schemas()
        ))
    })?;
    let base = match params {
        Some(v) => {
            let params = parse_params(v)?;
            if params.kind() != kind {
                return Err(bad(format!(
                    "`kind` is {} but `params.kind` is {}",
                    kind.name(),
                    params.kind().name()
                )));
            }
            params
        }
        None => kind.default_params(),
    };
    let params = apply_set(base, set)?;
    // Surface "wrong kind of track" early, with the schema.
    let on_audio = match owner {
        EffectOwner::Clip(c) => p
            .clip(c)
            .and_then(|c| p.track(c.track))
            .map(|t| t.kind)
            .ok_or_else(|| ApiError::NotFound(format!("unknown {owner}")))?,
        EffectOwner::Track(t) => p
            .track(t)
            .map(|t| t.kind)
            .ok_or_else(|| ApiError::NotFound(format!("unknown {owner}")))?,
    };
    if !kind.applies_to(on_audio) {
        return Err(bad(format!(
            "the {} effect does not work on {owner} ({on_audio:?} track); its schema: {}",
            kind.name(),
            schema_line(kind)
        )));
    }
    Ok(EditCommand::AddEffect {
        owner,
        params,
        index,
    })
}

/// `EditEffect`: switch it on or off and/or change static parameters (`set`
/// by name, or a whole `params` JSON of the effect's own kind).
pub fn build_edit_effect(
    p: &Project,
    id: EffectId,
    enabled: Option<bool>,
    set: &BTreeMap<String, f64>,
    params: Option<&serde_json::Value>,
) -> Result<EditCommand, ApiError> {
    let e = known(p, id)?;
    let new = if params.is_some() || !set.is_empty() {
        let base = match params {
            Some(v) => parse_params(v)?,
            None => e.params,
        };
        if base.kind() != e.kind() {
            return Err(bad(format!(
                "{id} is a {} effect; its kind cannot change (remove it and add a {} one)",
                e.kind().name(),
                base.kind().name()
            )));
        }
        Some(apply_set(base, set)?)
    } else {
        None
    };
    if enabled.is_none() && new.is_none() {
        return Err(bad(format!(
            "nothing to change: give `enabled`, `set` or `params`; the {} schema: {}",
            e.kind().name(),
            schema_line(e.kind())
        )));
    }
    Ok(EditCommand::EditEffect {
        id,
        enabled,
        params: new,
    })
}

/// One key to set: `param` at `at` (relative to the clip for a clip effect,
/// timeline time for a track effect) to `value`.
pub struct KeySpec {
    pub param: String,
    pub at: Ns,
    pub value: f64,
}

/// `SetEffectKeys` for each parameter named in `keys` (all its keys given
/// replace the old ones) and for each in `clear` (its keys are removed); one
/// command, or a `Batch` for several parameters.
pub fn build_set_effect_keys(
    p: &Project,
    id: EffectId,
    keys: Vec<KeySpec>,
    clear: &[String],
) -> Result<EditCommand, ApiError> {
    let e = known(p, id)?;
    let kind = e.kind();
    if keys.is_empty() && clear.is_empty() {
        return Err(bad(format!(
            "give `keys` to set or `clear` to remove; the {} schema: {}",
            kind.name(),
            schema_line(kind)
        )));
    }
    let mut by_param: Vec<(EffectParam, Vec<Key>)> = Vec::new();
    for k in keys {
        let param = param_of(kind, &k.param)?;
        let range = kind.info().param(param).map(|i| (i.min, i.max));
        if let Some((lo, hi)) = range
            && !(k.value.is_finite() && (lo..=hi).contains(&k.value))
        {
            return Err(bad(format!(
                "{} {} must be between {} and {}, not {}; the schema: {}",
                kind.name(),
                param.name(),
                num(lo),
                num(hi),
                k.value,
                schema_line(kind)
            )));
        }
        let key = Key {
            at: k.at,
            value: k.value,
        };
        match by_param.iter_mut().find(|(q, _)| *q == param) {
            Some((_, list)) => list.push(key),
            None => by_param.push((param, vec![key])),
        }
    }
    for name in clear {
        let param = param_of(kind, name)?;
        if by_param.iter().any(|(q, _)| *q == param) {
            return Err(bad(format!("{name:?} is both in `keys` and in `clear`")));
        }
        by_param.push((param, Vec::new()));
    }
    let mut commands: Vec<EditCommand> = by_param
        .into_iter()
        .map(|(param, keys)| EditCommand::SetEffectKeys { id, param, keys })
        .collect();
    Ok(if commands.len() == 1 {
        commands.remove(0)
    } else {
        EditCommand::Batch { commands }
    })
}

pub fn build_remove_effect(p: &Project, id: EffectId) -> Result<EditCommand, ApiError> {
    known(p, id)?;
    Ok(EditCommand::RemoveEffect { id })
}

pub fn build_move_effect(p: &Project, id: EffectId, index: usize) -> Result<EditCommand, ApiError> {
    known(p, id)?;
    Ok(EditCommand::MoveEffect { id, index })
}

// ------------------------------------------------------------------ params

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddEffectParams {
    /// The effect kind, from list_effect_kinds (e.g. `gain`).
    pub kind: String,
    /// The audio or video clip to put it on (`c12`). Give this or `track`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<String>,
    /// Or the track (`t3`): it then applies to everything on the track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Parameters to set by name, e.g. `{"gain": 0.5}`; the others keep their
    /// neutral value. Names and limits are in list_effect_kinds.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, f64>,
    /// Or the kind's whole parameters as JSON (`{"kind": "gain", "gain":
    /// 0.5}`; the `defaults` of list_effect_kinds show the shape). `set` is
    /// applied on top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
    /// Position among the owner's effects (0 is applied first); default last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditEffectParams {
    /// The effect id (`e6`, from list_effects).
    pub id: String,
    /// Switch it on or off. A disabled effect does nothing but keeps its
    /// settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Parameters to change by name, e.g. `{"gain": 0.5}` (the static value;
    /// it is used where the parameter has no keys).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, f64>,
    /// Or the whole parameters as JSON (the effect's own kind); `set` is
    /// applied on top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct KeyParam {
    /// The animated parameter (`gain`).
    pub param: String,
    /// When: relative to the start of the clip for a clip effect, timeline
    /// time for a track effect. `2.5s`, `1:02.5`, `90f` or integer
    /// nanoseconds.
    pub at: String,
    pub value: f64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetEffectKeysParams {
    /// The effect id (`e6`).
    pub id: String,
    /// Keyframes. For each parameter named here these replace its old keys
    /// (linear between them, held before the first and after the last).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<KeyParam>,
    /// Parameters whose keys to remove (they go back to the static value).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clear: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveEffectParams {
    /// The effect id (`e6`).
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveEffectParams {
    /// The effect id (`e6`).
    pub id: String,
    /// New position among its owner's effects; 0 is applied first.
    pub index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

// --------------------------------------------------------------------- ops

/// The answer of `add_effect`: the usual write result plus the new id.
#[derive(Clone, Debug, Serialize)]
pub struct AddEffectResult {
    /// The new effect's id (`e6`).
    pub effect: String,
    #[serde(flatten)]
    pub write: WriteResult,
}

pub(crate) async fn add_effect_op(st: AppState, q: AddEffectParams) -> OpResult<AddEffectResult> {
    let new_id = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let seen = new_id.clone();
    let r = write_op(&st, q.expected_revision, move |p| {
        let owner = owner_of(p, q.clip.as_deref(), q.track.as_deref())?;
        seen.store(p.next_id, std::sync::atomic::Ordering::SeqCst);
        build_add_effect(p, owner, &q.kind, &q.set, q.params.as_ref(), q.index)
    })
    .await?;
    let id = EffectId(new_id.load(std::sync::atomic::Ordering::SeqCst));
    Ok(Reply {
        revision: r.revision,
        data: AddEffectResult {
            effect: id.to_string(),
            write: r.data,
        },
    })
}

pub(crate) async fn edit_effect_op(st: AppState, q: EditEffectParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        build_edit_effect(p, effect_id(&q.id)?, q.enabled, &q.set, q.params.as_ref())
    })
    .await
}

pub(crate) async fn set_effect_keys_op(
    st: AppState,
    q: SetEffectKeysParams,
) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        let keys = q
            .keys
            .iter()
            .map(|k| {
                Ok(KeySpec {
                    param: k.param.clone(),
                    at: parse_ns(p, "keys.at", &k.at)?,
                    value: k.value,
                })
            })
            .collect::<Result<Vec<_>, ApiError>>()?;
        build_set_effect_keys(p, effect_id(&q.id)?, keys, &q.clear)
    })
    .await
}

pub(crate) async fn remove_effect_op(st: AppState, q: RemoveEffectParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        build_remove_effect(p, effect_id(&q.id)?)
    })
    .await
}

pub(crate) async fn move_effect_op(st: AppState, q: MoveEffectParams) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        build_move_effect(p, effect_id(&q.id)?, q.index)
    })
    .await
}

macro_rules! endpoint {
    ($name:ident, $op:ident) => {
        pub(crate) async fn $name(State(st): State<AppState>, body: Bytes) -> Response {
            handle(st, body, $op).await
        }
    };
}

endpoint!(add_effect, add_effect_op);
endpoint!(edit_effect, edit_effect_op);
endpoint!(set_effect_keys, set_effect_keys_op);
endpoint!(remove_effect, remove_effect_op);
endpoint!(move_effect, move_effect_op);
