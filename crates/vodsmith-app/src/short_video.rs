//! Making a short into its own video: a standalone video in the
//! library (`<library>/videos/<id>/`), linked to its episode and short, with
//! the vertical project of `vodsmith_core::shortvideo`.
//!
//! The new project shares what the episode computed for its recordings: the
//! cache rows (probe, waveforms, transcripts, analysis) are copied and the
//! proxy files hard linked (a symlink when the library spans two
//! filesystems), so opening the short starts no proxy or transcript job.

use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{CaptionLayout, Project, ShortId};
use vodsmith_core::shortvideo::{Logo, vertical_project};
use vodsmith_media::cache::CacheDb;
use vodsmith_media::series::SeriesList;
use vodsmith_media::videos::{ShortSource, VideoList};

/// What [`make`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct Made {
    pub dir: PathBuf,
    /// The video existed already; nothing was made.
    pub existed: bool,
    /// Caption lines placed (none without a transcript).
    pub captions: usize,
}

/// Makes short `id` of `project` (open in `episode`, its cache `db`) into a
/// video of `library`, or finds the one made before.
pub fn make(
    library: &Path,
    episode: &ProjectPaths,
    project: &Project,
    db: &CacheDb,
    id: ShortId,
) -> anyhow::Result<Made> {
    let short = project
        .short(id)
        .ok_or_else(|| anyhow!("there is no short {id}"))?;
    let mut list = VideoList::load_from(library)?;
    if let Some(v) = list.of_short(episode.root(), id) {
        return Ok(Made {
            dir: list.dir_of(&v.id),
            existed: true,
            captions: 0,
        });
    }
    let snapshot =
        vodsmith_engine::export_project(project, Some(short.range)).map_err(|e| anyhow!("{e}"))?;
    if snapshot.clips.is_empty() {
        return Err(anyhow!("there are no clips in the short's range"));
    }
    // Lines, not word groups: a title shows its text as typed.
    let style = vodsmith_core::model::CaptionStyle {
        style: CaptionLayout::Lines,
        ..short.captions.unwrap_or_default()
    };
    let cues: Vec<_> = vodsmith_media::shorts::short_captions(project, db, short)?
        .map(|c| vodsmith_engine::caption_cues(&c, &style))
        .unwrap_or_default()
        .into_iter()
        .map(|c| (c.range, c.text))
        .collect();
    let logo = series_logo(episode.root(), project);
    let layout = SeriesList::for_project(episode.root())
        .ok()
        .and_then(|l| l.get(project.metadata.series.as_deref()?)?.short_layout);
    let frame = (project.settings.width, project.settings.height);
    let vertical = vertical_project(
        &snapshot,
        short,
        frame,
        &cues,
        style.size,
        logo.as_ref(),
        layout.as_ref(),
    );

    let source = ShortSource {
        series: project.metadata.series.clone(),
        episode: project.metadata.episode,
        project: episode.root().to_path_buf(),
        short: id,
        number: None,
    };
    let (_, dir) = list.add_short(&short.name, source)?;
    let (_, paths) = vodsmith_core::io::create(&dir, vertical.settings.clone())
        .with_context(|| format!("making {}", dir.display()))?;
    vodsmith_core::io::save(&vertical, &paths)?;
    share_cache(episode, &paths, db, &vertical);
    Ok(Made {
        dir,
        existed: false,
        captions: cues.len(),
    })
}

/// The series logo the episode uses (its choice of the series' logos),
/// with its shape.
fn series_logo(episode_dir: &Path, project: &Project) -> Option<Logo> {
    let id = project.metadata.series.as_deref()?;
    let list = SeriesList::for_project(episode_dir).ok()?;
    let series = list.get(id)?.with_series_logo(project.metadata.series_logo);
    let file = list.dir_of(id)?.join(series.series_logo.as_deref()?);
    let (w, h) = crate::ui::overlay::image_size(&file)?;
    Some(Logo {
        image: file.to_string_lossy().into_owned(),
        aspect: f64::from(w) / f64::from(h.max(1)),
    })
}

