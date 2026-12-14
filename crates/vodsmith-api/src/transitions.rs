//! Transitions and video fades over the API: the typed
//! write operations behind `POST /v1/add_transition`, `set_transition`,
//! `remove_transition` and `set_clip_fades`, and the MCP tools of the same
//! names. The `build_*` functions are public so the command line builds the
//! very same commands (and gives the same errors) in both of its modes.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{ClipId, Project, TrackId, TrackKind, TransitionId, TransitionKind};
use vodsmith_core::time::Ns;

use crate::read::parse_ns;
use crate::server::{ApiError, AppState, OpResult};
use crate::write::{WriteResult, write_op};

/// Default length of a transition: one second.
pub const DEFAULT_TRANSITION: Ns = Ns(1_000_000_000);

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::BadRequest(msg.into())
}

/// What a transition does at its cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TransitionKindParam {
    /// Cross-dissolve: the outgoing picture blends into the incoming one.
    /// Needs unused source footage ("handles") past the left clip's end and
    /// before the right clip's start, each at least half the duration.
    Dissolve,
    /// The outgoing clip fades to black, the incoming one fades up from
    /// black. Needs no handles: the fallback when a dissolve is refused.
    #[serde(alias = "dip")]
    DipToBlack,
}

impl From<TransitionKindParam> for TransitionKind {
    fn from(k: TransitionKindParam) -> TransitionKind {
        match k {
            TransitionKindParam::Dissolve => TransitionKind::Dissolve,
            TransitionKindParam::DipToBlack => TransitionKind::DipToBlack,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddTransitionParams {
    /// Video track id (`t1`). Default: the first video track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Timeline time of the cut between two adjacent clips: `1:02:03.5`,
    /// `90s`, `5400f` (frames). The cut nearest to it, within one frame, is
    /// used; otherwise the error lists the nearest cuts.
    pub at: String,
    /// `dissolve` (default) or `dip_to_black` (`dip` also works).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<TransitionKindParam>,
    /// Length, centred on the cut, e.g. `1s` (default) or `15f`. Shortened,
    /// with a note, if the clips or their handles are too short.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetTransitionParams {
    /// Transition id (`x3`), from `timeline_summary`.
    pub id: String,
    /// New kind: `dissolve` or `dip_to_black`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<TransitionKindParam>,
    /// New length, e.g. `1s` or `15f`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveTransitionParams {
    /// Transition id (`x3`).
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetClipFadesParams {
    /// A video or overlay (title) clip id (`c12`).
    pub clip: String,
    /// Fade in from black (transparent on overlay tracks), e.g. `1s`. Leave
    /// out to keep it; `0s` removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_in: Option<String>,
    /// Fade out to black (transparent on overlay tracks). Leave out to keep
    /// it; `0s` removes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fade_out: Option<String>,
    /// Do not fade the clip's linked audio along with it (default false).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

fn transition_id(v: &str) -> Result<TransitionId, ApiError> {
    v.parse().map_err(|e| bad(format!("`id`: {e}")))
}

fn clock(p: &Project, t: Ns) -> String {
    t.to_timecode(p.settings.fps)
}

/// The cuts of a track (`left`, `right` clips with `left.end == right.start`
/// in whole frames), in time order.
fn cuts(p: &Project, track: TrackId) -> Vec<(ClipId, ClipId, Ns)> {
    let fps = p.settings.fps;
    let clips = p.clips_on_track(track);
    let media: Vec<_> = clips.iter().filter(|c| !c.is_title()).collect();
    media
        .windows(2)
        .filter(|w| {
            fps.ns_to_frame_round(w[0].timeline_end_on(fps))
                == fps.ns_to_frame_round(w[1].timeline_start)
        })
        .map(|w| (w[0].id, w[1].id, w[1].timeline_start))
        .collect()
}

/// `AddTransition` at the cut nearest `at` (within one frame) on `track`
/// (default: the first video track).
pub fn build_add_transition(
    p: &Project,
    track: Option<TrackId>,
    at: Ns,
    kind: TransitionKind,
    duration: Option<Ns>,
) -> Result<EditCommand, ApiError> {
    let track = match track {
        Some(t) => {
            let tr = p
                .track(t)
                .ok_or_else(|| ApiError::NotFound(format!("unknown track {t}")))?;
            if tr.kind != TrackKind::Video {
                return Err(bad(format!(
                    "track {t} is not a video track; transitions sit on video tracks"
                )));
            }
            t
        }
        None => p
            .tracks
            .iter()
            .find(|t| t.kind == TrackKind::Video)
            .map(|t| t.id)
            .ok_or_else(|| bad("the project has no video track"))?,
    };
    let fps = p.settings.fps;
    let want = fps.ns_to_frame_round(at);
    let mut all = cuts(p, track);
    if all.is_empty() {
        return Err(bad(format!(
            "track {track} has no cut between two adjacent clips to put a transition on"
        )));
    }
    all.sort_by_key(|(_, _, t)| (fps.ns_to_frame_round(*t) - want).abs());
    let (left, right, cut) = all[0];
    if (fps.ns_to_frame_round(cut) - want).abs() > 1 {
        let near: Vec<String> = all
            .iter()
            .take(3)
            .map(|(l, r, t)| format!("{} ({l} | {r})", clock(p, *t)))
            .collect();
        return Err(bad(format!(
            "no cut within one frame of {} on track {track}; nearest cuts: {}",
            clock(p, at),
            near.join(", ")
        )));
    }
    Ok(EditCommand::AddTransition {
        track,
        left,
        right,
        kind,
        duration: duration.unwrap_or(DEFAULT_TRANSITION),
    })
}

pub fn build_set_transition(
    p: &Project,
    id: TransitionId,
    kind: Option<TransitionKind>,
    duration: Option<Ns>,
) -> Result<EditCommand, ApiError> {
    if p.transition(id).is_none() {
        return Err(ApiError::NotFound(format!("unknown transition {id}")));
    }
    if kind.is_none() && duration.is_none() {
        return Err(bad("give a new `kind` and/or `duration`"));
    }
    Ok(EditCommand::SetTransition { id, kind, duration })
}

pub fn build_remove_transition(p: &Project, id: TransitionId) -> Result<EditCommand, ApiError> {
    if p.transition(id).is_none() {
        return Err(ApiError::NotFound(format!("unknown transition {id}")));
    }
    Ok(EditCommand::RemoveTransition { id })
}

/// `SetClipFades` on a video or overlay clip, with its linked audio clips
/// fading the same way in the same undo step unless `video_only`.
pub fn build_set_clip_fades(
    p: &Project,
    clip: ClipId,
    fade_in: Option<Ns>,
    fade_out: Option<Ns>,
    video_only: bool,
) -> Result<EditCommand, ApiError> {
    if fade_in.is_none() && fade_out.is_none() {
        return Err(bad("give `fade_in` and/or `fade_out`"));
    }
    let c = p
        .clip(clip)
        .ok_or_else(|| ApiError::NotFound(format!("unknown clip {clip}")))?;
    if p.track(c.track).is_none_or(|t| t.kind == TrackKind::Audio) {
        return Err(bad(format!(
            "clip {clip} is an audio clip; set its fades with the audio fade commands, not video fades"
        )));
    }
    let fades = EditCommand::SetClipFades {
        clips: vec![clip],
        fade_in,
        fade_out,
    };
    let audio: Vec<ClipId> = match c.link_group {
        Some(g) if !video_only => p
            .clips
            .iter()
            .filter(|o| {
                o.id != clip
                    && o.link_group == Some(g)
                    && p.track(o.track).is_some_and(|t| t.kind == TrackKind::Audio)
                    // One already fading that way would make the whole
                    // batch fail with "nothing to do".
                    && (fade_in.is_some_and(|f| f != o.fade_in)
                        || fade_out.is_some_and(|f| f != o.fade_out))
            })
            .map(|o| o.id)
            .collect(),
        _ => Vec::new(),
    };
    if audio.is_empty() {
        return Ok(fades);
    }
    Ok(EditCommand::Batch {
        commands: vec![
            fades,
            EditCommand::SetClipAudio {
                ids: audio,
                gain: None,
                fade_in,
                fade_out,
            },
        ],
    })
}

fn opt_ns(p: &Project, name: &str, v: &Option<String>) -> Result<Option<Ns>, ApiError> {
    v.as_deref().map(|s| parse_ns(p, name, s)).transpose()
}

pub(crate) async fn add_transition_op(
    st: AppState,
    q: AddTransitionParams,
) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        build_add_transition(
            p,
            q.track
                .as_deref()
                .map(|t| t.parse().map_err(|e| bad(format!("`track`: {e}"))))
                .transpose()?,
            parse_ns(p, "at", &q.at)?,
            q.kind.unwrap_or(TransitionKindParam::Dissolve).into(),
            opt_ns(p, "duration", &q.duration)?,
        )
    })
    .await
}

pub(crate) async fn set_transition_op(
    st: AppState,
    q: SetTransitionParams,
) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        build_set_transition(
            p,
            transition_id(&q.id)?,
            q.kind.map(Into::into),
            opt_ns(p, "duration", &q.duration)?,
        )
    })
    .await
}

