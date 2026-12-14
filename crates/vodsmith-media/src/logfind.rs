//! Finding the game log of a recording (EverQuest and EverQuest Legends;
//! feature `eq-logs`).
//!
//! Two parts:
//!
//! - [`LogFolders`], the user setting "where does each game write its logs"
//!   (`~/.config/vodsmith/log-folders.json`, or `$VODSMITH_CONFIG_DIR`), with
//!   the games' install folders in the standard Wine prefix as defaults when
//!   they exist. Folders are only ever read.
//! - [`find_logs`], which scans a folder's `eqlog_*.txt` files and returns
//!   those with lines inside a wall-clock window. It reads the first line
//!   and the end of each file, then bisects (see [`crate::logslice`]), so a
//!   folder of 400 MB logs scans in milliseconds.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vodsmith_core::model::Asset;

use crate::eqlogs::identity_from_log_path;
use crate::error::{MediaError, Result};
use crate::gamelog::LogTime;
use crate::logevents::{Anchor, anchor_for_asset};
use crate::logslice;

/// A game whose logs VODsmith can read; the id doubles as the parser id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogGame {
    /// EverQuest.
    Eq,
    /// EverQuest Legends.
    Eql,
}

impl LogGame {
    pub const ALL: [LogGame; 2] = [LogGame::Eq, LogGame::Eql];

    /// `eq` or `eql`: also the `LogAttachment::parser_id`.
    pub fn id(self) -> &'static str {
        match self {
            LogGame::Eq => "eq",
            LogGame::Eql => "eql",
        }
    }

    pub fn parse(s: &str) -> Option<LogGame> {
        match s.trim().to_ascii_lowercase().as_str() {
            "eq" | "everquest" => Some(LogGame::Eq),
            "eql" | "legends" | "everquest-legends" | "everquestlegends" => Some(LogGame::Eql),
            _ => None,
        }
    }

    /// Where the Daybreak launcher puts the game's logs in the standard Wine
    /// prefix (`$WINEPREFIX`, else `~/.wine`). Other setups (CrossOver
    /// bottles, Lutris, Steam/Proton prefixes) set the folder instead.
    pub fn default_dir(self) -> PathBuf {
        let install = match self {
            LogGame::Eq => "EverQuest",
            LogGame::Eql => "EverQuest Legends",
        };
        wine_prefix()
            .join("drive_c/users/Public/Daybreak Game Company/Installed Games")
            .join(install)
            .join("Logs")
    }
}

/// The standard Wine prefix: `$WINEPREFIX`, else `~/.wine`.
fn wine_prefix() -> PathBuf {
    if let Some(p) = std::env::var_os("WINEPREFIX").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    directories::BaseDirs::new()
        .map(|d| d.home_dir().to_path_buf())
        .unwrap_or_default()
        .join(".wine")
}

impl std::str::FromStr for LogGame {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<LogGame, String> {
        LogGame::parse(s).ok_or_else(|| format!("unknown game {s:?}: expected eq or eql"))
    }
}

/// The log folder per game, keyed by parser id ([`LogGame::id`]). A game with
/// no folder set uses [`LogGame::default_dir`] when that exists. On disk it is
/// a JSON object of id to folder (`{"eq": "...", "eql": "..."}`); ids this
/// build does not know are kept.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "BTreeMap<String, Option<PathBuf>>")]
pub struct LogFolders(BTreeMap<String, PathBuf>);

/// A `null` folder (allowed by the old `{eq, eql}` struct) means not set.
impl From<BTreeMap<String, Option<PathBuf>>> for LogFolders {
    fn from(m: BTreeMap<String, Option<PathBuf>>) -> LogFolders {
        LogFolders(m.into_iter().filter_map(|(k, v)| Some((k, v?))).collect())
    }
}

