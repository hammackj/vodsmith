//! The series library: one folder per series under the
//! library root, each with a `series.vodsmith.json` record.
//!
//! ```text
//! <library>/<series_id>/series.vodsmith.json
//! <library>/<series_id>/episodes/ep<NNN>/   a normal project
//! ```
//!
//! A series record is user data, not project state, so changes are plain
//! atomic writes and never `EditCommand`s. [`SeriesList`] keeps the original
//! API (list, get, add, edit, record_completed) but is backed by a scan of
//! the library, one level deep. A project finds its series by walking up to a
//! `series.vodsmith.json` ([`SeriesList::for_project`]), so a whole series
//! folder can be moved or copied. The old `~/.config/vodsmith/series.json` is
//! imported once ([`import_legacy`]).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vodsmith_core::series::{
    Series, bumped_last_episode, check_series_id, check_title_pattern, retitle_for_new_pattern,
};

use crate::error::{MediaError, Result};
use crate::library::{self, write_atomic};

/// The record file inside a series folder: `series.vodsmith.json`, or a
/// legacy `series.cutline.json` that is kept (see
/// [`vodsmith_core::io::record_file`]).
pub fn series_file(dir: &Path) -> PathBuf {
    vodsmith_core::io::record_file(dir, "series")
}
/// Subfolder holding the episode projects.
pub const EPISODES_DIR: &str = "episodes";
const SCHEMA_VERSION: u32 = 1;
const LEGACY_FILE: &str = "series.json";

fn schema_version() -> u32 {
    SCHEMA_VERSION
}

/// The file's content: the original `Series` fields plus `schema_version`.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    #[serde(default = "schema_version")]
    schema_version: u32,
    #[serde(flatten)]
    series: Series,
    /// Keys this version does not know (written by a newer VODsmith or by
    /// hand); kept so a rewrite does not drop them.
    #[serde(flatten)]
    extra: serde_json::Map<String, serde_json::Value>,
}

/// The pre-library `series.json`.
#[derive(Clone, Debug, Default, Deserialize)]
struct Legacy {
    #[serde(default)]
    series: Vec<Series>,
}

/// The series of a library and where each one lives.
#[derive(Clone, Debug, Default)]
pub struct SeriesList {
    root: Option<PathBuf>,
    pub series: Vec<Series>,
    /// Series folder of `series[i]`.
    dirs: Vec<PathBuf>,
}

fn invalid(msg: impl Into<String>) -> MediaError {
    MediaError::Invalid(msg.into())
}

pub(crate) fn read_record(dir: &Path) -> Result<Option<Series>> {
    let path = series_file(dir);
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(MediaError::io(&path, e)),
    };
    let rec = parse_record(&path, &bytes)?;
    Ok(Some(rec.series))
}

fn parse_record(path: &Path, bytes: &[u8]) -> Result<Record> {
    let rec: Record =
        serde_json::from_slice(bytes).map_err(|e| invalid(format!("{}: {e}", path.display())))?;
    if rec.schema_version > SCHEMA_VERSION {
        return Err(invalid(format!(
            "{} was written by a newer VODsmith (schema {})",
            path.display(),
            rec.schema_version
        )));
    }
    Ok(rec)
}

/// Writes the record, keeping any keys already in the file that this version
/// does not know. The schema version stays 1: logos only add optional keys.
fn write_record(dir: &Path, series: &Series) -> Result<()> {
    let path = series_file(dir);
    let extra = std::fs::read(&path)
        .ok()
        .and_then(|b| parse_record(&path, &b).ok())
        .map(|r| r.extra)
        .unwrap_or_default();
    let body = serde_json::to_vec_pretty(&Record {
        schema_version: SCHEMA_VERSION,
        series: series.clone(),
        extra,
    })?;
    write_atomic(&series_file(dir), &body)
}

