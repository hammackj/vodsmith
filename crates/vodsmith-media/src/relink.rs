//! Offline media and relink.
//!
//! - **State.** An asset is *online* (original exists), *offline* (original
//!   missing, proxies present) or *missing* (neither). [`media_status`] only
//!   stats files.
//! - **One refusal.** Everything that needs the original (render, proxy
//!   rebuild, transcription's audio proxy) calls [`require_originals`], so the
//!   message is the same everywhere and names the files. Playback and editing
//!   never need the original: the engine plays the proxies.
//! - **Verification.** [`verify`] decides whether a file is the asset's
//!   recording. With a stored content key the file's key must equal it.
//!   Without one (an old project whose file was missing when it was opened
//!   for the first time since schema 6), the file's cache key (size + mtime +
//!   content) must equal the stored `cache_key`, which holds for a moved file
//!   but not for a copy; anything else needs `force`.
//! - **Search.** [`plan_search`] looks for the other offline assets in the
//!   located folder(s), then in the configured media folders
//!   ([`MediaFolders`]), recursively to depth [`MAX_DEPTH`]. The walk only
//!   stats files and skips hidden folders. A file is hashed only when its
//!   name matches an offline asset's, or when its size equals the
//!   asset's stored size (a renamed recording), and at most once. Name
//!   matches are tried first. A same-size file that is not the recording is
//!   skipped silently; only name matches are reported as refused.
//!
//! The plan is data; applying it is one `Batch` of `RelinkAsset` (one undo
//! step) built by [`plan_command`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Asset, AssetId, Project};

use crate::cache::file_keys;
use crate::error::{MediaError, Result};
use crate::proxy::{proxy_dir, video_path};

/// Asset ids as `a1` strings in JSON, like everywhere else in the API.
mod asset_str {
    use serde::{Deserialize, Deserializer, Serializer};
    use vodsmith_core::model::AssetId;