impl LogFolders {
    /// `~/.config/vodsmith/log-folders.json`, or `$VODSMITH_CONFIG_DIR/log-folders.json`.
    pub fn default_path() -> Option<PathBuf> {
        crate::dirs::config_dir().map(|d| d.join("log-folders.json"))
    }

    /// A missing file means no folders set (the defaults apply).
    pub fn load(path: &Path) -> Result<LogFolders> {
        match std::fs::read(path) {
            Ok(b) => Ok(serde_json::from_slice(&b)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(LogFolders::default()),
            Err(e) => Err(MediaError::io(path, e)),
        }
    }

    pub fn load_default() -> Result<LogFolders> {
        match Self::default_path() {
            Some(p) => Self::load(&p),
            None => Ok(LogFolders::default()),
        }
    }

    /// Saves atomically (temp file, fsync, rename).
    pub fn save(&self, path: &Path) -> Result<()> {
        crate::library::write_atomic(path, &serde_json::to_vec_pretty(self)?)
    }

    /// What the user set, if anything.
    pub fn configured(&self, game: LogGame) -> Option<&Path> {
        self.0.get(game.id()).map(PathBuf::as_path)
    }

    pub fn set(&mut self, game: LogGame, dir: Option<PathBuf>) {
        match dir {
            Some(d) => self.0.insert(game.id().to_string(), d),
            None => self.0.remove(game.id()),
        };
    }

    /// The folder to scan: the user's setting, else the default when it exists.
    pub fn folder(&self, game: LogGame) -> Option<PathBuf> {
        self.configured(game)
            .map(Path::to_path_buf)
            .or_else(|| Some(game.default_dir()).filter(|d| d.is_dir()))
    }
}

/// A log whose lines fall inside a window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LogCandidate {
    pub path: PathBuf,
    pub character: Option<String>,
    pub server: Option<String>,
    /// Time of the log's first and last line.
    pub first: LogTime,
    pub last: LogTime,
    /// Bytes of the log inside the window (what a parse would read).
    pub window_bytes: u64,
}

/// `eqlog_*.txt` files of `dir` with at least one timestamped line in
/// `from..=to`, sorted by file name. Does not recurse.
pub fn find_logs(dir: &Path, from: LogTime, to: LogTime) -> Result<Vec<LogCandidate>> {
    let rd = std::fs::read_dir(dir).map_err(|e| MediaError::io(dir, e))?;
    let mut paths: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("eqlog_") && n.ends_with(".txt"))
        })
        .collect();
    paths.sort();
    let mut out = Vec::new();
    for path in paths {
        let Some((first, last)) = logslice::time_span(&path)? else {
            continue;
        };
        if last < from || first > to {
            continue;
        }
        let (start, end) = logslice::slice_range(&path, from, to)?;
        if end == start {
            continue; // the log spans the window but has no line inside it
        }
        let (character, server) = match identity_from_log_path(&path) {
            Some((c, s)) => (Some(c), Some(s)),
            None => (None, None),
        };
        out.push(LogCandidate {
            path,
            character,
            server,
            first,
            last,
            window_bytes: end - start,
        });
    }
    Ok(out)
}

/// The wall-clock window of an asset: its anchor and the log times it spans.
pub fn asset_window(asset: &Asset) -> Option<(Anchor, LogTime, LogTime)> {
    let anchor = anchor_for_asset(asset)?;
    let end = anchor.local_secs + asset.duration.0 / 1_000_000_000;
    Some((anchor, LogTime(anchor.local_secs), LogTime(end)))
}

