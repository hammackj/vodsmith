//! Project file I/O: directory layout, atomic save, load with migrations.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::model::{CURRENT_SCHEMA_VERSION, Project, ProjectSettings};

const PROJECT_STEM: &str = "project";
const STATE_DIR: &str = ".vodsmith";
const RECORD_SUFFIX: &str = ".vodsmith.json";

/// Names from before the rename to VODsmith (the app was called Cutline).
/// A folder made with them keeps them for good: nothing on disk is moved,
/// and an older build can still open it.
const LEGACY_STATE_DIR: &str = ".cutline";
const LEGACY_RECORD_SUFFIX: &str = ".cutline.json";

/// A folder's record file `<stem>.vodsmith.json` (`project`, `series`,
/// `video`, `outro`), or the legacy `<stem>.cutline.json` when only that one
/// exists. Write to the path this returns, so a legacy folder stays legacy.
pub fn record_file(dir: &Path, stem: &str) -> PathBuf {
    let new = dir.join(format!("{stem}{RECORD_SUFFIX}"));
    let old = dir.join(format!("{stem}{LEGACY_RECORD_SUFFIX}"));
    if !new.exists() && old.exists() {
        old
    } else {
        new
    }
}

/// Whether `dir` has a `<stem>` record file under either name.
pub fn has_record_file(dir: &Path, stem: &str) -> bool {
    record_file(dir, stem).is_file()
}

/// Whether `name` is a record file name for `<stem>` (either spelling).
pub fn is_record_file_name(name: &std::ffi::OsStr, stem: &str) -> bool {
    name.to_str().is_some_and(|n| {
        n.strip_prefix(stem)
            .is_some_and(|rest| rest == RECORD_SUFFIX || rest == LEGACY_RECORD_SUFFIX)
    })
}

/// Whether `name` is the name of a project's state folder (`.vodsmith`, or
/// the legacy `.cutline`).
pub fn is_state_dir_name(name: &std::ffi::OsStr) -> bool {
    name == STATE_DIR || name == LEGACY_STATE_DIR
}

/// Everything that can go wrong reading or writing a project.
#[derive(Debug, thiserror::Error)]
pub enum IoError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid project JSON in {path}: {source}")]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("project file has no integer schema_version")]
    MissingSchemaVersion,
    #[error(
        "project was saved by a newer VODsmith (schema version {found}, this build supports up to {supported})"
    )]
    NewerSchema { found: u32, supported: u32 },
    #[error("no migration from schema version {from}")]
    NoMigration { from: u32 },
    #[error("migration from schema version {from} failed: {message}")]
    Migration { from: u32, message: String },
    #[error("a project already exists at {0}")]
    AlreadyExists(PathBuf),
    #[error("invalid project: {0}")]
    Invalid(String),
}

fn io_err(path: &Path) -> impl FnOnce(std::io::Error) -> IoError + '_ {
    move |source| IoError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// File names a video proxy can have in `<proxies>/<key>/`, newest format
/// first: `video.mp4` (H.264) and the legacy MJPEG `video.mov`.
pub const VIDEO_PROXY_FILES: [&str; 2] = ["video.mp4", "video.mov"];

/// The one place that decides where the video proxy of a recording is: the
/// first of [`VIDEO_PROXY_FILES`] that exists in `dir`, else `None`.
pub fn find_video_proxy(dir: &Path) -> Option<PathBuf> {
    VIDEO_PROXY_FILES
        .iter()
        .map(|n| dir.join(n))
        .find(|p| p.is_file())
}

/// Whether `uri_or_path` names a video proxy of the recording `key`
/// (`.../<key>/video.mp4` or `.../<key>/video.mov`).
pub fn is_video_proxy_path(uri_or_path: &str, key: &str) -> bool {
    VIDEO_PROXY_FILES
        .iter()
        .any(|n| uri_or_path.ends_with(&format!("/{key}/{n}")))
}

/// Resolves every path in a project directory. Nothing else in the
/// codebase should hard-code these names.
///
/// A project is `project.vodsmith.json` plus a `.vodsmith/` state folder.
/// A legacy project (made before the rename: `project.cutline.json` or a
/// `.cutline/` folder, and neither new name) keeps `project.cutline.json`
/// and `.cutline/` for everything, for good; it is never moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectPaths {
    root: PathBuf,
    legacy: bool,
}

impl ProjectPaths {
    pub fn new(root: impl Into<PathBuf>) -> ProjectPaths {
        let root = root.into();
        let legacy = Self::detect_legacy(&root);
        ProjectPaths { root, legacy }
    }

