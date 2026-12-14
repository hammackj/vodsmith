//! Rebuilds saved jobs from the project.
//!
//! `jobs.json` keeps `(kind, asset key, params)` per job (see
//! [`crate::jobs::JobSpec`]); everything else (source path, stream roles,
//! proxy paths) comes from the project as it is when the job is rebuilt, so a
//! relinked recording or a moved project folder still resumes.

use std::sync::Arc;

use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::Asset;

use crate::activity::{ActivityJob, ActivityParams};
use crate::cache::CacheDb;
use crate::jobs::{Job, JobFactory, JobKind, JobSpec};
use crate::logevents::{EventsJob, EventsSpec};
use crate::proxy::{AudioProxyJob, ProxyJob};
use crate::shorts::{ShortJob, ShortRenderer, ShortSpec};
use crate::silence::{SilenceJob, SilenceSpec};
use crate::sounds::{Sounds, SoundsJob, SoundsSpec};
use crate::waveform::WaveformJob;

/// Finds a recording of the open project by cache key.
pub type AssetLookup = Arc<dyn Fn(&str) -> Option<Asset> + Send + Sync>;

pub struct ProjectJobFactory {
    paths: ProjectPaths,
    db: CacheDb,
    lookup: AssetLookup,
    /// Renders shorts; without it a saved short job cannot resume.
    shorts: Option<ShortRenderer>,
}

impl ProjectJobFactory {
    pub fn new(paths: ProjectPaths, db: CacheDb, lookup: AssetLookup) -> Arc<ProjectJobFactory> {
        Arc::new(ProjectJobFactory {
            paths,
            db,
            lookup,
            shorts: None,
        })
    }

    /// [`ProjectJobFactory::new`] that can also resume short renders.
    pub fn with_shorts(
        paths: ProjectPaths,
        db: CacheDb,
        lookup: AssetLookup,
        shorts: ShortRenderer,
    ) -> Arc<ProjectJobFactory> {
        Arc::new(ProjectJobFactory {
            paths,
            db,
            lookup,
            shorts: Some(shorts),
        })
    }
}

fn bad(kind: JobKind, e: impl std::fmt::Display) -> String {
    format!("saved {kind:?} job is unreadable: {e}")
}

