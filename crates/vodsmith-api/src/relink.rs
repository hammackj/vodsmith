//! Offline media and relink: `GET /v1/media/status`,
//! `POST /v1/relink`, MCP `media_status` and `relink`.
//!
//! The checks and the search live in `vodsmith_media::relink`; this only
//! turns a request into a plan and runs the plan as one `Batch` of
//! `RelinkAsset` commands as the agent (one undo step).

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_media::MediaError;
use vodsmith_media::relink::{
    AssetMedia, RelinkMatch, RelinkRefusal, RelinkRequest, configured_dirs, media_status,
    plan_request,
};

use crate::server::{ApiError, AppState, OpResult, Reply, respond_op};
use crate::write::handle;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MediaStatus {
    pub assets: Vec<AssetMedia>,
    /// Assets that are not online.
    pub offline: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RelinkParams {
    /// Asset id (`a1`) to relink to `path`. Give both or neither.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    /// The file the asset now lives at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Folders (or files whose folder counts) to search first for the other
    /// offline recordings; the user's media folders follow. Without `asset`
    /// and `path`, every offline recording is searched for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub search: Vec<String>,
    /// Accept a file whose content key does not match (or that cannot be
    /// verified). Only when the user said so.
    #[serde(default)]
    pub force: bool,
    /// Report what would be relinked and change nothing.
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelinkResult {
    /// True when the project was changed.
    pub applied: bool,
    pub dry_run: bool,
    pub matches: Vec<RelinkMatch>,
    /// Files found by name but turned down, with the reason.
    pub refused: Vec<RelinkRefusal>,
    /// Offline recordings nothing was found for.
    pub unmatched: Vec<String>,
    /// Files whose keys were read for the search.
    pub hashed: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

fn internal(e: tokio::task::JoinError) -> ApiError {
    ApiError::Internal(format!("task failed: {e}"))
}

pub(crate) async fn media_status_op(st: AppState) -> OpResult<MediaStatus> {
    let snap = st.shared.snapshot();
    let paths = st.shared.read(|s| s.paths().clone());
    let assets = tokio::task::spawn_blocking(move || media_status(&snap, &paths))
        .await
        .map_err(internal)?;
    let offline = assets.iter().filter(|a| !a.state.is_online()).count();
    Ok(Reply {
        revision: st.shared.revision(),
        data: MediaStatus { assets, offline },
    })
}

pub(crate) async fn relink_op(st: AppState, q: RelinkParams) -> OpResult<RelinkResult> {
    let bad = |m: String| ApiError::BadRequest(m);
    let req = RelinkRequest {
        asset: q
            .asset
            .as_deref()
            .map(|a| a.parse().map_err(|e| bad(format!("`asset`: {e}"))))
            .transpose()?,
        path: q.path.as_deref().map(Into::into),
        search: q.search.iter().map(Into::into).collect(),
        force: q.force,
    };
    let configured = st.media_dirs.clone().unwrap_or_else(configured_dirs);
    let shared = st.shared.clone();
    let (dry_run, expected) = (q.dry_run, q.expected_revision);
    tokio::task::spawn_blocking(move || {
        let snap = shared.snapshot();
        let plan = plan_request(&snap, &req, &configured).map_err(|e| match e {
            MediaError::Invalid(m) => ApiError::BadRequest(m),
            other => ApiError::BadRequest(other.to_string()),
        })?;
        let mut result = RelinkResult {
            applied: false,
            dry_run,
            matches: plan.matches.clone(),
            refused: plan.refused.clone(),
            unmatched: plan.unmatched.iter().map(ToString::to_string).collect(),
            hashed: plan.hashed,
            summary: None,
        };
        let mut revision = shared.revision();
        if !dry_run && let Some(cmd) = plan.command() {
            let out = shared
                .execute_as_agent(cmd, expected)
                .map_err(ApiError::Session)?;
            revision = out.revision;
            result.applied = true;
            result.summary = Some(out.summary);
        }
        Ok(Reply {
            revision,
            data: result,
        })
    })
    .await
    .map_err(internal)?
}

pub(crate) async fn media_status_route(State(st): State<AppState>) -> Response {
    respond_op(&st, media_status_op(st.clone()).await)
}

pub(crate) async fn relink_route(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, relink_op).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::tests::shared;
    use std::path::{Path, PathBuf};
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::model::Author;
    use vodsmith_core::testutil::GAME;
    use vodsmith_media::cache::file_keys;

    /// A state whose only asset has a content key and a file that then moved
    /// from `orig/` to `moved/`. Only injected folders are ever searched.
    fn moved_state(root: &Path, search: Vec<PathBuf>) -> (AppState, PathBuf, PathBuf) {
        let sh = shared(root);
        let orig = root.join("orig/game.mkv");
        let moved = root.join("moved/game.mkv");
        std::fs::create_dir_all(orig.parent().unwrap()).unwrap();
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::write(&orig, vec![3u8; 4096]).unwrap();
        let key = file_keys(&orig).unwrap().1;
        for cmd in [
            EditCommand::RelinkAsset {
                asset: GAME,
                path: orig.clone(),
            },
            EditCommand::SetAssetIdentity {
                id: GAME,
                content_key: Some(key),
                recorded_start: None,
                size: None,
            },
        ] {
            sh.execute(cmd, Author::User, None, None).unwrap();
        }
        std::fs::rename(&orig, &moved).unwrap();
        let mut st = AppState::new(sh, "t".into(), None);
        st.media_dirs = Some(search);
        (st, orig, moved)
    }

    #[tokio::test]
    async fn status_then_dry_run_then_relink_as_one_agent_step() {
        let tmp = tempfile::tempdir().unwrap();
        let (st, orig, moved) = moved_state(tmp.path(), vec![tmp.path().join("moved")]);

        let s = media_status_op(st.clone()).await.ok().unwrap().data;
        assert_eq!(s.offline, 1);
        assert_eq!(s.assets[0].path, orig);

        let dry = relink_op(
            st.clone(),
            RelinkParams {
                dry_run: true,
                ..Default::default()
            },
        )
        .await
        .ok()
        .unwrap()
        .data;
        assert!(!dry.applied && dry.matches.len() == 1);
        assert_eq!(st.shared.snapshot().asset(GAME).unwrap().path, orig);

        let before = st.shared.snapshot().asset(GAME).unwrap().clone();
        let done = relink_op(st.clone(), RelinkParams::default())
            .await
            .ok()
            .unwrap()
            .data;
        assert!(done.applied && done.summary.is_some());
        let after = st.shared.snapshot().asset(GAME).unwrap().clone();
        assert_eq!(after.path, std::fs::canonicalize(&moved).unwrap());
        assert_eq!(
            (&after.cache_key, &after.content_key),
            (&before.cache_key, &before.content_key)
        );
        assert_eq!(
            media_status_op(st.clone()).await.ok().unwrap().data.offline,
            0
        );

        st.shared.undo_last_agent_group().unwrap();
        assert_eq!(st.shared.snapshot().asset(GAME).unwrap().path, orig);
    }

    #[tokio::test]
    async fn imposters_are_refused_and_bad_requests_are_clear() {
        let tmp = tempfile::tempdir().unwrap();
        let (st, _orig, moved) = moved_state(tmp.path(), vec![]);
        std::fs::write(&moved, vec![4u8; 4096]).unwrap(); // same name and size
        let q = |force| RelinkParams {
            asset: Some("a5".into()),
            path: Some(moved.display().to_string()),
            force,
            ..Default::default()
        };
        let Err(ApiError::BadRequest(m)) = relink_op(st.clone(), q(false)).await else {
            panic!("should be refused");
        };
        assert!(m.contains("content key"), "{m}");
        assert_eq!(
            media_status_op(st.clone()).await.ok().unwrap().data.offline,
            1
        );

        // A search reports the refusal instead of failing.
        let r = relink_op(
            st.clone(),
            RelinkParams {
                search: vec![moved.parent().unwrap().display().to_string()],
                ..Default::default()
            },
        )
        .await
        .ok()
        .unwrap()
        .data;
        assert!(!r.applied && r.refused.len() == 1, "{r:?}");

        let forced = relink_op(st.clone(), q(true)).await.ok().unwrap().data;
        assert!(forced.applied && forced.matches[0].by == "forced");

        let Err(ApiError::BadRequest(m)) = relink_op(
            st,
            RelinkParams {
                asset: Some("a5".into()),
                ..Default::default()
            },
        )
        .await
        else {
            panic!("asset without path");
        };
        assert!(m.contains("both"), "{m}");
    }

    #[tokio::test]
    async fn raw_edit_relink_is_checked_unless_forced() {
        use crate::cli::{EditParams, edit_op};
        let tmp = tempfile::tempdir().unwrap();
        let (st, orig, moved) = moved_state(tmp.path(), vec![]);
        let relink = |path: &Path| EditCommand::RelinkAsset {
            asset: GAME,
            path: path.to_path_buf(),
        };
        let params = |command, force| EditParams {
            command,
            author: Some(Author::User),
            expected_revision: None,
            force,
        };
        // A different recording, alone or inside a batch: refused, nothing changes.
        let other = tmp.path().join("moved/other.mkv");
        std::fs::write(&other, vec![4u8; 4096]).unwrap();
        for cmd in [
            relink(&other),
            EditCommand::Batch {
                commands: vec![relink(&other)],
            },
        ] {
            let Err(e) = edit_op(st.clone(), params(cmd, false)).await else {
                panic!("should be refused");
            };
            assert!(matches!(e, ApiError::MediaMismatch(_)), "{e:?}");
            assert!(e.to_string().contains("content key"), "{e}");
            assert_eq!(st.shared.snapshot().asset(GAME).unwrap().path, orig);
        }
        // The same recording passes; a different one passes with force.
        edit_op(st.clone(), params(relink(&moved), false))
            .await
            .ok()
            .unwrap();
        assert_eq!(st.shared.snapshot().asset(GAME).unwrap().path, moved);
        edit_op(st.clone(), params(relink(&other), true))
            .await
            .ok()
            .unwrap();
        assert_eq!(st.shared.snapshot().asset(GAME).unwrap().path, other);
    }
}
