//! `POST /v1/set_speed` and the MCP tool `set_speed`: play clips, a stretch of the timeline or dead-air suggestions
//! at a constant speed.
//!
//! Three targets, exactly one per call: `clips` (and their linked partners),
//! a timeline range (`start` and `end`, split at the edges first) or `cuts`
//! (pending dead-air suggestions, which are then settled as rejected: speeding
//! them up is the alternative to cutting them). Each is one undo step.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::{self, EditCommand, EditError};
use vodsmith_core::model::{Author, ClipId, CutId, Project, SpeedAudio};
use vodsmith_core::time::{Range, Speed};

use crate::read::parse_ns;
use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::thumbnail::AuthorParam;
use crate::write::{handle, written};

/// What a sped-up clip does with its sound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpeedAudioParam {
    /// Silent above 2x, pitch-corrected up to 2x (the default).
    #[default]
    Auto,
    /// Pitch-corrected (up to 10x; faster clips are silent).
    Keep,
    /// Silent.
    Mute,
}

impl From<SpeedAudioParam> for SpeedAudio {
    fn from(a: SpeedAudioParam) -> SpeedAudio {
        match a {
            SpeedAudioParam::Auto => SpeedAudio::Auto,
            SpeedAudioParam::Keep => SpeedAudio::Keep,
            SpeedAudioParam::Mute => SpeedAudio::Mute,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetSpeedParams {
    /// The speed: `4x`, `2`, `0.5x`, `1/2`, or `normal`. From 0.25x to 16x.
    pub speed: String,
    /// Clips to change, e.g. `["c12"]`; their linked clips change with them
    /// and the clips after ripple. Or use a range or `cuts`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<String>,
    /// Start of a timeline range to play at that speed (`1:02:03.5`, `90s`,
    /// `5400f` or integer nanoseconds). The clips are split at the range's
    /// edges; needs `end`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// End of the range, same formats as `start`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// Or pending suggested cuts (`x3`), e.g. dead air: play what they cover
    /// at that speed instead of cutting it, and mark them rejected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cuts: Vec<String>,
    /// What to do with the audio of a sped-up clip; default `auto`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<SpeedAudioParam>,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetSpeedResult {
    /// The speed that was set (`4x`).
    pub speed: String,
    /// Each changed clip: `c12: 4x, 10.000 s -> 2.500 s`.
    pub changes: Vec<String>,
    /// The timeline length before and after, in nanoseconds.
    pub duration_before_ns: i64,
    pub duration_after_ns: i64,
    /// The `WriteResult` of the edit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit: Option<serde_json::Value>,
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

fn edit_error(e: EditError) -> ApiError {
    match e {
        EditError::Nothing(m) => ApiError::BadRequest(format!("nothing to do: {m}")),
        other => bad(other.to_string()),
    }
}

/// `(id, speed, duration)` of every clip, for the `changes` lines.
fn state(p: &Project) -> Vec<(ClipId, Speed, i64)> {
    p.clips
        .iter()
        .map(|c| (c.id, c.speed, c.duration.0))
        .collect()
}

fn seconds(ns: i64) -> String {
    format!("{:.3} s", ns as f64 / 1e9)
}

fn changes(before: &[(ClipId, Speed, i64)], after: &[(ClipId, Speed, i64)]) -> Vec<String> {
    let old: std::collections::HashMap<ClipId, (Speed, i64)> =
        before.iter().map(|(i, s, d)| (*i, (*s, *d))).collect();
    after
        .iter()
        .filter_map(|(id, speed, dur)| match old.get(id) {
            Some((s, d)) if s == speed => {
                let _ = d;
                None
            }
            Some((_, d)) => Some(format!(
                "{id}: {}, {} -> {}",
                speed.label(),
                seconds(*d),
                seconds(*dur)
            )),
            // A new piece of a split that plays at the new speed.
            None if !speed.is_normal() => {
                Some(format!("{id}: {}, {}", speed.label(), seconds(*dur)))
            }
            None => None,
        })
        .collect()
}

/// The command for a request, against `p`.
fn command(p: &Project, q: &SetSpeedParams) -> Result<EditCommand, ApiError> {
    let speed = Speed::parse(&q.speed).map_err(|e| bad(format!("`speed`: {e}")))?;
    let audio: SpeedAudio = q.audio.unwrap_or_default().into();
    let range = match (&q.start, &q.end) {
        (Some(s), Some(e)) => Some(Range::new(parse_ns(p, "start", s)?, parse_ns(p, "end", e)?)),
        (None, None) => None,
        _ => return Err(bad("a range needs both `start` and `end`")),
    };
    let targets = usize::from(!q.clips.is_empty())
        + usize::from(range.is_some())
        + usize::from(!q.cuts.is_empty());
    if targets != 1 {
        return Err(bad(
            "give exactly one of `clips`, a range (`start` and `end`) or `cuts`",
        ));
    }
    if !q.clips.is_empty() {
        let clips: Vec<ClipId> = q
            .clips
            .iter()
            .map(|c| c.parse().map_err(|e| bad(format!("`clips`: {e}"))))
            .collect::<Result<_, _>>()?;
        return Ok(EditCommand::SetClipSpeed {
            clips,
            speed,
            audio,
        });
    }
    if let Some(r) = range {
        if r.end <= r.start {
            return Err(bad("`end` must be after `start`"));
        }
        return edit::plan_speed_up(p, &[r], speed, audio).map_err(edit_error);
    }
    let cuts: Vec<CutId> = q
        .cuts
        .iter()
        .map(|c| c.parse().map_err(|e| bad(format!("`cuts`: {e}"))))
        .collect::<Result<_, _>>()?;
    edit::plan_speed_up_cuts(p, &cuts, speed, audio).map_err(edit_error)
}

pub(crate) async fn set_speed_op(st: AppState, q: SetSpeedParams) -> OpResult<SetSpeedResult> {
    let snapshot = st.shared.snapshot();
    let speed = Speed::parse(&q.speed).map_err(|e| bad(format!("`speed`: {e}")))?;
    let cmd = command(&snapshot, &q)?;
    let before = state(&snapshot);
    let duration_before = snapshot.timeline_duration().0;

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
        Ok::<_, ApiError>((written(out), state(&after), after.timeline_duration().0))
    })
    .await;
    let (reply, after, duration_after) =
        done.unwrap_or_else(|e| Err(ApiError::Internal(format!("speed task failed: {e}"))))?;
    Ok(Reply {
        revision: reply.revision,
        data: SetSpeedResult {
            speed: speed.label(),
            changes: changes(&before, &after),
            duration_before_ns: duration_before,
            duration_after_ns: duration_after,
            edit: serde_json::to_value(&reply.data).ok(),
        },
    })
}

pub(crate) async fn set_speed(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, set_speed_op).await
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
    use vodsmith_core::testutil::{A1, GAME, V1, clip, project_with_assets};
    use vodsmith_core::time::Ns;

    /// The test recordings; c10 on V1 and c11 on A1, linked, 0 to 10 s of
    /// GAME; c12 on V1 from 10 to 15 s, of BROLL.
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
        let snap = shared.snapshot();
        let track_of = |kind| snap.tracks.iter().find(|t| t.kind == kind).unwrap().id;
        let (video, audio) = (
            track_of(vodsmith_core::model::TrackKind::Video),
            track_of(vodsmith_core::model::TrackKind::Audio),
        );
        let s = |n: i64| Ns(n * 1_000_000_000);
        let mut clips = vec![
            clip(10, V1, s(0), s(10)),
            clip(11, A1, s(0), s(10)),
            clip(12, V1, s(10), s(5)),
        ];
        for c in &mut clips {
            c.asset = GAME;
            c.track = if c.track == A1 { audio } else { video };
        }
        clips[2].asset = vodsmith_core::testutil::BROLL;
        clips[1].link_group = Some(vodsmith_core::model::LinkId(90));
        clips[0].link_group = Some(vodsmith_core::model::LinkId(90));
        shared
            .execute(EditCommand::InsertClips { clips }, Author::User, None, None)
            .unwrap();
        let app = router(shared.clone(), "t0ken".into());
        (tmp, shared, app)
    }