/// The nearest `series.vodsmith.json` above `project_dir` (not counting the
/// project folder itself), as the series folder.
pub fn find_parent_series_dir(project_dir: &Path) -> Option<PathBuf> {
    let abs = std::path::absolute(project_dir).ok()?;
    abs.ancestors()
        .skip(1)
        .find(|a| series_file(a).is_file())
        .map(Path::to_path_buf)
}

/// `ep<NNN>`: at least three digits.
pub fn episode_folder_name(number: u32) -> String {
    format!("ep{number:03}")
}

/// The folder number of `ep<NNN>`, also `ep<NNN>-<K>` (the name a second
/// episode gets when `ep<NNN>` is taken, see [`SeriesList::plan_episode`]).
pub(crate) fn parse_episode_folder(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("ep")?;
    let digits = match digits.split_once('-') {
        Some((d, k)) if !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) => d,
        Some(_) => return None,
        None => digits,
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// `metadata.episode` of the project in `dir`, if it has a readable one.
/// Reads the file but keeps only that field.
pub(crate) fn project_episode(dir: &Path) -> Option<u32> {
    #[derive(Deserialize)]
    struct P {
        metadata: M,
    }
    #[derive(Deserialize)]
    struct M {
        episode: Option<u32>,
    }
    let bytes = std::fs::read(vodsmith_core::io::ProjectPaths::new(dir).project_file()).ok()?;
    let p: P = serde_json::from_slice(&bytes).ok()?;
    p.metadata.episode.filter(|n| *n > 0)
}

impl SeriesList {
    /// Scans `root` (one level deep). A missing root is an empty library; a
    /// series file that cannot be read is skipped and logged, so one broken
    /// folder does not hide the others.
    pub fn load_from(root: &Path) -> Result<SeriesList> {
        let mut found: Vec<(Series, PathBuf)> = Vec::new();
        match std::fs::read_dir(root) {
            Ok(rd) => {
                let mut dirs: Vec<PathBuf> = rd
                    .filter_map(|e| e.ok())
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                dirs.sort();
                for dir in dirs {
                    match read_record(&dir) {
                        Ok(Some(s)) => {
                            if found.iter().any(|(f, _)| f.id == s.id) {
                                tracing::warn!(
                                    "{} repeats series id {:?}; ignored",
                                    dir.display(),
                                    s.id
                                );
                            } else {
                                found.push((s, dir));
                            }
                        }
                        Ok(None) => {}
                        Err(e) => tracing::warn!("skipping series folder: {e}"),
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(MediaError::io(root, e)),
        }
        found.sort_by(|a, b| a.0.id.cmp(&b.0.id));
        let (series, dirs) = found.into_iter().unzip();
        Ok(SeriesList {
            root: Some(root.to_owned()),
            series,
            dirs,
        })
    }

    /// The library from the user's setting, after importing the old
    /// `series.json` if there still is one.
    pub fn load_default() -> Result<SeriesList> {
        let root = library::library_root()?;
        if let Some(cfg) = library::config_dir()
            && let Err(e) = import_legacy(&cfg, &root)
        {
            tracing::warn!("could not import the old series.json: {e}");
        }
        Self::load_from(&root)
    }

    /// The library plus the series whose folder is above `project_dir`, which
    /// wins over a library entry with the same id (so a series folder that
    /// lives outside the library still resolves).
    pub fn for_project_in(root: &Path, project_dir: &Path) -> Result<SeriesList> {
        let mut list = Self::load_from(root)?;
        list.add_parent_of(project_dir);
        Ok(list)
    }

    /// [`for_project_in`](Self::for_project_in) for the configured library.
    pub fn for_project(project_dir: &Path) -> Result<SeriesList> {
        let mut list = Self::load_default()?;
        list.add_parent_of(project_dir);
        Ok(list)
    }

    fn add_parent_of(&mut self, project_dir: &Path) {
        let Some(dir) = find_parent_series_dir(project_dir) else {
            return;
        };
        match read_record(&dir) {
            Ok(Some(s)) => match self.series.iter().position(|x| x.id == s.id) {
                Some(i) => {
                    self.series[i] = s;
                    self.dirs[i] = dir;
                }
                None => {
                    self.series.push(s);
                    self.dirs.push(dir);
                }
            },
            Ok(None) => {}
            Err(e) => tracing::warn!("ignoring the series file above the project: {e}"),
        }
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub fn get(&self, id: &str) -> Option<&Series> {
        self.series.iter().find(|s| s.id == id)
    }

    /// The folder of series `id`.
    pub fn dir_of(&self, id: &str) -> Option<&Path> {
        let i = self.series.iter().position(|s| s.id == id)?;
        Some(&self.dirs[i])
    }

    /// Adds a new series: creates `<library>/<id>/` with its record. The id
    /// must be valid and unused.
    pub fn add(&mut self, s: Series) -> Result<()> {
        validate(&s)?;
        validate_pattern(&s)?;
        if self.get(&s.id).is_some() {
            return Err(invalid(format!("series {:?} already exists", s.id)));
        }
        let root = self
            .root
            .clone()
            .ok_or_else(|| invalid("this series list has no library folder"))?;
        let dir = root.join(&s.id);
        if series_file(&dir).exists() {
            return Err(invalid(format!("series {:?} already exists", s.id)));
        }
        write_record(&dir, &s)?;
        self.series.push(s);
        self.dirs.push(dir);
        Ok(())
    }

    /// Changes one series in place; the id cannot change.
    pub fn edit(&mut self, id: &str, change: impl FnOnce(&mut Series)) -> Result<()> {
        let i = self
            .series
            .iter()
            .position(|s| s.id == id)
            .ok_or_else(|| invalid(format!("no series {id:?}")))?;
        let mut work = self.series[i].clone();
        change(&mut work);
        work.id = id.to_string();
        validate(&work)?;
        // A stored pattern with an unknown placeholder still loads and can
        // be left as it is; a changed pattern must be valid.
        if work.title_pattern != self.series[i].title_pattern {
            validate_pattern(&work)?;
        }
        write_record(&self.dirs[i], &work)?;
        self.series[i] = work;
        Ok(())
    }

    /// A render or thumbnail export of `episode` finished: the counter
    /// becomes `max(last, episode)` and, when given, `last_episode_kra`
    /// records the thumbnail file. Returns whether anything changed.
    /// An unknown series is ignored (`Ok(false)`).
    pub fn record_completed(
        &mut self,
        id: &str,
        episode: u32,
        thumbnail: Option<&str>,
    ) -> Result<bool> {
        let Some(i) = self.series.iter().position(|s| s.id == id) else {
            return Ok(false);
        };
        let mut s = self.series[i].clone();
        let last = bumped_last_episode(s.last_episode, episode);
        let kra = thumbnail.map(String::from);
        let changed = last != s.last_episode || (kra.is_some() && kra != s.last_episode_kra);
        if !changed {
            return Ok(false);
        }
        // Only move the thumbnail base forward with the counter.
        if kra.is_some() && episode >= s.last_episode {
            s.last_episode_kra = kra;
        }
        s.last_episode = last;
        write_record(&self.dirs[i], &s)?;
        self.series[i] = s;
        Ok(true)
    }

    /// The highest `ep<N>` folder number under the series' `episodes/`
    /// folder (0 when there is none).
    pub fn highest_episode_folder(&self, id: &str) -> u32 {
        let Some(dir) = self.dir_of(id) else {
            return 0;
        };
        std::fs::read_dir(dir.join(EPISODES_DIR))
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter_map(|e| parse_episode_folder(&e.file_name().to_string_lossy()))
            .max()
            .unwrap_or(0)
    }

    /// Every episode folder of the series with the episode number its
    /// project holds; the folder number only when the project has
    /// none or cannot be read. The folder name is storage, not identity.
    pub fn episode_numbers(&self, id: &str) -> Vec<(PathBuf, u32)> {
        let Some(dir) = self.dir_of(id) else {
            return Vec::new();
        };
        std::fs::read_dir(dir.join(EPISODES_DIR))
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let folder = parse_episode_folder(&e.file_name().to_string_lossy())?;
                let n = project_episode(&e.path()).unwrap_or(folder);
                Some((e.path(), n))
            })
            .collect()
    }

    /// The number of the next episode: one more than the largest of
    /// `last_episode`, the highest episode number any project holds and the
    /// highest episode folder number.
    pub fn next_episode(&self, id: &str) -> Option<u32> {
        let s = self.get(id)?;
        let highest = self
            .episode_numbers(id)
            .into_iter()
            .map(|(_, n)| n)
            .max()
            .unwrap_or(0);
        Some(
            s.last_episode
                .max(self.highest_episode_folder(id))
                .max(highest)
                .saturating_add(1),
        )
    }

    /// `<series folder>/episodes/ep<NNN>` (not created).
    pub fn episode_dir(&self, id: &str, number: u32) -> Option<PathBuf> {
        Some(
            self.dir_of(id)?
                .join(EPISODES_DIR)
                .join(episode_folder_name(number)),
        )
    }

    /// The number and folder for a new episode: `number`, or the next one.
    /// The folder is `ep<NNN>`; when that name is taken by an episode with
    /// another number (a renumbered project) it is `ep<NNN>-2`, `-3`, ...
    /// Refuses when an episode with this number already exists. Nothing is
    /// created.
    pub fn plan_episode(&self, id: &str, number: Option<u32>) -> Result<(u32, PathBuf)> {
        let next = self
            .next_episode(id)
            .ok_or_else(|| invalid(format!("no series {id:?}")))?;
        let number = number.unwrap_or(next);
        if number == 0 {
            return Err(invalid("episode numbers start at 1"));
        }
        if let Some((dir, _)) = self
            .episode_numbers(id)
            .into_iter()
            .find(|(_, n)| *n == number)
        {
            return Err(MediaError::Invalid(format!(
                "episode {number} already exists ({})",
                dir.display()
            )));
        }
        let mut dir = self
            .episode_dir(id, number)
            .ok_or_else(|| invalid(format!("no series {id:?}")))?;
        let mut k = 1u32;
        while dir.exists() {
            k += 1;
            dir = dir.with_file_name(format!("{}-{k}", episode_folder_name(number)));
        }
        Ok((number, dir))
    }
}

/// Imports the pre-library `<config_dir>/series.json` into series folders
/// under `root` and renames it to `series.json.imported`. Entries whose
/// folder already has a record are left alone. Returns how many series were
/// created; `Ok(0)` when there is no old file (so a second start does
/// nothing).
pub fn import_legacy(config_dir: &Path, root: &Path) -> Result<usize> {
    let old = config_dir.join(LEGACY_FILE);
    let bytes = match std::fs::read(&old) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(MediaError::io(&old, e)),
    };
    let legacy: Legacy = serde_json::from_slice(&bytes)?;
    let mut made = 0;
    for s in legacy.series {
        if let Err(e) = validate(&s) {
            tracing::warn!("not importing series {:?}: {e}", s.id);
            continue;
        }
        let dir = root.join(&s.id);
        if series_file(&dir).exists() {
            continue;
        }
        write_record(&dir, &s)?;
        made += 1;
    }
    let done = config_dir.join("series.json.imported");
    std::fs::rename(&old, &done).map_err(|e| MediaError::io(&old, e))?;
    Ok(made)
}

fn validate_pattern(s: &Series) -> Result<()> {
    match s.title_pattern.as_deref().map(check_title_pattern) {
        Some(Err(why)) => Err(invalid(why)),
        _ => Ok(()),
    }
}

fn validate(s: &Series) -> Result<()> {
    if let Some(reason) = check_series_id(&s.id) {
        return Err(invalid(reason));
    }
    if s.name.trim().is_empty() {
        return Err(invalid("the series needs a name"));
    }
    Ok(())
}

/// One episode whose title would change when a series' pattern changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PatternUpdate {
    pub episode: u32,
    pub dir: PathBuf,
    pub from: String,
    pub to: String,
}

/// The episodes of the series `new.id` whose title still equals what the
/// `old` pattern gave and would differ under `new`. Hand-edited
/// titles are not listed. Projects are only read.
pub fn pattern_updates(list: &SeriesList, old: &Series, new: &Series) -> Vec<PatternUpdate> {
    let Some(dir) = list.dir_of(&new.id) else {
        return Vec::new();
    };
    let mut out: Vec<PatternUpdate> = std::fs::read_dir(dir.join(EPISODES_DIR))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let n = parse_episode_folder(&e.file_name().to_string_lossy())?;
            let project =
                vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(e.path())).ok()?;
            let to = retitle_for_new_pattern(old, new, &project.metadata)?;
            Some(PatternUpdate {
                episode: n,
                dir: e.path(),
                from: project.metadata.title,
                to,
            })
        })
        .collect();
    out.sort_by_key(|u| u.episode);
    out
}

