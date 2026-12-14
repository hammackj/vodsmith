//! `POST /v1/trim_ends` and the MCP tool `trim_ends`: remove the dead
//! air before the first and after the last thing said.
//!
//! Speech comes from the Mic stream only (transcript words when a transcript
//! is cached, else the Mic silence, computed on demand through the job
//! queue). The planning is `vodsmith_core::trimends`; the edit is one batch of
//! ripple deletes, so it is one undo step. The window the rough cut keeps
//! around a learned sound (the ding) counts as speech, so it is not trimmed. `dry_run` answers with the ranges
//! and the speech times and changes nothing.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_core::model::{Author, Project};
use vodsmith_core::time::{Ns, Range};
use vodsmith_core::trimends::{
    AssetSpans, TrimEndsOptions, TrimEndsPlan, add_keeps, plan_trim_ends,
};
use vodsmith_media::settings::AnalysisSettings;
use vodsmith_media::sounds::{self, Sounds};
use vodsmith_media::speech::{self, AssetSpeech, SpeechSource};

use crate::read::parse_ns;
use crate::recordings;
use crate::server::{ApiError, AppState, OpResult, Reply};
use crate::thumbnail::AuthorParam;
use crate::write::{handle, written};

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrimEndsParams {
    /// Silence kept before the first word: `0.5s`, `15f`. Default: the
    /// project's Analysis setting (0.5 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_in: Option<String>,
    /// Silence kept after the last word: `1s`. Default: the Analysis setting
    /// (1 s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tail_out: Option<String>,
    /// Only report the two ranges and the speech times found; change nothing.
    #[serde(default)]
    pub dry_run: bool,
    /// Who the edit is recorded as; default the agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

/// A span of the timeline.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpanOut {
    pub start: String,
    pub end: String,
    pub start_ns: i64,
    pub end_ns: i64,
    pub seconds: f64,
}

impl From<Range> for SpanOut {
    fn from(r: Range) -> SpanOut {
        SpanOut {
            start: r.start.to_clock(),
            end: r.end.to_clock(),
            start_ns: r.start.0,
            end_ns: r.end.0,
            seconds: r.len().as_secs_f64(),
        }
    }
}

/// The speech found in one recording, in its own (source) time.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpeechOut {
    pub asset: String,
    pub stream: u32,
    /// `transcript` or `silence`.
    pub source: SpeechSource,
    pub first_ns: i64,
    pub last_ns: i64,
    pub first: String,
    pub last: String,
    /// Speech spans found (words or sound bursts).
    pub spans: usize,
}

/// What `trim_ends` answers with.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrimEndsResult {
    pub dry_run: bool,
    pub applied: bool,
    /// Both ends are already tight; nothing was (or would be) removed.
    pub nothing_to_do: bool,
    /// "Trimmed 42.3 s from the start and 18.0 s from the end", or why not.
    pub summary: String,
    /// First speech on the timeline.
    pub first_speech: SpanOut,
    /// Last speech on the timeline (its end).
    pub last_speech: SpanOut,
    pub head: Option<SpanOut>,
    pub tail: Option<SpanOut>,
    pub lead_in_ns: i64,
    pub tail_out_ns: i64,
    pub speech: Vec<SpeechOut>,
    /// Recordings on the timeline without usable speech, with the reason.
    pub warnings: Vec<String>,
    /// The edit, when applied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit: Option<serde_json::Value>,
}

fn secs(v: f64) -> Ns {
    Ns::from_secs_f64(v)
}

fn point(t: Ns) -> SpanOut {
    SpanOut::from(Range::new(t, t))
}

fn speech_out(s: &AssetSpeech) -> Option<SpeechOut> {
    let (first, last) = (s.first()?, s.last()?);
    Some(SpeechOut {
        asset: s.asset.to_string(),
        stream: s.stream,
        source: s.source,
        first_ns: first.0,
        last_ns: last.0,
        first: first.to_clock(),
        last: last.to_clock(),
        spans: s.spans.len(),
    })
}

fn options(
    p: &Project,
    q: &TrimEndsParams,
    settings: &AnalysisSettings,
) -> Result<TrimEndsOptions, ApiError> {
    let get = |name: &str, v: &Option<String>, default: f64| -> Result<Ns, ApiError> {
        match v {
            Some(v) => {
                let n = parse_ns(p, name, v)?;
                if n < Ns::ZERO {
                    return Err(ApiError::BadRequest(format!(
                        "`{name}` must not be negative"
                    )));
                }
                Ok(n)
            }
            None => Ok(secs(default)),
        }
    };
    Ok(TrimEndsOptions {
        lead_in: get("lead_in", &q.lead_in, settings.trim_lead_in_secs)?,
        tail_out: get("tail_out", &q.tail_out, settings.trim_tail_out_secs)?,
    })
}

