//! `POST /v1/credit_roll`, `GET /v1/credit_roll`, `GET /v1/outros` and the
//! MCP tools `credit_roll_from_members` / `credit_roll_status` and `list_outros`: the monthly refresh of
//! an outro's member credit roll from YouTube's "Your members" export, how
//! the roll stands, and the library's outros.
//!
//! The work is `vodsmith_media::outro::members_command`, shared with the
//! editor and the CLI: the export is kept in the series, an existing roll
//! keeps its window, length and look (only that clip changes, one undo
//! step), and its frames are drawn before the edit runs.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::model::Author;
use vodsmith_core::time::Ns;
use vodsmith_media::outro::{self, RollReport};
use vodsmith_media::outros::{Outro, OutroList};
use vodsmith_media::series::SeriesList;

use crate::server::{ApiError, AppState, OpResult, Reply, respond_op};
use crate::thumbnail::AuthorParam;
use crate::write::{handle, written};

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreditRollParams {
    /// Path of YouTube's "Your members" CSV export (Studio > Earn >
    /// Memberships > Your members > Export).
    pub csv: String,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreditRollResult {
    /// Members per tier (highest price first), the roll's height and speed
    /// in the project's pixels, seconds a name is on screen, and warnings
    /// (a missing font, a roll too fast to read).
    pub report: serde_json::Value,
    /// The `WriteResult` of the edit.
    pub edit: serde_json::Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreditRollStatus {
    /// `null` when the project has no credit roll.
    pub roll: Option<serde_json::Value>,
    /// The id of the outro whose project this is, if it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outro: Option<String>,
}

/// One outro of the library.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutroItem {
    #[serde(flatten)]
    pub outro: Outro,
    /// Its project folder.
    pub project: String,
    /// Its current render, which the series linked to it use; `null` until
    /// it is rendered.
    pub current: Option<String>,
    /// Whether it is the project open here.
    pub open: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OutrosList {
    pub outros: Vec<OutroItem>,
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

/// The folder the export is kept in: the outro project's `members/`, or
/// the project's series' `assets/members`.
fn keep_dir(st: &AppState, dir: &Path, series: Option<&str>) -> Option<PathBuf> {
    let series_dir = series.and_then(|id| {
        let list = match &st.library {
            Some(root) => SeriesList::for_project_in(root, dir),
            None => SeriesList::for_project(dir),
        }
        .ok()?;
        list.dir_of(id).map(Path::to_path_buf)
    });
    outro::keep_dir(dir, series_dir.as_deref())
}

pub(crate) async fn credit_roll_op(
    st: AppState,
    q: CreditRollParams,
) -> OpResult<CreditRollResult> {
    let csv = PathBuf::from(q.csv.trim());
    if !csv.is_file() {
        return Err(bad(format!("{} is not a file", csv.display())));
    }
    let shared = st.shared.clone();
    let author = q.author.unwrap_or_default();
    let expected = q.expected_revision;
    let st2 = st.clone();
    let done = tokio::task::spawn_blocking(move || {
        let snapshot = shared.snapshot();
        let paths = shared.read(|s| s.paths().clone());
        let dir = keep_dir(&st2, paths.root(), snapshot.metadata.series.as_deref());
        let (cmd, report) = outro::members_command(
            &snapshot,
            &paths,
            dir.as_deref(),
            &csv,
            Ns::ZERO,
            &|_| {},
            &AtomicBool::new(false),
        )
        .map_err(|e| bad(e.to_string()))?;
        let out = match Author::from(author) {
            Author::Agent => shared.execute_as_agent(cmd, expected),
            Author::User => shared.execute(cmd, Author::User, None, expected),
        }
        .map_err(ApiError::Session)?;
        Ok::<_, ApiError>((written(out), report))
    })
    .await;
    let (reply, report) =
        done.unwrap_or_else(|e| Err(ApiError::Internal(format!("credit roll task failed: {e}"))))?;
    Ok(Reply {
        revision: reply.revision,
        data: CreditRollResult {
            report: to_json(&report),
            edit: serde_json::to_value(&reply.data).unwrap_or_default(),
        },
    })
}

fn to_json(r: &RollReport) -> serde_json::Value {
    serde_json::to_value(r).unwrap_or_default()
}

/// The library's outros, or none without a library.
fn library_outros(st: &AppState) -> Option<OutroList> {
    let root = match &st.library {
        Some(root) => root.clone(),
        None => SeriesList::load_default().ok()?.root()?.to_path_buf(),
    };
    OutroList::load_from(&root).ok()
}

use vodsmith_core::io::same_dir;

pub(crate) async fn credit_roll_status_op(st: AppState) -> OpResult<CreditRollStatus> {
    let snapshot = st.shared.snapshot();
    let dir = st.shared.read(|s| s.paths().root().to_path_buf());
    let outro = library_outros(&st).and_then(|l| {
        l.outros
            .iter()
            .find(|o| same_dir(&outro::project_of(&l.dir_of(&o.id)), &dir))
            .map(|o| o.id.clone())
    });
    Ok(Reply {
        revision: snapshot.revision,
        data: CreditRollStatus {
            roll: outro::roll_report(&snapshot).as_ref().map(to_json),
            outro,
        },
    })
}

pub(crate) async fn list_outros_op(st: AppState) -> OpResult<OutrosList> {
    let revision = st.shared.snapshot().revision;
    let dir = st.shared.read(|s| s.paths().root().to_path_buf());
    let outros = library_outros(&st).map_or_else(Vec::new, |l| {
        l.outros
            .iter()
            .map(|o| {
                let project = outro::project_of(&l.dir_of(&o.id));
                OutroItem {
                    outro: o.clone(),
                    open: same_dir(&project, &dir),
                    project: project.display().to_string(),
                    current: l.current(&o.id).map(|p| p.display().to_string()),
                }
            })
            .collect()
    });
    Ok(Reply {
        revision,
        data: OutrosList { outros },
    })
}

pub(crate) async fn list_outros(State(st): State<AppState>) -> Response {
    respond_op(&st, list_outros_op(st.clone()).await)
}

pub(crate) async fn credit_roll(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, credit_roll_op).await
}

pub(crate) async fn credit_roll_status(State(st): State<AppState>) -> Response {
    respond_op(&st, credit_roll_status_op(st.clone()).await)
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vodsmith_core::session::ProjectSession;

    use crate::server::router;
    use crate::shared::SharedSession;

    async fn call(app: &axum::Router, method: &str, body: Option<Value>) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri("/v1/credit_roll")
            .header("host", "127.0.0.1:1")
            .header("authorization", "Bearer t0ken")
            .header("content-type", "application/json")
            .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    /// Made-up members only.
    #[tokio::test]
    async fn the_agent_refreshes_the_roll_and_reads_how_it_stands() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(60, 1),
            640,
            360,
        );
        let shared =
            SharedSession::new(ProjectSession::create(tmp.path().join("proj"), settings).unwrap());
        let app = router(shared.clone(), "t0ken".into());
        let csv = tmp.path().join("Your members.csv");
        std::fs::write(
            &csv,
            "Member,Current level,Price\nAmy Example,Member,$4.99\nCy Example,Member,$4.99\nBo Example,Small,$0.99\n",
        )
        .unwrap();

        let (s, v) = call(&app, "GET", None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(v["data"]["roll"].is_null(), "no roll yet");

        let depth = shared.read(|s| s.stack().entries().len());
        let (s, v) = call(&app, "POST", Some(json!({ "csv": csv }))).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let r = &v["data"]["report"];
        assert_eq!(r["members"], 3);
        assert_eq!(r["tiers"][0], json!(["MEMBER", 2]));
        assert_eq!(r["tiers"][1], json!(["SMALL", 1]));
        assert!(r["name_secs"].as_f64().unwrap() > 4.0);
        assert!(r["px_per_s"].as_f64().unwrap() > 0.0);

        let (_, v) = call(&app, "GET", None).await;
        assert_eq!(v["data"]["roll"]["members"], 3);

        // The same export again changes nothing.
        let (s, _) = call(&app, "POST", Some(json!({ "csv": csv }))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        // A newer export: an update of the same roll, one more agent step.
        let newer = tmp.path().join("Your members Nov.csv");
        std::fs::write(
            &newer,
            "Member,Current level,Price\nDee Example,Member,$4.99\n",
        )
        .unwrap();
        let (s, v) = call(&app, "POST", Some(json!({ "csv": newer }))).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["report"]["members"], 1);
        let entries = shared.read(|s| s.stack().entries().to_vec());
        assert_eq!(entries.len(), depth + 2);
        assert_eq!(
            entries.last().unwrap().author,
            vodsmith_core::model::Author::Agent
        );
        assert!(
            entries.last().unwrap().summary.contains("Edit credit roll"),
            "{}",
            entries.last().unwrap().summary
        );

        let (s, v) = call(&app, "POST", Some(json!({ "csv": "/no/such.csv" }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    }
}
