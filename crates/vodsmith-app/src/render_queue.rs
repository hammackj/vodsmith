//! The render queue's entries and store.
//!
//! The queue is the user's, not a project's: `<config>/render-queue/` holds
//! `queue.json` (the entries, in order, written atomically) and one
//! `<id>.project.json` per entry, the project as it was when queued. That
//! snapshot is what renders; edits made afterwards are not in it until the
//! entry is updated. Whoever renders the queue (the editor or `vodsmith queue
//! run`) holds `.vodsmith/lock` in the same folder, the project lock's code
//! (`vodsmith_core::lock`), so the two never render it at once.
//!
//! Every change reloads the file first, so the editor and the CLI can both
//! add entries.
//!
//! Rendering an entry is one [`Step`], the same in the editor (on its
//! workers) and in `vodsmith queue run`: claim it, load its snapshot, check
//! its audio is prepared, start the render (and its thumbnails beside it),
//! then record how it ended and whether it uploads.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::lock::{self, LockGuard};
use vodsmith_core::model::Project;
use vodsmith_core::time::Range;
use vodsmith_core::time::unix_secs as now;
use vodsmith_engine::{EncoderPolicy, EngineError, Loudness, RenderResult};
use vodsmith_media::library::write_atomic;

use crate::export::{ExportRequest, Preset};
use crate::export_steps::{self, Begun};

const QUEUE_FILE: &str = "queue.json";

/// How long a change waits for another process's change to the queue
/// before giving up.
const LOCK_WAIT: Duration = Duration::from_secs(30);

/// `<config>/render-queue`.
pub fn default_dir() -> Option<PathBuf> {
    vodsmith_media::library::config_dir().map(|d| d.join("render-queue"))
}

/// An export request as stored: everything the Export dialog sets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueuedRequest {
    pub preset: Preset,
    pub out: PathBuf,
    #[serde(default)]
    pub range: Option<Range>,
    /// Loudness target, when normalising.
    #[serde(default)]
    pub lufs: Option<f64>,
    /// Whether `lufs` was chosen (the Export dialog, the CLI). Settings
    /// saved before normalising was the default have `false` and no
    /// target: they render at [`DEFAULT_LUFS`] (-14, YouTube's
    /// playback loudness).
    #[serde(default)]
    pub lufs_chosen: bool,
    #[serde(default)]
    pub captions: bool,
    /// Also write the 12 thumbnail candidates.
    #[serde(default)]
    pub thumbnails: bool,
    /// `auto`, `nvenc` or `software`.
    #[serde(default = "auto")]
    pub encoder: String,
}

fn auto() -> String {
    "auto".into()
}

/// The loudness every export is normalised to unless turned off.
pub const DEFAULT_LUFS: f64 = -14.0;

impl QueuedRequest {
    pub fn from_request(req: &ExportRequest, thumbnails: bool) -> QueuedRequest {
        QueuedRequest {
            preset: req.preset.clone(),
            out: req.out.clone(),
            range: req.range,
            lufs: req.loudness.map(|l| l.target_lufs),
            lufs_chosen: true,
            captions: req.captions,
            thumbnails,
            encoder: match req.policy {
                EncoderPolicy::Auto => "auto",
                EncoderPolicy::NvencOnly => "nvenc",
                EncoderPolicy::SoftwareOnly => "software",
            }
            .into(),
        }
    }

    /// The loudness target it renders at: the chosen one, else (saved
    /// before it could be chosen) [`DEFAULT_LUFS`].
    pub fn target_lufs(&self) -> Option<f64> {
        match (self.lufs, self.lufs_chosen) {
            (Some(l), _) => Some(l),
            (None, true) => None,
            (None, false) => Some(DEFAULT_LUFS),
        }
    }

    pub fn to_request(&self) -> ExportRequest {
        ExportRequest {
            preset: self.preset.clone(),
            out: self.out.clone(),
            range: self.range,
            loudness: self
                .target_lufs()
                .map(|target_lufs| Loudness { target_lufs }),
            policy: match self.encoder.as_str() {
                "nvenc" => EncoderPolicy::NvencOnly,
                "software" => EncoderPolicy::SoftwareOnly,
                _ => EncoderPolicy::Auto,
            },
            captions: self.captions,
        }
    }
}

/// Where an entry is.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum State {
    #[default]
    Waiting,
    Rendering,
    Done {
        /// Wall seconds the render took.
        seconds: f64,
    },
    Failed {
        reason: String,
    },
    Cancelled,
}

/// One queued video.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    pub project_dir: PathBuf,
    /// "Testchar's Journey #7", else the project folder's name.
    pub label: String,
    #[serde(default)]
    pub series: Option<String>,
    #[serde(default)]
    pub episode: Option<u32>,
    pub request: QueuedRequest,
    /// The project's revision in the snapshot.
    pub revision: u64,
    /// Unix seconds.
    pub added: u64,
    /// Upload it to YouTube once it rendered well: private, with its
    /// thumbnail and metadata, no publish time
    /// (`vodsmith_api::youtube::upload::upload_unscheduled`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub upload: bool,
    #[serde(flatten)]
    pub state: State,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct QueueFile {
    #[serde(default)]
    entries: Vec<Entry>,
}

/// The queue in its folder.
#[derive(Clone, Debug)]
pub struct Queue {
    dir: PathBuf,
    pub entries: Vec<Entry>,
    /// The snapshot files of the change under way: replacements
    /// written beside their old file (moved in once the queue is saved),
    /// new files (removed if it fails) and files to remove once it is saved.
    staged: Staged,
}

#[derive(Clone, Debug, Default)]
struct Staged {
    renames: Vec<(PathBuf, PathBuf)>,
    created: Vec<PathBuf>,
    garbage: Vec<PathBuf>,
}

