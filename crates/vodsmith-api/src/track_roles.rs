//! `POST /v1/track_roles` and the MCP tool `set_track_roles`: list,
//! and change, what each audio stream of a recording is (mic, game, music,
//! ...).
//!
//! Without `set` it only lists the roles. With it, one `SetAssetRoles` runs
//! (a `Batch` when several recordings change), so it is one undo step, and
//! with `remember` the new roles also become the default for recordings with
//! the same layout (the user's saved defaults). Clips stay on their
//! tracks. Tracks are numbered from 1, as the editor shows them.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Asset, AudioRole, Author};
use vodsmith_media::roles::RoleDefaults;
use vodsmith_media::transcribing;

use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::thumbnail::AuthorParam;
use crate::write::{handle, written};

/// What an audio stream carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RoleName {
    Mix,
    Mic,
    Game,
    Music,
    Other,
    Unused,
}

impl From<RoleName> for AudioRole {
    fn from(r: RoleName) -> AudioRole {
        match r {
            RoleName::Mix => AudioRole::Mix,
            RoleName::Mic => AudioRole::Mic,
            RoleName::Game => AudioRole::Game,
            RoleName::Music => AudioRole::Music,
            RoleName::Other => AudioRole::Other,
            RoleName::Unused => AudioRole::Unused,
        }
    }
}

impl From<AudioRole> for RoleName {
    fn from(r: AudioRole) -> RoleName {
        match r {
            AudioRole::Mix => RoleName::Mix,
            AudioRole::Mic => RoleName::Mic,
            AudioRole::Game => RoleName::Game,
            AudioRole::Music => RoleName::Music,
            AudioRole::Other => RoleName::Other,
            AudioRole::Unused => RoleName::Unused,
        }
    }
}

