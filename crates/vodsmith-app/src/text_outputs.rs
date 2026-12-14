//! Chapters and description files next to an export.
//!
//! The text itself comes from `vodsmith_core::outputs`; this module writes it
//! atomically beside the video: `chapters.txt` (only when the project has
//! chapter markers) and `description.md`. A copy of the whole video's
//! `description.md` also goes into the project folder
//! ([`write_project_copy`]): the export folders are moved off the disk once
//! uploaded, the project stays.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use vodsmith_core::model::Project;
use vodsmith_core::outputs::chapters::chapters;
use vodsmith_core::outputs::description::{Defaults, description_with};
use vodsmith_core::time::Range;

pub const CHAPTERS_FILE: &str = "chapters.txt";
pub const DESCRIPTION_FILE: &str = "description.md";

/// What [`write`] did.
#[derive(Clone, Debug, Default)]
pub struct TextOutputs {
    /// `None` when there are no chapter markers.
    pub chapters: Option<PathBuf>,
    pub chapter_count: usize,
    /// `None` when the description, chapters and tags are all empty.
    pub description: Option<PathBuf>,
    /// YouTube rules the chapter list breaks.
    pub warnings: Vec<String>,
}

impl TextOutputs {
    /// One line for a log or toast.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(p) = &self.chapters {
            parts.push(format!(
                "chapters {} ({} {})",
                p.display(),
                self.chapter_count,
                if self.chapter_count == 1 {
                    "entry"
                } else {
                    "entries"
                }
            ));
        }
        if let Some(p) = &self.description {
            parts.push(format!("description {}", p.display()));
        }
        if parts.is_empty() {
            "no chapters or description to write".to_string()
        } else {
            parts.join(", ")
        }
    }
}

/// Writes `chapters.txt` and `description.md` into `dir` for `range` of the
/// timeline (or all of it), the description with `defaults` (the series' or
/// global standing text and tags) added.
pub fn write(
    project: &Project,
    dir: &Path,
    range: Option<Range>,
    defaults: &Defaults,
) -> Result<TextOutputs> {
    let list = chapters(project, range);
    let mut out = TextOutputs {
        warnings: list.warnings.clone(),
        chapter_count: list.chapters.len(),
        ..TextOutputs::default()
    };
    if !list.chapters.is_empty() {
        let path = dir.join(CHAPTERS_FILE);
        write_atomic(&path, list.to_text().as_bytes())?;
        out.chapters = Some(path);
    }
    let text = description_with(&project.metadata, &list, defaults);
    if !text.is_empty() {
        let path = dir.join(DESCRIPTION_FILE);
        write_atomic(&path, text.as_bytes())?;
        out.description = Some(path);
    }
    Ok(out)
}

/// Writes the whole timeline's `description.md` into the project folder
/// `project_dir`, whatever range was exported. `None` when the description
/// is empty (nothing is written).
pub fn write_project_copy(
    project: &Project,
    project_dir: &Path,
    defaults: &Defaults,
) -> Result<Option<PathBuf>> {
    let list = chapters(project, None);
    let text = description_with(&project.metadata, &list, defaults);
    if text.is_empty() {
        return Ok(None);
    }
    let path = project_dir.join(DESCRIPTION_FILE);
    write_atomic(&path, text.as_bytes())?;
    Ok(Some(path))
}

/// Whether the whole video's [`write_project_copy`] would replace the
/// description [`write`] put beside a `range` export: the export is in the
/// project folder itself (however the two paths are spelled).
pub fn range_export_shares_project_copy(
    export_dir: &Path,
    project_dir: &Path,
    range: Option<Range>,
) -> bool {
    range.is_some() && vodsmith_core::io::same_dir(export_dir, project_dir)
}

