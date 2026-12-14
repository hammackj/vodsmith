//! Shorts: output layout and the render job.
//!
//! A short renders to `<exports>/<name>/shorts/<stem>.mp4` plus a cover
//! frame `<stem>.jpg`, where `<name>` is the episode's export folder (the
//! same one as the main export, see `vodsmith-app`'s `export::default_output`)
//! and `<stem>` is [`short_stem`].
//!
//! The render itself is the engine's (`vodsmith_engine::render` with a
//! `Reframe`); this crate does not depend on the engine, so the job takes it
//! as a [`ShortRenderer`] closure that the app supplies. The job owns what is
//! media's: the output names, the captions from the cached transcripts
//! (mapped to the edited timeline by `vodsmith_core::captions`), the cover
//! frame, cancellation and progress through the persistent queue. A saved job
//! is rebuilt after a restart from the project file on disk
//! (see `jobspec`), so the short is rendered as last saved.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use vodsmith_core::captions::{Caption, SourceWord, build_captions};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Project, Short, ShortId};
use vodsmith_core::time::Ns;

use crate::cache::{ArtifactKind, CacheDb};
use crate::error::{MediaError, Result};
use crate::framegrab::{JPG_QUALITY, png_to_jpg};
use crate::jobs::{Job, JobCtx, JobError, JobKind, Resource};
use crate::library::write_atomic;
use crate::thumb::candidates::FrameGrabber;
use crate::transcript::Transcript;

/// `<export folder>/shorts`
pub const SHORTS_DIR: &str = "shorts";

/// Everything the renderer needs for one short.
#[derive(Clone, Debug)]
pub struct ShortRenderRequest {
    /// The project as it was when the job was made (or last saved, for a
    /// resumed job).
    pub project: Arc<Project>,
    pub short: Short,
    /// The MP4 to write (the renderer writes it atomically).
    pub out: PathBuf,
    /// Captions on the edited timeline with times relative to the short's
    /// start; `None` when the short has none.
    pub captions: Option<Vec<Caption>>,
    /// Integrated loudness to normalise to, as the main export; `None` = as is.
    pub loudness_lufs: Option<f64>,
}

/// Renders a short: blocks until done, reports through `ctx` and returns
/// [`JobError::Cancelled`] soon after `ctx.is_cancelled()`.
pub type ShortRenderer =
    Arc<dyn Fn(&ShortRenderRequest, &JobCtx) -> std::result::Result<(), JobError> + Send + Sync>;

/// `<export_dir>/shorts`, where `export_dir` is `<exports>/<name>`.
pub fn shorts_dir(export_dir: &Path) -> PathBuf {
    export_dir.join(SHORTS_DIR)
}

/// The file stem of a short's outputs: the name as a lower-case slug, plus
/// the short's id (`-h5`) when another short of the project has the same
/// slug, so two shorts never write the same file (names need not be unique).
/// A name with no letters or digits becomes `short`.
pub fn short_stem(project: &Project, short: &Short) -> String {
    let slug = slug(&short.name);
    let clash = project
        .shorts
        .iter()
        .any(|o| o.id != short.id && self::slug(&o.name) == slug);
    if clash {
        format!("{slug}-{}", short.id)
    } else {
        slug
    }
}

fn slug(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.chars() {
        if c.is_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.extend(c.to_lowercase());
        } else {
            dash = true;
        }
    }
    if out.is_empty() { "short".into() } else { out }
}

/// Where a short's files go.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShortOutputs {
    pub video: PathBuf,
    pub cover: PathBuf,
}

/// The outputs of `short` in `export_dir` (`<exports>/<name>`).
pub fn short_outputs(export_dir: &Path, project: &Project, short: &Short) -> ShortOutputs {
    let stem = short_stem(project, short);
    let dir = shorts_dir(export_dir);
    ShortOutputs {
        video: dir.join(format!("{stem}.mp4")),
        cover: dir.join(format!("{stem}.jpg")),
    }
}

/// The words of `tr` in source time of `asset`. A segment without word
/// timings (a transcript from before whisper's word times were stored) has
/// its text split on whitespace and spread evenly across the segment, so the
/// word captions still move at a plausible pace.
pub fn source_words(asset: vodsmith_core::model::AssetId, tr: &Transcript) -> Vec<SourceWord> {
    let mut out = Vec::new();
    for seg in &tr.segments {
        if !seg.words.is_empty() {
            out.extend(seg.words.iter().map(|w| SourceWord {
                asset,
                start: w.start,
                end: w.end,
                text: w.text.clone(),
            }));
            continue;
        }
        let parts: Vec<&str> = seg.text.split_whitespace().collect();
        let n = parts.len() as i64;
        let len = (seg.end - seg.start).max(0);
        for (i, text) in parts.into_iter().enumerate() {
            let i = i as i64;
            out.push(SourceWord {
                asset,
                start: seg.start + len * i / n,
                end: seg.start + len * (i + 1) / n,
                text: text.to_string(),
            });
        }
    }
    out
}