fn spans_of(found: &[AssetSpeech]) -> Vec<AssetSpans> {
    found
        .iter()
        .map(|s| AssetSpans {
            asset: s.asset,
            spans: s.spans.clone(),
        })
        .collect()
}

pub(crate) async fn trim_ends_op(st: AppState, q: TrimEndsParams) -> OpResult<TrimEndsResult> {
    let snapshot = st.shared.snapshot();
    if snapshot.clips.iter().all(|c| c.is_title()) {
        return Err(ApiError::BadRequest(
            "the timeline has no recordings to trim".into(),
        ));
    }
    let paths = st.shared.read(|s| s.paths().clone());
    let settings = AnalysisSettings::load(&paths).map_err(|e| ApiError::Internal(e.to_string()))?;
    let opts = options(&snapshot, &q, &settings)?;
    let (queue, db, _rt) = recordings::jobs(&st)?;

    let found = speech::for_timeline(&queue, &db, &paths, &snapshot, &settings).await;
    let warnings: Vec<String> = found.problems.iter().map(|e| e.to_string()).collect();
    if found.assets.is_empty() {
        let why = if warnings.is_empty() {
            "no recording on the timeline has a Mic stream".to_string()
        } else {
            warnings.join("; ")
        };
        return Err(ApiError::BadRequest(format!("no speech found: {why}")));
    }
    let mut spans = spans_of(&found.assets);
    // A learned sound (the ding) keeps its window, like speech.
    add_keeps(
        &mut spans,
        sounds::timeline_keeps(&db, &Sounds::load_default(), &snapshot),
    );

    // Plan and run on the blocking pool (the session fsyncs). The edit is
    // pinned to the revision that was planned against.
    let shared = st.shared.clone();
    let author = q.author.unwrap_or_default();
    let (dry_run, expected) = (q.dry_run, q.expected_revision);
    let done = tokio::task::spawn_blocking(move || {
        let project = shared.snapshot();
        let plan = plan_trim_ends(&project, &spans, opts)
            .map_err(|e| ApiError::Session(vodsmith_core::session::SessionError::Edit(e)))?;
        let mut edit = None;
        let mut revision = project.revision;
        if !dry_run && let Some(cmd) = plan.command.clone() {
            let expected = expected.or(Some(project.revision));
            let out = match Author::from(author) {
                Author::Agent => shared.execute_as_agent(cmd, expected),
                Author::User => shared.execute(cmd, Author::User, None, expected),
            }
            .map_err(ApiError::Session)?;
            let r = written(out);
            revision = r.revision;
            edit = serde_json::to_value(&r.data).ok();
        }
        Ok::<_, ApiError>((plan, edit, revision))
    })
    .await;
    let (plan, edit, revision) =
        done.unwrap_or_else(|e| Err(ApiError::Internal(format!("trim task failed: {e}"))))?;

    Ok(Reply {
        revision,
        data: result(&plan, &found.assets, warnings, opts, q.dry_run, edit),
    })
}

fn result(
    plan: &TrimEndsPlan,
    found: &[AssetSpeech],
    warnings: Vec<String>,
    opts: TrimEndsOptions,
    dry_run: bool,
    edit: Option<serde_json::Value>,
) -> TrimEndsResult {
    TrimEndsResult {
        dry_run,
        applied: edit.is_some(),
        nothing_to_do: plan.command.is_none(),
        summary: plan.summary(dry_run),
        first_speech: point(plan.first_speech),
        last_speech: point(plan.last_speech),
        head: plan.head.map(SpanOut::from),
        tail: plan.tail.map(SpanOut::from),
        lead_in_ns: opts.lead_in.0,
        tail_out_ns: opts.tail_out.0,
        speech: found.iter().filter_map(speech_out).collect(),
        warnings,
        edit,
    }
}