#[cfg(test)]
thread_local! {
    /// Makes this thread's next queue save fail (tests of a failed commit).
    static FAIL_NEXT_SAVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The label of a project: its series' name and episode, else its folder.
pub fn label_of(project: &Project, project_dir: &Path, series_name: Option<&str>) -> String {
    match (series_name, project.metadata.episode) {
        (Some(s), Some(n)) => format!("{s} #{n}"),
        (Some(s), None) => s.to_string(),
        _ => project_dir.file_name().map_or_else(
            || project_dir.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
    }
}

impl Queue {
    /// Reads the queue in `dir` (empty when there is none yet).
    pub fn load(dir: &Path) -> Result<Queue> {
        let path = dir.join(QUEUE_FILE);
        let file: QueueFile = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b)
                .with_context(|| format!("cannot read the render queue {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => QueueFile::default(),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        Ok(Queue {
            dir: dir.to_path_buf(),
            entries: file.entries,
            staged: Staged::default(),
        })
    }

    /// The queue in `dir` without reading it: for its runner lock.
    pub fn at(dir: &Path) -> Queue {
        Queue {
            dir: dir.to_path_buf(),
            entries: Vec::new(),
            staged: Staged::default(),
        }
    }

    /// The queue in the config directory.
    pub fn load_default() -> Result<Queue> {
        let dir = default_dir().ok_or_else(|| anyhow!("cannot find the config directory"))?;
        Queue::load(&dir)
    }

    fn save(&self) -> Result<()> {
        #[cfg(test)]
        if FAIL_NEXT_SAVE.with(|f| f.replace(false)) {
            return Err(anyhow!("the queue could not be saved (test)"));
        }
        let file = QueueFile {
            entries: self.entries.clone(),
        };
        write_atomic(
            &self.dir.join(QUEUE_FILE),
            &serde_json::to_vec_pretty(&file)?,
        )?;
        Ok(())
    }

    /// Holds the queue's mutation lock (a kernel lock on `queue.lock`,
    /// separate from the runner's) until the file is dropped: the editor
    /// and the CLI change the queue one at a time. Never blocks for good:
    /// it retries for [`LOCK_WAIT`], then says the queue is busy.
    fn mutation_lock(&self) -> Result<std::fs::File> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("cannot create {}", self.dir.display()))?;
        let path = self.dir.join("queue.lock");
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))?;
        let started = Instant::now();
        loop {
            match f.try_lock() {
                Ok(()) => return Ok(f),
                Err(std::fs::TryLockError::WouldBlock) if started.elapsed() < LOCK_WAIT => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(anyhow!(
                        "the render queue is busy (another VODsmith is changing it); try again"
                    ));
                }
                Err(std::fs::TryLockError::Error(e)) => {
                    return Err(e).with_context(|| format!("cannot lock {}", path.display()));
                }
            }
        }
    }

    /// Under the mutation lock: rereads the file, applies `change` and
    /// saves. Snapshot files change only once the queue is saved, so a
    /// failure leaves the previous queue and its snapshots as they were.
    fn change<T>(&mut self, change: impl FnOnce(&mut Queue) -> Result<T>) -> Result<T> {
        let _lock = self.mutation_lock()?;
        *self = Queue::load(&self.dir)?;
        let out = change(self).and_then(|out| self.save().map(|()| out));
        let staged = std::mem::take(&mut self.staged);
        match out {
            Ok(out) => {
                for (from, to) in staged.renames {
                    if let Err(e) = std::fs::rename(&from, &to) {
                        tracing::warn!("cannot move {} into place: {e}", from.display());
                    }
                }
                for g in staged.garbage {
                    remove_file_quietly(&g);
                }
                Ok(out)
            }
            Err(e) => {
                for (from, _) in staged.renames {
                    remove_file_quietly(&from);
                }
                for c in staged.created {
                    remove_file_quietly(&c);
                }
                // What is on disk is the truth again.
                if let Ok(q) = Queue::load(&self.dir) {
                    *self = q;
                }
                Err(e)
            }
        }
    }

    /// Writes the snapshot of `id` as part of the change under way.
    fn stage_snapshot(&mut self, id: &str, project: &Project) -> Result<()> {
        let path = self.snapshot_path(id);
        let bytes = serde_json::to_vec(project)?;
        if path.exists() {
            let mut next = path.clone().into_os_string();
            next.push(".next");
            let next = PathBuf::from(next);
            write_atomic(&next, &bytes)?;
            self.staged.renames.push((next, path));
        } else {
            write_atomic(&path, &bytes)?;
            self.staged.created.push(path);
        }
        Ok(())
    }

    fn snapshot_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.project.json"))
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// The project an entry renders.
    pub fn snapshot(&self, id: &str) -> Result<Project> {
        let path = self.snapshot_path(id);
        let bytes =
            std::fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let p: Project = serde_json::from_slice(&bytes)
            .with_context(|| format!("cannot read {}", path.display()))?;
        // The same checks as a project file: a damaged snapshot
        // fails here, not in the renderer.
        vodsmith_core::query::check_loaded(&p)
            .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        Ok(p)
    }

    /// Queues `project` (in `project_dir`) with `request`. A waiting or
    /// finished entry of the same project is replaced (one that is rendering
    /// stays, and this one is added after it). Returns the new entry's id.
    pub fn add(
        &mut self,
        project: &Project,
        project_dir: &Path,
        label: String,
        request: QueuedRequest,
    ) -> Result<String> {
        let dir = std::path::absolute(project_dir)?;
        self.change(|q| {
            let id = q.next_id();
            q.stage_snapshot(&id, project)?;
            let entry = Entry {
                id: id.clone(),
                project_dir: dir.clone(),
                label,
                series: project.metadata.series.clone(),
                episode: project.metadata.episode,
                request,
                revision: project.revision,
                added: now(),
                upload: false,
                state: State::Waiting,
            };
            let old = q
                .entries
                .iter()
                .position(|e| e.project_dir == dir && e.state != State::Rendering);
            match old {
                Some(i) => {
                    // Queued again: it still uploads when it did.
                    let entry = Entry {
                        upload: q.entries[i].upload,
                        ..entry
                    };
                    let gone = std::mem::replace(&mut q.entries[i], entry);
                    q.remove_snapshot(&gone.id);
                }
                None => q.entries.push(entry),
            }
            Ok(id)
        })
    }

    fn next_id(&self) -> String {
        let n = self
            .entries
            .iter()
            .filter_map(|e| e.id.strip_prefix('q')?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        // Ids are not reused while a snapshot file of an old one is around.
        let mut n = n + 1;
        while self.snapshot_path(&format!("q{n}")).exists() {
            n += 1;
        }
        format!("q{n}")
    }

    /// Removes the snapshot of `id` once the change under way is saved.
    fn remove_snapshot(&mut self, id: &str) {
        let path = self.snapshot_path(id);
        self.staged.garbage.push(path);
    }

    /// Takes an entry out of the queue (not one that is rendering).
    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.change(|q| {
            let i = q.index(id)?;
            if q.entries[i].state == State::Rendering {
                return Err(anyhow!(
                    "{} is rendering; cancel it first",
                    q.entries[i].label
                ));
            }
            let e = q.entries.remove(i);
            q.remove_snapshot(&e.id);
            Ok(())
        })
    }

    fn index(&self, id: &str) -> Result<usize> {
        self.entries
            .iter()
            .position(|e| e.id == id)
            .ok_or_else(|| anyhow!("there is no queued render {id:?}"))
    }

    /// Moves an entry up (`-1`) or down (`1`) in the order.
    pub fn shift(&mut self, id: &str, by: isize) -> Result<()> {
        self.change(|q| {
            let i = q.index(id)?;
            let j = (i as isize + by).clamp(0, q.entries.len() as isize - 1) as usize;
            let e = q.entries.remove(i);
            q.entries.insert(j, e);
            Ok(())
        })
    }

    /// An entry's render ended in `state`: a finished one leaves the queue
    /// when the queue clears itself, anything else stays with
    /// its state. Returns whether it was removed.
    pub fn finish(&mut self, id: &str, state: State, auto_clear: bool) -> Result<bool> {
        let done = matches!(state, State::Done { .. });
        // Out of `rendering` first: a rendering entry cannot be removed.
        self.set_state(id, state)?;
        if auto_clear && done {
            self.remove(id)?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Moves an entry to position `to` (0 is the top; past the end is the
    /// end).
    pub fn move_to(&mut self, id: &str, to: usize) -> Result<()> {
        self.change(|q| {
            let i = q.index(id)?;
            let e = q.entries.remove(i);
            let to = to.min(q.entries.len());
            q.entries.insert(to, e);
            Ok(())
        })
    }

    /// Moves an entry to render next: before every other waiting entry
    /// (after the one rendering and the finished ones above it).
    pub fn render_next(&mut self, id: &str) -> Result<()> {
        self.change(|q| {
            let i = q.index(id)?;
            let e = q.entries.remove(i);
            let to = q
                .entries
                .iter()
                .position(|x| x.state == State::Waiting)
                .unwrap_or(q.entries.len());
            q.entries.insert(to, e);
            Ok(())
        })
    }

    /// Takes the project as it is now for a waiting or finished entry: the
    /// snapshot, its revision, and back to waiting.
    pub fn update_snapshot(&mut self, id: &str, project: &Project) -> Result<()> {
        self.change(|q| {
            let i = q.index(id)?;
            if q.entries[i].state == State::Rendering {
                return Err(anyhow!("{} is rendering", q.entries[i].label));
            }
            q.stage_snapshot(id, project)?;
            let e = &mut q.entries[i];
            e.revision = project.revision;
            e.state = State::Waiting;
            Ok(())
        })
    }

    /// Turns "Upload when done" on or off; also while it renders.
    pub fn set_upload(&mut self, id: &str, on: bool) -> Result<()> {
        self.change(|q| {
            let i = q.index(id)?;
            q.entries[i].upload = on;
            Ok(())
        })
    }

    /// Turns "Upload when done" on or off for every entry still to render
    /// (waiting or rendering); how many changed.
    pub fn set_upload_all(&mut self, on: bool) -> Result<usize> {
        self.change(|q| {
            let mut n = 0;
            for e in q.entries.iter_mut() {
                if matches!(e.state, State::Waiting | State::Rendering) && e.upload != on {
                    e.upload = on;
                    n += 1;
                }
            }
            Ok(n)
        })
    }

    /// Whether entry `id` uploads when done, as saved now (the editor and
    /// the CLI can change it while it renders).
    pub fn wants_upload(&mut self, id: &str) -> bool {
        if let Ok(q) = Queue::load(&self.dir) {
            *self = q;
        }
        self.get(id).is_some_and(|e| e.upload)
    }

    pub fn set_state(&mut self, id: &str, state: State) -> Result<()> {
        self.change(|q| {
            let i = q.index(id)?;
            q.entries[i].state = state;
            Ok(())
        })
    }

    /// Changes how entry `id` renders (its output, preset, loudness,
    /// captions, thumbnails) before it does; not while it renders.
    pub fn set_request(&mut self, id: &str, request: QueuedRequest) -> Result<()> {
        self.change(|q| {
            let i = q.index(id)?;
            if q.entries[i].state == State::Rendering {
                anyhow::bail!("it is rendering; cancel it first");
            }
            q.entries[i].request = request;
            Ok(())
        })
    }

    /// Removes the done entries (failed and cancelled stay, to retry).
    pub fn clear_finished(&mut self) -> Result<usize> {
        self.change(|q| {
            let (done, keep): (Vec<Entry>, Vec<Entry>) = std::mem::take(&mut q.entries)
                .into_iter()
                .partition(|e| matches!(e.state, State::Done { .. }));
            q.entries = keep;
            for e in &done {
                q.remove_snapshot(&e.id);
            }
            Ok(done.len())
        })
    }

    /// Takes waiting entry `id` to render: it becomes `rendering`. `None`
    /// when it is gone or no longer waiting (changed elsewhere meanwhile).
    pub fn claim(&mut self, id: &str) -> Result<Option<Entry>> {
        self.change(|q| {
            let Some(e) = q.entries.iter_mut().find(|e| e.id == id) else {
                return Ok(None);
            };
            if e.state != State::Waiting {
                return Ok(None);
            }
            e.state = State::Rendering;
            Ok(Some(e.clone()))
        })
    }

    /// The first waiting entry.
    pub fn next_waiting(&self) -> Option<&Entry> {
        self.entries.iter().find(|e| e.state == State::Waiting)
    }

    /// Entries left `rendering` by a runner that went away (a crash, a
    /// quit) go back to waiting; they start over.
    pub fn reset_interrupted(&mut self) -> Result<usize> {
        self.change(|q| {
            let mut n = 0;
            for e in &mut q.entries {
                if e.state == State::Rendering {
                    e.state = State::Waiting;
                    n += 1;
                }
            }
            Ok(n)
        })
    }

    /// Becomes the queue's runner, or says who is.
    pub fn take_runner_lock(&self) -> Result<LockGuard> {
        lock::acquire(&ProjectPaths::new(&self.dir), None).map_err(|e| match e {
            lock::LockError::Held { pid, kind, .. } => anyhow!(
                "the render queue is being rendered by {} (pid {pid})",
                match kind {
                    lock::LockKind::Cli => "`vodsmith queue run`",
                    _ => "the editor",
                }
            ),
            e => e.into(),
        })
    }
}

fn remove_file_quietly(path: &Path) {
    if let Err(e) = std::fs::remove_file(path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("cannot remove {}: {e}", path.display());
    }
}

/// The revision of the project in `project_dir` as saved, without reading
/// the rest of it into a project (a long one with transcripts is large).
pub fn saved_revision(project_dir: &Path) -> Option<u64> {
    #[derive(Deserialize)]
    struct RevisionOnly {
        #[serde(default)]
        revision: u64,
    }
    let bytes = std::fs::read(ProjectPaths::new(project_dir).project_file()).ok()?;
    serde_json::from_slice::<RevisionOnly>(&bytes)
        .ok()
        .map(|r| r.revision)
}

/// Whether projects changed since their entries were queued, for a
/// window that asks every couple of seconds: a project file is read again
/// only when its size or time changed.
#[derive(Default)]
pub struct RevisionCache {
    seen: HashMap<PathBuf, (SystemTime, u64, Option<u64>)>,
}

impl RevisionCache {
    /// The project's revision on disk when it differs from the snapshot's
    /// (`None` when it cannot be read).
    pub fn changed_since(&mut self, entry: &Entry) -> Option<u64> {
        let file = ProjectPaths::new(&entry.project_dir).project_file();
        let meta = std::fs::metadata(&file).ok()?;
        let stamp = (meta.modified().ok()?, meta.len());
        let r = match self.seen.get(&file) {
            Some((t, len, r)) if (*t, *len) == stamp => *r,
            _ => {
                let r = saved_revision(&entry.project_dir);
                self.seen.insert(file, (stamp.0, stamp.1, r));
                r
            }
        }?;
        (r != entry.revision).then_some(r)
    }
}

/// One entry rendering: its snapshot and where its project is.
pub struct Step {
    pub entry: Entry,
    pub project: Arc<Project>,
    pub paths: ProjectPaths,
}

/// How a [`Step`] ended, as recorded in the queue.
#[derive(Clone, Debug, PartialEq)]
pub struct Ended {
    pub state: State,
    /// It rendered well and "Upload when done" is on (as saved now: it may
    /// have been ticked while it rendered).
    pub upload: bool,
    /// It left the queue (cleared automatically).
    pub removed: bool,
}

impl Step {
    /// Renders claimed entry `entry` ([`Queue::claim`]): its snapshot, the
    /// check that its audio is prepared, the render's start. When it cannot
    /// start, the entry is marked failed and the error says why.
    pub fn begin(q: &mut Queue, entry: Entry) -> std::result::Result<(Step, Begun), String> {
        let started = Step::prepare(q, entry).and_then(|step| {
            let begun = export_steps::begin(
                step.project.clone(),
                &step.paths,
                &step.entry.request.to_request(),
            )
            .map_err(|e| (step.entry.id.clone(), format!("{e:#}")))?;
            Ok((step, begun))
        });
        started.map_err(|(id, reason)| {
            if let Err(e) = q.set_state(
                &id,
                State::Failed {
                    reason: reason.clone(),
                },
            ) {
                tracing::warn!("render queue: {e:#}");
            }
            reason
        })
    }

    fn prepare(q: &Queue, entry: Entry) -> std::result::Result<Step, (String, String)> {
        let id = entry.id.clone();
        let project = Arc::new(
            q.snapshot(&id)
                .map_err(|e| (id.clone(), format!("{e:#}")))?,
        );
        let paths = ProjectPaths::new(&entry.project_dir);
        // Its audio plays only from the editing copies (decision 0003).
        let silent: Vec<String> = vodsmith_media::ingest::missing_media(&project, &paths)
            .into_iter()
            .filter(|m| m.audio)
            .map(|m| {
                m.path.file_name().map_or_else(
                    || m.path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                )
            })
            .collect();
        if !silent.is_empty() {
            return Err((
                id,
                format!(
                    "the audio of {} is not prepared yet (open the project and let its jobs \
                     finish, or run `vodsmith proxies -p {}`)",
                    silent.join(", "),
                    entry.project_dir.display()
                ),
            ));
        }
        Ok(Step {
            entry,
            project,
            paths,
        })
    }

    /// Its 12 thumbnail candidates, made beside the render when asked for.
    pub fn thumbnails(&self) -> Option<JoinHandle<std::result::Result<usize, String>>> {
        if !self.entry.request.thumbnails {
            return None;
        }
        let (project, paths) = (self.project.clone(), self.paths.clone());
        let out = crate::export::thumbnails_dir(&self.entry.request.out);
        Some(std::thread::spawn(move || {
            crate::export::generate_thumbnails(&project, &paths, &out, 12)
                .map(|v| v.len())
                .map_err(|e| format!("{e:#}"))
        }))
    }
}

impl State {
    /// How a render's result is kept in the queue.
    pub fn of(result: &std::result::Result<RenderResult, EngineError>) -> State {
        match result {
            Ok(r) => State::Done {
                seconds: r.wall_seconds,
            },
            Err(EngineError::Cancelled) => State::Cancelled,
            Err(e) => State::Failed {
                reason: e.to_string(),
            },
        }
    }
}

/// Records how the render of entry `id` ended ([`State::of`]): whether it
/// uploads now, and (done, when the queue clears itself) out of the queue.
pub fn end_step(q: &mut Queue, id: &str, state: State) -> Result<Ended> {
    let upload = matches!(state, State::Done { .. }) && q.wants_upload(id);
    let removed = q.finish(
        id,
        state.clone(),
        vodsmith_media::library::queue_auto_clear(),
    )?;
    Ok(Ended {
        state,
        upload,
        removed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(out: &str) -> QueuedRequest {
        QueuedRequest {
            preset: crate::export::builtin()[0].clone(),
            out: PathBuf::from(out),
            range: None,
            lufs: Some(-14.0),
            lufs_chosen: true,
            captions: true,
            thumbnails: false,
            encoder: "auto".into(),
        }
    }

    fn project(rev: u64) -> Project {
        let mut p = vodsmith_core::testutil::project_with_assets();
        p.revision = rev;
        p
    }

    #[test]
    fn a_finished_render_leaves_the_queue_when_it_clears_itself() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let mut add = |n: &str| {
            q.add(
                &project(1),
                Path::new(&format!("/p/{n}")),
                n.into(),
                request(&format!("/o/{n}.mp4")),
            )
            .unwrap()
        };
        let (a, b, c) = (add("a"), add("b"), add("c"));
        for id in [&a, &b, &c] {
            q.set_state(id, State::Rendering).unwrap();
        }
        assert!(q.finish(&a, State::Done { seconds: 9.0 }, true).unwrap());
        assert!(
            !q.finish(&b, State::Failed { reason: "x".into() }, true)
                .unwrap()
        );
        assert!(!q.finish(&c, State::Done { seconds: 9.0 }, false).unwrap());
        let ids: Vec<_> = Queue::load(t.path())
            .unwrap()
            .entries
            .iter()
            .map(|e| e.id.clone())
            .collect();
        assert_eq!(ids, [b, c], "only the cleared one is gone");
    }

    #[test]
    fn old_settings_without_a_choice_normalise_to_the_default() {
        // Saved before normalising was the default: no target, no choice.
        let old: QueuedRequest = serde_json::from_value(serde_json::json!({
            "preset": crate::export::builtin()[0],
            "out": "/o/a.mp4",
            "lufs": null,
        }))
        .unwrap();
        assert!(!old.lufs_chosen);
        assert_eq!(old.to_request().loudness.unwrap().target_lufs, DEFAULT_LUFS);
        // Turned off on purpose: stays off.
        let off = QueuedRequest {
            lufs: None,
            lufs_chosen: true,
            ..request("/o/b.mp4")
        };
        assert!(off.to_request().loudness.is_none());
        // A new episode with nothing remembered: the default.
        let t = tempfile::tempdir().unwrap();
        let r = request_for_episode(&project(1), t.path());
        assert_eq!(r.target_lufs(), Some(DEFAULT_LUFS));
    }

    /// An export of a range does not render the episode: it is recorded
    /// apart, so the whole render stays the one to upload and to queue
    /// again, and alone it leaves the episode unrendered.
    #[test]
    fn a_range_export_is_recorded_apart_from_the_whole_video() {
        use vodsmith_api::youtube::upload::rendered_video;
        let range = Some(vodsmith_core::time::Range::new(
            vodsmith_core::time::Ns(0),
            vodsmith_core::time::Ns(1_000_000_000),
        ));
        let t = tempfile::tempdir().unwrap();
        let dir = t.path();
        std::fs::create_dir_all(dir.join(".vodsmith")).unwrap();
        let p = project(3);
        record_export(
            &p,
            dir,
            QueuedRequest {
                range,
                ..request("/o/excerpt.mp4")
            },
        );
        assert!(!is_rendered(&p, dir), "an excerpt alone is not a render");
        assert_eq!(rendered_video(dir), None, "nothing to upload");
        assert_eq!(request_for_episode(&p, dir).range, None);

        record_export(&p, dir, request("/o/whole.mp4"));
        record_export(
            &p,
            dir,
            QueuedRequest {
                range,
                ..request("/o/excerpt.mp4")
            },
        );
        assert!(is_rendered(&p, dir));
        assert_eq!(rendered_video(dir), Some(PathBuf::from("/o/whole.mp4")));
        assert_eq!(request_for_episode(&p, dir).range, None);
    }

    #[test]
    fn entries_survive_a_reload_with_their_snapshot() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let id = q
            .add(
                &project(5),
                Path::new("/x/ep1"),
                "A #1".into(),
                request("/o/a.mp4"),
            )
            .unwrap();
        let q = Queue::load(t.path()).unwrap();
        let e = q.get(&id).unwrap();
        assert_eq!((e.label.as_str(), e.revision), ("A #1", 5));
        assert_eq!(e.state, State::Waiting);
        assert_eq!(e.request.to_request().loudness.unwrap().target_lufs, -14.0);
        assert_eq!(q.snapshot(&id).unwrap().revision, 5);
    }

    #[test]
    fn the_editor_and_the_cli_changing_the_queue_at_once_lose_nothing() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().to_path_buf();
        let mut first = Queue::load(&dir).unwrap();
        let q0 = first
            .add(
                &project(1),
                Path::new("/x/ep0"),
                "E0".into(),
                request("/o/0.mp4"),
            )
            .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let (d, b) = (dir.clone(), barrier.clone());
        // "The CLI": adds 20 projects.
        let adder = std::thread::spawn(move || {
            let mut q = Queue::load(&d).unwrap();
            b.wait();
            (1..=20)
                .map(|i| {
                    q.add(
                        &project(i),
                        &PathBuf::from(format!("/x/ep{i}")),
                        format!("E{i}"),
                        request("/o/a.mp4"),
                    )
                    .unwrap()
                })
                .collect::<Vec<_>>()
        });
        // "The editor", holding a stale copy: toggles the upload flag.
        let mut stale = Queue::load(&dir).unwrap();
        barrier.wait();
        for i in 0..20 {
            stale.set_upload(&q0, i % 2 == 0).unwrap();
        }
        let ids = adder.join().unwrap();
        let q = Queue::load(&dir).unwrap();
        assert_eq!(q.entries.len(), 21, "no add was lost");
        let mut all: Vec<&str> = q.entries.iter().map(|e| e.id.as_str()).collect();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 21, "unique ids");
        assert!(!q.get(&q0).unwrap().upload, "the last toggle (off) kept");
        for id in ids {
            assert!(q.snapshot(&id).is_ok(), "{id} has its own snapshot");
        }
    }

    #[test]
    fn a_failed_save_leaves_the_queue_and_its_snapshots_as_they_were() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let id = q
            .add(
                &project(5),
                Path::new("/x/ep1"),
                "A #1".into(),
                request("/o/a.mp4"),
            )
            .unwrap();
        // A newer snapshot whose save fails: the old one stays.
        FAIL_NEXT_SAVE.with(|f| f.set(true));
        assert!(q.update_snapshot(&id, &project(9)).is_err());
        let back = Queue::load(t.path()).unwrap();
        assert_eq!(back.get(&id).unwrap().revision, 5);
        assert_eq!(back.snapshot(&id).unwrap().revision, 5);
        // Queued again (replacing the entry) and failing: the old snapshot
        // is not removed and the new one not left behind.
        FAIL_NEXT_SAVE.with(|f| f.set(true));
        assert!(
            q.add(
                &project(7),
                Path::new("/x/ep1"),
                "A #1".into(),
                request("/o/a.mp4")
            )
            .is_err()
        );
        let back = Queue::load(t.path()).unwrap();
        assert_eq!(back.entries.len(), 1);
        assert_eq!(back.snapshot(&id).unwrap().revision, 5);
        let files: Vec<String> = std::fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".json") || n.ends_with(".next"))
            .collect();
        assert_eq!(files.len(), 2, "queue.json and one snapshot: {files:?}");
        // Then it works.
        q.update_snapshot(&id, &project(9)).unwrap();
        assert_eq!(
            Queue::load(t.path())
                .unwrap()
                .snapshot(&id)
                .unwrap()
                .revision,
            9
        );
    }

    #[test]
    fn a_damaged_snapshot_is_refused_not_rendered() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let id = q
            .add(
                &project(5),
                Path::new("/x/ep1"),
                "A #1".into(),
                request("/o/a.mp4"),
            )
            .unwrap();
        let path = q.snapshot_path(&id);
        let mut v: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        v["next_id"] = serde_json::json!(0);
        std::fs::write(&path, v.to_string()).unwrap();
        let e = q.snapshot(&id).unwrap_err().to_string();
        assert!(e.contains("next_id"), "{e}");
    }

    #[test]
    fn the_same_project_again_replaces_its_entry() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let a = q
            .add(
                &project(1),
                Path::new("/x/ep1"),
                "A".into(),
                request("/o/a.mp4"),
            )
            .unwrap();
        q.add(
            &project(1),
            Path::new("/x/ep2"),
            "B".into(),
            request("/o/b.mp4"),
        )
        .unwrap();
        let a2 = q
            .add(
                &project(2),
                Path::new("/x/ep1"),
                "A".into(),
                request("/o/a.mp4"),
            )
            .unwrap();
        assert_eq!(q.entries.len(), 2);
        assert_eq!(q.entries[0].id, a2, "it keeps its place");
        assert!(!t.path().join(format!("{a}.project.json")).exists());
        // While rendering it stays, and the new one goes after.
        q.set_state(&a2, State::Rendering).unwrap();
        q.add(
            &project(3),
            Path::new("/x/ep1"),
            "A".into(),
            request("/o/a.mp4"),
        )
        .unwrap();
        assert_eq!(q.entries.len(), 3);
        assert!(q.remove(&a2).is_err(), "not while rendering");
    }

    #[test]
    fn order_states_and_clearing() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let ids: Vec<String> = ["a", "b", "c"]
            .iter()
            .map(|n| {
                q.add(
                    &project(1),
                    &Path::new("/x").join(n),
                    n.to_string(),
                    request("/o/x.mp4"),
                )
                .unwrap()
            })
            .collect();
        q.shift(&ids[2], -1).unwrap();
        let order: Vec<&str> = q.entries.iter().map(|e| e.label.as_str()).collect();
        assert_eq!(order, ["a", "c", "b"]);
        q.set_state(&ids[0], State::Done { seconds: 3.0 }).unwrap();
        q.set_state(&ids[1], State::Rendering).unwrap();
        assert_eq!(q.next_waiting().unwrap().id, ids[2]);
        assert_eq!(q.reset_interrupted().unwrap(), 1);
        assert_eq!(q.clear_finished().unwrap(), 1);
        assert_eq!(q.entries.len(), 2);
    }

    #[test]
    fn upload_when_done_is_saved_and_survives_queueing_again() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let id = q
            .add(
                &project(1),
                Path::new("/x/ep1"),
                "A".into(),
                request("/o/a.mp4"),
            )
            .unwrap();
        assert!(!q.wants_upload(&id));
        // Ticked from another process while it renders.
        q.set_state(&id, State::Rendering).unwrap();
        Queue::load(t.path())
            .unwrap()
            .set_upload(&id, true)
            .unwrap();
        assert!(q.wants_upload(&id));
        q.set_state(&id, State::Done { seconds: 1.0 }).unwrap();
        let again = q
            .add(
                &project(2),
                Path::new("/x/ep1"),
                "A".into(),
                request("/o/a.mp4"),
            )
            .unwrap();
        assert!(q.wants_upload(&again), "queued again, it still uploads");
        q.set_upload(&again, false).unwrap();
        assert!(!Queue::load(t.path()).unwrap().get(&again).unwrap().upload);
        // Off is not written at all (older queues read the same).
        let text = std::fs::read_to_string(t.path().join(QUEUE_FILE)).unwrap();
        assert!(!text.contains("upload"), "{text}");
    }

    #[test]
    fn status_entries_show_state_and_timing() {
        let entry = |id: &str, state: State| Entry {
            id: id.into(),
            project_dir: PathBuf::from("/x").join(id),
            label: format!("Testchar #{id}"),
            series: None,
            episode: None,
            request: QueuedRequest {
                lufs: None,
                ..request(&format!("/nonexistent/{id}.mp4"))
            },
            revision: 1,
            added: 0,
            upload: false,
            state,
        };
        let e = status_entries(&[
            entry("q1", State::Done { seconds: 1010.5 }),
            entry(
                "q3",
                State::Failed {
                    reason: "gone".into(),
                },
            ),
            entry("q4", State::Waiting),
        ]);
        assert_eq!(e.len(), 3);
        assert_eq!(e[0]["state"], "done");
        assert_eq!(e[0]["seconds"], 1010.5);
        assert_eq!(e[0]["preset"], crate::export::builtin()[0].name.as_str());
        assert!(e[0]["lufs"].is_null());
        assert_eq!(e[0]["out"], "/nonexistent/q1.mp4");
        assert_eq!(e[1]["reason"], "gone");
        assert!(e[1]["out_bytes"].is_null());
        assert_eq!(e[2]["state"], "waiting");
        assert!(e[2].get("seconds").is_none());
    }

    #[test]
    fn the_saved_revision_is_read_and_cached_by_file_time() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("ep");
        let paths = ProjectPaths::new(&dir);
        let mut p = project(3);
        std::fs::create_dir_all(paths.state_dir()).unwrap();
        vodsmith_core::io::save(&p, &paths).unwrap();
        assert_eq!(saved_revision(&dir), Some(3));
        let mut entry = Queue::load(t.path()).unwrap();
        let id = entry
            .add(&p, &dir, "A".into(), request("/o/a.mp4"))
            .unwrap();
        let e = entry.get(&id).unwrap().clone();
        let mut cache = RevisionCache::default();
        assert_eq!(cache.changed_since(&e), None, "not changed");
        p.revision = 7;
        vodsmith_core::io::save(&p, &paths).unwrap();
        assert_eq!(cache.changed_since(&e), Some(7));
        assert_eq!(RevisionCache::default().changed_since(&e), Some(7));
    }

    #[test]
    fn a_claim_takes_only_a_waiting_entry() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let id = q
            .add(
                &project(1),
                Path::new("/x/ep1"),
                "A".into(),
                request("/o/a.mp4"),
            )
            .unwrap();
        let e = q.claim(&id).unwrap().expect("waiting: claimed");
        assert_eq!(e.state, State::Rendering);
        assert!(q.claim(&id).unwrap().is_none(), "already rendering");
        assert!(q.claim("q99").unwrap().is_none(), "gone");
        assert_eq!(
            Queue::load(t.path()).unwrap().get(&id).unwrap().state,
            State::Rendering
        );
    }

    #[test]
    fn a_step_that_cannot_start_marks_its_entry_failed() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let id = q
            .add(
                &project(1),
                Path::new("/x/ep1"),
                "A".into(),
                request("/o/a.mp4"),
            )
            .unwrap();
        // Its snapshot is gone.
        std::fs::remove_file(q.snapshot_path(&id)).unwrap();
        let e = q.claim(&id).unwrap().unwrap();
        let reason = Step::begin(&mut q, e).err().expect("cannot start");
        assert!(reason.contains("cannot read"), "{reason}");
        let back = Queue::load(t.path()).unwrap();
        assert!(
            matches!(&back.get(&id).unwrap().state, State::Failed { reason: r } if *r == reason)
        );
    }

    #[test]
    fn a_finished_step_says_whether_it_uploads() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let id = q
            .add(
                &project(1),
                Path::new("/x/ep1"),
                "A".into(),
                request("/o/a.mp4"),
            )
            .unwrap();
        q.claim(&id).unwrap().unwrap();
        // Ticked while it rendered, elsewhere.
        Queue::load(t.path())
            .unwrap()
            .set_upload(&id, true)
            .unwrap();
        let failed = end_step(&mut q, &id, State::of(&Err(EngineError::Cancelled))).unwrap();
        assert_eq!(failed.state, State::Cancelled);
        assert!(!failed.upload, "only a good render uploads");
        q.set_state(&id, State::Rendering).unwrap();
        let done = end_step(&mut q, &id, State::Done { seconds: 12.0 }).unwrap();
        assert_eq!(done.state, State::Done { seconds: 12.0 });
        assert!(done.upload);
    }

    #[test]
    fn one_runner_at_a_time() {
        let t = tempfile::tempdir().unwrap();
        let q = Queue::load(t.path()).unwrap();
        let held = q.take_runner_lock().unwrap();
        assert!(q.take_runner_lock().is_err());
        drop(held);
        assert!(q.take_runner_lock().is_ok());
    }

    #[test]
    fn entries_move_to_a_place_or_to_render_next() {
        let t = tempfile::tempdir().unwrap();
        let mut q = Queue::load(t.path()).unwrap();
        let ids: Vec<String> = ["a", "b", "c", "d"]
            .iter()
            .map(|n| {
                q.add(
                    &project(1),
                    Path::new(&format!("/p/{n}")),
                    n.to_string(),
                    request(&format!("/o/{n}.mp4")),
                )
                .unwrap()
            })
            .collect();
        let order = |q: &Queue| q.entries.iter().map(|e| e.id.clone()).collect::<Vec<_>>();
        q.move_to(&ids[3], 1).unwrap();
        assert_eq!(
            order(&q),
            [
                ids[0].clone(),
                ids[3].clone(),
                ids[1].clone(),
                ids[2].clone()
            ]
        );
        q.move_to(&ids[0], 99).unwrap();
        assert_eq!(
            order(&q),
            [
                ids[3].clone(),
                ids[1].clone(),
                ids[2].clone(),
                ids[0].clone()
            ]
        );
        // The first one is rendering: "next" goes right after it.
        q.set_state(&ids[3], State::Rendering).unwrap();
        q.render_next(&ids[0]).unwrap();
        assert_eq!(
            order(&q),
            [
                ids[3].clone(),
                ids[0].clone(),
                ids[1].clone(),
                ids[2].clone()
            ]
        );
        // Saved: a reload has the same order.
        assert_eq!(order(&Queue::load(t.path()).unwrap()), order(&q));
    }
}