    pub fn serialize<S: Serializer>(id: &AssetId, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(id)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<AssetId, D::Error> {
        let v = String::deserialize(d)?;
        v.parse().map_err(serde::de::Error::custom)
    }

    pub mod list {
        use super::*;
        pub fn serialize<S: Serializer>(ids: &[AssetId], s: S) -> Result<S::Ok, S::Error> {
            s.collect_seq(ids.iter().map(ToString::to_string))
        }
        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<AssetId>, D::Error> {
            Vec::<String>::deserialize(d)?
                .into_iter()
                .map(|v| v.parse().map_err(serde::de::Error::custom))
                .collect()
        }
    }
}

/// How deep the search goes below each folder (the folder itself is 0).
pub const MAX_DEPTH: usize = 4;

/// Extensions the search considers (lower case).
const MEDIA_EXTENSIONS: [&str; 10] = [
    "mkv", "mp4", "mov", "webm", "m4v", "avi", "ts", "flv", "mpg", "mpeg",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaState {
    /// The original exists.
    Online,
    /// The original is gone; the proxies are there, so the asset plays and edits.
    Offline,
    /// Neither the original nor the proxies.
    Missing,
}

impl MediaState {
    pub fn is_online(self) -> bool {
        self == MediaState::Online
    }
    pub fn label(self) -> &'static str {
        match self {
            MediaState::Online => "online",
            MediaState::Offline => "offline",
            MediaState::Missing => "missing",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AssetMedia {
    #[serde(with = "asset_str")]
    pub asset: AssetId,
    pub path: PathBuf,
    pub state: MediaState,
    /// The video proxy exists.
    pub has_proxy: bool,
}

/// Stat-only state of one asset.
pub fn asset_state(paths: &ProjectPaths, asset: &Asset) -> AssetMedia {
    let has_proxy = video_path(&proxy_dir(paths, &asset.cache_key)).is_file();
    let state = if asset.path.is_file() {
        MediaState::Online
    } else if has_proxy {
        MediaState::Offline
    } else {
        MediaState::Missing
    };
    AssetMedia {
        asset: asset.id,
        path: asset.path.clone(),
        state,
        has_proxy,
    }
}

/// State of every asset, in project order. Stats only.
pub fn media_status(project: &Project, paths: &ProjectPaths) -> Vec<AssetMedia> {
    project
        .assets
        .iter()
        .map(|a| asset_state(paths, a))
        .collect()
}

/// The assets that are not online.
pub fn offline_assets(project: &Project, paths: &ProjectPaths) -> Vec<AssetMedia> {
    media_status(project, paths)
        .into_iter()
        .filter(|m| !m.state.is_online())
        .collect()
}

/// A job that needs original files found some of them gone.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error(
    "cannot {what}: {} offline: {}; relink with `vodsmith relink` (or the Relink dialog)",
    if .files.len() == 1 { "the original recording is" } else { "the original recordings are" },
    names(.files)
)]
pub struct OfflineError {
    pub what: String,
    pub files: Vec<PathBuf>,
}

fn names(files: &[PathBuf]) -> String {
    files
        .iter()
        .map(|f| f.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Refuses when any of `assets` has no original file. The single place where
/// "needs the original" is decided; `what` is the verb phrase ("render",
/// "rebuild proxies").
pub fn require_originals<'a>(
    assets: impl IntoIterator<Item = &'a Asset>,
    what: &str,
) -> std::result::Result<(), OfflineError> {
    let mut files: Vec<PathBuf> = Vec::new();
    for a in assets {
        if !a.path.is_file() && !files.contains(&a.path) {
            files.push(a.path.clone());
        }
    }
    if files.is_empty() {
        Ok(())
    } else {
        Err(OfflineError {
            what: what.to_string(),
            files,
        })
    }
}

// --------------------------------------------------------------- settings

/// The user setting `media_search_dirs`
/// (`~/.config/vodsmith/media-folders.json`, or `$VODSMITH_CONFIG_DIR/...`).
/// Folders are only ever read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaFolders {
    /// `None`: not set, the default applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_search_dirs: Option<Vec<PathBuf>>,
}

impl MediaFolders {
    /// The folder searched when the setting is not set: the user's Videos
    /// folder (`XDG_VIDEOS_DIR`), when there is one.
    pub fn default_dir() -> Option<PathBuf> {
        // Isolated tests never search the user's videos.
        if crate::dirs::test_root().is_some() {
            return None;
        }
        directories::UserDirs::new()
            .and_then(|d| d.video_dir().map(Path::to_path_buf))
            .filter(|d| d.is_dir())
    }

    pub fn default_path() -> Option<PathBuf> {
        crate::dirs::config_dir().map(|d| d.join("media-folders.json"))
    }

    /// A missing file means not set.
    pub fn load(path: &Path) -> Result<MediaFolders> {
        match std::fs::read(path) {
            Ok(b) => Ok(serde_json::from_slice(&b)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(MediaFolders::default()),
            Err(e) => Err(MediaError::io(path, e)),
        }
    }

    pub fn load_default() -> Result<MediaFolders> {
        match Self::default_path() {
            Some(p) => Self::load(&p),
            None => Ok(MediaFolders::default()),
        }
    }

    /// Saves atomically (temp file, fsync, rename).
    pub fn save(&self, path: &Path) -> Result<()> {
        crate::library::write_atomic(path, &serde_json::to_vec_pretty(self)?)
    }

    /// The folders to search: the setting, else [`Self::default_dir`].
    pub fn dirs(&self) -> Vec<PathBuf> {
        match &self.media_search_dirs {
            Some(d) => d.clone(),
            None => Self::default_dir().into_iter().collect(),
        }
    }
}

/// The configured search folders; an unreadable settings file counts as
/// not set (logged).
pub fn configured_dirs() -> Vec<PathBuf> {
    match MediaFolders::load_default() {
        Ok(f) => f.dirs(),
        Err(e) => {
            tracing::warn!("ignoring the unreadable media folders setting: {e}");
            MediaFolders::default().dirs()
        }
    }
}

// ----------------------------------------------------------- verification

/// What a file is, compared with an asset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Same recording; `by` says which key proved it.
    Same { by: &'static str },
    /// Not the asset's recording.
    Different(String),
    /// The asset has no content key and the file's cache key differs (a copy
    /// resets the mtime), so nothing proves it: needs `force`.
    Unverified(String),
}

/// Compares `(cache_key, content_key)` of a file with the asset's identity.
pub fn judge(asset: &Asset, keys: &(String, String)) -> Verdict {
    match &asset.content_key {
        Some(k) if *k == keys.1 => Verdict::Same { by: "content key" },
        Some(_) => Verdict::Different(
            "its content key differs from the recording's (not the same file)".into(),
        ),
        None if asset.cache_key == keys.0 => Verdict::Same { by: "cache key" },
        None => Verdict::Unverified(
            "the project has no content key for this recording and the file's cache key \
             differs (a copy, or a different file); use force if you are sure"
                .into(),
        ),
    }
}

/// Reads `path` and judges it against `asset`.
pub fn verify(asset: &Asset, path: &Path) -> Result<Verdict> {
    Ok(judge(asset, &file_keys(path)?))
}

// ------------------------------------------------------------------- plan

/// One accepted match.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RelinkMatch {
    #[serde(with = "asset_str")]
    pub asset: AssetId,
    pub old_path: PathBuf,
    pub new_path: PathBuf,
    /// `content key`, `cache key` or `forced`.
    pub by: String,
}

/// A candidate that was found and turned down.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RelinkRefusal {
    #[serde(with = "asset_str")]
    pub asset: AssetId,
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RelinkPlan {
    pub matches: Vec<RelinkMatch>,
    pub refused: Vec<RelinkRefusal>,
    /// Targets with no candidate at all.
    #[serde(with = "asset_str::list")]
    pub unmatched: Vec<AssetId>,
    /// Files whose keys were read (for tests and `--json`).
    pub hashed: usize,
}

impl RelinkPlan {
    /// One `Batch` of `RelinkAsset` (one undo step), or `None` when empty.
    pub fn command(&self) -> Option<EditCommand> {
        plan_command(&self.matches)
    }
}

pub fn plan_command(matches: &[RelinkMatch]) -> Option<EditCommand> {
    let mut commands: Vec<EditCommand> = matches
        .iter()
        .map(|m| EditCommand::RelinkAsset {
            asset: m.asset,
            path: m.new_path.clone(),
        })
        .collect();
    match commands.len() {
        0 => None,
        1 => commands.pop(),
        _ => Some(EditCommand::Batch { commands }),
    }
}

/// The message for a file that is not accepted as `asset`'s recording; shared
/// by `/v1/relink` and the raw edit check.
pub fn refusal_message(asset: &Asset, path: &Path, why: &str) -> String {
    format!(
        "{} is not accepted for asset {}: {why}",
        path.display(),
        asset.id
    )
}

/// Relink of one asset to one file the user named. Refuses a different file
/// unless `force`; an unverifiable one (no content key) also needs `force`.
pub fn plan_explicit(asset: &Asset, path: &Path, force: bool) -> Result<RelinkMatch> {
    let path = std::fs::canonicalize(path).map_err(|e| MediaError::io(path, e))?;
    if !path.is_file() {
        return Err(MediaError::Invalid(format!(
            "{} is not a file",
            path.display()
        )));
    }
    let by = match verify(asset, &path)? {
        Verdict::Same { by } => by.to_string(),
        Verdict::Different(why) | Verdict::Unverified(why) if !force => {
            return Err(MediaError::Invalid(refusal_message(asset, &path, &why)));
        }
        _ => "forced".to_string(),
    };
    Ok(RelinkMatch {
        asset: asset.id,
        old_path: asset.path.clone(),
        new_path: path,
        by,
    })
}

#[derive(Debug)]
struct Found {
    path: PathBuf,
    name_lower: String,
    size: u64,
}

fn is_media(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| MEDIA_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

/// Stat-only walk of `root` to [`MAX_DEPTH`]: media files in directory order
/// within each folder (sorted by name for a stable result), hidden entries
/// and symlinked folders skipped.
fn walk(root: &Path, depth: usize, out: &mut Vec<Found>) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    let mut entries: Vec<_> = rd.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.file_name());
    let mut dirs = Vec::new();
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            if depth < MAX_DEPTH {
                dirs.push(e.path());
            }
        } else if ft.is_file() && is_media(&name) {
            out.push(Found {
                path: e.path(),
                size: e.metadata().map(|m| m.len()).unwrap_or(0),
                name_lower: name.to_lowercase(),
            });
        }
    }
    for d in dirs {
        walk(&d, depth + 1, out);
    }
}

