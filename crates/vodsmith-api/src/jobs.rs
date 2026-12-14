//! The background job queue: `GET /v1/jobs`, `POST /v1/jobs/cancel`,
//! `POST /v1/jobs/retry`, and the read-only MCP tool `jobs`.
//!
//! With the editor open this is its live queue. Without it (the CLI reading
//! the project directly) it is the saved list in `.vodsmith/jobs.json`; ids
//! are then positions in that file, cancel removes the entry and retry clears
//! its error so the next open runs it.

use axum::body::Bytes;
use axum::extract::State;
use axum::response::Response;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use vodsmith_media::jobs::{JobState, JobStatus, read_saved, write_saved};

use crate::server::{ApiError, AppState, OpResult, Reply, respond_op};
use crate::write::handle;

/// One job, live or saved.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobView {
    pub id: u64,
    /// `audio`, `proxy`, `waveform`, `transcript`, `silence`, `events`,
    /// `activity`, ...
    pub kind: String,
    /// Recording file name (or the cache key when it left the project).
    pub recording: String,
    /// `queued`, `running`, `done`, `cached`, `failed`, `cancelled`, or
    /// `saved` (waiting in `jobs.json` for the editor to open).
    pub state: String,
    /// 0.0 ..= 1.0
    pub progress: f32,
    pub message: String,
    pub error: Option<String>,
    pub attempts: u32,
    pub eta_seconds: Option<f64>,
    /// "Run next" was used.
    pub next: bool,
    /// Kept in `jobs.json`; can be retried and resumed.
    pub resumable: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobsView {
    /// `live` (the editor's queue) or `saved` (read from `jobs.json`).
    pub source: String,
    pub paused: bool,
    pub jobs: Vec<JobView>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobIdParams {
    /// The job's `id` from `GET /v1/jobs`.
    pub id: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobChange {
    pub id: u64,
    /// The id the retried job runs under (live queue only).
    pub new_id: Option<u64>,
}

fn kind_text(k: vodsmith_media::jobs::JobKind) -> String {
    serde_json::to_value(k)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{k:?}"))
}

fn state_text(s: &JobState) -> &'static str {
    match s {
        JobState::Queued => "queued",
        JobState::Running => "running",
        JobState::Done => "done",
        JobState::Skipped => "cached",
        JobState::Failed(_) => "failed",
        JobState::Cancelled => "cancelled",
    }
}

fn view(s: &JobStatus, name: &dyn Fn(&str) -> String) -> JobView {
    JobView {
        id: s.id,
        kind: kind_text(s.kind),
        recording: name(&s.asset),
        state: state_text(&s.state).into(),
        progress: s.progress,
        message: s.message.clone(),
        error: match &s.state {
            JobState::Failed(m) => Some(m.clone()),
            _ => None,
        },
        attempts: s.attempts,
        eta_seconds: s.eta().map(|d| d.as_secs_f64()),
        next: s.boosted,
        resumable: s.resumable,
    }
}

fn name_lookup(st: &AppState) -> impl Fn(&str) -> String {
    let snap = st.shared.snapshot();
    move |key: &str| {
        snap.assets
            .iter()
            .find(|a| a.cache_key == key)
            .and_then(|a| a.path.file_name())
            .map_or_else(
                || key.chars().take(8).collect(),
                |n| n.to_string_lossy().into_owned(),
            )
    }
}

pub(crate) async fn jobs_op(st: AppState) -> OpResult<JobsView> {
    let revision = st.shared.revision();
    let name = name_lookup(&st);
    let data = match &st.jobs {
        Some(q) => JobsView {
            source: "live".into(),
            paused: q.is_paused(),
            jobs: q.statuses().iter().map(|s| view(s, &name)).collect(),
        },
        None => {
            let path = st.shared.read(|s| s.paths().jobs_file());
            let saved = read_saved(&path).map_err(|e| ApiError::Internal(e.to_string()))?;
            JobsView {
                source: "saved".into(),
                paused: false,
                jobs: saved
                    .iter()
                    .enumerate()
                    .map(|(i, r)| JobView {
                        id: i as u64 + 1,
                        kind: kind_text(r.spec.kind),
                        recording: name(&r.spec.asset),
                        state: if r.error.is_some() { "failed" } else { "saved" }.into(),
                        progress: 0.0,
                        message: String::new(),
                        error: r.error.clone(),
                        attempts: r.attempts,
                        eta_seconds: None,
                        next: false,
                        resumable: true,
                    })
                    .collect(),
            }
        }
    };
    Ok(Reply { revision, data })
}

pub(crate) async fn cancel_op(st: AppState, q: JobIdParams) -> OpResult<JobChange> {
    let revision = st.shared.revision();
    match &st.jobs {
        Some(queue) => {
            if !queue.cancel(q.id) && !queue.dismiss(q.id) {
                return Err(ApiError::NotFound(format!(
                    "no unfinished job {} (see `vodsmith jobs`)",
                    q.id
                )));
            }
        }
        None => edit_saved(&st, q.id, |jobs, i| {
            jobs.remove(i);
        })?,
    }
    Ok(Reply {
        revision,
        data: JobChange {
            id: q.id,
            new_id: None,
        },
    })
}

pub(crate) async fn retry_op(st: AppState, q: JobIdParams) -> OpResult<JobChange> {
    let revision = st.shared.revision();
    let new_id = match &st.jobs {
        Some(queue) => Some(queue.retry(q.id).map_err(ApiError::BadRequest)?),
        None => {
            edit_saved(&st, q.id, |jobs, i| {
                jobs[i].error = None;
                jobs[i].attempts = 0;
            })?;
            None
        }
    };
    Ok(Reply {
        revision,
        data: JobChange { id: q.id, new_id },
    })
}

/// Edits entry `id` (1-based) of the saved list.
fn edit_saved(
    st: &AppState,
    id: u64,
    f: impl FnOnce(&mut Vec<vodsmith_media::jobs::JobRecord>, usize),
) -> Result<(), ApiError> {
    let path = st.shared.read(|s| s.paths().jobs_file());
    let mut jobs = read_saved(&path).map_err(|e| ApiError::Internal(e.to_string()))?;
    let i = (id as usize)
        .checked_sub(1)
        .filter(|i| *i < jobs.len())
        .ok_or_else(|| ApiError::NotFound(format!("no saved job {id}")))?;
    f(&mut jobs, i);
    write_saved(&path, &jobs).map_err(|e| ApiError::Internal(e.to_string()))
}

pub(crate) async fn jobs_route(State(st): State<AppState>) -> Response {
    respond_op(&st, jobs_op(st.clone()).await)
}

pub(crate) async fn cancel_route(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, cancel_op).await
}