    fn detect_legacy(root: &Path) -> bool {
        if root.join(format!("{PROJECT_STEM}{RECORD_SUFFIX}")).exists()
            || root.join(STATE_DIR).exists()
        {
            return false;
        }
        root.join(format!("{PROJECT_STEM}{LEGACY_RECORD_SUFFIX}"))
            .is_file()
            || root.join(LEGACY_STATE_DIR).is_dir()
    }

    /// Whether `dir` holds a project, under either name.
    pub fn is_project(dir: &Path) -> bool {
        ProjectPaths::new(dir).project_file().is_file()
    }

    /// Whether this project uses the pre-rename names (`project.cutline.json`,
    /// `.cutline/`).
    pub fn is_legacy(&self) -> bool {
        self.legacy
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `<dir>/project.vodsmith.json` (`project.cutline.json` in a legacy
    /// project).
    pub fn project_file(&self) -> PathBuf {
        let suffix = if self.legacy {
            LEGACY_RECORD_SUFFIX
        } else {
            RECORD_SUFFIX
        };
        self.root.join(format!("{PROJECT_STEM}{suffix}"))
    }

    /// The temp file `save` writes before renaming over the project file.
    pub fn project_tmp_file(&self) -> PathBuf {
        let mut name = self.project_file().into_os_string();
        name.push(".tmp");
        PathBuf::from(name)
    }

    /// `<dir>/.vodsmith` (`.cutline` in a legacy project): everything the
    /// app keeps about the project besides the project file.
    pub fn state_dir(&self) -> PathBuf {
        self.root.join(if self.legacy {
            LEGACY_STATE_DIR
        } else {
            STATE_DIR
        })
    }

    /// The unfinished background jobs, rewritten atomically.
    pub fn jobs_file(&self) -> PathBuf {
        self.state_dir().join("jobs.json")
    }

    pub fn cache_db(&self) -> PathBuf {
        self.state_dir().join("cache.db")
    }

    /// Per-episode editor state that is not part of the project (dismissed
    /// notices and the like): `.vodsmith/ui-state.json`.
    pub fn ui_state_file(&self) -> PathBuf {
        self.state_dir().join("ui-state.json")
    }

    pub fn proxies_dir(&self) -> PathBuf {
        self.state_dir().join("proxies")
    }

    pub fn exports_dir(&self) -> PathBuf {
        self.state_dir().join("exports")
    }

    /// Lock file holding pid and port (decision Q13).
    pub fn lock_file(&self) -> PathBuf {
        self.state_dir().join("lock")
    }

    /// The undo journal (see `journal`).
    pub fn journal_file(&self) -> PathBuf {
        self.state_dir().join("journal.jsonl")
    }

    /// Where a journal that no longer matches the project is moved to.
    pub fn stale_journal_file(&self, timestamp_ms: i64) -> PathBuf {
        self.state_dir()
            .join(format!("journal.{timestamp_ms}.stale.jsonl"))
    }
}

/// Creates the directory layout and an empty project, and saves it.
/// Fails if a project file already exists there.
pub fn create(
    dir: impl Into<PathBuf>,
    settings: ProjectSettings,
) -> Result<(Project, ProjectPaths), IoError> {
    let paths = ProjectPaths::new(dir);
    if paths.project_file().exists() {
        return Err(IoError::AlreadyExists(paths.project_file()));
    }
    for d in [paths.proxies_dir(), paths.exports_dir()] {
        fs::create_dir_all(&d).map_err(io_err(&d))?;
    }
    let project = Project::new(settings);
    save(&project, &paths)?;
    Ok((project, paths))
}

/// Saves atomically: write a temp file, fsync it, rename over the target,
/// fsync the directory. A crash at any point leaves either the old or the new
/// file, never a truncated one.
pub fn save(project: &Project, paths: &ProjectPaths) -> Result<(), IoError> {
    write_tmp(project, paths)?;
    commit_tmp(paths)
}

/// First half of [`save`]: the temp file is complete and synced, the real
/// project file is untouched. Split out so tests can simulate a crash here.
fn write_tmp(project: &Project, paths: &ProjectPaths) -> Result<(), IoError> {
    let tmp = paths.project_tmp_file();
    let mut stored = project.clone();
    for asset in &mut stored.assets {
        if let Ok(rel) = asset.path.strip_prefix(paths.root()) {
            asset.path = rel.to_path_buf();
        }
    }
    for log in &mut stored.logs {
        if let Ok(rel) = log.path.strip_prefix(paths.root()) {
            log.path = rel.to_path_buf();
        }
    }
    let mut json = serde_json::to_string_pretty(&stored).map_err(|source| IoError::Json {
        path: tmp.clone(),
        source,
    })?;
    json.push('\n');
    crate::atomic::write_synced(&tmp, json.as_bytes()).map_err(atomic_err)
}

/// Second half of [`save`].
fn commit_tmp(paths: &ProjectPaths) -> Result<(), IoError> {
    crate::atomic::commit(&paths.project_tmp_file(), &paths.project_file()).map_err(atomic_err)
}

fn atomic_err((path, source): crate::atomic::Failed) -> IoError {
    IoError::Io { path, source }
}

/// Loads a project, migrating older schema versions and resolving relative
/// asset paths against the project directory.
pub fn load(paths: &ProjectPaths) -> Result<Project, IoError> {
    let file = paths.project_file();
    let text = fs::read_to_string(&file).map_err(io_err(&file))?;
    let mut project = parse_project(&text, CURRENT_SCHEMA_VERSION, MIGRATIONS, &file)?;
    for asset in &mut project.assets {
        if asset.path.is_relative() {
            asset.path = paths.root().join(&asset.path);
        }
    }
    for log in &mut project.logs {
        if log.path.is_relative() {
            log.path = paths.root().join(&log.path);
        }
    }
    Ok(project)
}

/// Upgrades one schema version: takes the JSON of version `N`, returns `N + 1`.
/// The error string ends up in [`IoError::Migration`].
pub type MigrationFn = fn(Value) -> Result<Value, String>;

/// Schema 1 -> 2: projects gain an empty `logs` list.
fn v1_to_v2(mut v: Value) -> Result<Value, String> {
    let obj = v.as_object_mut().ok_or("project is not an object")?;
    obj.entry("logs")
        .or_insert_with(|| Value::Array(Vec::new()));
    Ok(v)
}

/// Schema 2 -> 3: every clip gains `content` (`media`).
fn v2_to_v3(mut v: Value) -> Result<Value, String> {
    let obj = v.as_object_mut().ok_or("project is not an object")?;
    if let Some(Value::Array(clips)) = obj.get_mut("clips") {
        for clip in clips {
            let c = clip.as_object_mut().ok_or("clip is not an object")?;
            c.entry("content")
                .or_insert_with(|| serde_json::json!({ "kind": "media" }));
        }
    }
    Ok(v)
}

/// Schema 3 -> 4: `settings.explicit`. Existing projects count as explicit,
/// so the first-recording rule (Q9) never rewrites their fps or size.
fn v3_to_v4(mut v: Value) -> Result<Value, String> {
    let obj = v.as_object_mut().ok_or("project is not an object")?;
    let settings = obj
        .get_mut("settings")
        .and_then(Value::as_object_mut)
        .ok_or("project has no settings")?;
    settings.insert("explicit".to_string(), Value::Bool(true));
    Ok(v)
}

/// Schema 4 -> 5: `metadata` gains `series`, `episode`, `subtitle`
/// (all `null`).
fn v4_to_v5(mut v: Value) -> Result<Value, String> {
    let obj = v.as_object_mut().ok_or("project is not an object")?;
    let meta = obj
        .get_mut("metadata")
        .and_then(Value::as_object_mut)
        .ok_or("project has no metadata")?;
    for key in ["series", "episode", "subtitle"] {
        meta.entry(key).or_insert(Value::Null);
    }
    Ok(v)
}

/// Schema 5 -> 6: every asset gains `content_key` and
/// `recorded_start` (both `null`). A one-time step in vodsmith-media fills
/// them in when the project is opened; core never reads media.
fn v5_to_v6(mut v: Value) -> Result<Value, String> {
    let obj = v.as_object_mut().ok_or("project is not an object")?;
    if let Some(Value::Array(assets)) = obj.get_mut("assets") {
        for asset in assets {
            let a = asset.as_object_mut().ok_or("asset is not an object")?;
            for key in ["content_key", "recorded_start"] {
                a.entry(key).or_insert(Value::Null);
            }
        }
    }
    Ok(v)
}

/// Schema 6 -> 7: the project gains an empty `transitions` list.
fn v6_to_v7(mut v: Value) -> Result<Value, String> {
    let obj = v.as_object_mut().ok_or("project is not an object")?;
    obj.entry("transitions")
        .or_insert_with(|| Value::Array(Vec::new()));
    Ok(v)
}

/// Schema 7 -> 8: the project gains an empty `shorts` list.
fn v7_to_v8(mut v: Value) -> Result<Value, String> {
    let obj = v.as_object_mut().ok_or("project is not an object")?;
    obj.entry("shorts")
        .or_insert_with(|| Value::Array(Vec::new()));
    Ok(v)
}

/// Schema 8 -> 9: the project gains an empty `effects` list.
fn v8_to_v9(mut v: Value) -> Result<Value, String> {
    let obj = v.as_object_mut().ok_or("project is not an object")?;
    obj.entry("effects")
        .or_insert_with(|| Value::Array(Vec::new()));
    Ok(v)
}

/// `(from_version, step)` pairs. Add an entry here when
/// `CURRENT_SCHEMA_VERSION` is bumped.
const MIGRATIONS: &[(u32, MigrationFn)] = &[
    (1, v1_to_v2),
    (2, v2_to_v3),
    (3, v3_to_v4),
    (4, v4_to_v5),
    (5, v5_to_v6),
    (6, v6_to_v7),
    (7, v7_to_v8),
    (8, v8_to_v9),
];

/// Runs the registered migrations from `from` up to the current version.
pub fn migrate(value: Value, from: u32) -> Result<Value, IoError> {
    migrate_with(value, from, CURRENT_SCHEMA_VERSION, MIGRATIONS)
}

/// [`migrate`] with an explicit target and registry, so tests can use a fake.
fn migrate_with(
    mut value: Value,
    from: u32,
    target: u32,
    migrations: &[(u32, MigrationFn)],
) -> Result<Value, IoError> {
    for version in from..target {
        let (_, step) = migrations
            .iter()
            .find(|(v, _)| *v == version)
            .ok_or(IoError::NoMigration { from: version })?;
        value = step(value).map_err(|message| IoError::Migration {
            from: version,
            message,
        })?;
        value["schema_version"] = Value::from(version + 1);
    }
    Ok(value)
}

fn parse_project(
    text: &str,
    supported: u32,
    migrations: &[(u32, MigrationFn)],
    path: &Path,
) -> Result<Project, IoError> {
    let json_err = |source| IoError::Json {
        path: path.to_path_buf(),
        source,
    };
    let value: Value = serde_json::from_str(text).map_err(json_err)?;
    let found = value
        .get("schema_version")
        .and_then(Value::as_u64)
        .and_then(|v| u32::try_from(v).ok())
        .ok_or(IoError::MissingSchemaVersion)?;
    if found > supported {
        return Err(IoError::NewerSchema { found, supported });
    }
    let value = migrate_with(value, found, supported, migrations)?;
    let project: Project = serde_json::from_value(value).map_err(json_err)?;
    if !project.settings.fps.is_valid() {
        return Err(IoError::Invalid("frame rate must be non-zero".into()));
    }
    // Everything the edit commands promise (valid speeds, sorted clips
    // that reference real assets and tracks, ids below `next_id`, ...):
    // a hand-edited or damaged file is refused here, not left to panic in
    // the code that trusts it.
    crate::query::check_loaded(&project)
        .map_err(|e| IoError::Invalid(format!("{}: {e}", path.display())))?;
    Ok(project)
}

/// Whether `a` and `b` are the same folder: equal as written, or both
/// exist and resolve (links, `..`) to the same place. Two different paths
/// that do not exist are not the same folder.
pub fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;
    use serde_json::json;

    #[test]
    fn same_dir_needs_both_folders_to_resolve() {
        let t = tempfile::tempdir().unwrap();
        let a = t.path().join("a");
        fs::create_dir(&a).unwrap();
        assert!(same_dir(&a, &t.path().join("a/../a")));
        assert!(same_dir(&a, &a));
        let gone1 = t.path().join("gone1");
        let gone2 = t.path().join("gone2");
        assert!(!same_dir(&gone1, &gone2), "two missing folders differ");
        assert!(!same_dir(&a, &gone1));
        assert!(same_dir(&gone1, &gone1), "the same path is the same folder");
    }

    fn tmp() -> (tempfile::TempDir, ProjectPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(dir.path());
        (dir, paths)
    }

    #[test]
    fn legacy_projects_keep_their_names() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let fresh = ProjectPaths::new(root.join("none"));
        assert!(!fresh.is_legacy());
        assert_eq!(
            fresh.project_file(),
            root.join("none/project.vodsmith.json")
        );
        assert_eq!(fresh.state_dir(), root.join("none/.vodsmith"));
        assert_eq!(
            fresh.project_tmp_file(),
            root.join("none/project.vodsmith.json.tmp")
        );

        // The old project file: everything stays under the old names.
        let old = root.join("old");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("project.cutline.json"), "{}").unwrap();
        let p = ProjectPaths::new(&old);
        assert!(p.is_legacy() && ProjectPaths::is_project(&old));
        assert_eq!(p.project_file(), old.join("project.cutline.json"));
        assert_eq!(p.project_tmp_file(), old.join("project.cutline.json.tmp"));
        assert_eq!(p.state_dir(), old.join(".cutline"));
        for f in [
            p.jobs_file(),
            p.cache_db(),
            p.ui_state_file(),
            p.proxies_dir(),
            p.exports_dir(),
            p.lock_file(),
            p.journal_file(),
        ] {
            assert!(f.starts_with(old.join(".cutline")), "{}", f.display());
        }

