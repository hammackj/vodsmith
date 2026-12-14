//! `POST /v1/add_overlay`, `POST /v1/edit_overlay` and the MCP tools of the
//! same names: still images over the picture.
//!
//! `add_overlay` takes a **preset**: `watermark` (a corner, faint, the whole
//! episode unless a range is given), `corner_card` (slides in and out over
//! `slide`) or `subscribe_card` (the same, bigger, from a series image
//! asset), or `custom` for a plain static placement. The image is an
//! absolute file path or the name of an image asset of the episode's series
//! (`subscribe.png`). Each call is one `AddOverlay`/`EditOverlay` command,
//! so one undo step; fades are the existing `set_clip_fades`.

use std::path::{Path, PathBuf};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{
    Author, ClipContent, ClipId, OverlayKey, OverlayPlace, Project, TrackId,
};
use vodsmith_core::overlay::{
    self, CARD_SLIDE, CARD_WIDTH, Corner, WATERMARK_OPACITY, WATERMARK_WIDTH, corner_card,
    corner_xy, watermark,
};
use vodsmith_core::time::{Ns, Range};
use vodsmith_media::series_assets::{self, AssetKind, Detail, SeriesAsset};

use crate::read::parse_ns;
use crate::server::{ApiError, AppState, OpResult};
use crate::shared::SharedSession;
use crate::thumbnail::AuthorParam;
use crate::write::{WriteResult, handle, written};

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