pub(crate) async fn retry_route(State(st): State<AppState>, body: Bytes) -> Response {
    handle(st, body, retry_op).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::tests::shared;
    use std::sync::Arc;
    use vodsmith_media::jobs::{
        AssetKey, Job, JobCtx, JobError, JobFactory, JobKind, JobQueue, JobSpec, Resource,
    };

    struct Hold;
    impl Job for Hold {
        fn kind(&self) -> JobKind {
            JobKind::Proxy
        }
        fn asset(&self) -> AssetKey {
            "k".into()
        }
        fn resource(&self) -> Resource {
            Resource::Cpu
        }
        fn params(&self) -> Option<serde_json::Value> {
            Some(serde_json::Value::Null)
        }
        fn run(&mut self, ctx: &JobCtx) -> Result<(), JobError> {
            while !ctx.is_cancelled() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(JobError::Failed("stopped".into()))
        }
    }
    struct F;
    impl JobFactory for F {
        fn build(&self, _: &JobSpec) -> Result<Box<dyn Job>, String> {
            Ok(Box::new(Hold))
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn live_queue_is_listed_and_cancelled() {
        let tmp = tempfile::tempdir().unwrap();
        let q = JobQueue::new(tokio::runtime::Handle::current(), None);
        let st = AppState::new(shared(tmp.path()), "t".into(), Some(q.clone()));
        let id = q.submit(Hold);
        let v = jobs_op(st.clone()).await.ok().unwrap().data;
        assert_eq!(v.source, "live");
        assert_eq!(v.jobs[0].kind, "proxy");
        assert!(!v.paused);
        cancel_op(st.clone(), JobIdParams { id })
            .await
            .ok()
            .unwrap();
        q.wait(id).await;
        assert!(
            cancel_op(st.clone(), JobIdParams { id: 99 }).await.is_err(),
            "unknown job"
        );
        // Not saved (no store attached): retrying says so.
        assert!(retry_op(st, JobIdParams { id }).await.is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_job_is_retried_through_the_queue() {
        let tmp = tempfile::tempdir().unwrap();
        let q = JobQueue::new(tokio::runtime::Handle::current(), None);
        q.attach_store(tmp.path().join("jobs.json"), Arc::new(F));
        let st = AppState::new(shared(tmp.path()), "t".into(), Some(q.clone()));
        let id = q.submit(Hold);
        q.cancel(id);
        let state = q.wait(id).await.unwrap().state;
        assert!(matches!(state, vodsmith_media::jobs::JobState::Failed(_)));
        let v = jobs_op(st.clone()).await.ok().unwrap().data;
        assert_eq!(v.jobs[0].state, "failed");
        assert_eq!(v.jobs[0].error.as_deref(), Some("stopped"));
        let r = retry_op(st.clone(), JobIdParams { id })
            .await
            .ok()
            .unwrap()
            .data;
        assert!(r.new_id.is_some());
        let v = jobs_op(st).await.ok().unwrap().data;
        assert_eq!(v.jobs.len(), 1);
        assert_eq!(v.jobs[0].state, "running");
        q.shutdown();
    }

    #[tokio::test]
    async fn without_a_queue_the_saved_file_is_listed_and_edited() {
        let tmp = tempfile::tempdir().unwrap();
        let sh = shared(tmp.path());
        let st = AppState::new(sh.clone(), "t".into(), None);
        let path = sh.read(|s| s.paths().jobs_file());
        let rec = |kind, error: Option<&str>| vodsmith_media::jobs::JobRecord {
            spec: JobSpec {
                kind,
                asset: "zz".into(),
                params: serde_json::Value::Null,
            },
            requested_at: 1,
            attempts: 2,
            force: false,
            error: error.map(Into::into),
        };
        write_saved(
            &path,
            &[
                rec(JobKind::Proxy, None),
                rec(JobKind::Waveform, Some("bad")),
            ],
        )
        .unwrap();
        let v = jobs_op(st.clone()).await.ok().unwrap().data;
        assert_eq!(v.source, "saved");
        assert_eq!(v.jobs[0].state, "saved");
        assert_eq!(v.jobs[1].state, "failed");
        retry_op(st.clone(), JobIdParams { id: 2 })
            .await
            .ok()
            .unwrap();
        assert_eq!(read_saved(&path).unwrap()[1].error, None);
        cancel_op(st.clone(), JobIdParams { id: 1 })
            .await
            .ok()
            .unwrap();
        assert_eq!(read_saved(&path).unwrap().len(), 1);
        assert!(cancel_op(st, JobIdParams { id: 5 }).await.is_err());
    }
}