        // Only the old state folder (a project being set up by an older
        // build): legacy too.
        let half = root.join("half");
        fs::create_dir_all(half.join(".cutline")).unwrap();
        assert!(ProjectPaths::new(&half).is_legacy());
        assert!(!ProjectPaths::is_project(&half));

        // Both files: the new one wins.
        fs::write(old.join("project.vodsmith.json"), "{}").unwrap();
        assert!(!ProjectPaths::new(&old).is_legacy());
        assert_eq!(
            ProjectPaths::new(&old).project_file(),
            old.join("project.vodsmith.json")
        );
    }

    #[test]
    fn record_files_keep_a_legacy_name() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path();
        assert_eq!(record_file(dir, "series"), dir.join("series.vodsmith.json"));
        assert!(!has_record_file(dir, "series"));
        fs::write(dir.join("series.cutline.json"), "{}").unwrap();
        assert_eq!(record_file(dir, "series"), dir.join("series.cutline.json"));
        assert!(has_record_file(dir, "series"));
        fs::write(dir.join("series.vodsmith.json"), "{}").unwrap();
        assert_eq!(record_file(dir, "series"), dir.join("series.vodsmith.json"));
        for (name, yes) in [
            ("project.vodsmith.json", true),
            ("project.cutline.json", true),
            ("project.json", false),
            ("series.vodsmith.json", false),
        ] {
            assert_eq!(
                is_record_file_name(std::ffi::OsStr::new(name), "project"),
                yes,
                "{name}"
            );
        }
        assert!(is_state_dir_name(std::ffi::OsStr::new(".cutline")));
        assert!(is_state_dir_name(std::ffi::OsStr::new(".vodsmith")));
        assert!(!is_state_dir_name(std::ffi::OsStr::new("vodsmith")));
    }

    #[test]
    fn create_makes_layout_and_loads_back() {
        let (dir, _) = tmp();
        let (p, paths) = create(dir.path().join("proj"), testutil::settings()).unwrap();
        assert!(paths.project_file().is_file());
        assert!(paths.proxies_dir().is_dir() && paths.exports_dir().is_dir());
        assert_eq!(load(&paths).unwrap(), p);
        assert!(matches!(
            create(paths.root(), testutil::settings()),
            Err(IoError::AlreadyExists(_))
        ));
    }

    #[test]
    fn save_load_round_trip_with_asset_paths() {
        let (dir, paths) = tmp();
        let mut p = testutil::project_with_assets();
        p.assets[0].path = dir.path().join("media/inside.mkv");
        p.assets[1].path = PathBuf::from("/elsewhere/outside.mkv");
        save(&p, &paths).unwrap();

        // On disk: relative inside the project dir, absolute outside.
        let raw: Value =
            serde_json::from_str(&fs::read_to_string(paths.project_file()).unwrap()).unwrap();
        assert_eq!(raw["assets"][0]["path"], "media/inside.mkv");
        assert_eq!(raw["assets"][1]["path"], "/elsewhere/outside.mkv");
        assert!(!paths.project_tmp_file().exists());

        assert_eq!(load(&paths).unwrap(), p);
    }

    #[test]
    fn crash_before_rename_leaves_original_intact() {
        let (_dir, paths) = tmp();
        let mut p = testutil::project_with_assets();
        save(&p, &paths).unwrap();
        let original = fs::read_to_string(paths.project_file()).unwrap();

        p.metadata.title = "changed".into();
        write_tmp(&p, &paths).unwrap(); // ...then "crash" before commit_tmp
        assert!(paths.project_tmp_file().exists());
        assert_eq!(fs::read_to_string(paths.project_file()).unwrap(), original);
        assert_ne!(load(&paths).unwrap(), p);

        // A later save replaces the stale temp file.
        save(&p, &paths).unwrap();
        assert_eq!(load(&paths).unwrap(), p);
    }

    #[test]
    fn schema_2_clips_gain_media_content() {
        let mut p = testutil::project_with_assets();
        testutil::insert(
            &mut p,
            vec![testutil::clip(
                30,
                testutil::V1,
                crate::time::Ns::ZERO,
                testutil::secs(2),
            )],
        );
        let mut v = serde_json::to_value(&p).unwrap();
        v["schema_version"] = json!(2);
        v["clips"][0].as_object_mut().unwrap().remove("content");
        let migrated = migrate(v, 2).unwrap();
        assert_eq!(migrated["clips"][0]["content"], json!({"kind": "media"}));
        assert_eq!(migrated["schema_version"], json!(CURRENT_SCHEMA_VERSION));
    }

    #[test]
    fn schema_4_metadata_gains_episode_fields() {
        let mut v = serde_json::to_value(testutil::project_with_assets()).unwrap();
        let meta = v["metadata"].as_object_mut().unwrap();
        for k in ["series", "episode", "subtitle"] {
            meta.remove(k);
        }
        v["schema_version"] = json!(4);
        let migrated = migrate(v.clone(), 4).unwrap();
        assert_eq!(migrated["schema_version"], json!(CURRENT_SCHEMA_VERSION));
        assert_eq!(migrated["metadata"]["series"], Value::Null);
        // Also loads without the migration thanks to serde defaults.
        let p: Project = serde_json::from_value(migrated).unwrap();
        assert_eq!(p.metadata.series, None);
        assert_eq!(p.metadata.episode, None);
        assert_eq!(p.metadata.subtitle, None);
    }

    #[test]
    fn schema_5_assets_gain_identity_fields() {
        let mut v = serde_json::to_value(testutil::project_with_assets()).unwrap();
        for a in v["assets"].as_array_mut().unwrap() {
            let a = a.as_object_mut().unwrap();
            a.remove("content_key");
            a.remove("recorded_start");
        }
        v["schema_version"] = json!(5);
        let migrated = migrate(v, 5).unwrap();
        assert_eq!(migrated["schema_version"], json!(CURRENT_SCHEMA_VERSION));
        assert_eq!(migrated["assets"][0]["content_key"], Value::Null);
        assert_eq!(migrated["assets"][0]["recorded_start"], Value::Null);
        let p: Project = serde_json::from_value(migrated).unwrap();
        assert!(p.assets.iter().all(|a| a.content_key.is_none()));
        assert!(p.assets.iter().all(|a| a.recorded_start.is_none()));
    }

    #[test]
    fn schema_6_project_gains_transitions_and_shorts() {
        let mut v = serde_json::to_value(testutil::project_with_assets()).unwrap();
        v.as_object_mut().unwrap().remove("transitions");
        v.as_object_mut().unwrap().remove("shorts");
        v["schema_version"] = json!(6);
        let migrated = migrate(v, 6).unwrap();
        assert_eq!(migrated["schema_version"], json!(CURRENT_SCHEMA_VERSION));
        assert_eq!(migrated["transitions"], json!([]));
        assert_eq!(migrated["shorts"], json!([]));
    }

    #[test]
    fn schema_7_project_opens_unchanged_and_saves_as_8() {
        let (_dir, paths) = tmp();
        let mut v = serde_json::to_value(testutil::project_with_assets()).unwrap();
        v.as_object_mut().unwrap().remove("shorts");
        v["schema_version"] = json!(7);
        let migrated = migrate(v.clone(), 7).unwrap();
        assert_eq!(migrated["schema_version"], json!(CURRENT_SCHEMA_VERSION));
        assert_eq!(migrated["shorts"], json!([]));
        // The file on disk opens unchanged and is saved as the current schema.
        fs::write(paths.project_file(), serde_json::to_string(&v).unwrap()).unwrap();
        let p = load(&paths).unwrap();
        assert_eq!(p.schema_version, CURRENT_SCHEMA_VERSION);
        assert!(p.shorts.is_empty());
        assert_eq!(p.assets, testutil::project_with_assets().assets);
        save(&p, &paths).unwrap();
        let text = fs::read_to_string(paths.project_file()).unwrap();
        assert!(
            text.contains(&format!("\"schema_version\": {CURRENT_SCHEMA_VERSION}")),
            "{text}"
        );
        assert!(text.contains("\"shorts\": []"), "{text}");
    }

    #[test]
    fn schema_8_project_opens_unchanged_and_saves_as_9() {
        let (_dir, paths) = tmp();
        let mut v = serde_json::to_value(testutil::project_with_assets()).unwrap();
        v.as_object_mut().unwrap().remove("effects");
        v["schema_version"] = json!(8);
        let migrated = migrate(v.clone(), 8).unwrap();
        assert_eq!(migrated["schema_version"], json!(9));
        assert_eq!(migrated["effects"], json!([]));
        // The file on disk opens unchanged and is saved as schema 9.
        fs::write(paths.project_file(), serde_json::to_string(&v).unwrap()).unwrap();
        let p = load(&paths).unwrap();
        assert_eq!(p.schema_version, 9);
        assert!(p.effects.is_empty());
        assert_eq!(p.assets, testutil::project_with_assets().assets);
        save(&p, &paths).unwrap();
        let text = fs::read_to_string(paths.project_file()).unwrap();
        assert!(text.contains("\"schema_version\": 9"), "{text}");
        assert!(text.contains("\"effects\": []"), "{text}");
    }

    #[test]
    fn effects_survive_a_save_and_load() {
        use crate::edit::EditCommand;
        use crate::effect::{EffectOwner, EffectParam, EffectParams, GainParams, Key};
        use crate::testutil::{A1, clip, insert, run, secs};
        let (_dir, paths) = tmp();
        let mut p = testutil::project_with_assets();
        insert(&mut p, vec![clip(10, A1, secs(0), secs(10))]);
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Clip(crate::model::ClipId(10)),
                params: EffectParams::Gain(GainParams { gain: 0.5 }),
                index: None,
            },
        );
        let id = p.effects[0].id;
        run(
            &mut p,
            EditCommand::SetEffectKeys {
                id,
                param: EffectParam::Gain,
                keys: vec![
                    Key {
                        at: secs(0),
                        value: 1.0,
                    },
                    Key {
                        at: secs(5),
                        value: 2.0,
                    },
                ],
            },
        );
        save(&p, &paths).unwrap();
        assert_eq!(load(&paths).unwrap(), p);
        let raw = fs::read_to_string(paths.project_file()).unwrap();
        assert!(raw.contains("\"kind\": \"gain\""), "{raw}");
    }

    #[test]
    fn schema_3_settings_become_explicit() {
        let mut v = serde_json::to_value(testutil::project_with_assets()).unwrap();
        v["settings"].as_object_mut().unwrap().remove("explicit");
        v["schema_version"] = json!(3);
        let migrated = migrate(v, 3).unwrap();
        assert_eq!(migrated["schema_version"], json!(CURRENT_SCHEMA_VERSION));
        assert_eq!(migrated["settings"]["explicit"], json!(true));
    }

    const CURRENT_SCHEMA_VERSION_PLUS_ONE: u32 = CURRENT_SCHEMA_VERSION + 1;

    #[test]
    fn newer_schema_is_rejected() {
        let (_dir, paths) = tmp();
        let mut v = serde_json::to_value(testutil::project_with_assets()).unwrap();
        v["schema_version"] = json!(CURRENT_SCHEMA_VERSION + 1);
        fs::write(paths.project_file(), v.to_string()).unwrap();
        match load(&paths) {
            Err(
                e @ IoError::NewerSchema {
                    found: CURRENT_SCHEMA_VERSION_PLUS_ONE,
                    supported: CURRENT_SCHEMA_VERSION,
                },
            ) => {
                assert!(e.to_string().contains("newer VODsmith"));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn missing_or_bad_files_error() {
        let (_dir, paths) = tmp();
        assert!(matches!(load(&paths), Err(IoError::Io { .. })));
        fs::write(paths.project_file(), "{}").unwrap();
        assert!(matches!(load(&paths), Err(IoError::MissingSchemaVersion)));
        fs::write(paths.project_file(), "not json").unwrap();
        assert!(matches!(load(&paths), Err(IoError::Json { .. })));
    }

    #[test]
    fn zero_frame_rate_is_rejected() {
        let (_dir, paths) = tmp();
        let mut v = serde_json::to_value(testutil::project_with_assets()).unwrap();
        v["settings"]["fps"]["num"] = json!(0);
        fs::write(paths.project_file(), v.to_string()).unwrap();
        assert!(matches!(load(&paths), Err(IoError::Invalid(_))));
    }

    /// A file whose clips break what the edit commands promise is refused
    /// with the clip named, never loaded to panic later.
    #[test]
    fn broken_clips_ids_and_order_are_refused_on_load() {
        let (_dir, paths) = tmp();
        let mut p = testutil::project_with_assets();
        testutil::insert(
            &mut p,
            vec![
                testutil::clip(10, testutil::V1, testutil::secs(0), testutil::secs(5)),
                testutil::clip(11, testutil::V1, testutil::secs(5), testutil::secs(5)),
            ],
        );
        let good = serde_json::to_value(&p).unwrap();
        fs::write(paths.project_file(), good.to_string()).unwrap();
        load(&paths).expect("the valid project loads");
        let refused = |edit: &dyn Fn(&mut Value), what: &str| {
            let mut v = good.clone();
            edit(&mut v);
            fs::write(paths.project_file(), v.to_string()).unwrap();
            match load(&paths) {
                Err(IoError::Invalid(m)) => assert!(m.contains(what), "{what}: {m}"),
                other => panic!("{what}: {other:?}"),
            }
        };
        for (num, den) in [(1, 0), (0, 1), (100, 1), (2, 4)] {
            refused(
                &|v| v["clips"][0]["speed"] = json!({"num": num, "den": den}),
                "clip c10",
            );
        }
        refused(
            &|v| v["clips"].as_array_mut().unwrap().swap(0, 1),
            "not sorted",
        );
        refused(&|v| v["clips"][1]["asset"] = json!(999), "999");
        refused(&|v| v["clips"][1]["track"] = json!(999), "999");
        refused(&|v| v["next_id"] = json!(5), "next_id");
        refused(&|v| v["clips"][0]["duration"] = json!(-1), "clip c10");
        // A clip off the frame grid (an older short) still loads.
        let mut v = good.clone();
        v["clips"][1]["duration"] = json!(testutil::secs(5).0 + 1);
        fs::write(paths.project_file(), v.to_string()).unwrap();
        load(&paths).expect("off-grid times load");
    }

    /// Fake v0 -> v1: v0 kept the title at the top level.
    fn fake_v0_to_v1(mut v: Value) -> Result<Value, String> {
        let title = v["title"].take();
        v.as_object_mut().unwrap().remove("title");
        v["metadata"] = json!({ "title": title, "description": "", "tags": [] });
        Ok(v)
    }

    #[test]
    fn migration_hook_runs() {
        let mut expected = testutil::project_with_assets();
        expected.schema_version = 1;
        expected.metadata.title = "old title".into();
        let mut v0 = serde_json::to_value(&expected).unwrap();
        v0["schema_version"] = json!(0);
        v0.as_object_mut().unwrap().remove("metadata");
        v0["title"] = json!("old title");

        let registry: &[(u32, MigrationFn)] = &[(0, fake_v0_to_v1)];
        let got = parse_project(&v0.to_string(), 1, registry, Path::new("x")).unwrap();
        assert_eq!(got, expected);

        // Without a registered step the load fails clearly.
        assert!(matches!(
            parse_project(&v0.to_string(), 1, &[], Path::new("x")),
            Err(IoError::NoMigration { from: 0 })
        ));
    }

    #[test]
    fn failing_migration_reports_version() {
        fn boom(_: Value) -> Result<Value, String> {
            Err("nope".into())
        }
        let err = migrate_with(json!({}), 0, 1, &[(0, boom as MigrationFn)]).unwrap_err();
        assert!(matches!(err, IoError::Migration { from: 0, .. }));
    }

    #[test]
    fn current_version_migrate_is_identity() {
        let v = json!({"schema_version": CURRENT_SCHEMA_VERSION, "x": 1});
        assert_eq!(migrate(v.clone(), CURRENT_SCHEMA_VERSION).unwrap(), v);
    }

    #[test]
    fn schema_1_project_migrates_to_current() {
        let (_dir, paths) = tmp();
        let mut expected = testutil::project_with_assets();
        expected.settings.explicit = true; // migrated projects count as explicit
        let mut v1 = serde_json::to_value(&expected).unwrap();
        v1["schema_version"] = json!(1);
        v1.as_object_mut().unwrap().remove("logs");
        fs::write(paths.project_file(), v1.to_string()).unwrap();
        let loaded = load(&paths).unwrap();
        assert_eq!(loaded.schema_version, CURRENT_SCHEMA_VERSION);
        assert!(loaded.logs.is_empty());
        assert_eq!(loaded, expected);
    }
}