    async fn post(app: &axum::Router, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri("/v1/set_speed")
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

    fn dur(shared: &SharedSession, id: u64) -> i64 {
        shared.snapshot().clip(ClipId(id)).unwrap().duration.0 / 1_000_000
    }

    #[tokio::test]
    async fn clips_at_4x_lasts_a_quarter_and_undoes_in_one_step() {
        let (_tmp, shared, app) = rig();
        let depth = shared.read(|s| s.stack().entries().len());
        let (s, v) = post(&app, json!({ "speed": "4x", "clips": ["c10"] })).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["speed"], "4x");
        assert_eq!(v["data"]["duration_before_ns"], 15_000_000_000_i64);
        assert_eq!(v["data"]["duration_after_ns"], 7_500_000_000_i64);
        assert_eq!(v["data"]["changes"][0], "c10: 4x, 10.000 s -> 2.500 s");
        assert_eq!((dur(&shared, 10), dur(&shared, 11)), (2500, 2500));
        assert_eq!(
            shared.snapshot().clip(ClipId(12)).unwrap().timeline_start,
            Ns(2_500_000_000)
        );
        let entries = shared.read(|s| s.stack().entries().to_vec());
        assert_eq!(entries.len(), depth + 1);
        assert_eq!(entries.last().unwrap().author, Author::Agent);
        shared.undo(Author::User, None).unwrap();
        assert_eq!((dur(&shared, 10), dur(&shared, 11)), (10_000, 10_000));
        assert_eq!(
            shared.snapshot().clip(ClipId(12)).unwrap().timeline_start,
            Ns(10_000_000_000)
        );
        // Back to normal.
        let (s, _) = post(
            &app,
            json!({ "speed": "2", "clips": ["c12"], "audio": "keep" }),
        )
        .await;
        assert_eq!(s, StatusCode::OK);
        let (s, v) = post(&app, json!({ "speed": "normal", "clips": ["c12"] })).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(dur(&shared, 12), 5000);
    }