/// Finds files for `targets` (assets that are not online). Order: `first`
/// (the located folders), then `then` (the configured folders); within that,
/// the first file that verifies wins. Names are compared exactly first, then
/// ignoring case. With `force`, the first name match is taken even when it
/// does not verify.
pub fn plan_search(
    project: &Project,
    targets: &[AssetId],
    first: &[PathBuf],
    then: &[PathBuf],
    force: bool,
) -> RelinkPlan {
    plan_search_with(project, targets, first, then, force, &mut file_keys)
}

/// [`plan_search`] with the hashing injected (tests count the calls).
pub fn plan_search_with(
    project: &Project,
    targets: &[AssetId],
    first: &[PathBuf],
    then: &[PathBuf],
    force: bool,
    keys: &mut dyn FnMut(&Path) -> Result<(String, String)>,
) -> RelinkPlan {
    let mut plan = RelinkPlan::default();
    let mut found: Vec<Found> = Vec::new();
    let mut seen_roots = std::collections::HashSet::new();
    for root in first.iter().chain(then) {
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.clone());
        if seen_roots.insert(root.clone()) {
            walk(&root, 0, &mut found);
        }
    }
    let mut seen_files = std::collections::HashSet::new();
    found.retain(|f| seen_files.insert(f.path.clone()));

    let mut memo: HashMap<PathBuf, Option<(String, String)>> = HashMap::new();
    let mut taken: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for id in targets {
        let Some(asset) = project.asset(*id) else {
            continue;
        };
        let Some(file_name) = asset
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
        else {
            plan.unmatched.push(*id);
            continue;
        };
        let lower = file_name.to_lowercase();
        let mut cands: Vec<&Found> = found
            .iter()
            .filter(|f| f.name_lower == lower && !taken.contains(&f.path))
            .collect();
        // Exact-case names before case-insensitive ones; order otherwise kept.
        cands.sort_by_key(|f| {
            f.path
                .file_name()
                .is_none_or(|n| n.to_string_lossy() != file_name)
        });
        let name_cands = cands.len();
        if let Some(size) = asset.size {
            // Renamed recordings: same size, different name, after the name matches.
            cands.extend(
                found.iter().filter(|f| {
                    f.size == size && f.name_lower != lower && !taken.contains(&f.path)
                }),
            );
        }
        if cands.is_empty() {
            plan.unmatched.push(*id);
            continue;
        }
        let mut accepted = None;
        let mut refusals = Vec::new();
        for (i, c) in cands.iter().enumerate() {
            let by_name = i < name_cands;
            let k = memo.entry(c.path.clone()).or_insert_with(|| {
                plan.hashed += 1;
                match keys(&c.path) {
                    Ok(k) => Some(k),
                    Err(e) => {
                        tracing::warn!("cannot read {}: {e}", c.path.display());
                        None
                    }
                }
            });
            let Some(k) = k.as_ref() else {
                if by_name {
                    refusals.push((c.path.clone(), "cannot be read".to_string()));
                }
                continue;
            };
            match judge(asset, k) {
                Verdict::Same { by } => {
                    accepted = Some((c.path.clone(), by.to_string()));
                    break;
                }
                Verdict::Different(why) | Verdict::Unverified(why) => {
                    if by_name {
                        refusals.push((c.path.clone(), why));
                    }
                }
            }
        }
        if accepted.is_none() && force {
            accepted = cands
                .iter()
                .take(name_cands)
                .find(|c| memo.get(&c.path).is_some_and(|k| k.is_some()))
                .map(|c| (c.path.clone(), "forced".to_string()));
        }
        match accepted {
            Some((path, by)) => {
                taken.insert(path.clone());
                plan.matches.push(RelinkMatch {
                    asset: *id,
                    old_path: asset.path.clone(),
                    new_path: path,
                    by,
                });
            }
            None if name_cands == 0 => plan.unmatched.push(*id),
            None => plan
                .refused
                .extend(refusals.into_iter().map(|(path, reason)| RelinkRefusal {
                    asset: *id,
                    path,
                    reason,
                })),
        }
    }
    plan
}