/// The API's view of the queue: the MCP tools `list_render_queue`
/// and `add_to_render_queue`, which queue the open project with the given
/// options into the export folder, like `vodsmith queue add`.
pub fn api_hook() -> vodsmith_api::render_queue::RenderQueueHook {
    use std::sync::Arc;
    use vodsmith_api::render_queue::{AddToQueueParams, QueueView};
    let list = |view: QueueView| -> Result<serde_json::Value, String> {
        let q = Queue::load_default().map_err(|e| format!("{e:#}"))?;
        match view {
            QueueView::Entries => serde_json::to_value(&q.entries).map_err(|e| e.to_string()),
            QueueView::Status => Ok(serde_json::Value::Array(status_entries(&q.entries))),
        }
    };
    let add = |project: &Project,
               dir: &Path,
               p: &AddToQueueParams|
     -> Result<serde_json::Value, String> {
        let paths = ProjectPaths::new(dir);
        let preset = match p.preset.as_deref() {
            None => crate::export::default_preset(),
            Some(name) => crate::export::all_from_config()
                .into_iter()
                .find(|x| x.name == name)
                .ok_or_else(|| format!("unknown preset `{name}`"))?,
        };
        let range = crate::cli::parse_range(project, p.from.as_deref(), p.to.as_deref())
            .map_err(|e| format!("{e:#}"))?;
        if let Some(l) = p.lufs
            && !(-70.0..=0.0).contains(&l)
        {
            return Err("lufs must be between -70 and 0".into());
        }
        let req = ExportRequest {
            preset,
            out: crate::export::default_output(&paths, &project.metadata),
            range,
            // -14 unless turned off (2026-10-28).
            loudness: (p.normalize != Some(false)).then(|| Loudness {
                target_lufs: p.lufs.unwrap_or(DEFAULT_LUFS),
            }),
            policy: EncoderPolicy::Auto,
            captions: p.srt,
        };
        let series_name = project.metadata.series.as_deref().and_then(|id| {
            let list = vodsmith_media::series::SeriesList::load_default().ok()?;
            list.get(id).map(|s| s.name.clone())
        });
        let label = label_of(project, dir, series_name.as_deref());
        let mut q = Queue::load_default().map_err(|e| format!("{e:#}"))?;
        let id = q
            .add(
                project,
                dir,
                label,
                QueuedRequest::from_request(&req, p.thumbnails),
            )
            .map_err(|e| format!("{e:#}"))?;
        if p.upload {
            q.set_upload(&id, true).map_err(|e| format!("{e:#}"))?;
        }
        let entry = q.get(&id).cloned();
        serde_json::to_value(entry).map_err(|e| e.to_string())
    };
    let presets = || -> serde_json::Value {
        let all = crate::export::all_from_config();
        let default = crate::export::default_preset().name;
        serde_json::json!({ "presets": all, "default": default })
    };
    vodsmith_api::render_queue::RenderQueueHook {
        list: Arc::new(list),
        add: Arc::new(add),
        presets: Arc::new(presets),
    }
}