/// The directory of an export: where its video is.
pub fn dir_of(video: &Path) -> &Path {
    video.parent().unwrap_or_else(|| Path::new("."))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        if dir.exists() && !dir.is_dir() {
            return Err(crate::cli::bad_request(format!(
                "{} exists and is not a directory",
                dir.display()
            )));
        }
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    vodsmith_media::library::write_atomic(path, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::{Marker, MarkerId, MarkerKind};
    use vodsmith_core::testutil::*;
    use vodsmith_core::time::Ns;

    fn project() -> Project {
        let mut p = project_with_assets();
        p.clips.push(clip(10, V1, secs(0), secs(300)));
        for (i, (at, name)) in [(0, "Start"), (60, "Boss"), (200, "Loot")]
            .into_iter()
            .enumerate()
        {
            p.markers.push(Marker {
                id: MarkerId(100 + i as u64),
                at: Ns(secs(at).0),
                name: name.into(),
                kind: MarkerKind::Chapter,
            });
        }
        p.metadata.description = "Dungeon run.".into();
        p.metadata.tags = vec!["wow".into()];
        p
    }

    #[test]
    fn writes_both_files_next_to_the_video() {
        let dir = tempfile::tempdir().unwrap();
        let out = write(
            &project(),
            &dir.path().join("exp"),
            None,
            &Defaults::default(),
        )
        .unwrap();
        assert!(out.warnings.is_empty(), "{:?}", out.warnings);
        assert_eq!(out.chapter_count, 3);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("exp/chapters.txt")).unwrap(),
            "0:00 Start\n1:00 Boss\n3:20 Loot\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("exp/description.md")).unwrap(),
            "Dungeon run.\n\n0:00 Start\n1:00 Boss\n3:20 Loot\n\nTags: wow\n"
        );
        assert!(vodsmith_media::library::no_temp_files(
            &dir.path().join("exp")
        ));
        assert!(out.summary().contains("3 entries"));
    }

    #[test]
    fn without_chapters_only_the_description_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let mut p = project();
        p.markers.clear();
        let out = write(&p, dir.path(), None, &Defaults::default()).unwrap();
        assert!(out.chapters.is_none());
        assert_eq!(out.warnings.len(), 1);
        assert!(!dir.path().join("chapters.txt").exists());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("description.md")).unwrap(),
            "Dungeon run.\n\nTags: wow\n"
        );
        p.metadata = Default::default();
        let out = write(&p, dir.path(), None, &Defaults::default()).unwrap();
        assert!(out.description.is_none());
    }

    #[test]
    fn the_project_gets_the_whole_videos_description() {
        let dir = tempfile::tempdir().unwrap();
        let defaults = Defaults {
            text: "Links.".into(),
            tags: vec![],
        };
        let path = write_project_copy(&project(), dir.path(), &defaults)
            .unwrap()
            .unwrap();
        assert_eq!(path, dir.path().join("description.md"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "Dungeon run.\n\nLinks.\n\n0:00 Start\n1:00 Boss\n3:20 Loot\n\nTags: wow\n"
        );
        let mut p = project();
        p.metadata = Default::default();
        p.markers.clear();
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            write_project_copy(&p, empty.path(), &Defaults::default()).unwrap(),
            None
        );
    }

    #[test]
    fn a_range_exported_into_the_project_folder_keeps_its_own_description() {
        let t = tempfile::tempdir().unwrap();
        let project_dir = t.path().join("ep");
        std::fs::create_dir(&project_dir).unwrap();
        let alias = t.path().join("alias");
        std::os::unix::fs::symlink(&project_dir, &alias).unwrap();
        let p = project();
        let range = Some(Range::new(secs(60), secs(120)));
        // The same folder, spelled through a link: shared.
        assert!(range_export_shares_project_copy(
            &alias,
            &project_dir,
            range
        ));
        assert!(range_export_shares_project_copy(
            &project_dir.join("."),
            &project_dir,
            range
        ));
        // A whole export, or a range elsewhere: the copy is written.
        assert!(!range_export_shares_project_copy(
            &alias,
            &project_dir,
            None
        ));
        assert!(!range_export_shares_project_copy(
            t.path(),
            &project_dir,
            range
        ));

        let out = write(&p, &alias, range, &Defaults::default()).unwrap();
        assert_eq!(out.chapter_count, 1);
        let chapters = std::fs::read_to_string(project_dir.join("chapters.txt")).unwrap();
        assert_eq!(chapters, "0:00 Boss\n");
        let desc = std::fs::read_to_string(project_dir.join("description.md")).unwrap();
        assert!(desc.contains(&chapters), "{desc}");
        assert!(!desc.contains("Start") && !desc.contains("Loot"), "{desc}");
    }
}
