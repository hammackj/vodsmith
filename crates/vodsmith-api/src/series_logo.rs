//! Series logos: `POST /v1/series/{id}/logo` and MCP
//! `set_series_logo`.
//!
//! The series record is user data, not project state, so this is a plain
//! file operation on the library (no `EditCommand`, no undo). The logo
//! files are copied into the series folder; the source files can go away.

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::series::Series;
use vodsmith_media::MediaError;
use vodsmith_media::logos::{self, LogoKind};
use vodsmith_media::series::SeriesList;

use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::write::handle;

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetSeriesLogoParams {
    /// Series id. In the HTTP route it comes from the URL.
    #[serde(default)]
    pub series: String,
    /// Image file (PNG, JPG or WebP; not SVG) to use as the series logo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_logo: Option<String>,
    /// Image file to use as the game logo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_logo: Option<String>,
    /// Logos to remove: `series` and/or `game`. Applied before the new files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clear: Vec<String>,
    /// Image files to add as more series logos (logo 2, 3, ...), so
    /// episodes can alternate: an episode picks one with `set_episode`
    /// `series_logo`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_series_logos: Vec<String>,
    /// Remove series logo N (2 or more); the ones after it move up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remove_series_logo: Option<u32>,
}

fn bad(e: MediaError) -> ApiError {
    ApiError::BadRequest(e.to_string())
}

pub(crate) async fn set_series_logo_op(st: AppState, q: SetSeriesLogoParams) -> OpResult<Series> {
    let kinds = q
        .clear
        .iter()
        .map(|k| {
            LogoKind::parse(k).ok_or_else(|| {
                ApiError::BadRequest(format!("`clear`: {k:?} is not series or game"))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let library = st.library.clone();
    let shared = st.shared.clone();
    let series = tokio::task::spawn_blocking(move || {
        let mut list = match &library {
            Some(root) => SeriesList::load_from(root),
            None => SeriesList::load_default(),
        }
        .map_err(bad)?;
        // A series folder outside the library, above the open project.
        let dir = shared.read(|s| s.paths().root().to_path_buf());
        if list.get(&q.series).is_none() {
            list = match &library {
                Some(root) => SeriesList::for_project_in(root, &dir),
                None => SeriesList::for_project(&dir),
            }
            .map_err(bad)?;
        }
        let more = !q.add_series_logos.is_empty() || q.remove_series_logo.is_some();
        if q.series_logo.is_some() || q.game_logo.is_some() || !kinds.is_empty() || !more {
            logos::apply(
                &mut list,
                &q.series,
                q.series_logo.as_deref().map(std::path::Path::new),
                q.game_logo.as_deref().map(std::path::Path::new),
                &kinds,
            )
            .map_err(bad)?;
        }
        if let Some(n) = q.remove_series_logo {
            logos::remove_alt(&mut list, &q.series, n).map_err(bad)?;
        }
        for src in &q.add_series_logos {
            logos::add_alt(&mut list, &q.series, std::path::Path::new(src)).map_err(bad)?;
        }
        list.get(&q.series)
            .cloned()
            .ok_or_else(|| ApiError::BadRequest(format!("no series {:?}", q.series)))
    })
    .await
    .map_err(|e| ApiError::Internal(format!("task failed: {e}")))??;
    Ok(Reply {
        revision: st.shared.revision(),
        data: series,
    })
}

pub(crate) async fn set_series_logo(
    State(st): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    handle(st, body, move |st, mut q: SetSeriesLogoParams| {
        q.series = id;
        set_series_logo_op(st, q)
    })
    .await
}

pub(crate) async fn set_series_logo_body(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, set_series_logo_op).await
}

#[cfg(test)]
mod tests {
    use crate::shared::SharedSession;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vodsmith_core::session::ProjectSession;
    use vodsmith_media::series::SeriesList;

    async fn post(app: &axum::Router, path: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(path)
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
    async fn logo_endpoint_attaches_clears_and_refuses() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("lib");
        let mut list = SeriesList::load_from(&lib).unwrap();
        list.add(vodsmith_core::series::Series {
            id: "zz".into(),
            name: "ZZ".into(),
            ..Default::default()
        })
        .unwrap();
        let png = tmp.path().join("l.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]))
            .save(&png)
            .unwrap();
        let settings = vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(30, 1),
            1920,
            1080,
        );
        let session = ProjectSession::create(tmp.path().join("proj"), settings).unwrap();
        let shared = SharedSession::new(session);
        let app = crate::server::router_with_library(shared.clone(), "t0ken".into(), lib.clone());
        let rev = shared.revision();

        let (s, v) = post(
            &app,
            "/v1/series/zz/logo",
            json!({ "series_logo": png, "game_logo": png }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["series_logo"], "logos/series.png");
        assert!(lib.join("zz/logos/game.png").is_file());
        assert_eq!(shared.revision(), rev, "not a project edit");

        let (s, v) = post(&app, "/v1/series/zz/logo", json!({ "clear": ["game"] })).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(v["data"]["game_logo"].is_null());
        assert!(!lib.join("zz/logos/game.png").exists());

        let txt = tmp.path().join("t.png");
        std::fs::write(&txt, "no").unwrap();
        let (s, _) = post(&app, "/v1/series/zz/logo", json!({ "series_logo": txt })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = post(&app, "/v1/series/nope/logo", json!({ "series_logo": png })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = post(&app, "/v1/series/zz/logo", json!({ "clear": ["x"] })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = post(&app, "/v1/series/zz/logo", json!({})).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }
}