/// The captions of `short` from the cached transcripts, on the edited
/// timeline, times relative to the short's start. `None` when no recording
/// has a transcript (so there is nothing to burn in and the user should
/// transcribe first); `Some(vec![])` when there are transcripts but nobody
/// speaks in the range.
pub fn short_captions(
    project: &Project,
    db: &CacheDb,
    short: &Short,
) -> Result<Option<Vec<Caption>>> {
    let mut words = Vec::new();
    let mut any = false;
    for a in &project.assets {
        let Some(art) = db.latest_artifact(&a.cache_key, ArtifactKind::Transcript)? else {
            continue;
        };
        let Some(data) = art.data else { continue };
        any = true;
        let tr = Transcript::from_json(&data)?;
        words.extend(source_words(a.id, &tr));
    }
    Ok(any.then(|| build_captions(project, &words, Some(short.range))))
}

/// Seconds into a short of its cover frame: one second in, or the middle of
/// a shorter one.
fn cover_time(short: &Short) -> Ns {
    let len = short.range.end - short.range.start;
    Ns((len.0 / 2).min(1_000_000_000))
}

/// What a saved short render needs besides the project (see `jobspec`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShortSpec {
    pub short: ShortId,
    /// `<exports>/<name>`.
    pub export_dir: PathBuf,
    #[serde(default)]
    pub loudness_lufs: Option<f64>,
}

/// The queue job that renders one short and its cover.
pub struct ShortJob {
    project: Arc<Project>,
    short: Short,
    spec: ShortSpec,
    db: CacheDb,
    renderer: ShortRenderer,
}

impl ShortJob {
    /// `project` is a snapshot. Fails if the short is not in it.
    pub fn new(
        project: Arc<Project>,
        short: ShortId,
        export_dir: PathBuf,
        loudness_lufs: Option<f64>,
        db: CacheDb,
        renderer: ShortRenderer,
    ) -> Result<ShortJob> {
        let s = project
            .short(short)
            .cloned()
            .ok_or_else(|| MediaError::Invalid(format!("no short {short}")))?;
        Ok(ShortJob {
            project,
            short: s,
            spec: ShortSpec {
                short,
                export_dir,
                loudness_lufs,
            },
            db,
            renderer,
        })
    }

    /// Rebuilds a saved job from the project file on disk.
    pub fn from_saved(
        paths: &ProjectPaths,
        spec: ShortSpec,
        db: CacheDb,
        renderer: ShortRenderer,
    ) -> std::result::Result<ShortJob, String> {
        let project = vodsmith_core::io::load(paths).map_err(|e| e.to_string())?;
        ShortJob::new(
            Arc::new(project),
            spec.short,
            spec.export_dir,
            spec.loudness_lufs,
            db,
            renderer,
        )
        .map_err(|e| e.to_string())
    }

    /// The job's queue key.
    pub fn key(short: ShortId) -> String {
        format!("short:{short}")
    }

    fn cover(&self, video: &Path, cover: &Path) -> Result<()> {
        let grabber = FrameGrabber::open(video)?;
        let frame = grabber.grab(cover_time(&self.short))?;
        let (jpg, _, _) = png_to_jpg(&frame.png, JPG_QUALITY)?;
        write_atomic(cover, &jpg)
    }
}

impl Job for ShortJob {
    fn kind(&self) -> JobKind {
        JobKind::Short
    }

    fn asset(&self) -> String {
        ShortJob::key(self.short.id)
    }

    fn resource(&self) -> Resource {
        // NVENC (the render takes the export permit of `vodsmith_core::gpu`).
        Resource::Gpu
    }

    fn params(&self) -> Option<serde_json::Value> {
        serde_json::to_value(&self.spec).ok()
    }