/// The entries as the agent's `render_status` shows them: what, its state,
/// its preset and loudness, and how much of the output is written.
pub fn status_entries(entries: &[Entry]) -> Vec<serde_json::Value> {
    #[derive(Serialize)]
    struct StatusEntry<'a> {
        id: &'a str,
        label: &'a str,
        #[serde(flatten)]
        state: &'a State,
        preset: &'a str,
        lufs: Option<f64>,
        out: &'a Path,
        out_bytes: Option<u64>,
    }
    entries
        .iter()
        .filter_map(|e| {
            serde_json::to_value(StatusEntry {
                id: &e.id,
                label: &e.label,
                state: &e.state,
                preset: &e.request.preset.name,
                lufs: e.request.lufs,
                out: &e.request.out,
                out_bytes: std::fs::metadata(&e.request.out).ok().map(|m| m.len()),
            })
            .ok()
        })
        .collect()
}

/// What a project's last finished export was, in
/// `.vodsmith/last-export.json`: its settings, so the library can queue it
/// again the same way, and the revision it rendered, so "unrendered" means
/// changed since. An export of a range goes in `last-range-export.json`
/// instead, so it leaves the episode unrendered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LastExport {
    pub request: QueuedRequest,
    pub revision: u64,
    /// Unix seconds.
    pub at: u64,
}