pub(crate) async fn trim_ends(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, trim_ends_op).await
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
    use vodsmith_core::testutil::{A1, V1, clip, project_with_assets, secs};
    use vodsmith_media::cache::{Artifact, ArtifactKind, CacheDb};
    use vodsmith_media::silence::SilenceResult;

    /// V1: c10 = source 0..30 at 0, c11 = source 40..50 at 30; A1: c12 at
    /// 0..30. The Mic is silent 0-5 s and 20-60 s of the source (speech
    /// 5-20 s), seeded into the analysis cache.
    fn rig() -> (tempfile::TempDir, SharedSession, axum::Router) {
        let tmp = tempfile::tempdir().unwrap();
        let settings = vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(30, 1),
            1920,
            1080,
        );
        let session = ProjectSession::create(tmp.path().join("proj"), settings).unwrap();
        let shared = SharedSession::new(session);
        let user = |cmd| shared.execute(cmd, Author::User, None, None).unwrap();
        let asset = project_with_assets().assets[0].clone();
        user(EditCommand::AddAsset {
            asset: asset.clone(),
        });
        let mut second = clip(11, V1, secs(30), secs(10));
        second.source_in = secs(40);
        user(EditCommand::InsertClips {
            clips: vec![
                clip(10, V1, secs(0), secs(30)),
                second,
                clip(12, A1, secs(0), secs(30)),
            ],
        });
        let paths = shared.read(|s| s.paths().clone());
        let db = CacheDb::open(&paths).unwrap();
        let sil = SilenceResult {
            window: Ns(50_000_000),
            ranges: vec![
                Range::new(Ns::ZERO, secs(5)),
                Range::new(secs(20), secs(60)),
            ],
            rms_db: vec![],
        };
        db.put_artifact(&Artifact::ready(
            &asset.cache_key,
            ArtifactKind::Silence,
            &AnalysisSettings::default().mic_params().hash(0),
            None,
            Some(sil.encode()),
        ))
        .unwrap();
        let app = router(shared.clone(), "t0ken".into());
        (tmp, shared, app)
    }

    async fn post(app: &axum::Router, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri("/v1/trim_ends")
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
    async fn dry_run_reports_and_changes_nothing_then_apply_is_one_agent_step() {
        let (_tmp, shared, app) = rig();
        let before = shared.snapshot();
        let depth = shared.read(|s| s.stack().cursor());

        let (s, v) = post(&app, json!({ "dry_run": true })).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let d = &v["data"];
        assert_eq!(d["applied"], false);
        assert_eq!(d["nothing_to_do"], false);
        assert_eq!(d["head"]["end_ns"], 4_500_000_000i64);
        assert_eq!(d["tail"]["start_ns"], 21_000_000_000i64);
        assert_eq!(d["tail"]["end_ns"], 40_000_000_000i64);
        assert_eq!(d["first_speech"]["start_ns"], 5_000_000_000i64);
        assert_eq!(d["last_speech"]["start_ns"], 20_000_000_000i64);
        assert_eq!(d["speech"][0]["source"], "silence");
        assert!(d["summary"].as_str().unwrap().starts_with("Would trim"));
        assert_eq!(shared.snapshot().revision, before.revision);

        let (s, v) = post(&app, json!({})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["applied"], true);
        assert_eq!(
            v["data"]["summary"],
            "Trimmed 4.5 s from the start and 19.0 s from the end"
        );
        let p = shared.snapshot();
        assert_eq!(
            p.timeline_duration(),
            secs(40) - Ns(4_500_000_000) - secs(19)
        );
        // One undo step, recorded as the agent.
        let entries = shared.read(|s| s.stack().entries().to_vec());
        assert_eq!(entries.len(), depth + 1);
        assert_eq!(entries.last().unwrap().author, Author::Agent);
        shared.undo(Author::User, None).unwrap();
        assert!(vodsmith_core::testutil::same_content(
            &shared.snapshot(),
            &before
        ));

        // Done twice: now it is tight, so there is nothing to do.
        post(&app, json!({})).await;
        let (_, v) = post(&app, json!({})).await;
        assert_eq!(v["data"]["nothing_to_do"], true, "{v}");
        assert_eq!(v["data"]["applied"], false);
    }

    #[tokio::test]
    async fn margins_can_be_overridden_and_bad_ones_are_refused() {
        let (_tmp, _shared, app) = rig();
        let (_, v) = post(
            &app,
            json!({ "dry_run": true, "lead_in": "1s", "tail_out": "0s" }),
        )
        .await;
        assert_eq!(v["data"]["head"]["end_ns"], 4_000_000_000i64);
        assert_eq!(v["data"]["tail"]["start_ns"], 20_000_000_000i64);
        let (s, v) = post(&app, json!({ "lead_in": "-1s" })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{v}");
        let (s, _) = post(&app, json!({ "bogus": 1 })).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_stale_expected_revision_changes_nothing() {
        let (_tmp, shared, app) = rig();
        let rev = shared.snapshot().revision;
        let (s, v) = post(&app, json!({ "expected_revision": rev - 1 })).await;
        assert_eq!(s, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["error"]["code"], "revision_mismatch");
        assert_eq!(shared.snapshot().revision, rev);
    }
}
