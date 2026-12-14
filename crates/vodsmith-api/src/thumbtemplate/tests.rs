//! `render_thumbnail` and `get_thumbnail_layout` over HTTP, on temp
//! series library and project folders.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ProjectSettings};
use vodsmith_core::series::Series;
use vodsmith_core::session::ProjectSession;
use vodsmith_core::thumblayout::{Anchor, AssetRef, Preset, Slot, SlotKind, ThumbLayout};
use vodsmith_core::time::FrameRate;
use vodsmith_media::series::SeriesList;

use crate::shared::SharedSession;

fn frame_layout() -> ThumbLayout {
    ThumbLayout {
        size: (320, 180),
        slots: vec![Slot {
            id: "frame".into(),
            kind: SlotKind::Frame,
            anchor: Anchor::Center,
            offset: (0.0, 0.0),
            width: 1.0,
            height: Some(1.0),
            z: 0,
            visible: true,
        }],
        background: [0, 0, 0, 255],
    }
}

struct Rig {
    tmp: tempfile::TempDir,
    lib: std::path::PathBuf,
    shared: SharedSession,
    app: axum::Router,
}

impl Rig {
    /// `layout`: the layout of series `brightvale`, or `None` for a series
    /// without one.
    fn new(layout: Option<ThumbLayout>) -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("library");
        let mut list = SeriesList::load_from(&lib).unwrap();
        list.add(Series {
            id: "brightvale".into(),
            name: "Spirit of Brightvale".into(),
            thumbnail_layout: layout,
            ..Default::default()
        })
        .unwrap();
        let settings = ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080);
        let shared =
            SharedSession::new(ProjectSession::create(tmp.path().join("proj"), settings).unwrap());
        let app = crate::server::router_with_library(shared.clone(), "t0ken".into(), lib.clone());
        Rig {
            tmp,
            lib,
            shared,
            app,
        }
    }

    fn episode(&self, episode: Option<u32>) {
        self.shared
            .execute(
                EditCommand::SetEpisode {
                    series: Some("brightvale".into()),
                    episode,
                    subtitle: Some("The Hunt".into()),
                },
                Author::User,
                None,
                None,
            )
            .unwrap();
    }

    fn frame(&self, name: &str, colour: [u8; 4]) -> String {
        let p = self.tmp.path().join(name);
        image::RgbaImage::from_pixel(64, 36, image::Rgba(colour))
            .save(&p)
            .unwrap();
        p.display().to_string()
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "127.0.0.1:1")
            .header("authorization", "Bearer t0ken")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }
}

#[tokio::test]
async fn get_layout_says_so_when_the_series_has_none() {
    let r = Rig::new(None);
    // No series on the project at all.
    let (s, v) = r.call("GET", "/v1/thumbnail/layout", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["has_layout"], false, "{v}");
    assert!(v["data"]["summary"].as_str().unwrap().contains("no series"));
    // A series without a layout.
    r.episode(Some(1));
    let (_, v) = r.call("GET", "/v1/thumbnail/layout", json!({})).await;
    assert_eq!(v["data"]["has_layout"], false, "{v}");
    assert_eq!(v["data"]["series"], "brightvale");
    assert!(
        v["data"]["summary"]
            .as_str()
            .unwrap()
            .contains("no thumbnail layout"),
        "{v}"
    );
    assert_eq!(v["data"]["slots"], json!([]));
}