impl JobFactory for ProjectJobFactory {
    fn build(&self, spec: &JobSpec) -> Result<Box<dyn Job>, String> {
        if spec.kind == JobKind::Short {
            // Keyed by short, not by recording: rebuilt from the saved project.
            let renderer = self
                .shorts
                .clone()
                .ok_or_else(|| "short renders cannot be resumed here".to_string())?;
            let short: ShortSpec =
                serde_json::from_value(spec.params.clone()).map_err(|e| bad(spec.kind, e))?;
            return Ok(Box::new(ShortJob::from_saved(
                &self.paths,
                short,
                self.db.clone(),
                renderer,
            )?));
        }
        let asset = (self.lookup)(&spec.asset)
            .ok_or_else(|| "the recording is no longer in the project".to_string())?;
        let key = asset.cache_key.clone();
        let size = asset.video.as_ref().map(|v| (v.width, v.height));
        let params = spec.params.clone();
        let kind = spec.kind;
        Ok(match kind {
            JobKind::Audio => Box::new(AudioProxyJob {
                src: asset.path.clone(),
                key,
                paths: self.paths.clone(),
                db: self.db.clone(),
                source_size: size,
            }),
            JobKind::Proxy => Box::new(ProxyJob {
                src: asset.path.clone(),
                key,
                paths: self.paths.clone(),
                db: self.db.clone(),
                source_size: size,
                // Older saved jobs have no params: the default.
                codec: params
                    .get("codec")
                    .and_then(|c| c.as_str())
                    .and_then(|c| c.parse().ok())
                    .unwrap_or_default(),
                rebuild: params
                    .get("rebuild")
                    .and_then(|r| r.as_bool())
                    .unwrap_or(false),
            }),
            JobKind::Waveform => {
                let stream = params
                    .get("stream")
                    .and_then(|s| s.as_u64())
                    .ok_or_else(|| bad(kind, "no stream"))? as u32;
                Box::new(WaveformJob::new(&self.paths, self.db.clone(), &key, stream))
            }
            JobKind::Sounds => {
                let s: SoundsSpec = serde_json::from_value(params).map_err(|e| bad(kind, e))?;
                let clips = Sounds::load_default().clips_for(s.role);
                if clips.is_empty() {
                    return Err("no sounds to listen for".into());
                }
                Box::new(SoundsJob::new(
                    &self.paths,
                    self.db.clone(),
                    &key,
                    s.stream,
                    s.role,
                    clips,
                ))
            }
            JobKind::Silence => {
                let s: SilenceSpec = serde_json::from_value(params).map_err(|e| bad(kind, e))?;
                Box::new(SilenceJob::new(
                    &self.paths,
                    self.db.clone(),
                    &key,
                    s.stream,
                    s.params,
                ))
            }
            JobKind::Activity => {
                let p: ActivityParams = serde_json::from_value(params).map_err(|e| bad(kind, e))?;
                Box::new(ActivityJob::new(&self.paths, self.db.clone(), &key, p))
            }
            JobKind::Events => {
                let s: EventsSpec = serde_json::from_value(params).map_err(|e| bad(kind, e))?;
                Box::new(EventsJob::new(
                    self.db.clone(),
                    &key,
                    s.log,
                    &s.parser_id,
                    s.anchor,
                    s.duration,
                ))
            }
            #[cfg(feature = "whisper")]
            JobKind::Transcript => {
                use crate::transcribe::{TranscribeJob, TranscribeOptions};
                let model = params
                    .get("model")
                    .and_then(|m| m.as_str())
                    .ok_or_else(|| bad(kind, "no model"))?;
                let language = params
                    .get("language")
                    .and_then(|m| m.as_str())
                    .unwrap_or("en");
                let wav = crate::transcribing::mic_wav(&self.paths, &asset)
                    .ok_or_else(|| "the recording has no Mic audio stream".to_string())?;
                let opts = TranscribeOptions {
                    model: model.to_string(),
                    language: language.to_string(),
                    ..Default::default()
                };
                Box::new(TranscribeJob::new(key, wav, opts, self.db.clone()))
            }
            #[cfg(feature = "whisper")]
            JobKind::VoiceOver => {
                use crate::transcribe::{TranscribeJob, TranscribeOptions};
                let model = params
                    .get("model")
                    .and_then(|m| m.as_str())
                    .ok_or_else(|| bad(kind, "no model"))?;
                let wav = crate::voiceover::game_wav(&self.paths, &asset)
                    .ok_or_else(|| "the recording has no Game audio stream".to_string())?;
                let opts = TranscribeOptions {
                    model: model.to_string(),
                    language: "en".to_string(),
                    ..Default::default()
                };
                Box::new(TranscribeJob::voice_over(key, wav, opts, self.db.clone()))
            }
            other => return Err(format!("{other:?} jobs cannot be resumed")),
        })
    }
}

/// Saves the queue's resumable jobs in the project's `.vodsmith/jobs.json`.
/// Call [`JobQueue::resume`] afterwards to run what an earlier run
/// left behind.
pub fn attach_project_store(
    queue: &crate::jobs::JobQueue,
    paths: &ProjectPaths,
    db: &CacheDb,
    lookup: AssetLookup,
) {
    queue.attach_store(
        paths.jobs_file(),
        ProjectJobFactory::new(paths.clone(), db.clone(), lookup),
    );
}

/// [`attach_project_store`] for an app that renders shorts: saved short jobs
/// resume through `shorts`.
pub fn attach_project_store_with_shorts(
    queue: &crate::jobs::JobQueue,
    paths: &ProjectPaths,
    db: &CacheDb,
    lookup: AssetLookup,
    shorts: ShortRenderer,
) {
    queue.attach_store(
        paths.jobs_file(),
        ProjectJobFactory::with_shorts(paths.clone(), db.clone(), lookup, shorts),
    );
}