/// Copies the episode's cache rows for the short's recordings and links
/// their proxies. Best effort: what fails is computed again when the short
/// is opened.
fn share_cache(from: &ProjectPaths, to: &ProjectPaths, db: &CacheDb, project: &Project) {
    let dst = match CacheDb::open(to) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("short video: no cache: {e}");
            return;
        }
    };
    let (old, new) = (from.proxies_dir(), to.proxies_dir());
    let rebase = |p: &Path| match p.strip_prefix(&old) {
        Ok(rest) => new.join(rest),
        Err(_) => p.to_path_buf(),
    };
    for a in &project.assets {
        if let Err(e) = dst.copy_key_from(db, &a.cache_key, &rebase) {
            tracing::warn!("short video: cache of {}: {e}", a.path.display());
        }
        let src = old.join(&a.cache_key);
        if src.is_dir()
            && let Err(e) = link_dir(&src, &new.join(&a.cache_key))
        {
            tracing::warn!("short video: proxies of {}: {e}", a.path.display());
        }
    }
}

/// Hard links every file of `src` into `dst` (made), recursively; a file
/// that cannot be hard linked is symlinked.
fn link_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let (from, to) = (e.path(), dst.join(e.file_name()));
        if e.file_type()?.is_dir() {
            link_dir(&from, &to)?;
        } else if !to.exists() && std::fs::hard_link(&from, &to).is_err() {
            std::os::unix::fs::symlink(&from, &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::{Author, Short};
    use vodsmith_core::testutil::{V1, clip, insert, project_with_assets, secs};
    use vodsmith_core::time::Range;

    #[test]
    fn a_short_becomes_a_linked_vertical_video_once() {
        let lib = tempfile::tempdir().unwrap();
        let ep_dir = lib.path().join("hollow/episodes/ep002");
        let (_, ep) = vodsmith_core::io::create(&ep_dir, project_with_assets().settings).unwrap();
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(100, V1, secs(0), secs(30))]);
        p.metadata.series = Some("hollow".into());
        p.metadata.episode = Some(2);
        p.shorts.push(Short {
            id: ShortId(50),
            name: "Big Pull".into(),
            range: Range::new(secs(5), secs(25)),
            crop: Vec::new(),
            captions: None,
            hide_titles: false,
            created_by: Author::User,
        });
        // A proxy and a cache row the short should share.
        let key = p.assets[0].cache_key.clone();
        let proxy = ep.proxies_dir().join(&key);
        std::fs::create_dir_all(&proxy).unwrap();
        std::fs::write(proxy.join("video.mp4"), b"proxy").unwrap();
        let db = CacheDb::open(&ep).unwrap();
        db.put_artifact(&vodsmith_media::cache::Artifact::ready(
            &key,
            vodsmith_media::cache::ArtifactKind::Proxy,
            "h",
            Some(proxy.join("video.mp4")),
            None,
        ))
        .unwrap();

        let made = make(lib.path(), &ep, &p, &db, ShortId(50)).unwrap();
        assert!(!made.existed);
        let paths = ProjectPaths::new(&made.dir);
        let v = vodsmith_core::io::load(&paths).unwrap();
        assert_eq!((v.settings.width, v.settings.height), (1080, 1920));
        assert_eq!(v.timeline_duration(), secs(20));
        assert_eq!(v.metadata.title, "Big Pull");
        assert_eq!(
            crate::export::default_name(&paths, &v.metadata),
            "hollow-02-short01"
        );
        let linked = paths.proxies_dir().join(&key).join("video.mp4");
        assert_eq!(std::fs::read(&linked).unwrap(), b"proxy");
        let art = CacheDb::open(&paths)
            .unwrap()
            .latest_artifact(&key, vodsmith_media::cache::ArtifactKind::Proxy)
            .unwrap()
            .unwrap();
        assert_eq!(art.path.as_deref(), Some(linked.as_path()));

        let list = VideoList::load_from(lib.path()).unwrap();
        assert_eq!(list.shorts_of("hollow").len(), 1);
        assert!(list.standalone().is_empty());
        // Asked again: the same video.
        let again = make(lib.path(), &ep, &p, &db, ShortId(50)).unwrap();
        assert!(again.existed && again.dir == made.dir);
    }
}