pub(crate) async fn remove_transition_op(
    st: AppState,
    q: RemoveTransitionParams,
) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        build_remove_transition(p, transition_id(&q.id)?)
    })
    .await
}

pub(crate) async fn set_clip_fades_op(
    st: AppState,
    q: SetClipFadesParams,
) -> OpResult<WriteResult> {
    write_op(&st, q.expected_revision, move |p| {
        build_set_clip_fades(
            p,
            q.clip.parse().map_err(|e| bad(format!("`clip`: {e}")))?,
            opt_ns(p, "fade_in", &q.fade_in)?,
            opt_ns(p, "fade_out", &q.fade_out)?,
            q.video_only.unwrap_or(false),
        )
    })
    .await
}

macro_rules! handlers {
    ($($name:ident => $op:ident),* $(,)?) => {$(
        pub(crate) async fn $name(
            axum::extract::State(st): axum::extract::State<AppState>,
            body: axum::body::Bytes,
        ) -> axum::response::Response {
            crate::write::handle(st, body, $op).await
        }
    )*};
}

handlers! {
    add_transition => add_transition_op,
    set_transition => set_transition_op,
    remove_transition => remove_transition_op,
    set_clip_fades => set_clip_fades_op,
}

#[cfg(test)]
mod tests {
    use crate::server::router;
    use crate::shared::SharedSession;
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::model::{Author, LinkId};
    use vodsmith_core::session::ProjectSession;
    use vodsmith_core::testutil::{A1, V1, clip, project_with_assets, secs};
    use vodsmith_core::time::Ns;