/// One audio track and the role to give it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RoleSetting {
    /// The audio track, counted from 1 as the editor shows it (`Track 1`).
    pub track: u32,
    pub role: RoleName,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackRolesParams {
    /// The recording: asset id (`a1`), path or file name. Omit to list every
    /// recording; required with `set` when the project has several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    /// Roles to change, e.g. `[{"track": 3, "role": "mic"}]`. The other
    /// tracks keep theirs. Omit to only list the roles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set: Vec<RoleSetting>,
    /// Also make these roles the default for recordings with the same audio
    /// layout (the user's saved defaults).
    #[serde(default)]
    pub remember: bool,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackRoleOut {
    /// Counted from 1.
    pub track: u32,
    pub title: Option<String>,
    pub role: RoleName,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssetRolesOut {
    pub asset: String,
    pub path: String,
    pub tracks: Vec<TrackRoleOut>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackRolesResult {
    /// The roles after the change (or as they are, when listing).
    pub assets: Vec<AssetRolesOut>,
    /// True when the project was changed.
    pub applied: bool,
    /// The mic track changed, so the transcript and the mic silence of that
    /// recording are out of date: run `transcribe --force` and the silence
    /// analysis again.
    pub mic_changed: bool,
    /// The roles were saved as the default for their layout.
    pub remembered: bool,
    pub warnings: Vec<String>,
    /// The `WriteResult` of the edit, when one ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit: Option<serde_json::Value>,
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

fn view(only: &[&Asset]) -> Vec<AssetRolesOut> {
    only.iter()
        .map(|a| AssetRolesOut {
            asset: a.id.to_string(),
            path: a.path.display().to_string(),
            tracks: a
                .audio
                .iter()
                .map(|s| TrackRoleOut {
                    track: s.index + 1,
                    title: s.title.clone(),
                    role: s.role.into(),
                })
                .collect(),
        })
        .collect()
}

/// The command for `set` on `asset`, with track numbers turned into stream
/// indices.
fn command(asset: &Asset, set: &[RoleSetting]) -> Result<EditCommand, ApiError> {
    let mut roles = Vec::new();
    for s in set {
        let stream = s
            .track
            .checked_sub(1)
            .and_then(|i| asset.audio.get(i as usize))
            .map(|a| a.index)
            .ok_or_else(|| {
                bad(format!(
                    "`track` {} does not exist: {} has {} audio track(s), numbered from 1",
                    s.track,
                    asset.id,
                    asset.audio.len()
                ))
            })?;
        roles.push((stream, AudioRole::from(s.role)));
    }
    Ok(EditCommand::SetAssetRoles {
        asset: asset.id,
        roles,
    })
}

pub(crate) async fn track_roles_op(
    st: AppState,
    q: TrackRolesParams,
) -> OpResult<TrackRolesResult> {
    let snapshot = st.shared.snapshot();
    if snapshot.assets.is_empty() {
        return Err(bad("the project has no recordings; add some first"));
    }
    let selectors: Vec<String> = q.asset.clone().into_iter().collect();
    let picked = transcribing::select_assets(&snapshot, &selectors).map_err(bad)?;
    if q.set.is_empty() {
        if q.remember {
            return Err(bad("`remember` needs `set`"));
        }
        return Ok(Reply {
            revision: snapshot.revision,
            data: TrackRolesResult {
                assets: view(&picked),
                applied: false,
                mic_changed: false,
                remembered: false,
                warnings: Vec::new(),
                edit: None,
            },
        });
    }
    let [asset] = picked.as_slice() else {
        return Err(bad(
            "several recordings: name the one to change in `asset` (an id like `a1`)",
        ));
    };
    let cmd = command(asset, &q.set)?;
    let (id, mic_before) = (asset.id, transcribing::mic_stream(asset));

    let shared = st.shared.clone();
    let author = q.author.unwrap_or_default();
    let (expected, remember) = (q.expected_revision, q.remember);
    let done = tokio::task::spawn_blocking(move || {
        let out = match Author::from(author) {
            Author::Agent => shared.execute_as_agent(cmd, expected),
            Author::User => shared.execute(cmd, Author::User, None, expected),
        }
        .map_err(ApiError::Session)?;
        let after = shared.snapshot();
        let asset = after
            .asset(id)
            .cloned()
            .ok_or_else(|| ApiError::Internal("the recording vanished".into()))?;
        let mut warnings = Vec::new();
        let mut remembered = false;
        if remember {
            match RoleDefaults::load_default().and_then(|mut d| d.remember_asset(&asset)) {
                Ok(()) => remembered = true,
                Err(e) => warnings.push(format!("could not save the default roles: {e}")),
            }
        }
        Ok::<_, ApiError>((written(out), asset, remembered, warnings))
    })
    .await;
    let (reply, asset, remembered, warnings) =
        done.unwrap_or_else(|e| Err(ApiError::Internal(format!("roles task failed: {e}"))))?;
    let mic_changed = transcribing::mic_stream(&asset) != mic_before;
    let revision = reply.revision;
    let mut warnings = warnings;
    if mic_changed {
        warnings.push(
            "the mic track changed: the transcript and mic silence of this recording are out \
             of date; run `transcribe --force` and the silence analysis again"
                .into(),
        );
    }
    Ok(Reply {
        revision,
        data: TrackRolesResult {
            assets: view(&[&asset]),
            applied: true,
            mic_changed,
            remembered,
            warnings,
            edit: serde_json::to_value(&reply.data).ok(),
        },
    })
}

pub(crate) async fn track_roles(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, track_roles_op).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::router;
    use crate::shared::SharedSession;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vodsmith_core::session::ProjectSession;
    use vodsmith_core::testutil::project_with_assets;

    /// A project with the two test recordings (a5: mic + game, a6: mic).
    fn rig() -> (tempfile::TempDir, SharedSession, axum::Router) {
        let tmp = tempfile::tempdir().unwrap();
        let settings = vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(30, 1),
            1920,
            1080,
        );
        let shared =
            SharedSession::new(ProjectSession::create(tmp.path().join("proj"), settings).unwrap());
        for asset in project_with_assets().assets {
            shared
                .execute(EditCommand::AddAsset { asset }, Author::User, None, None)
                .unwrap();
        }
        let app = router(shared.clone(), "t0ken".into());
        (tmp, shared, app)
    }

    async fn post(app: &axum::Router, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri("/v1/track_roles")
            .header("host", "127.0.0.1:1")
            .header("authorization", "Bearer t0ken")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    #[tokio::test]
    async fn listing_changes_nothing() {
        let (_tmp, shared, app) = rig();
        let rev = shared.snapshot().revision;
        let (s, v) = post(&app, json!({})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["applied"], false);
        assert_eq!(v["data"]["assets"].as_array().unwrap().len(), 2);
        assert_eq!(v["data"]["assets"][0]["tracks"][0]["role"], "mic");
        assert_eq!(v["data"]["assets"][0]["tracks"][1]["track"], 2);
        assert_eq!(shared.snapshot().revision, rev);
    }

    #[tokio::test]
    async fn setting_the_mic_is_one_agent_step_and_flags_the_mic_change() {
        let (_tmp, shared, app) = rig();
        let depth = shared.read(|s| s.stack().cursor());
        let (s, v) = post(
            &app,
            json!({ "asset": "a5", "set": [
                {"track": 1, "role": "game"}, {"track": 2, "role": "mic"} ] }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["applied"], true);
        assert_eq!(v["data"]["mic_changed"], true);
        assert_eq!(v["data"]["remembered"], false);
        assert_eq!(v["data"]["assets"][0]["tracks"][1]["role"], "mic");
        let a = shared
            .snapshot()
            .asset(vodsmith_core::testutil::GAME)
            .unwrap()
            .clone();
        assert_eq!(transcribing::mic_stream(&a), Some(1));
        let entries = shared.read(|s| s.stack().entries().to_vec());
        assert_eq!(entries.len(), depth + 1);
        assert_eq!(entries.last().unwrap().author, Author::Agent);

        // As the user, and not a mic change: the answer says so.
        let (_, v) = post(
            &app,
            json!({ "asset": "a5", "author": "user", "set": [{"track": 1, "role": "music"}] }),
        )
        .await;
        assert_eq!(v["data"]["mic_changed"], false);
        let entries = shared.read(|s| s.stack().entries().to_vec());
        assert_eq!(entries.last().unwrap().author, Author::User);
        // One undo step each.
        shared.undo(Author::User, None).unwrap();
        shared.undo(Author::User, None).unwrap();
        let a = shared
            .snapshot()
            .asset(vodsmith_core::testutil::GAME)
            .unwrap()
            .clone();
        assert_eq!(transcribing::mic_stream(&a), Some(0));
    }

    #[tokio::test]
    async fn bad_requests_change_nothing() {
        let (_tmp, shared, app) = rig();
        let rev = shared.snapshot().revision;
        for body in [
            // Several recordings and none named.
            json!({ "set": [{"track": 1, "role": "game"}] }),
            // No such track (counted from 1).
            json!({ "asset": "a5", "set": [{"track": 0, "role": "game"}] }),
            json!({ "asset": "a5", "set": [{"track": 3, "role": "game"}] }),
            // Already that role.
            json!({ "asset": "a5", "set": [{"track": 1, "role": "mic"}] }),
            // Unknown recording, unknown role, unknown field, remember alone.
            json!({ "asset": "a99", "set": [{"track": 1, "role": "game"}] }),
            json!({ "asset": "a5", "set": [{"track": 1, "role": "drums"}] }),
            json!({ "asset": "a5", "bogus": 1 }),
            json!({ "asset": "a5", "remember": true }),
        ] {
            let (s, v) = post(&app, body.clone()).await;
            assert!(s.is_client_error(), "{body}: {s} {v}");
        }
        assert_eq!(shared.snapshot().revision, rev);
        let (s, v) = post(
            &app,
            json!({ "asset": "a5", "expected_revision": rev + 5,
                    "set": [{"track": 1, "role": "game"}] }),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
    }
}