    #[tokio::test]
    async fn a_range_is_split_and_sped_up() {
        let (_tmp, shared, app) = rig();
        let (s, v) = post(
            &app,
            json!({ "speed": "4", "start": "2s", "end": "6s", "author": "user" }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["duration_after_ns"], 12_000_000_000_i64);
        let sped: Vec<_> = shared
            .snapshot()
            .clips
            .iter()
            .filter(|c| !c.speed.is_normal())
            .map(|c| (c.timeline_start.0, c.duration.0))
            .collect();
        assert_eq!(sped.len(), 2, "video and its linked audio");
        assert_eq!(sped[0], (2_000_000_000, 1_000_000_000));
        let entries = shared.read(|s| s.stack().entries().to_vec());
        assert_eq!(entries.last().unwrap().author, Author::User);
    }

    #[tokio::test]
    async fn dead_air_suggestions_are_sped_up_instead_of_cut() {
        let (_tmp, shared, app) = rig();
        shared
            .execute(
                EditCommand::ProposeCuts {
                    cuts: vec![vodsmith_core::model::NewSuggestedCut {
                        source: vodsmith_core::model::SourceRange {
                            asset: GAME,
                            range: Range::new(Ns(3_000_000_000), Ns(7_000_000_000)),
                        },
                        reason: "silence".into(),
                        confidence: 0.9,
                    }],
                },
                Author::Agent,
                None,
                None,
            )
            .unwrap();
        let id = shared.snapshot().suggested_cuts[0].id;
        let (s, v) = post(&app, json!({ "speed": "8x", "cuts": [id.to_string()] })).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let snap = shared.snapshot();
        assert_eq!(snap.timeline_duration().0, 11_500_000_000);
        assert_eq!(
            snap.suggested_cuts[0].status,
            vodsmith_core::model::CutStatus::Rejected
        );
        shared.undo(Author::User, None).unwrap();
        let snap = shared.snapshot();
        assert_eq!(snap.timeline_duration().0, 15_000_000_000);
        assert_eq!(
            snap.suggested_cuts[0].status,
            vodsmith_core::model::CutStatus::Pending
        );
    }

    #[tokio::test]
    async fn bad_requests_change_nothing() {
        let (_tmp, shared, app) = rig();
        let rev = shared.snapshot().revision;
        for body in [
            json!({ "speed": "17x", "clips": ["c10"] }),
            json!({ "speed": "fast", "clips": ["c10"] }),
            json!({ "speed": "2x" }),
            json!({ "speed": "2x", "clips": ["c10"], "start": "1s", "end": "2s" }),
            json!({ "speed": "2x", "start": "1s" }),
            json!({ "speed": "2x", "start": "3s", "end": "2s" }),
            json!({ "speed": "2x", "clips": ["c99"] }),
            json!({ "speed": "2x", "clips": ["x1"] }),
            json!({ "speed": "2x", "cuts": ["x99"] }),
            // Already at that speed.
            json!({ "speed": "1x", "clips": ["c10"] }),
            json!({ "speed": "2x", "clips": ["c10"], "bogus": 1 }),
        ] {
            let (s, v) = post(&app, body.clone()).await;
            assert!(s.is_client_error(), "{body}: {s} {v}");
        }
        assert_eq!(shared.snapshot().revision, rev);
        let (s, v) = post(
            &app,
            json!({ "speed": "2x", "clips": ["c10"], "expected_revision": rev + 5 }),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
    }
}
