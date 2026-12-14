//! `POST /v1/gain_preset` and the MCP tool `apply_gain_preset`:
//! list the gain presets, or apply one to clips or a track.
//!
//! A preset multiplies the gain that is already there (Lower music twice is
//! ×0.3025). It is one undo step: the existing `SetClipAudio` /
//! `SetTrackMix` commands, in a `Batch` for several clips. The presets are
//! the user's (`gain-presets.json`, `vodsmith_media::gain_presets`).

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditError;
use vodsmith_core::gain::{self, GainTarget};
use vodsmith_core::model::{Author, ClipId, Project, TrackId};
use vodsmith_media::gain_presets::GainSettings;

use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::thumbnail::AuthorParam;
use crate::write::{handle, written};

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GainPresetParams {
    /// The preset's name, e.g. `Lower music` or `Voice boost` (case does not
    /// matter). Omit to only list the presets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    /// Audio clips to apply it to, e.g. `["c12", "c13"]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<String>,
    /// Or one audio track: its id (`t3`) or its name (`Music`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PresetOut {
    pub name: String,
    /// The linear factor it multiplies the gain by.
    pub gain: f64,
    pub db: f64,
    /// Percent change from unity (-45 for ×0.55).
    pub percent: f64,
    /// `-5.19 dB / -45 %`
    pub text: String,
}