/// What a relink request asks for (CLI, API and MCP share it).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RelinkRequest {
    /// With `path`: relink this one asset to that file.
    pub asset: Option<AssetId>,
    pub path: Option<PathBuf>,
    /// Folders (or a file whose folder counts) to search first for the other
    /// offline assets; the configured folders follow.
    pub search: Vec<PathBuf>,
    pub force: bool,
}

/// Plans a request against the project. `configured` are the media search
/// folders (injected; [`configured_dirs`] in production). An explicit
/// asset + path that is refused is an error; the search never errors, it
/// reports what it refused and what it did not find.
///
/// With neither asset/path nor folders, the configured folders are searched
/// for every asset that is not online.
pub fn plan_request(
    project: &Project,
    req: &RelinkRequest,
    configured: &[PathBuf],
) -> Result<RelinkPlan> {
    let mut plan = RelinkPlan::default();
    let mut skip = Vec::new();
    match (req.asset, &req.path) {
        (Some(id), Some(path)) => {
            let asset = project
                .asset(id)
                .ok_or_else(|| MediaError::Invalid(format!("unknown asset {id}")))?;
            plan.matches.push(plan_explicit(asset, path, req.force)?);
            skip.push(id);
        }
        (None, None) => {}
        _ => {
            return Err(MediaError::Invalid(
                "give both an asset and a path, or neither".into(),
            ));
        }
    }
    let targets: Vec<AssetId> = project
        .assets
        .iter()
        .filter(|a| !a.path.is_file() && !skip.contains(&a.id))
        .map(|a| a.id)
        .collect();
    let first: Vec<PathBuf> = req.search.iter().map(|p| located_dir(p)).collect();
    // `ASSET PATH` alone relinks only that asset.
    let search = !(req.asset.is_some() && req.search.is_empty());
    if search && !targets.is_empty() {
        let rest = plan_search(project, &targets, &first, configured, req.force);
        plan.hashed = rest.hashed;
        plan.matches.extend(rest.matches);
        plan.refused = rest.refused;
        plan.unmatched = rest.unmatched;
    }
    Ok(plan)
}