/// Candidates for one asset in a game's folder, optionally limited to one
/// character (case-insensitive). `Ok(None)` when no folder is known for the game.
pub fn find_for_asset(
    folders: &LogFolders,
    game: LogGame,
    asset: &Asset,
    character: Option<&str>,
) -> Result<Option<Vec<LogCandidate>>> {
    let Some(dir) = folders.folder(game) else {
        return Ok(None);
    };
    let Some((_, from, to)) = asset_window(asset) else {
        return Ok(Some(Vec::new()));
    };
    let mut found = find_logs(&dir, from, to)?;
    if let Some(c) = character {
        found.retain(|f| {
            f.character
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(c))
        });
    }
    Ok(Some(found))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: i64 = 86_400 * 20_749; // 2026-10-23

    fn write_log(dir: &Path, name: &str, from_h: i64, to_h: i64) {
        let mut text = String::new();
        for m in (from_h * 60..to_h * 60).step_by(5) {
            text += &format!("[Fri Oct 23 {:02}:{:02}:00 2026] a line\n", m / 60, m % 60);
        }
        std::fs::write(dir.join(name), text).unwrap();
    }

    #[test]
    fn game_names() {
        assert_eq!(LogGame::parse("EQL"), Some(LogGame::Eql));
        assert_eq!(LogGame::parse("eq"), Some(LogGame::Eq));
        assert_eq!(LogGame::parse("wow"), None);
        assert!(
            LogGame::Eql
                .default_dir()
                .ends_with("EverQuest Legends/Logs")
        );
    }

    #[test]
    fn folders_round_trip_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cfg/log-folders.json");
        assert_eq!(LogFolders::load(&file).unwrap(), LogFolders::default());
        let mut f = LogFolders::default();
        f.set(LogGame::Eq, Some(dir.path().to_path_buf()));
        f.save(&file).unwrap();
        let g = LogFolders::load(&file).unwrap();
        assert_eq!(g.folder(LogGame::Eq).as_deref(), Some(dir.path()));
        assert_eq!(g.configured(LogGame::Eql), None);
    }

    #[test]
    fn folders_file_format_is_an_object_by_game_id() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("log-folders.json");
        std::fs::write(
            &file,
            r#"{"eq": "/path/to/eq", "eql": "/path/to/eql", "other": "/x", "none": null}"#,
        )
        .unwrap();
        let mut f = LogFolders::load(&file).unwrap();
        assert_eq!(f.configured(LogGame::Eq), Some(Path::new("/path/to/eq")));
        assert_eq!(f.configured(LogGame::Eql), Some(Path::new("/path/to/eql")));
        f.set(LogGame::Eq, None);
        assert_eq!(
            serde_json::to_value(&f).unwrap(),
            serde_json::json!({"eql": "/path/to/eql", "other": "/x"})
        );
        assert_eq!(serde_json::to_string(&LogFolders::default()).unwrap(), "{}");
    }

    #[test]
    fn finds_logs_covering_a_window() {
        let dir = tempfile::tempdir().unwrap();
        write_log(dir.path(), "eqlog_Alice_srv.txt", 10, 14);
        write_log(dir.path(), "eqlog_Bob_srv.txt", 12, 18);
        write_log(dir.path(), "eqlog_Cleo_srv.txt", 1, 3);
        std::fs::write(
            dir.path().join("notes.txt"),
            "[Fri Oct 23 12:00:00 2026] x\n",
        )
        .unwrap();
        let at = |h: i64, m: i64| LogTime(DAY + h * 3600 + m * 60);

        let names = |from, to| -> Vec<String> {
            find_logs(dir.path(), from, to)
                .unwrap()
                .into_iter()
                .map(|c| c.character.unwrap())
                .collect()
        };
        assert_eq!(names(at(12, 30), at(13, 0)), ["Alice", "Bob"]);
        assert_eq!(names(at(15, 0), at(16, 0)), ["Bob"]);
        assert_eq!(names(at(5, 0), at(6, 0)), Vec::<String>::new());
        // Straddling the start of a log counts; ending before it does not.
        assert_eq!(names(at(9, 0), at(10, 30)), ["Alice"]);
        assert_eq!(names(at(9, 0), at(9, 59)), Vec::<String>::new());
        // Inside the span of a log but between two lines: no line in the window.
        assert_eq!(names(at(11, 1), at(11, 4)), Vec::<String>::new());
    }
}