#[tokio::test]
async fn get_layout_lists_slots_assets_and_the_preset() {
    let layout = Preset::CornerBadge.build(AssetRef::Font("Impact.ttf".into()));
    let r = Rig::new(Some(layout));
    r.episode(Some(7));
    let (s, v) = r.call("GET", "/v1/thumbnail/layout", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let d = &v["data"];
    assert_eq!(d["has_layout"], true);
    assert_eq!(d["preset"], "corner_badge");
    assert_eq!(d["size"], json!([1920, 1080]));
    let slots = d["slots"].as_array().unwrap();
    assert_eq!(slots.len(), 4);
    // Bottom to top: the frame first.
    assert_eq!(slots[0]["id"], "frame");
    assert_eq!(slots[0]["kind"], "frame");
    let number = slots.iter().find(|s| s["id"] == "number").unwrap();
    assert_eq!(number["pattern"], "{ep}");
    assert_eq!(number["text"], "7");
    assert_eq!(number["assets"][0]["kind"], "font");
    assert_eq!(number["assets"][0]["path"], "assets/fonts/Impact.ttf");
    assert_eq!(number["assets"][0]["present"], false);
    let logo = slots.iter().find(|s| s["id"] == "series_logo").unwrap();
    assert_eq!(logo["assets"][0]["kind"], "series_logo");
    assert_eq!(logo["assets"][0]["path"], Value::Null);
    assert!(d["summary"].as_str().unwrap().contains("1920x1080"));
}

#[tokio::test]
async fn render_uses_the_layout_like_the_editor_and_moves_the_counter() {
    let r = Rig::new(Some(frame_layout()));
    let frame = r.frame("f.png", [200, 20, 20, 255]);

    // The project needs a series and an episode number.
    let (s, v) = r
        .call("POST", "/v1/thumbnail/render", json!({ "frame": frame }))
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    r.episode(Some(3));

    let (s, v) = r.call("POST", "/v1/thumbnail/render", json!({})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "no frame: {v}");
    let (s, v) = r
        .call(
            "POST",
            "/v1/thumbnail/render",
            json!({ "frame": "/nonexistent.png" }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");

    let (s, v) = r
        .call(
            "POST",
            "/v1/thumbnail/render",
            json!({ "frame": frame, "title": "Big fight" }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let d = &v["data"];
    assert_eq!(d["route"], "layout");
    assert_eq!(d["title"], "Big fight");
    let jpg = std::path::PathBuf::from(d["jpg"]["path"].as_str().unwrap());
    assert!(jpg.ends_with("thumbnails/brightvale_ep03.jpg"), "{jpg:?}");
    let img = image::open(&jpg).unwrap();
    assert_eq!((img.width(), img.height()), (320, 180));
    assert!(std::fs::metadata(&jpg).unwrap().len() <= 2_000_000);
    assert!(jpg.with_extension("thumb.json").is_file());
    assert_eq!(d["series_recorded"], true);
    let list = SeriesList::load_from(&r.lib).unwrap();
    assert_eq!(list.get("brightvale").unwrap().last_episode, 3);

    // The same bytes as the call the editor makes, with the same inputs.
    let paths = vodsmith_core::io::ProjectPaths::new(
        std::path::absolute(r.tmp.path().join("proj")).unwrap(),
    );
    let mut list = SeriesList::load_from(&r.lib).unwrap();
    let expected = r.tmp.path().join("editor.jpg");
    let exported = vodsmith_media::thumbepisode::export_episode(
        &mut list,
        &vodsmith_media::thumbepisode::EpisodeThumb {
            paths: &paths,
            series_id: "brightvale",
            episode: 3,
            title: Some("The Hunt"),
            title_override: Some("Big fight"),
            frame: std::path::Path::new(&frame),
            placement: Default::default(),
        },
    )
    .unwrap();
    std::fs::copy(&exported.layout.jpg.path, &expected).unwrap();
    assert_eq!(
        std::fs::read(&jpg).unwrap(),
        std::fs::read(&expected).unwrap()
    );

    // Without `frame` and `title` the saved choices are reused.
    let (s, v) = r.call("POST", "/v1/thumbnail/render", json!({})).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["title"], "Big fight");
    assert_eq!(v["data"]["frame"], frame);
    let (_, v) = r.call("GET", "/v1/thumbnail/layout", json!({})).await;
    assert_eq!(v["data"]["saved_title"], "Big fight", "{v}");
    assert!(v["data"]["jpg"].as_str().is_some(), "{v}");
}

#[tokio::test]
async fn render_without_a_layout_takes_the_krita_route() {
    let r = Rig::new(None);
    r.episode(Some(2));
    let frame = r.frame("f.png", [0, 0, 200, 255]);
    // `auto` goes to Krita, which here has no template to start from: that
    // is the existing make_thumbnail error, not a layout render.
    let (s, v) = r
        .call("POST", "/v1/thumbnail/render", json!({ "frame": frame }))
        .await;
    assert_ne!(s, StatusCode::OK, "{v}");
    assert!(
        !r.tmp
            .path()
            .join("proj/thumbnails/brightvale_ep02.jpg")
            .exists(),
        "no layout JPG without a layout"
    );
    // Asking for the layout is a clear error.
    let (s, v) = r
        .call(
            "POST",
            "/v1/thumbnail/render",
            json!({ "frame": frame, "route": "layout" }),
        )
        .await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no thumbnail layout")
    );
    // The Krita route needs the frame.
    let (s, v) = r.call("POST", "/v1/thumbnail/render", json!({})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
}

#[tokio::test]
async fn auto_prefers_krita_when_the_series_has_both_like_the_editor() {
    let r = Rig::new(Some(frame_layout()));
    let mut list = SeriesList::load_from(&r.lib).unwrap();
    list.edit("brightvale", |s| {
        s.thumbnail_template = Some("/nonexistent/series.kra".into());
    })
    .unwrap();
    r.episode(Some(5));
    let frame = r.frame("f.png", [1, 2, 3, 255]);
    let jpg = r.tmp.path().join("proj/thumbnails/brightvale_ep05.jpg");
    // Auto goes to Krita (which fails here: no such template), no layout JPG.
    let (s, _) = r
        .call("POST", "/v1/thumbnail/render", json!({ "frame": frame }))
        .await;
    assert_ne!(s, StatusCode::OK);
    assert!(!jpg.exists());
    // Forcing the layout works.
    let (s, v) = r
        .call(
            "POST",
            "/v1/thumbnail/render",
            json!({ "frame": frame, "route": "layout" }),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["route"], "layout");
    assert!(jpg.is_file());
}