impl From<&gain::GainPreset> for PresetOut {
    fn from(p: &gain::GainPreset) -> PresetOut {
        PresetOut {
            name: p.name.clone(),
            gain: p.gain,
            db: gain::linear_to_db(p.gain),
            percent: gain::linear_to_percent(p.gain),
            text: gain::describe_gain(p.gain),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GainPresetResult {
    pub presets: Vec<PresetOut>,
    /// True when the project was changed.
    pub applied: bool,
    /// The preset that was applied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preset: Option<PresetOut>,
    /// Each changed target: `c12: 0.00 dB -> -5.19 dB`.
    pub changes: Vec<String>,
    /// The `WriteResult` of the edit, when one ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit: Option<serde_json::Value>,
}

fn bad(m: impl Into<String>) -> ApiError {
    ApiError::BadRequest(m.into())
}

/// A track by id (`t3`) or name.
fn find_track(p: &Project, text: &str) -> Result<TrackId, ApiError> {
    let t = text.trim();
    if t.starts_with('t')
        && let Ok(id) = t.parse::<TrackId>()
    {
        return p
            .track(id)
            .map(|t| t.id)
            .ok_or_else(|| bad(format!("`track`: no track {id}")));
    }
    let named: Vec<&vodsmith_core::model::Track> = p
        .tracks
        .iter()
        .filter(|x| x.name.eq_ignore_ascii_case(t))
        .collect();
    match named.as_slice() {
        [one] => Ok(one.id),
        [] => Err(bad(format!(
            "`track` {t:?} is not a track id (t3) or the name of a track"
        ))),
        _ => Err(bad(format!(
            "several tracks are called {t:?}; use the id (t3)"
        ))),
    }
}

/// The gain of every target, for the `changes` lines.
fn gains(p: &Project, clips: &[ClipId], track: Option<TrackId>) -> Vec<(String, f64)> {
    match track {
        Some(t) => p
            .track(t)
            .map(|t| (t.id.to_string(), t.gain))
            .into_iter()
            .collect(),
        None => clips
            .iter()
            .filter_map(|c| p.clip(*c).map(|c| (c.id.to_string(), c.gain)))
            .collect(),
    }
}

fn edit_error(e: EditError) -> ApiError {
    match e {
        EditError::Nothing(m) => ApiError::BadRequest(format!("nothing to do: {m}")),
        other => bad(other.to_string()),
    }
}

pub(crate) async fn gain_preset_op(
    st: AppState,
    q: GainPresetParams,
) -> OpResult<GainPresetResult> {
    let settings = GainSettings::load_or_default();
    let presets: Vec<PresetOut> = settings.presets().iter().map(PresetOut::from).collect();
    let snapshot = st.shared.snapshot();
    let Some(name) = q.preset.as_deref() else {
        if !q.clips.is_empty() || q.track.is_some() {
            return Err(bad("`clips` and `track` need a `preset` to apply"));
        }
        return Ok(Reply {
            revision: snapshot.revision,
            data: GainPresetResult {
                presets,
                applied: false,
                preset: None,
                changes: Vec::new(),
                edit: None,
            },
        });
    };
    let preset = settings.find(name).ok_or_else(|| {
        let names: Vec<&str> = presets.iter().map(|p| p.name.as_str()).collect();
        bad(format!(
            "no gain preset {name:?}; the presets are: {}",
            names.join(", ")
        ))
    })?;
    let clips: Vec<ClipId> = q
        .clips
        .iter()
        .map(|c| c.parse().map_err(|e| bad(format!("`clips`: {e}"))))
        .collect::<Result<_, _>>()?;
    let track = q
        .track
        .as_deref()
        .map(|t| find_track(&snapshot, t))
        .transpose()?;
    if track.is_some() == !clips.is_empty() {
        return Err(bad(
            "give either `clips` or one `track`, not both or neither",
        ));
    }
    let target = match track {
        Some(t) => GainTarget::Track(t),
        None => GainTarget::Clips(&clips),
    };
    let cmd = gain::apply_preset(&snapshot, target, preset.gain).map_err(edit_error)?;
    let before = gains(&snapshot, &clips, track);

    let shared = st.shared.clone();
    let author = q.author.unwrap_or_default();
    let expected = q.expected_revision;
    let (clips2, label) = (clips.clone(), preset.clone());
    let done = tokio::task::spawn_blocking(move || {
        let out = match Author::from(author) {
            Author::Agent => shared.execute_as_agent(cmd, expected),
            Author::User => shared.execute(cmd, Author::User, None, expected),
        }
        .map_err(ApiError::Session)?;
        let after = gains(&shared.snapshot(), &clips2, track);
        Ok::<_, ApiError>((written(out), after))
    })
    .await;
    let (reply, after) =
        done.unwrap_or_else(|e| Err(ApiError::Internal(format!("gain task failed: {e}"))))?;
    let changes = before
        .iter()
        .zip(&after)
        .filter(|(b, a)| b.1 != a.1)
        .map(|(b, a)| {
            format!(
                "{}: {} -> {}",
                b.0,
                vodsmith_core::model::format_gain(b.1),
                vodsmith_core::model::format_gain(a.1)
            )
        })
        .collect();
    Ok(Reply {
        revision: reply.revision,
        data: GainPresetResult {
            presets,
            applied: true,
            preset: Some(PresetOut::from(&label)),
            changes,
            edit: serde_json::to_value(&reply.data).ok(),
        },
    })
}

pub(crate) async fn gain_preset(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, gain_preset_op).await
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
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::session::ProjectSession;
    use vodsmith_core::testutil::{A1, GAME, clip, project_with_assets};
    use vodsmith_core::time::Ns;

    /// A project with the test recordings and two clips on audio track A1
    /// (c10, c11) and one on the video track (c12).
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
        let audio = snap
            .tracks
            .iter()
            .find(|t| t.kind == vodsmith_core::model::TrackKind::Audio)
            .unwrap()
            .id;
        let video = snap.tracks[0].id;
        let s = |n: i64| Ns(n * 1_000_000_000);
        let mut clips = vec![
            clip(10, A1, s(0), s(5)),
            clip(11, A1, s(6), s(2)),
            clip(12, vodsmith_core::testutil::V1, s(0), s(5)),
        ];
        for c in &mut clips {
            c.asset = GAME;
            if c.track == A1 {
                c.track = audio;
            } else {
                c.track = video;
            }
        }
        shared
            .execute(EditCommand::InsertClips { clips }, Author::User, None, None)
            .unwrap();
        let app = router(shared.clone(), "t0ken".into());
        (tmp, shared, app)
    }

    async fn post(app: &axum::Router, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri("/v1/gain_preset")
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

    fn clip_gain(shared: &SharedSession, id: u64) -> f64 {
        shared.snapshot().clip(ClipId(id)).unwrap().gain
    }

    #[tokio::test]
    async fn listing_shows_both_units_and_changes_nothing() {
        let (_tmp, shared, app) = rig();
        let rev = shared.snapshot().revision;
        let (s, v) = post(&app, json!({})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["applied"], false);
        let first = &v["data"]["presets"][0];
        assert_eq!(first["name"], "Lower music");
        assert_eq!(first["gain"], 0.55);
        assert!((first["percent"].as_f64().unwrap() + 45.0).abs() < 1e-9);
        assert_eq!(first["text"], "-5.19 dB / -45 %");
        assert_eq!(v["data"]["presets"][1]["name"], "Voice boost");
        assert_eq!(shared.snapshot().revision, rev);
    }

    #[tokio::test]
    async fn applying_to_clips_multiplies_and_is_one_agent_step_each_time() {
        let (_tmp, shared, app) = rig();
        let depth = shared.read(|s| s.stack().entries().len());
        let (s, v) = post(
            &app,
            json!({ "preset": "lower MUSIC", "clips": ["c10", "c11"] }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["applied"], true);
        assert_eq!(v["data"]["changes"][0], "c10: 0.00 dB -> -5.19 dB");
        assert_eq!(clip_gain(&shared, 10), 0.55);
        let (_, _) = post(&app, json!({ "preset": "Lower music", "clips": ["c10"] })).await;
        assert!((clip_gain(&shared, 10) - 0.3025).abs() < 1e-12);
        assert_eq!(clip_gain(&shared, 11), 0.55);
        let entries = shared.read(|s| s.stack().entries().to_vec());
        assert_eq!(entries.len(), depth + 2, "one undo step per request");
        assert_eq!(entries.last().unwrap().author, Author::Agent);
        shared.undo(Author::User, None).unwrap();
        assert_eq!(clip_gain(&shared, 10), 0.55);
        shared.undo(Author::User, None).unwrap();
        assert_eq!((clip_gain(&shared, 10), clip_gain(&shared, 11)), (1.0, 1.0));
    }

    #[tokio::test]
    async fn applying_to_a_track_by_id_or_name() {
        let (_tmp, shared, app) = rig();
        let audio = shared
            .snapshot()
            .tracks
            .iter()
            .find(|t| t.kind == vodsmith_core::model::TrackKind::Audio)
            .unwrap()
            .clone();
        let (s, v) = post(
            &app,
            json!({ "preset": "Voice boost", "track": audio.name.to_lowercase(),
                    "author": "user" }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let g = shared.snapshot().track(audio.id).unwrap().gain;
        assert!((20.0 * g.log10() - 1.0).abs() < 1e-9);
        let entries = shared.read(|s| s.stack().entries().to_vec());
        assert_eq!(entries.last().unwrap().author, Author::User);
        let (s, v) = post(
            &app,
            json!({ "preset": "Lower music", "track": audio.id.to_string() }),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }

    #[tokio::test]
    async fn bad_requests_change_nothing() {
        let (_tmp, shared, app) = rig();
        let rev = shared.snapshot().revision;
        for body in [
            json!({ "preset": "Nope", "clips": ["c10"] }),
            json!({ "preset": "Lower music" }),
            json!({ "preset": "Lower music", "clips": ["c10"], "track": "t3" }),
            // A video clip has no volume.
            json!({ "preset": "Lower music", "clips": ["c12"] }),
            json!({ "preset": "Lower music", "clips": ["c99"] }),
            json!({ "preset": "Lower music", "clips": ["x1"] }),
            json!({ "preset": "Lower music", "track": "no such track" }),
            json!({ "clips": ["c10"] }),
            json!({ "preset": "Lower music", "clips": ["c10"], "bogus": 1 }),
        ] {
            let (s, v) = post(&app, body.clone()).await;
            assert!(s.is_client_error(), "{body}: {s} {v}");
        }
        assert_eq!(shared.snapshot().revision, rev);
        let (s, v) = post(
            &app,
            json!({ "preset": "Lower music", "clips": ["c10"], "expected_revision": rev + 5 }),
        )
        .await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
    }
}
