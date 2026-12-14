//! Outros in the library: several outros, each a folder
//! `<library>/outros/<id>/` with its record, its VODsmith project, its
//! assets, the members exports of its roll, its renders and the current
//! render (`outro.mp4`) that videos use.
//!
//! An outro is linked to games (every series of that game) and/or to
//! series. The outro a series uses: its own choice (a linked outro, or a
//! plain video file from its assets, handled by `bookends`), else an outro
//! linked to its game, the most recently linked one when there are several.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vodsmith_core::series::{Series, check_series_id};

use crate::error::{MediaError, Result};
use crate::library::write_atomic;
use vodsmith_core::time::unix_secs as now;

/// The library folder that holds the outros.
pub const OUTROS_DIR: &str = "outros";
/// The record file inside an outro's folder.
/// (`outro.vodsmith.json`, or a legacy `outro.cutline.json` that is kept; see
/// [`vodsmith_core::io::record_file`].)
pub fn record_file(dir: &Path) -> PathBuf {
    vodsmith_core::io::record_file(dir, "outro")
}
/// The current render inside an outro's folder.
pub const CURRENT: &str = "outro.mp4";
/// Removed outros go here, under the library.
const TRASH_DIR: &str = ".trash";

fn invalid(m: impl Into<String>) -> MediaError {
    MediaError::Invalid(m.into())
}

/// One outro's record.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Outro {
    pub id: String,
    pub name: String,
    /// Games (`eq`, `ff14`, …) whose series use this outro unless they chose
    /// another.
    pub games: Vec<String>,
    /// Series (ids) linked from this outro's page.
    pub series: Vec<String>,
    /// When the game links last changed (unix seconds): with two outros on
    /// one game, the most recent wins.
    pub linked_at: u64,
}

/// The outros of a library.
#[derive(Clone, Debug)]
pub struct OutroList {
    root: PathBuf,
    pub outros: Vec<Outro>,
}

/// Which outro a series gets from a link, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Linked {
    pub id: String,
    pub name: String,
    /// Its current render, if it was rendered.
    pub file: Option<PathBuf>,
    pub via: Via,
    /// Other outros linked to the same game that lost to this one.
    pub also: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    /// The series chose it.
    Series,
    /// It is linked to the series' game.
    Game,
}