/// The folders to search first for a located path: the folder itself, or the
/// folder holding the file.
pub fn located_dir(p: &Path) -> PathBuf {
    if p.is_dir() {
        p.to_path_buf()
    } else {
        p.parent().map(Path::to_path_buf).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::AssetId;
    use vodsmith_core::testutil::{BROLL, GAME, project_with_assets};

    fn write(p: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, bytes).unwrap();
    }

    /// A project whose two assets point at files in `orig/` and carry the
    /// keys of those files; the originals are then moved to `moved/`.
    struct Moved {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        project: Project,
    }

    fn moved() -> Moved {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let mut project = project_with_assets();
        for (id, name, fill) in [(GAME, "game.mkv", 1u8), (BROLL, "broll.mkv", 2u8)] {
            let orig = root.join("orig").join(name);
            write(&orig, &vec![fill; 5000]);
            let (ck, content) = file_keys(&orig).unwrap();
            let a = project.assets.iter_mut().find(|a| a.id == id).unwrap();
            a.path = orig.clone();
            a.cache_key = ck;
            a.content_key = Some(content);
            std::fs::rename(&orig, root.join("new").join(name).tap_dir()).unwrap();
        }
        Moved {
            _tmp: tmp,
            root,
            project,
        }
    }

    trait TapDir {
        fn tap_dir(self) -> PathBuf;
    }
    impl TapDir for PathBuf {
        fn tap_dir(self) -> PathBuf {
            std::fs::create_dir_all(self.parent().unwrap()).unwrap();
            self
        }
    }

    #[test]
    fn states_online_offline_missing() {
        let m = moved();
        let paths = ProjectPaths::new(m.root.join("proj"));
        let a = m.project.asset(GAME).unwrap().clone();
        assert_eq!(asset_state(&paths, &a).state, MediaState::Missing);
        let dir = proxy_dir(&paths, &a.cache_key);
        write(&video_path(&dir), b"x");
        assert_eq!(asset_state(&paths, &a).state, MediaState::Offline);
        write(&a.path, b"y");
        assert_eq!(asset_state(&paths, &a).state, MediaState::Online);
    }

    #[test]
    fn require_originals_names_every_missing_file() {
        let m = moved();
        let err = require_originals(m.project.assets.iter(), "render").unwrap_err();
        assert_eq!(err.files.len(), 2);
        let msg = err.to_string();
        assert!(msg.starts_with("cannot render:"), "{msg}");
        assert!(
            msg.contains("game.mkv") && msg.contains("broll.mkv"),
            "{msg}"
        );
        assert!(require_originals(std::iter::empty(), "render").is_ok());
    }

    #[test]
    fn search_finds_moved_files_and_hashes_only_name_matches() {
        let mut m = moved();
        // Decoys: other names, hidden folders, too deep, wrong extension.
        write(&m.root.join("new/other.mkv"), &vec![9u8; 5000]);
        write(&m.root.join("new/.Trash-1000/game.mkv"), &vec![1u8; 5000]);
        write(&m.root.join("new/a/b/c/d/e/game.mkv"), &vec![1u8; 5000]);
        write(&m.root.join("new/notes.txt"), b"hi");
        let mut hashed = Vec::new();
        let targets = [GAME, BROLL];
        let plan = plan_search_with(
            &m.project,
            &targets,
            &[m.root.join("new")],
            &[],
            false,
            &mut |p| {
                hashed.push(p.to_path_buf());
                file_keys(p)
            },
        );
        assert_eq!(plan.matches.len(), 2, "{plan:?}");
        assert_eq!(plan.matches[0].new_path, m.root.join("new/game.mkv"));
        assert_eq!(plan.matches[0].by, "content key");
        assert_eq!(hashed.len(), 2, "{hashed:?}"); // not other.mkv, not hidden, not deep
        assert!(plan.unmatched.is_empty() && plan.refused.is_empty());

        // The plan is one batch; applying it changes only the paths.
        let cmd = plan.command().unwrap();
        let before = m.project.clone();
        cmd.apply(&mut m.project).unwrap();
        let (a, b) = (m.project.asset(GAME).unwrap(), before.asset(GAME).unwrap());
        assert_eq!(
            (&a.cache_key, &a.content_key),
            (&b.cache_key, &b.content_key)
        );
        assert_ne!(a.path, b.path);
    }

    #[test]
    fn search_order_prefers_the_located_folder() {
        let m = moved();
        // The same recording in two places: the located one wins.
        write(&m.root.join("near/game.mkv"), &vec![1u8; 5000]);
        let plan = plan_search(
            &m.project,
            &[GAME],
            &[m.root.join("near")],
            &[m.root.join("new")],
            false,
        );
        assert_eq!(plan.matches[0].new_path, m.root.join("near/game.mkv"));
        let plan = plan_search(
            &m.project,
            &[GAME],
            &[],
            &[m.root.join("new"), m.root.join("near")],
            false,
        );
        assert_eq!(plan.matches[0].new_path, m.root.join("new/game.mkv"));
    }

    #[test]
    fn same_name_different_bytes_is_refused_unless_forced() {
        let m = moved();
        let other = m.root.join("other");
        write(&other.join("game.mkv"), &vec![7u8; 5000]); // same name and size
        let plan = plan_search(
            &m.project,
            &[GAME],
            std::slice::from_ref(&other),
            &[],
            false,
        );
        assert!(plan.matches.is_empty());
        assert_eq!(plan.refused.len(), 1);
        assert!(plan.refused[0].reason.contains("content key"));
        let forced = plan_search(&m.project, &[GAME], std::slice::from_ref(&other), &[], true);
        assert_eq!(forced.matches[0].by, "forced");

        let a = m.project.asset(GAME).unwrap();
        let err = plan_explicit(a, &other.join("game.mkv"), false).unwrap_err();
        assert!(err.to_string().contains("not accepted"), "{err}");
        assert_eq!(
            plan_explicit(a, &other.join("game.mkv"), true).unwrap().by,
            "forced"
        );
        let ok = plan_explicit(a, &m.root.join("new/game.mkv"), false).unwrap();
        assert_eq!(ok.by, "content key");
    }

    #[test]
    fn assets_without_a_content_key_need_the_cache_key_or_force() {
        let mut m = moved();
        for a in &mut m.project.assets {
            a.content_key = None;
        }
        // A pure move keeps the mtime, so the cache key still matches.
        let plan = plan_search(&m.project, &[GAME], &[m.root.join("new")], &[], false);
        assert_eq!(plan.matches[0].by, "cache key", "{plan:?}");
        // A copy with another mtime does not.
        let copy = m.root.join("copy/game.mkv");
        write(&copy, &vec![1u8; 5000]);
        std::fs::File::options()
            .write(true)
            .open(&copy)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(90))
            .unwrap();
        let a = m.project.asset(GAME).unwrap();
        let err = plan_explicit(a, &copy, false).unwrap_err().to_string();
        assert!(err.contains("force"), "{err}");
        assert_eq!(plan_explicit(a, &copy, true).unwrap().by, "forced");
    }

    #[test]
    fn renamed_files_are_found_by_size_and_hashed_once() {
        let mut m = moved();
        for a in &mut m.project.assets {
            a.size = Some(5000);
        }
        // The recordings were renamed; a decoy has the same size and other bytes,
        // another file has another size.
        std::fs::rename(m.root.join("new/game.mkv"), m.root.join("new/x1.mkv")).unwrap();
        std::fs::rename(m.root.join("new/broll.mkv"), m.root.join("new/x2.mkv")).unwrap();
        write(&m.root.join("new/decoy.mkv"), &vec![8u8; 5000]);
        write(&m.root.join("new/big.mkv"), &vec![1u8; 6000]);
        let mut hashed = Vec::new();
        let plan = plan_search_with(
            &m.project,
            &[GAME, BROLL],
            &[m.root.join("new")],
            &[],
            false,
            &mut |p| {
                hashed.push(p.to_path_buf());
                file_keys(p)
            },
        );
        assert_eq!(plan.matches.len(), 2, "{plan:?}");
        assert_eq!(plan.matches[0].new_path, m.root.join("new/x1.mkv"));
        assert_eq!(plan.matches[1].new_path, m.root.join("new/x2.mkv"));
        assert_eq!(plan.matches[0].by, "content key");
        // Never the other size, and nothing twice.
        let mut sorted = hashed.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), hashed.len(), "{hashed:?}");
        assert_eq!(plan.hashed, hashed.len());
        assert!(!hashed.contains(&m.root.join("new/big.mkv")));
        assert!(plan.refused.is_empty() && plan.unmatched.is_empty());
    }

    #[test]
    fn same_size_other_content_is_not_relinked() {
        let mut m = moved();
        m.project
            .assets
            .iter_mut()
            .for_each(|a| a.size = Some(5000));
        let dir = m.root.join("only");
        write(&dir.join("renamed.mkv"), &vec![9u8; 5000]);
        let plan = plan_search(&m.project, &[GAME], std::slice::from_ref(&dir), &[], false);
        assert!(
            plan.matches.is_empty() && plan.refused.is_empty(),
            "{plan:?}"
        );
        assert_eq!(plan.unmatched, vec![GAME]);
        assert_eq!(plan.hashed, 1);
        // Force only applies to name matches.
        let plan = plan_search(&m.project, &[GAME], &[dir], &[], true);
        assert!(plan.matches.is_empty());
    }

    #[test]
    fn without_a_stored_size_renames_are_not_hashed() {
        let m = moved();
        let plan = plan_search(&m.project, &[GAME], &[], &[m.root.join("new")], false);
        assert_eq!(plan.matches.len(), 1);
        std::fs::rename(m.root.join("new/game.mkv"), m.root.join("new/z.mkv")).unwrap();
        let plan = plan_search(&m.project, &[GAME], &[], &[m.root.join("new")], false);
        assert!(plan.matches.is_empty() && plan.hashed == 0);
    }

    #[test]
    fn media_folders_default_and_setting() {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("media-folders.json");
        let f = MediaFolders::load(&path).unwrap();
        assert!(f.media_search_dirs.is_none());
        let set = MediaFolders {
            media_search_dirs: Some(vec![t.path().to_path_buf()]),
        };
        set.save(&path).unwrap();
        let back = MediaFolders::load(&path).unwrap();
        assert_eq!(back.dirs(), vec![t.path().to_path_buf()]);
        // An empty list switches the default off.
        let none = MediaFolders {
            media_search_dirs: Some(vec![]),
        };
        assert!(none.dirs().is_empty());
    }

    #[test]
    fn unknown_ids_are_ignored() {
        let m = moved();
        let plan = plan_search(&m.project, &[AssetId(99)], &[], &[], false);
        assert_eq!(plan, RelinkPlan::default());
    }
}