fn last_export_path(project_dir: &Path) -> PathBuf {
    ProjectPaths::new(project_dir)
        .state_dir()
        .join(vodsmith_media::gallery::LAST_EXPORT_FILE)
}

pub fn last_export(project_dir: &Path) -> Option<LastExport> {
    serde_json::from_slice(&std::fs::read(last_export_path(project_dir)).ok()?).ok()
}

/// The series' last export settings: `<queue dir>/series.json`.
fn series_defaults_path() -> Option<PathBuf> {
    default_dir().map(|d| d.join("series.json"))
}

fn series_defaults() -> std::collections::BTreeMap<String, QueuedRequest> {
    series_defaults_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// After an export finished: remembers its settings for the project and
/// its series. An export of a range is recorded apart from the whole
/// video's, and the series keeps its settings without the range. Failing
/// to write is only logged.
pub fn record_export(project: &Project, project_dir: &Path, request: QueuedRequest) {
    let path = match request.range {
        Some(_) => ProjectPaths::new(project_dir)
            .state_dir()
            .join(vodsmith_media::gallery::LAST_RANGE_EXPORT_FILE),
        None => last_export_path(project_dir),
    };
    let last = LastExport {
        request: request.clone(),
        revision: project.revision,
        at: now(),
    };
    let write = || -> Result<()> {
        write_atomic(&path, &serde_json::to_vec_pretty(&last)?)?;
        if let (Some(series), Some(path)) = (&project.metadata.series, series_defaults_path()) {
            let mut all = series_defaults();
            all.insert(
                series.clone(),
                QueuedRequest {
                    range: None,
                    ..request
                },
            );
            write_atomic(&path, &serde_json::to_vec_pretty(&all)?)?;
        }
        Ok(())
    };
    if let Err(e) = write() {
        tracing::warn!("cannot remember the export settings: {e:#}");
    }
}

/// Whether `project` was exported since its last change that reaches the
/// video (a new title or release date does not need a new render).
pub fn is_rendered(project: &Project, project_dir: &Path) -> bool {
    vodsmith_media::gallery::rendered_state(project_dir, project.revision)
        == vodsmith_media::gallery::Rendered::Current
}

/// How to queue an episode from the library: its last export's settings,
/// else its series', else the first preset; the output follows the export
/// folder, and the whole video renders (settings saved before range exports
/// were kept apart may hold a range).
pub fn request_for_episode(project: &Project, project_dir: &Path) -> QueuedRequest {
    let paths = ProjectPaths::new(project_dir);
    let out = crate::export::default_output(&paths, &project.metadata);
    let remembered = last_export(project_dir).map(|l| l.request).or_else(|| {
        let series = project.metadata.series.as_ref()?;
        series_defaults().remove(series)
    });
    match remembered {
        Some(r) => QueuedRequest {
            out,
            range: None,
            ..r
        },
        None => QueuedRequest {
            preset: crate::export::default_preset(),
            out,
            range: None,
            lufs: Some(DEFAULT_LUFS),
            lufs_chosen: false,
            captions: false,
            thumbnails: false,
            encoder: auto(),
        },
    }
}