/// Which preset `add_overlay` places.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverlayPresetParam {
    /// A small, faint image in a corner for the whole episode (or the given
    /// range).
    Watermark,
    /// A card that slides in from the side for `duration`, holds, and slides
    /// out.
    CornerCard,
    /// A corner card from a series image asset, bigger by default.
    SubscribeCard,
    /// A static image at `x`, `y`, `width` and `opacity` (full by default).
    Custom,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddOverlayParams {
    pub preset: OverlayPresetParam,
    /// An absolute path to a PNG, JPEG or WebP file, or the name of an image
    /// asset of the episode's series (like `subscribe.png`).
    pub image: String,
    /// Overlay track id (`t2`). Default: the first overlay track with nothing
    /// in the range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// When it appears (`1:02:03.5`, `90s`, `5400f`). Default: 0 for a
    /// watermark; required for the others.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// When it disappears. Default: the end of the timeline for a watermark.
    /// Give this or `duration`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// How long it stays, e.g. `6s`. Default 6 s for the cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    /// `top-left`, `top-right`, `bottom-left` or `bottom-right`. Default
    /// top-right for a watermark, bottom-right for the cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub corner: Option<String>,
    /// Width as a fraction of the frame width (0.01 to 2); the height follows
    /// the picture. Default 0.12 watermark, 0.22 card, 0.25 subscribe card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    /// 0 to 1. Default 0.35 for a watermark, otherwise 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
    /// Left edge, a fraction of the frame width; overrides the corner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    /// Top edge, a fraction of the frame height; overrides the corner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    /// How long a card takes to slide in, and to slide out (default `0.5s`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slide: Option<String>,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// One position key of an overlay.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverlayKeyParam {
    /// Time from the clip's start (`0s`, `1.5s`, `30f`).
    pub at: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditOverlayParams {
    /// The overlay clip (`c12`).
    pub clip: String,
    /// A new image (path or series asset name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<f64>,
    /// Replaces the position keys (sorted by time, linear, held outside).
    /// An empty list removes them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<OverlayKeyParam>>,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// `(path, native width, native height)` of the image named by `image`: an
/// absolute file or an image asset of the project's series.
pub(crate) fn resolve_image(
    st: &AppState,
    p: &Project,
    image: &str,
) -> Result<(PathBuf, (u32, u32)), ApiError> {
    let direct = Path::new(image);
    let path = if direct.is_absolute() || image.contains('/') {
        if !direct.is_absolute() {
            return Err(bad(format!(
                "`image` {image:?} is a relative path; give an absolute path or an asset name"
            )));
        }
        if !direct.is_file() {
            return Err(bad(format!("`image` {image} does not exist")));
        }
        direct.to_path_buf()
    } else {
        let root = st.shared.read(|s| s.paths().root().to_path_buf());
        let list = crate::thumbnail::series_list(st, &root);
        let dir = p
            .metadata
            .series
            .as_deref()
            .and_then(|id| list.dir_of(id).map(Path::to_path_buf))
            .ok_or_else(|| {
                bad(format!(
                    "`image` {image:?} is not a path, and the episode has no series to look \
                     for an asset in; give an absolute path"
                ))
            })?;
        let assets = series_assets::list(&dir);
        match assets
            .iter()
            .find(|a| a.kind == AssetKind::Image && a.name == image)
        {
            Some(a) => a.path.clone(),
            None => {
                let names: Vec<&str> = assets
                    .iter()
                    .filter(|a| a.kind == AssetKind::Image)
                    .map(|a| a.name.as_str())
                    .collect();
                return Err(bad(format!(
                    "the series has no image asset {image:?} (it has: {})",
                    if names.is_empty() {
                        "none".to_string()
                    } else {
                        names.join(", ")
                    }
                )));
            }
        }
    };
    let probe = SeriesAsset {
        kind: AssetKind::Image,
        name: image.to_string(),
        path: path.clone(),
        bytes: 0,
    };
    match series_assets::describe(&probe) {
        Detail::Image { width, height } if width > 0 && height > 0 => Ok((path, (width, height))),
        _ => Err(bad(format!(
            "{} is not a readable PNG, JPEG or WebP picture",
            path.display()
        ))),
    }
}

const CARD_DURATION: Ns = Ns(6_000_000_000);

/// The command for `q` against `p`.
fn add_command(st: &AppState, p: &Project, q: &AddOverlayParams) -> Result<EditCommand, ApiError> {
    let (path, (iw, ih)) = resolve_image(st, p, &q.image)?;
    let aspect = f64::from(iw) / f64::from(ih);
    let frame_aspect = f64::from(p.settings.width) / f64::from(p.settings.height);
    let whole = q.preset == OverlayPresetParam::Watermark;
    let start = match &q.start {
        Some(s) => parse_ns(p, "start", s)?,
        None if whole => Ns::ZERO,
        None => return Err(bad("`start` is required for this preset")),
    };
    let end = match (&q.end, &q.duration) {
        (Some(_), Some(_)) => return Err(bad("give `end` or `duration`, not both")),
        (Some(e), None) => parse_ns(p, "end", e)?,
        (None, Some(d)) => start + parse_ns(p, "duration", d)?,
        (None, None) if whole => p.timeline_duration(),
        (None, None) => start + CARD_DURATION,
    };
    if end <= start {
        return Err(bad(if whole && p.timeline_duration() <= start {
            "the timeline is empty; give `start` and `end`".to_string()
        } else {
            "the overlay must end after it starts".to_string()
        }));
    }
    let range = Range::new(start, end);
    let corner: Corner = match &q.corner {
        Some(c) => c
            .parse()
            .map_err(|e: String| bad(format!("`corner`: {e}")))?,
        None if whole => Corner::TopRight,
        None => Corner::BottomRight,
    };
    let slide = match &q.slide {
        Some(s) => parse_ns(p, "slide", s)?,
        None => CARD_SLIDE,
    };
    let preset = match q.preset {
        OverlayPresetParam::Watermark => {
            let mut w = watermark(corner, aspect, frame_aspect);
            if let Some(width) = q.width {
                w = custom_width(corner, width, aspect, frame_aspect, w.place.opacity);
            }
            w
        }
        OverlayPresetParam::CornerCard | OverlayPresetParam::SubscribeCard => {
            let width = q
                .width
                .unwrap_or(if q.preset == OverlayPresetParam::CornerCard {
                    CARD_WIDTH
                } else {
                    0.25
                });
            corner_card(corner, width, end - start, slide, aspect, frame_aspect)
        }
        OverlayPresetParam::Custom => {
            let width = q.width.unwrap_or(WATERMARK_WIDTH * 2.0);
            custom_width(corner, width, aspect, frame_aspect, 1.0)
        }
    };
    let mut place = preset.place;
    let mut keys = preset.keys;
    if q.preset == OverlayPresetParam::Watermark && q.opacity.is_none() {
        place.opacity = WATERMARK_OPACITY;
    }
    if let Some(o) = q.opacity {
        place.opacity = o;
    }
    // An explicit position replaces the corner's, keys included.
    if q.x.is_some() || q.y.is_some() {
        place.x = q.x.unwrap_or(place.x);
        place.y = q.y.unwrap_or(place.y);
        keys.clear();
    }
    let track = q
        .track
        .as_deref()
        .map(|t| {
            t.parse::<TrackId>()
                .map_err(|e| bad(format!("`track`: {e}")))
        })
        .transpose()?;
    // No track named: a free overlay track, or a new one in the same undo
    // step.
    Ok(overlay::add_command(
        p,
        track,
        range,
        path.to_string_lossy().into_owned(),
        place,
        keys,
    ))
}

/// Runs `cmd` as `author`: the agent's request is its own undo group (or part
/// of the group it has open).
fn run(
    shared: &SharedSession,
    author: Author,
    cmd: EditCommand,
    expected: Option<u64>,
) -> Result<vodsmith_core::session::Outcome, ApiError> {
    match author {
        Author::Agent => shared.execute_as_agent(cmd, expected),
        Author::User => shared.execute(cmd, Author::User, None, expected),
    }
    .map_err(ApiError::Session)
}

/// A static preset of `width` in `corner`.
fn custom_width(
    corner: Corner,
    width: f64,
    aspect: f64,
    frame_aspect: f64,
    opacity: f64,
) -> vodsmith_core::overlay::Preset {
    let (x, y) = corner_xy(corner, width, aspect, frame_aspect);
    vodsmith_core::overlay::Preset {
        place: OverlayPlace {
            x,
            y,
            w: width,
            opacity,
        },
        keys: Vec::new(),
        fade: Ns::ZERO,
    }
}

pub(crate) async fn add_overlay_op(st: AppState, q: AddOverlayParams) -> OpResult<WriteResult> {
    let shared = st.shared.clone();
    let st2 = st.clone();
    let done = tokio::task::spawn_blocking(move || {
        let author = Author::from(q.author.unwrap_or_default());
        let cmd = add_command(&st2, &shared.snapshot(), &q)?;
        run(&shared, author, cmd, q.expected_revision).map(written)
    })
    .await;
    let mut r =
        done.unwrap_or_else(|e| Err(ApiError::Internal(format!("edit task failed: {e}"))))?;
    r.data.clip = r
        .data
        .diff
        .clips
        .added
        .iter()
        .map(|c| c.id)
        .max()
        .map(|id| id.to_string());
    Ok(r)
}

pub(crate) async fn edit_overlay_op(st: AppState, q: EditOverlayParams) -> OpResult<WriteResult> {
    let shared = st.shared.clone();
    let st2 = st.clone();
    let done = tokio::task::spawn_blocking(move || {
        let p = shared.snapshot();
        let clip: ClipId = q.clip.parse().map_err(|e| bad(format!("`clip`: {e}")))?;
        let ClipContent::Image {
            place: old_place, ..
        } = &p
            .clip(clip)
            .ok_or_else(|| bad(format!("no clip {clip}")))?
            .content
        else {
            return Err(bad(format!("{clip} is not an image overlay")));
        };
        let image = q
            .image
            .as_deref()
            .map(|i| {
                resolve_image(&st2, &p, i).map(|(path, _)| path.to_string_lossy().into_owned())
            })
            .transpose()?;
        let place = if q.x.is_some() || q.y.is_some() || q.width.is_some() || q.opacity.is_some() {
            Some(OverlayPlace {
                x: q.x.unwrap_or(old_place.x),
                y: q.y.unwrap_or(old_place.y),
                w: q.width.unwrap_or(old_place.w),
                opacity: q.opacity.unwrap_or(old_place.opacity),
            })
        } else {
            None
        };
        let keys = q
            .keys
            .as_ref()
            .map(|ks| {
                ks.iter()
                    .map(|k| {
                        Ok(OverlayKey {
                            at: parse_ns(&p, "keys.at", &k.at)?,
                            x: k.x,
                            y: k.y,
                            w: k.width,
                        })
                    })
                    .collect::<Result<Vec<_>, ApiError>>()
            })
            .transpose()?;
        let cmd = EditCommand::EditOverlay {
            clip,
            image,
            place,
            keys,
        };
        run(
            &shared,
            Author::from(q.author.unwrap_or_default()),
            cmd,
            q.expected_revision,
        )
        .map(written)
    })
    .await;
    done.unwrap_or_else(|e| Err(ApiError::Internal(format!("edit task failed: {e}"))))
}

pub(crate) async fn add_overlay(
    axum::extract::State(st): axum::extract::State<AppState>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    handle(st, body, add_overlay_op).await
}

pub(crate) async fn edit_overlay(
    axum::extract::State(st): axum::extract::State<AppState>,
    body: axum::body::Bytes,
) -> axum::response::Response {
    handle(st, body, edit_overlay_op).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::router_with_library;
    use crate::shared::SharedSession;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vodsmith_core::model::Author;
    use vodsmith_core::session::ProjectSession;
    use vodsmith_core::testutil::{GAME, V1, clip, project_with_assets};

    struct Rig {
        _tmp: tempfile::TempDir,
        shared: SharedSession,
        app: axum::Router,
        png: PathBuf,
    }

    /// A 10 s timeline and a 40x20 PNG, in a throwaway library.
    fn rig() -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("library");
        std::fs::create_dir_all(&lib).unwrap();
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
        let snap = shared.snapshot();
        let video = snap
            .tracks
            .iter()
            .find(|t| t.kind == vodsmith_core::model::TrackKind::Video)
            .unwrap()
            .id;
        let mut c = clip(10, V1, Ns::ZERO, Ns(10_000_000_000));
        c.asset = GAME;
        c.track = video;
        shared
            .execute(
                EditCommand::InsertClips { clips: vec![c] },
                Author::User,
                None,
                None,
            )
            .unwrap();
        let png = tmp.path().join("logo.png");
        image::RgbaImage::from_pixel(40, 20, image::Rgba([255, 0, 255, 255]))
            .save(&png)
            .unwrap();
        let app = router_with_library(shared.clone(), "t0ken".into(), lib);
        Rig {
            _tmp: tmp,
            shared,
            app,
            png,
        }
    }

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

    fn overlay(shared: &SharedSession) -> vodsmith_core::model::Clip {
        shared
            .snapshot()
            .clips
            .iter()
            .find(|c| c.is_image())
            .cloned()
            .expect("an overlay")
    }

    #[tokio::test]
    async fn a_watermark_covers_the_episode_in_a_corner_and_undoes() {
        let r = rig();
        let depth = r.shared.read(|s| s.stack().entries().len());
        let (s, v) = post(
            &r.app,
            "/v1/add_overlay",
            json!({ "preset": "watermark", "image": r.png.to_str().unwrap(), "corner": "bottom-left" }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert!(v["data"]["clip"].as_str().is_some(), "{v}");
        let c = overlay(&r.shared);
        assert_eq!(c.timeline_start, Ns::ZERO);
        assert_eq!(c.duration, Ns(10_000_000_000));
        let ClipContent::Image { place, keys, .. } = &c.content else {
            unreachable!()
        };
        assert!(keys.is_empty());
        assert_eq!(place.opacity, WATERMARK_OPACITY);
        assert!(place.x < 0.1 && place.y > 0.7, "{place:?}");
        // One undo step.
        assert_eq!(r.shared.read(|s| s.stack().entries().len()), depth + 1);
        r.shared.undo_last_agent_group().unwrap();
        assert!(r.shared.snapshot().clips.iter().all(|c| !c.is_image()));
    }

    #[tokio::test]
    async fn a_corner_card_gets_slide_keys_and_a_free_track() {
        let r = rig();
        let (s, v) = post(
            &r.app,
            "/v1/add_overlay",
            json!({ "preset": "corner_card", "image": r.png.to_str().unwrap(),
                    "start": "2s", "duration": "5s", "slide": "1s" }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let c = overlay(&r.shared);
        let ClipContent::Image { keys, .. } = &c.content else {
            unreachable!()
        };
        assert_eq!(keys.len(), 4);
        assert_eq!(keys[1].at, Ns(1_000_000_000));
        assert_eq!(keys[3].at, Ns(5_000_000_000));
        // A watermark over the same time cannot share the track: a second
        // overlay track is made, in the same undo step.
        let tracks = r.shared.snapshot().tracks.len();
        let depth = r.shared.read(|s| s.stack().entries().len());
        let (s, v) = post(
            &r.app,
            "/v1/add_overlay",
            json!({ "preset": "watermark", "image": r.png.to_str().unwrap() }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let snap = r.shared.snapshot();
        assert_eq!(snap.tracks.len(), tracks + 1);
        let marks: Vec<_> = snap.clips.iter().filter(|c| c.is_image()).collect();
        assert_eq!(marks.len(), 2);
        assert_ne!(marks[0].track, marks[1].track);
        // The track and the overlay are one command: one undo entry.
        assert_eq!(r.shared.read(|s| s.stack().entries().len()), depth + 1);
        r.shared.undo_last_agent_group().unwrap();
        let snap = r.shared.snapshot();
        assert_eq!(snap.tracks.len(), tracks);
        assert_eq!(snap.clips.iter().filter(|c| c.is_image()).count(), 1);
    }

    #[tokio::test]
    async fn series_assets_resolve_by_name_and_bad_images_are_refused() {
        let r = rig();
        for body in [
            json!({ "preset": "watermark", "image": "nope.png" }),
            json!({ "preset": "watermark", "image": "/does/not/exist.png" }),
            json!({ "preset": "corner_card", "image": r.png.to_str().unwrap() }),
            json!({ "preset": "watermark", "image": r.png.to_str().unwrap(), "opacity": 2.0 }),
        ] {
            let (s, v) = post(&r.app, "/v1/add_overlay", body.clone()).await;
            assert!(s.is_client_error(), "{body}: {v}");
        }
        assert!(r.shared.snapshot().clips.iter().all(|c| !c.is_image()));
    }

    #[tokio::test]
    async fn edit_overlay_moves_it_and_sets_keys() {
        let r = rig();
        post(
            &r.app,
            "/v1/add_overlay",
            json!({ "preset": "custom", "image": r.png.to_str().unwrap(), "start": "1s", "duration": "4s" }),
        )
        .await;
        let id = overlay(&r.shared).id;
        let (s, v) = post(
            &r.app,
            "/v1/edit_overlay",
            json!({ "clip": id.to_string(), "x": 0.3, "opacity": 0.5,
                    "keys": [{ "at": "0s", "x": 0.0, "y": 0.1, "width": 0.2 },
                             { "at": "1s", "x": 0.3, "y": 0.1, "width": 0.2 }] }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let ClipContent::Image { place, keys, .. } = overlay(&r.shared).content else {
            unreachable!()
        };
        assert_eq!((place.x, place.opacity), (0.3, 0.5));
        assert_eq!(keys.len(), 2);
        // Not an overlay.
        let (s, _) = post(
            &r.app,
            "/v1/edit_overlay",
            json!({ "clip": "c10", "opacity": 0.5 }),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }
}