    fn run(&mut self, ctx: &JobCtx) -> std::result::Result<(), JobError> {
        ctx.progress(0.0, "preparing");
        let out = short_outputs(&self.spec.export_dir, &self.project, &self.short);
        let captions = match self.short.captions {
            Some(_) => match short_captions(&self.project, &self.db, &self.short)? {
                Some(c) => Some(c),
                None => {
                    return Err(JobError::Failed(
                        "the short has captions but no recording has a transcript; run transcription first, or turn the captions off".into(),
                    ));
                }
            },
            None => None,
        };
        if ctx.is_cancelled() {
            return Err(JobError::Cancelled);
        }
        let req = ShortRenderRequest {
            project: self.project.clone(),
            short: self.short.clone(),
            out: out.video.clone(),
            captions,
            loudness_lufs: self.spec.loudness_lufs,
        };
        (self.renderer)(&req, ctx)?;
        if ctx.is_cancelled() {
            return Err(JobError::Cancelled);
        }
        ctx.progress(0.97, "cover frame");
        self.cover(&out.video, &out.cover)?;
        ctx.progress(1.0, "done");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{Segment, Word};
    use vodsmith_core::model::Author;
    use vodsmith_core::testutil::{project_with_assets, secs};
    use vodsmith_core::time::Range;

    fn short(id: u64, name: &str) -> Short {
        Short {
            id: ShortId(id),
            name: name.into(),
            range: Range::new(secs(0), secs(10)),
            crop: Vec::new(),
            captions: None,
            hide_titles: false,
            created_by: Author::User,
        }
    }

    #[test]
    fn stems_are_slugs_and_clashes_get_the_id() {
        let mut p = project_with_assets();
        p.shorts = vec![
            short(1, "Boss kill!"),
            short(2, "boss  KILL"),
            short(3, "Loot / drop"),
            short(4, "???"),
        ];
        let stems: Vec<String> = p.shorts.iter().map(|s| short_stem(&p, s)).collect();
        assert_eq!(
            stems,
            ["boss-kill-h1", "boss-kill-h2", "loot-drop", "short"]
        );
        let mut all = stems.clone();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 4, "no two shorts share a file");
        let dir = Path::new("/x/exports/ep");
        let o = short_outputs(dir, &p, &p.shorts[2]);
        assert_eq!(o.video, dir.join("shorts/loot-drop.mp4"));
        assert_eq!(o.cover, dir.join("shorts/loot-drop.jpg"));
    }

    #[test]
    fn the_cover_is_one_second_in_or_the_middle() {
        let mut s = short(1, "a");
        assert_eq!(cover_time(&s), Ns(1_000_000_000));
        s.range = Range::new(secs(2), secs(3));
        assert_eq!(cover_time(&s), Ns(500_000_000));
    }

    use crate::jobs::{JobQueue, JobState};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::runtime::Handle;

    fn ffmpeg_ok() -> bool {
        gst::init().is_ok()
            && std::process::Command::new("ffmpeg")
                .arg("-version")
                .output()
                .is_ok()
    }

    fn project_with_short() -> Arc<Project> {
        let mut p = project_with_assets();
        p.shorts.push(short(5, "Boss kill"));
        Arc::new(p)
    }