/// Applies `updates`: a `SetMetadata` per episode through a normal session
/// (journal, atomic save). An episode open in another editor (its project
/// lock is held) or otherwise unreadable is skipped; each result is
/// `Ok(())` or the reason for skipping.
pub fn apply_pattern_updates(updates: &[PatternUpdate]) -> Vec<Result<()>> {
    use vodsmith_core::edit::EditCommand;
    use vodsmith_core::model::Author;
    use vodsmith_core::session::{ProjectSession, SessionError};
    updates
        .iter()
        .map(|u| {
            let mut session = ProjectSession::open(&u.dir).map_err(|e| match e {
                SessionError::Lock(_) => invalid("open in another editor"),
                e => invalid(e.to_string()),
            })?;
            // The title may have changed since the preview.
            if session.project().metadata.title != u.from {
                return Err(invalid("the title changed meanwhile"));
            }
            session
                .execute(
                    EditCommand::SetMetadata {
                        title: Some(u.to.clone()),
                        description: None,
                        tags: None,
                    },
                    Author::User,
                    None,
                    None,
                )
                .map_err(|e| invalid(e.to_string()))?;
            Ok(())
        })
        .collect()
}

/// Records a completed render/export for the series of the project in
/// `project_dir` (the series folder above it, else the library entry).
/// Failures are logged, not raised: a finished render must not turn into an
/// error because the counter could not be saved.
pub fn record_completed_default(
    project_dir: &Path,
    id: &str,
    episode: u32,
    thumbnail: Option<&str>,
) {
    let result = SeriesList::for_project(project_dir)
        .and_then(|mut l| l.record_completed(id, episode, thumbnail));
    if let Err(e) = result {
        tracing::warn!("could not update the series record: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nj() -> Series {
        Series {
            id: "nj".into(),
            name: "Testchar's Journey".into(),
            title_pattern: Some("{series} #{ep}".into()),
            ..Default::default()
        }
    }

    fn lib() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("lib");
        (t, root)
    }

    #[test]
    fn scan_add_and_atomic_write() {
        let (_t, root) = lib();
        let mut l = SeriesList::load_from(&root).unwrap();
        assert!(l.series.is_empty(), "a missing library is empty");
        l.add(nj()).unwrap();
        let file = series_file(&root.join("nj"));
        assert!(file.is_file());
        assert!(!file.with_extension("json.tmp").exists());
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(v["schema_version"], 1);
        assert_eq!(v["id"], "nj");
        let again = SeriesList::load_from(&root).unwrap();
        assert_eq!(again.series, vec![nj()]);
        assert_eq!(again.dir_of("nj"), Some(root.join("nj").as_path()));
        assert!(l.add(nj()).is_err(), "duplicate id");
        assert!(
            l.add(Series {
                id: "Bad Id".into(),
                name: "x".into(),
                ..Default::default()
            })
            .is_err()
        );
        // Stray folders and files are ignored; a broken record is skipped.
        std::fs::create_dir_all(root.join("junk")).unwrap();
        std::fs::write(root.join("note.txt"), "x").unwrap();
        std::fs::create_dir_all(root.join("broken")).unwrap();
        std::fs::write(series_file(&root.join("broken")), "{").unwrap();
        assert_eq!(SeriesList::load_from(&root).unwrap().series.len(), 1);
    }

    #[test]
    fn edit_round_trips_and_keeps_the_id() {
        let (_t, root) = lib();
        let mut l = SeriesList::load_from(&root).unwrap();
        l.add(nj()).unwrap();
        l.edit("nj", |s| {
            s.id = "other".into();
            s.game = Some("eq".into());
        })
        .unwrap();
        assert_eq!(l.get("nj").unwrap().game.as_deref(), Some("eq"));
        assert!(l.edit("missing", |_| {}).is_err());
        let again = SeriesList::load_from(&root).unwrap();
        assert_eq!(again.get("nj").unwrap().game.as_deref(), Some("eq"));
        assert!(again.get("other").is_none());
    }

    #[test]
    fn counter_only_moves_up() {
        let (_t, root) = lib();
        let mut l = SeriesList::load_from(&root).unwrap();
        l.add(nj()).unwrap();
        assert!(l.record_completed("nj", 2, Some("/t/ep02.kra")).unwrap());
        assert!(!l.record_completed("nj", 1, None).unwrap());
        assert!(!l.record_completed("nj", 2, None).unwrap());
        assert!(!l.record_completed("zz", 9, None).unwrap());
        let on_disk = SeriesList::load_from(&root).unwrap();
        let s = on_disk.get("nj").unwrap();
        assert_eq!(s.last_episode, 2);
        assert_eq!(s.next_episode(), 3);
        assert_eq!(s.last_episode_kra.as_deref(), Some("/t/ep02.kra"));
    }

    #[test]
    fn next_episode_is_the_larger_of_counter_and_folders() {
        let (_t, root) = lib();
        let mut l = SeriesList::load_from(&root).unwrap();
        l.add(nj()).unwrap();
        assert_eq!(l.next_episode("nj"), Some(1));
        assert_eq!(l.next_episode("zz"), None);
        let eps = root.join("nj").join(EPISODES_DIR);
        std::fs::create_dir_all(eps.join("ep007")).unwrap();
        std::fs::create_dir_all(eps.join("ep002")).unwrap();
        std::fs::create_dir_all(eps.join("notes")).unwrap();
        assert_eq!(l.highest_episode_folder("nj"), 7);
        assert_eq!(l.next_episode("nj"), Some(8));
        l.edit("nj", |s| s.last_episode = 12).unwrap();
        assert_eq!(l.next_episode("nj"), Some(13));
        let (n, dir) = l.plan_episode("nj", None).unwrap();
        assert_eq!((n, dir), (13, eps.join("ep013")));
        assert!(l.plan_episode("nj", Some(7)).is_err(), "number exists");
        assert!(l.plan_episode("nj", Some(0)).is_err());
        assert_eq!(l.plan_episode("nj", Some(3)).unwrap().0, 3);
    }

    #[test]
    fn taken_folder_gets_a_suffix_and_duplicates_are_refused() {
        let (_t, root) = lib();
        let mut l = SeriesList::load_from(&root).unwrap();
        l.add(nj()).unwrap();
        let settings = || {
            vodsmith_core::model::ProjectSettings::new(
                vodsmith_core::time::FrameRate::new(60, 1),
                1920,
                1080,
            )
        };
        let eps = root.join("nj").join(EPISODES_DIR);
        // ep001 holds episode 35.
        let (mut p, paths) = vodsmith_core::io::create(eps.join("ep001"), settings()).unwrap();
        p.metadata.episode = Some(35);
        vodsmith_core::io::save(&p, &paths).unwrap();
        assert_eq!(l.next_episode("nj"), Some(36));
        // Episode 1 is free (the project says 35) but ep001 is taken.
        let (n, dir) = l.plan_episode("nj", Some(1)).unwrap();
        assert_eq!((n, dir.clone()), (1, eps.join("ep001-2")));
        vodsmith_core::io::create(&dir, settings()).unwrap();
        let (_, dir3) = l.plan_episode("nj", Some(2)).unwrap();
        assert_eq!(dir3, eps.join("ep002"));
        // The suffixed folder still parses as folder number 1.
        assert_eq!(parse_episode_folder("ep001-2"), Some(1));
        assert_eq!(parse_episode_folder("ep001-"), None);
        assert_eq!(parse_episode_folder("ep001-x"), None);
        // 35 is taken by the project in ep001.
        let e = l.plan_episode("nj", Some(35)).unwrap_err().to_string();
        assert!(e.contains("episode 35 already exists"), "{e}");
    }

    #[test]
    fn project_finds_the_series_above_it_even_outside_the_library() {
        let (t, root) = lib();
        let mut l = SeriesList::load_from(&root).unwrap();
        l.add(nj()).unwrap();
        // Move the whole series folder to another library and point at it.
        let other = t.path().join("moved");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::rename(root.join("nj"), other.join("nj")).unwrap();
        let ep = other.join("nj").join(EPISODES_DIR).join("ep001");
        std::fs::create_dir_all(&ep).unwrap();
        // From the old (now empty) library the parent folder still resolves.
        let mut found = SeriesList::for_project_in(&root, &ep).unwrap();
        assert_eq!(found.dir_of("nj"), Some(other.join("nj").as_path()));
        assert!(found.record_completed("nj", 1, None).unwrap());
        // From the new library root it is the same series.
        let moved = SeriesList::for_project_in(&other, &ep).unwrap();
        assert_eq!(moved.series.len(), 1);
        assert_eq!(moved.get("nj").unwrap().last_episode, 1);
        // A project elsewhere resolves by id through the library only.
        let loose = t.path().join("loose");
        std::fs::create_dir_all(&loose).unwrap();
        assert!(
            SeriesList::for_project_in(&root, &loose)
                .unwrap()
                .series
                .is_empty()
        );
        assert_eq!(
            SeriesList::for_project_in(&other, &loose)
                .unwrap()
                .series
                .len(),
            1
        );
    }

    #[test]
    fn legacy_file_is_imported_once() {
        let t = tempfile::tempdir().unwrap();
        let (cfg, root) = (t.path().join("cfg"), t.path().join("lib"));
        std::fs::create_dir_all(&cfg).unwrap();
        let old = serde_json::json!({ "series": [
            { "id": "nj", "name": "NJ", "last_episode": 3 },
            { "id": "Bad Id", "name": "x" },
            { "id": "soh", "name": "Spirit of Brightvale", "game": "eq" },
        ]});
        std::fs::write(cfg.join("series.json"), old.to_string()).unwrap();
        assert_eq!(import_legacy(&cfg, &root).unwrap(), 2);
        assert!(!cfg.join("series.json").exists());
        assert!(cfg.join("series.json.imported").is_file());
        let l = SeriesList::load_from(&root).unwrap();
        assert_eq!(l.series.len(), 2);
        assert_eq!(l.get("nj").unwrap().last_episode, 3);
        // Second start: nothing to import.
        assert_eq!(import_legacy(&cfg, &root).unwrap(), 0);
        assert_eq!(SeriesList::load_from(&root).unwrap().series.len(), 2);
    }

    #[test]
    fn import_keeps_an_existing_series_folder() {
        let t = tempfile::tempdir().unwrap();
        let (cfg, root) = (t.path().join("cfg"), t.path().join("lib"));
        std::fs::create_dir_all(&cfg).unwrap();
        let mut l = SeriesList::load_from(&root).unwrap();
        l.add(nj()).unwrap();
        std::fs::write(
            cfg.join("series.json"),
            r#"{"series":[{"id":"nj","name":"Old name"}]}"#,
        )
        .unwrap();
        assert_eq!(import_legacy(&cfg, &root).unwrap(), 0);
        let l = SeriesList::load_from(&root).unwrap();
        assert_eq!(l.get("nj").unwrap().name, "Testchar's Journey");
    }

    fn episode(l: &SeriesList, n: u32, sub: &str, title: &str) -> PathBuf {
        use vodsmith_core::edit::EditCommand;
        use vodsmith_core::model::{Author, ProjectSettings};
        use vodsmith_core::session::ProjectSession;
        use vodsmith_core::time::FrameRate;
        let (_, dir) = l.plan_episode("nj", Some(n)).unwrap();
        let mut s = ProjectSession::create(
            &dir,
            ProjectSettings::new(FrameRate::new(60, 1), 1920, 1080),
        )
        .unwrap();
        let cmds = [
            EditCommand::SetEpisode {
                series: Some("nj".into()),
                episode: Some(n),
                subtitle: Some(sub.into()),
            },
            EditCommand::SetMetadata {
                title: Some(title.into()),
                description: None,
                tags: None,
            },
        ];
        for c in cmds {
            s.execute(c, Author::User, None, None).unwrap();
        }
        dir
    }

    fn title_of(dir: &Path) -> String {
        vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(dir))
            .unwrap()
            .metadata
            .title
    }

    #[test]
    fn unknown_placeholders_are_refused_on_save_but_old_records_load() {
        let (_t, root) = lib();
        let mut l = SeriesList::load_from(&root).unwrap();
        let bad = Series {
            title_pattern: Some("{ep_titel} - {series}".into()),
            ..nj()
        };
        let e = l.add(bad.clone()).unwrap_err().to_string();
        assert!(e.contains("{ep_titel}") && e.contains("{ep_title}"), "{e}");
        assert!(!root.join("nj").exists());
        // A record already on disk still loads, and other fields still save.
        write_record(&root.join("nj"), &bad).unwrap();
        let mut l = SeriesList::load_from(&root).unwrap();
        assert_eq!(l.series[0].title_pattern, bad.title_pattern);
        l.edit("nj", |s| s.last_episode = 2).unwrap();
        assert!(
            l.edit("nj", |s| s.title_pattern = Some("{x}".into()))
                .is_err()
        );
        l.edit("nj", |s| {
            s.title_pattern = Some("{title} - {series}".into())
        })
        .unwrap();
    }

    #[test]
    fn pattern_updates_list_followers_and_apply_skips_open_editors() {
        let (_t, root) = lib();
        let mut l = SeriesList::load_from(&root).unwrap();
        l.add(nj()).unwrap();
        let d1 = episode(&l, 1, "A", "Testchar's Journey #1");
        let d2 = episode(&l, 2, "B", "By hand");
        let d3 = episode(&l, 3, "C", "Testchar's Journey #3");
        let old = nj();
        let new = Series {
            title_pattern: Some("{ep_title} - {series} - {ep}".into()),
            ..nj()
        };
        let ups = pattern_updates(&l, &old, &new);
        assert_eq!(ups.iter().map(|u| u.episode).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(ups[0].to, "A - Testchar's Journey - 1");
        // Episode 3 is open in "another editor".
        let _held = vodsmith_core::session::ProjectSession::open(&d3).unwrap();
        let r = apply_pattern_updates(&ups);
        assert!(r[0].is_ok());
        assert!(
            r[1].as_ref()
                .unwrap_err()
                .to_string()
                .contains("another editor")
        );
        assert_eq!(title_of(&d1), "A - Testchar's Journey - 1");
        assert_eq!(title_of(&d2), "By hand");
        assert_eq!(title_of(&d3), "Testchar's Journey #3");
    }
}
