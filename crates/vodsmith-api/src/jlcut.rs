//! `POST /v1/set_audio_cut` and the MCP tool `set_audio_cut` (brief
//! 12 section 10): J and L cuts. A linked audio clip starts before (`lead`)
//! or ends after (`tail`) the video it is linked with, using the recording's
//! extra audio at that edge; the audio next to it on its track is trimmed
//! underneath. One undo step for all the clips named.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::{self, EditCommand};
use vodsmith_core::model::{Author, ClipId, Project};

use crate::read::parse_ns;
use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::thumbnail::AuthorParam;
use crate::write::{handle, written};

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetAudioCutParams {
    /// The clips to cut, e.g. `["c12"]`. A video clip stands for the audio
    /// clips linked to it (every stream of its recording); an audio clip for
    /// itself. They must be linked.
    pub clips: Vec<String>,
    /// How long the audio starts before the video (a J cut): `1s`, `12f`,
    /// `0.5s`. `0` takes the audio back to the video's start; a negative
    /// value starts it later. Absolute, not a change.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// How long the audio ends after the video (an L cut), same forms as
    /// `lead`. `0` takes it back to the video's end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail: Option<String>,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetAudioCutResult {
    /// Each audio clip now: `c11: lead 1.000 s, tail 0.000 s`.
    pub clips: Vec<String>,
    /// Notes on what was clamped or trimmed underneath.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// The `WriteResult` of the edit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit: Option<serde_json::Value>,
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

fn seconds(ns: i64) -> String {
    format!("{:.3} s", ns as f64 / 1e9)
}

fn line(p: &Project, id: ClipId) -> String {
    match p.clip(id) {
        Some(c) => format!(
            "{id}: lead {}, tail {}",
            seconds(c.jl.lead.0),
            seconds(c.jl.tail.0)
        ),
        None => format!("{id}: removed"),
    }
}

/// The batch for a request, and the audio clips it covers.
fn command(p: &Project, q: &SetAudioCutParams) -> Result<(EditCommand, Vec<ClipId>), ApiError> {
    if q.lead.is_none() && q.tail.is_none() {
        return Err(bad("give `lead` (a J cut) and/or `tail` (an L cut)"));
    }
    if q.clips.is_empty() {
        return Err(bad("give the `clips` to cut"));
    }
    let lead = q
        .lead
        .as_ref()
        .map(|v| parse_ns(p, "lead", v))
        .transpose()?;
    let tail = q
        .tail
        .as_ref()
        .map(|v| parse_ns(p, "tail", v))
        .transpose()?;
    let mut targets: Vec<ClipId> = Vec::new();
    for c in &q.clips {
        let id: ClipId = c.parse().map_err(|e| bad(format!("`clips`: {e}")))?;
        if p.clip(id).is_none() {
            return Err(ApiError::NotFound(format!("unknown clip {id}")));
        }
        let found = edit::cut_targets(p, id);
        if found.is_empty() {
            return Err(bad(format!(
                "{id} has no linked audio clip to cut; link the audio to the video first"
            )));
        }
        for t in found {
            if !targets.contains(&t) {
                targets.push(t);
            }
        }
    }
    let mut commands = Vec::new();
    for id in &targets {
        let c = p.clip(*id).expect("checked");
        if let Some(l) = lead
            && p.settings.fps.snap(l) != c.jl.lead
        {
            commands.push(EditCommand::SetAudioLead { clip: *id, lead: l });
        }
        if let Some(t) = tail
            && p.settings.fps.snap(t) != c.jl.tail
        {
            commands.push(EditCommand::SetAudioTail { clip: *id, tail: t });
        }
    }
    let cmd = match commands.len() {
        0 => return Err(bad("nothing to do: the audio already has those offsets")),
        1 => commands.remove(0),
        _ => EditCommand::Batch { commands },
    };
    Ok((cmd, targets))
}

pub(crate) async fn set_audio_cut_op(
    st: AppState,
    q: SetAudioCutParams,
) -> OpResult<SetAudioCutResult> {
    let snapshot = st.shared.snapshot();
    let (cmd, targets) = command(&snapshot, &q)?;
    let shared = st.shared.clone();
    let author = q.author.unwrap_or_default();
    let expected = q.expected_revision;
    let done = tokio::task::spawn_blocking(move || {
        let out = match Author::from(author) {
            Author::Agent => shared.execute_as_agent(cmd, expected),
            Author::User => shared.execute(cmd, Author::User, None, expected),
        }
        .map_err(ApiError::Session)?;
        let after = shared.snapshot();
        let lines = targets.iter().map(|id| line(&after, *id)).collect();
        Ok::<_, ApiError>((written(out), lines))
    })
    .await;
    let (reply, clips) =
        done.unwrap_or_else(|e| Err(ApiError::Internal(format!("J/L cut task failed: {e}"))))?;
    let notes = reply.data.notes.clone();
    Ok(Reply {
        revision: reply.revision,
        data: SetAudioCutResult {
            clips,
            notes,
            edit: serde_json::to_value(&reply.data).ok(),
        },
    })
}

pub(crate) async fn set_audio_cut(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, set_audio_cut_op).await
}