impl OutroList {
    /// The outros under `root` (none when the folder is missing). An
    /// unreadable record is skipped with a warning.
    pub fn load_from(root: &Path) -> Result<OutroList> {
        let dir = root.join(OUTROS_DIR);
        let mut outros = Vec::new();
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(OutroList {
                    root: root.to_path_buf(),
                    outros,
                });
            }
            Err(e) => return Err(MediaError::io(&dir, e)),
        };
        let mut dirs: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        dirs.sort();
        for d in dirs {
            let path = record_file(&d);
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            match serde_json::from_slice::<Outro>(&bytes) {
                Ok(o) => outros.push(o),
                Err(e) => tracing::warn!("skipping {}: {e}", path.display()),
            }
        }
        Ok(OutroList {
            root: root.to_path_buf(),
            outros,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A link time later than every other outro's, so "most recently
    /// linked" holds within one second too.
    fn next_link_stamp(&self) -> u64 {
        let latest = self.outros.iter().map(|o| o.linked_at).max().unwrap_or(0);
        now().max(latest + 1)
    }

    pub fn get(&self, id: &str) -> Option<&Outro> {
        self.outros.iter().find(|o| o.id == id)
    }

    /// `<library>/outros/<id>`.
    pub fn dir_of(&self, id: &str) -> PathBuf {
        self.root.join(OUTROS_DIR).join(id)
    }

    /// The outro's current render, if it was rendered.
    pub fn current(&self, id: &str) -> Option<PathBuf> {
        Some(self.dir_of(id).join(CURRENT)).filter(|p| p.is_file())
    }

    fn write(&self, o: &Outro) -> Result<()> {
        let dir = self.dir_of(&o.id);
        std::fs::create_dir_all(&dir).map_err(|e| MediaError::io(&dir, e))?;
        write_atomic(&record_file(&dir), &serde_json::to_vec_pretty(o)?)
    }

    /// Adds an outro (its folder and record). The id follows the series id
    /// rules and must be unused.
    pub fn add(&mut self, mut o: Outro) -> Result<()> {
        if let Some(why) = check_series_id(&o.id) {
            return Err(invalid(why));
        }
        if o.name.trim().is_empty() {
            return Err(invalid("the outro needs a name"));
        }
        if self.get(&o.id).is_some() || self.dir_of(&o.id).exists() {
            return Err(invalid(format!("an outro {:?} already exists", o.id)));
        }
        if !o.games.is_empty() {
            o.linked_at = self.next_link_stamp();
        }
        self.write(&o)?;
        self.outros.push(o);
        Ok(())
    }

    /// Changes an outro's record. Changing its games marks it as the most
    /// recently linked.
    pub fn edit(&mut self, id: &str, change: impl FnOnce(&mut Outro)) -> Result<()> {
        let i = self
            .outros
            .iter()
            .position(|o| o.id == id)
            .ok_or_else(|| invalid(format!("no outro {id:?}")))?;
        let mut work = self.outros[i].clone();
        change(&mut work);
        work.id = id.to_string();
        if work.name.trim().is_empty() {
            return Err(invalid("the outro needs a name"));
        }
        work.games.sort();
        work.games.dedup();
        work.series.sort();
        work.series.dedup();
        if work.games != self.outros[i].games {
            work.linked_at = self.next_link_stamp();
        }
        self.write(&work)?;
        self.outros[i] = work;
        Ok(())
    }

    /// Moves an outro's folder to the library's trash (never deleted
    /// outright). Returns where it went.
    pub fn remove(&mut self, id: &str) -> Result<PathBuf> {
        let i = self
            .outros
            .iter()
            .position(|o| o.id == id)
            .ok_or_else(|| invalid(format!("no outro {id:?}")))?;
        let from = self.dir_of(id);
        let trash = self.root.join(TRASH_DIR).join(OUTROS_DIR);
        std::fs::create_dir_all(&trash).map_err(|e| MediaError::io(&trash, e))?;
        let to = trash.join(format!("{id}-{}", now()));
        std::fs::rename(&from, &to).map_err(|e| MediaError::io(&from, e))?;
        self.outros.remove(i);
        Ok(to)
    }

    /// The outro `series` gets from a link: one it chose (`outro_link`),
    /// else, when it has no outro file of its own, one linked to it from an
    /// outro's page or to its game (the most recently linked wins).
    pub fn linked_for(&self, series: &Series) -> Option<Linked> {
        let linked = |o: &Outro, via, also| Linked {
            id: o.id.clone(),
            name: o.name.clone(),
            file: self.current(&o.id),
            via,
            also,
        };
        if let Some(id) = &series.outro_link {
            return self.get(id).map(|o| linked(o, Via::Series, Vec::new()));
        }
        if series.outro.is_some() {
            return None;
        }
        if let Some(o) = self.outros.iter().find(|o| o.series.contains(&series.id)) {
            return Some(linked(o, Via::Series, Vec::new()));
        }
        let game = series.game.as_deref()?;
        let mut on_game: Vec<&Outro> = self
            .outros
            .iter()
            .filter(|o| o.games.iter().any(|g| g == game))
            .collect();
        on_game.sort_by_key(|o| std::cmp::Reverse(o.linked_at));
        let (first, rest) = on_game.split_first()?;
        Some(linked(
            first,
            Via::Game,
            rest.iter().map(|o| o.name.clone()).collect(),
        ))
    }
}

/// Moves the Phase 14 library outro project (`<library>/outro/`) into the
/// outro `members` (`<library>/outros/members/project`), once: its members
/// exports and current render move along, and the image paths in the
/// project (text and roll frames) are rewritten to the new place. Does
/// nothing when there is no old project, the new one exists, or the old
/// project is open in an editor. Returns whether it moved.
pub fn migrate_library_outro(root: &Path) -> Result<bool> {
    let old = root.join("outro");
    let paths = vodsmith_core::io::ProjectPaths::new(&old);
    if !paths.project_file().is_file() {
        return Ok(false);
    }
    let mut list = OutroList::load_from(root)?;
    if list.get("members").is_some() || list.dir_of("members").exists() {
        return Ok(false);
    }
    if paths.lock_file().exists() {
        return Ok(false);
    }
    list.add(Outro {
        id: "members".into(),
        name: "Members".into(),
        ..Default::default()
    })?;
    let dir = list.dir_of("members");
    let project = dir.join("project");
    std::fs::rename(&old, &project).map_err(|e| MediaError::io(&old, e))?;
    for (from, to) in [
        (project.join("members"), dir.join("members")),
        (project.join(CURRENT), dir.join(CURRENT)),
    ] {
        if from.exists() {
            std::fs::rename(&from, &to).map_err(|e| MediaError::io(&from, e))?;
        }
    }
    // Generated images are named by absolute path in the project file.
    let file = project.join(
        vodsmith_core::io::ProjectPaths::new(&project)
            .project_file()
            .file_name()
            .unwrap_or_default(),
    );
    let text = std::fs::read_to_string(&file).map_err(|e| MediaError::io(&file, e))?;
    let from = format!("{}/", old.display());
    let to = format!("{}/", project.display());
    write_atomic(&file, text.replace(&from, &to).as_bytes())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(id: &str, game: Option<&str>) -> Series {
        Series {
            id: id.into(),
            name: id.into(),
            game: game.map(String::from),
            ..Default::default()
        }
    }

    fn outro(id: &str, games: &[&str]) -> Outro {
        Outro {
            id: id.into(),
            name: format!("{id} outro"),
            games: games.iter().map(|g| g.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn add_edit_list_and_remove() {
        let t = tempfile::tempdir().unwrap();
        let mut list = OutroList::load_from(t.path()).unwrap();
        assert!(list.outros.is_empty());
        list.add(outro("eq-members", &["eq"])).unwrap();
        assert!(list.add(outro("eq-members", &[])).is_err(), "taken");
        assert!(list.add(outro("Bad Id", &[])).is_err(), "series id rules");
        assert!(
            list.add(Outro {
                id: "x".into(),
                ..Default::default()
            })
            .is_err(),
            "needs a name"
        );
        list.edit("eq-members", |o| o.series.push("cataxe".into()))
            .unwrap();
        let again = OutroList::load_from(t.path()).unwrap();
        assert_eq!(again.get("eq-members").unwrap().series, ["cataxe"]);
        assert!(record_file(&again.dir_of("eq-members")).is_file());
        let gone = list.remove("eq-members").unwrap();
        assert!(gone.starts_with(t.path().join(".trash/outros")));
        assert!(record_file(&gone).is_file(), "moved, not deleted");
        assert!(OutroList::load_from(t.path()).unwrap().outros.is_empty());
    }

    #[test]
    fn a_series_gets_its_choice_then_its_game_link() {
        let t = tempfile::tempdir().unwrap();
        let mut list = OutroList::load_from(t.path()).unwrap();
        list.add(outro("eq-members", &["eq"])).unwrap();
        list.add(outro("ff14", &[])).unwrap();
        std::fs::write(list.dir_of("eq-members").join(CURRENT), b"v").unwrap();

        // nome (eq) has no choice: the game link.
        let nome = series("nome", Some("eq"));
        let l = list.linked_for(&nome).unwrap();
        assert_eq!((l.id.as_str(), l.via), ("eq-members", Via::Game));
        assert_eq!(l.file, Some(list.dir_of("eq-members").join(CURRENT)));
        // Its own file wins over a game link.
        let own = Series {
            outro: Some("oct_2026_outro.mov".into()),
            ..nome.clone()
        };
        assert_eq!(list.linked_for(&own), None);
        // A chosen outro wins over everything; not rendered yet: no file.
        let chosen = Series {
            outro_link: Some("ff14".into()),
            ..own
        };
        let l = list.linked_for(&chosen).unwrap();
        assert_eq!((l.id.as_str(), l.via, l.file), ("ff14", Via::Series, None));
        // A series linked from an outro's page.
        list.edit("ff14", |o| o.series.push("cataxe".into()))
            .unwrap();
        let cataxe = series("cataxe", Some("ff14"));
        assert_eq!(list.linked_for(&cataxe).unwrap().id, "ff14");
        // No choice and no link: nothing.
        assert_eq!(list.linked_for(&series("other", Some("wow"))), None);
    }

    #[test]
    fn two_outros_on_one_game_the_most_recent_wins_and_is_reported() {
        let t = tempfile::tempdir().unwrap();
        let mut list = OutroList::load_from(t.path()).unwrap();
        list.add(outro("old", &["eq"])).unwrap();
        list.add(outro("new", &[])).unwrap();
        list.edit("new", |o| o.games.push("eq".into())).unwrap();
        let l = list.linked_for(&series("nome", Some("eq"))).unwrap();
        assert_eq!(l.id, "new");
        assert_eq!(l.also, ["old outro"]);
    }

    #[test]
    fn the_phase_14_outro_moves_once_with_its_paths() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        let old = root.join("outro");
        let (mut p, paths) = vodsmith_core::io::create(
            &old,
            vodsmith_core::model::ProjectSettings::new(
                vodsmith_core::time::FrameRate::new(60, 1),
                64,
                36,
            ),
        )
        .unwrap();
        p.metadata.description = format!("{}/.vodsmith/text/a.png", old.display());
        vodsmith_core::io::save(&p, &paths).unwrap();
        std::fs::create_dir_all(old.join("members")).unwrap();
        std::fs::write(old.join("members/m.csv"), "x").unwrap();
        std::fs::write(old.join(CURRENT), b"v").unwrap();

        assert!(migrate_library_outro(root).unwrap());
        let list = OutroList::load_from(root).unwrap();
        let dir = list.dir_of("members");
        assert!(dir.join("project/project.vodsmith.json").is_file());
        assert!(dir.join("members/m.csv").is_file());
        assert_eq!(list.current("members"), Some(dir.join(CURRENT)));
        let moved =
            vodsmith_core::io::load(&vodsmith_core::io::ProjectPaths::new(dir.join("project")))
                .unwrap();
        assert!(
            moved
                .metadata
                .description
                .starts_with(&dir.join("project").display().to_string())
        );
        assert!(!old.exists());
        assert!(!migrate_library_outro(root).unwrap(), "only once");
    }
}