    fn job(renderer: ShortRenderer, dir: &Path) -> ShortJob {
        ShortJob::new(
            project_with_short(),
            ShortId(5),
            dir.to_path_buf(),
            Some(-14.0),
            CacheDb::open_in_memory().unwrap(),
            renderer,
        )
        .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_job_renders_to_the_short_path_and_writes_a_cover() {
        if !ffmpeg_ok() {
            eprintln!("skipping: needs ffmpeg");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(None));
        let seen2 = seen.clone();
        let renderer: ShortRenderer = Arc::new(move |req, ctx| {
            *seen2.lock().unwrap() =
                Some((req.out.clone(), req.captions.clone(), req.loudness_lufs));
            ctx.progress(0.5, "encoding");
            std::fs::create_dir_all(req.out.parent().unwrap()).unwrap();
            // A 2 s stand-in for the render.
            let ok = std::process::Command::new("ffmpeg")
                .args([
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=270x480:rate=30:duration=2",
                    "-pix_fmt",
                    "yuv420p",
                ])
                .arg(&req.out)
                .status()
                .unwrap()
                .success();
            assert!(ok);
            Ok(())
        });
        let q = JobQueue::new(Handle::current(), None);
        let id = q.submit(job(renderer, dir.path()));
        let st = q.wait(id).await.unwrap();
        assert_eq!(st.state, JobState::Done, "{st:?}");
        assert_eq!(st.kind, JobKind::Short);
        assert_eq!(st.asset, "short:h5");
        assert!(st.resumable, "short jobs are saved in the queue");
        let (out, captions, lufs) = seen.lock().unwrap().clone().unwrap();
        assert_eq!(out, dir.path().join("shorts/boss-kill.mp4"));
        assert_eq!(captions, None, "no captions asked for");
        assert_eq!(lufs, Some(-14.0));
        let cover = dir.path().join("shorts/boss-kill.jpg");
        let jpg = std::fs::read(&cover).expect("cover");
        assert_eq!(&jpg[..2], &[0xFF, 0xD8], "a JPG");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("shorts"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(leftovers.len(), 2, "{leftovers:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelling_stops_the_job_and_writes_no_cover() {
        let dir = tempfile::tempdir().unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let s2 = started.clone();
        let renderer: ShortRenderer = Arc::new(move |_, ctx| {
            s2.store(true, Ordering::SeqCst);
            while !ctx.is_cancelled() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(JobError::Cancelled)
        });
        let q = JobQueue::new(Handle::current(), None);
        let id = q.submit(job(renderer, dir.path()));
        while !started.load(Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let t = std::time::Instant::now();
        assert!(q.cancel(id));
        let st = q.wait(id).await.unwrap();
        assert_eq!(st.state, JobState::Cancelled);
        assert!(t.elapsed() < std::time::Duration::from_secs(1));
        assert!(!dir.path().join("shorts").exists(), "nothing written");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn captions_without_a_transcript_fail_before_rendering() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = (*project_with_short()).clone();
        p.shorts[0].captions = Some(vodsmith_core::model::CaptionStyle::default());
        let renderer: ShortRenderer = Arc::new(|_, _| panic!("must not render"));
        let j = ShortJob::new(
            Arc::new(p),
            ShortId(5),
            dir.path().to_path_buf(),
            None,
            CacheDb::open_in_memory().unwrap(),
            renderer,
        )
        .unwrap();
        let q = JobQueue::new(Handle::current(), None);
        let id = q.submit(j);
        let st = q.wait(id).await.unwrap();
        match st.state {
            JobState::Failed(m) => assert!(m.contains("transcript"), "{m}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn captions_are_the_transcript_on_the_edited_timeline_relative_to_the_short() {
        use crate::cache::Artifact;
        use vodsmith_core::testutil::{GAME, V1, clip, insert};

        let mut p = project_with_assets();
        // Timeline 0..10 is source 0..10, timeline 10..20 is source 20..30.
        let second = vodsmith_core::model::Clip {
            source_in: secs(20),
            ..clip(11, V1, secs(10), secs(10))
        };
        insert(&mut p, vec![clip(10, V1, secs(0), secs(10)), second]);
        let word = |start: i64, text: &str| Word {
            start: start * 1_000_000,
            end: (start + 400) * 1_000_000,
            text: format!(" {text}"),
            prob: 1.0,
        };
        let tr = Transcript {
            model: "t".into(),
            language: "en".into(),
            segments: vec![Segment {
                start: 1_000_000_000,
                end: 21_400_000_000,
                text: "Hello cut Back".into(),
                words: vec![
                    word(1000, "Hello"),
                    word(12_000, "cut"), // source 10..20 is cut out
                    word(21_000, "Back"),
                ],
            }],
        };
        let asset = p.asset(GAME).unwrap().clone();
        let db = CacheDb::open_in_memory().unwrap();
        let mut s = short(1, "second half");
        s.range = Range::new(secs(10), secs(20));
        // No transcript yet: nothing to burn in.
        assert_eq!(short_captions(&p, &db, &s).unwrap(), None);
        db.put_artifact(&Artifact::ready(
            &asset.cache_key,
            ArtifactKind::Transcript,
            "h",
            None,
            Some(tr.to_json().unwrap()),
        ))
        .unwrap();
        let caps = short_captions(&p, &db, &s).unwrap().unwrap();
        assert_eq!(caps.len(), 1, "{caps:?}");
        assert_eq!(caps[0].text, "Back");
        assert_eq!(caps[0].range.start, secs(1), "relative to the short");
        // A range where nobody speaks has transcripts but no captions.
        s.range = Range::new(secs(0), secs(0) + Ns(500_000_000));
        assert_eq!(short_captions(&p, &db, &s).unwrap(), Some(vec![]));
    }

    #[test]
    fn segments_without_word_times_are_split_evenly() {
        let tr = Transcript {
            model: "m".into(),
            language: "en".into(),
            segments: vec![
                Segment {
                    start: 0,
                    end: 3_000,
                    text: " one two three".into(),
                    words: Vec::new(),
                },
                Segment {
                    start: 5_000,
                    end: 6_000,
                    text: "timed".into(),
                    words: vec![Word {
                        start: 5_100,
                        end: 5_900,
                        text: " timed".into(),
                        prob: 1.0,
                    }],
                },
            ],
        };
        let w = source_words(vodsmith_core::model::AssetId(1), &tr);
        let got: Vec<(i64, i64, &str)> =
            w.iter().map(|w| (w.start, w.end, w.text.trim())).collect();
        assert_eq!(
            got,
            vec![
                (0, 1_000, "one"),
                (1_000, 2_000, "two"),
                (2_000, 3_000, "three"),
                (5_100, 5_900, "timed"),
            ]
        );
    }
}