    struct Rig {
        _tmp: tempfile::TempDir,
        shared: SharedSession,
        app: Router,
    }

    /// V1: c10 = source 0..30 at 0, c11 = source 40..50 at 30 (a cut at 30 s
    /// with handles of 30 s and 40 s); A1: c12 = source 0..30 at 0, linked
    /// to c10.
    fn rig() -> Rig {
        let tmp = tempfile::tempdir().unwrap();
        let settings = vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(30, 1),
            1920,
            1080,
        );
        let session = ProjectSession::create(tmp.path().join("proj"), settings).unwrap();
        let shared = SharedSession::new(session);
        let user = |cmd| shared.execute(cmd, Author::User, None, None).unwrap();
        user(EditCommand::AddAsset {
            asset: project_with_assets().assets[0].clone(),
        });
        let mut first = clip(10, V1, secs(0), secs(30));
        first.link_group = Some(LinkId(1));
        let mut second = clip(11, V1, secs(30), secs(10));
        second.source_in = secs(40);
        let mut audio = clip(12, A1, secs(0), secs(30));
        audio.link_group = Some(LinkId(1));
        user(EditCommand::InsertClips {
            clips: vec![first, second, audio],
        });
        let app = router(shared.clone(), "t0ken".into());
        Rig {
            _tmp: tmp,
            shared,
            app,
        }
    }

    impl Rig {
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

        async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
            self.call("POST", path, body).await
        }

        async fn ok(&self, path: &str, body: Value) -> Value {
            let (status, v) = self.post(path, body).await;
            assert_eq!(status, StatusCode::OK, "{path}: {v}");
            v
        }

        async fn timeline(&self) -> Value {
            let (s, v) = self.call("GET", "/v1/timeline", json!({})).await;
            assert_eq!(s, StatusCode::OK, "{v}");
            v
        }
    }

    #[tokio::test]
    async fn add_set_remove_a_transition_and_read_it_back() {
        let r = rig();
        let v = r
            .ok(
                "/v1/add_transition",
                json!({ "at": "30s", "duration": "2s" }),
            )
            .await;
        assert!(v["data"]["summary"].as_str().unwrap().contains("dissolve"));
        let t = r.timeline().await;
        let x = &t["data"]["transitions"][0];
        assert_eq!(x["kind"], "dissolve");
        assert_eq!(x["left"], "c10");
        assert_eq!(x["right"], "c11");
        assert_eq!(x["at_ns"], 30_000_000_000i64);
        assert_eq!(x["duration_ns"], 2_000_000_000i64);
        assert_eq!(x["left_handle_ns"], 30_000_000_000i64);
        assert_eq!(x["right_handle_ns"], 40_000_000_000i64);
        let id = x["id"].as_str().unwrap().to_string();

        r.ok(
            "/v1/set_transition",
            json!({ "id": id, "kind": "dip", "duration": "15f" }),
        )
        .await;
        let p = r.shared.snapshot();
        assert_eq!(p.transitions[0].kind.name(), "dip to black");
        assert_eq!(p.transitions[0].duration, Ns(500_000_000));

        r.ok("/v1/remove_transition", json!({ "id": id })).await;
        assert!(r.shared.snapshot().transitions.is_empty());
    }

    #[tokio::test]
    async fn a_cut_is_found_within_one_frame_and_errors_list_the_nearest() {
        let r = rig();
        // 20 ms is within a frame (33 ms) of the cut at 30 s.
        r.ok(
            "/v1/add_transition",
            json!({ "at": "30.02s", "kind": "dip_to_black" }),
        )
        .await;
        let (s, v) = r
            .post("/v1/add_transition", json!({ "at": "12s", "track": "t1" }))
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        let m = v["error"]["message"].as_str().unwrap();
        assert!(
            m.contains("nearest cuts") && m.contains("c10") && m.contains("c11"),
            "{m}"
        );
        // Not a video track.
        let (s, v) = r
            .post("/v1/add_transition", json!({ "at": "30s", "track": "t3" }))
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        let (s, _) = r
            .post("/v1/add_transition", json!({ "at": "30s", "bogus": 1 }))
            .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_dissolve_without_handles_is_refused_and_suggests_dip_to_black() {
        let r = rig();
        // c10 now plays source 30..60: nothing is left after its out point.
        r.shared
            .execute(
                EditCommand::Slip {
                    clip: "c10".parse().unwrap(),
                    delta: secs(30),
                },
                Author::User,
                None,
                None,
            )
            .unwrap();
        let (s, v) = r
            .post(
                "/v1/add_transition",
                json!({ "at": "30s", "kind": "dissolve" }),
            )
            .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
        assert!(
            v["error"]["message"]
                .as_str()
                .unwrap()
                .contains("dip_to_black"),
            "{v}"
        );
        r.ok(
            "/v1/add_transition",
            json!({ "at": "30s", "kind": "dip_to_black" }),
        )
        .await;
        // Switching it to a dissolve is refused the same way.
        let id = r.shared.snapshot().transitions[0].id.to_string();
        let (s, _) = r
            .post(
                "/v1/set_transition",
                json!({ "id": id, "kind": "dissolve" }),
            )
            .await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        let (s, _) = r.post("/v1/set_transition", json!({ "id": id })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let (s, _) = r
            .post("/v1/remove_transition", json!({ "id": "x99" }))
            .await;
        assert_eq!(s, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn clip_fades_take_linked_audio_along_in_one_step() {
        let r = rig();
        let before = r.shared.read(|s| s.stack().undo_steps());
        r.ok(
            "/v1/set_clip_fades",
            json!({ "clip": "c10", "fade_in": "1s", "fade_out": "2s" }),
        )
        .await;
        let p = r.shared.snapshot();
        assert_eq!(p.clip("c10".parse().unwrap()).unwrap().fade_in, secs(1));
        assert_eq!(p.clip("c12".parse().unwrap()).unwrap().fade_out, secs(2));
        assert_eq!(r.shared.read(|s| s.stack().undo_steps()), before + 1);
        let t = r.timeline().await;
        let c10 = t["data"]["clips"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "c10")
            .unwrap()
            .clone();
        assert_eq!(c10["fade_in_ns"], 1_000_000_000i64);

        r.ok(
            "/v1/set_clip_fades",
            json!({ "clip": "c10", "fade_in": "0s", "fade_out": "0s", "video_only": true }),
        )
        .await;
        let p = r.shared.snapshot();
        assert_eq!(p.clip("c10".parse().unwrap()).unwrap().fade_in, secs(0));
        assert_eq!(p.clip("c12".parse().unwrap()).unwrap().fade_out, secs(2));

        for body in [
            json!({ "clip": "c12", "fade_in": "1s" }),
            json!({ "clip": "c10" }),
            json!({ "clip": "c99", "fade_in": "1s" }),
        ] {
            let (s, v) = r.post("/v1/set_clip_fades", body.clone()).await;
            assert!(s.is_client_error(), "{body}: {v}");
        }
    }
}
