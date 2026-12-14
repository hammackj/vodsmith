//! A project's link to its video on YouTube (`.vodsmith/youtube.json`): the
//! video id, the last snapshot of the video as YouTube has it, and what the
//! project would send now, so the gallery and the uploads window can say
//! whether the two differ. The network side is `vodsmith_api::youtube`.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::Project;
use vodsmith_core::outputs::description::{all_tags, description_with};

/// Inside the project's `.vodsmith` folder.
pub const STATE_FILE: &str = "youtube.json";

pub fn state_path(dir: &Path) -> PathBuf {
    ProjectPaths::new(dir).state_dir().join(STATE_FILE)
}

/// A video as YouTube had it when it was last read.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RemoteVideo {
    pub id: String,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    /// `private`, `unlisted`, `public`.
    pub privacy: String,
    /// RFC 3339; a scheduled video's publish time.
    pub publish_at: Option<String>,
    /// RFC 3339; when it was uploaded.
    pub published_at: String,
    pub duration_secs: u64,
    pub views: u64,
    pub likes: u64,
    pub comments: u64,
    pub category_id: String,
    /// Unix seconds this was read.
    pub fetched_at: i64,
}

impl RemoteVideo {
    pub fn url(&self) -> String {
        format!("https://youtu.be/{}", self.id)
    }
}

/// What the project would put on YouTube: its title, the built description
/// (with the series' or global default text and the chapters, without
/// `description.md`'s tags line) and its tags with the defaults'.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct LocalText {
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
}

pub fn local_text(dir: &Path, project: &Project) -> LocalText {
    let m = &project.metadata;
    let defaults = crate::library::description_defaults(dir, m);
    let chapters = vodsmith_core::outputs::chapters::chapters(project, None);
    // The tags go in YouTube's own field, not as `description.md`'s
    // "Tags:" line.
    let mut no_tags = m.clone();
    no_tags.tags.clear();
    let text_only = vodsmith_core::outputs::description::Defaults {
        tags: Vec::new(),
        ..defaults.clone()
    };
    LocalText {
        title: m.title.trim().to_string(),
        description: description_with(&no_tags, &chapters, &text_only),
        tags: all_tags(m, &defaults),
    }
}

/// Which text fields differ between the project and YouTube.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct TextDiff {
    pub title: bool,
    pub description: bool,
    pub tags: bool,
}

impl TextDiff {
    pub fn any(self) -> bool {
        self.title || self.description || self.tags
    }

    /// `title, description` for a line.
    pub fn names(self) -> Vec<&'static str> {
        [
            (self.title, "title"),
            (self.description, "description"),
            (self.tags, "tags"),
        ]
        .into_iter()
        .filter_map(|(on, n)| on.then_some(n))
        .collect()
    }
}

/// YouTube keeps descriptions with `\n` line ends and no trailing space;
/// compare the text, not those.
fn norm(s: &str) -> String {
    s.replace("\r\n", "\n")
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// YouTube hands the tags back in its own (alphabetical) order, so the
/// order does not count as a change.
fn norm_tags(t: &[String]) -> Vec<String> {
    let mut out: Vec<String> = t
        .iter()
        .map(|t| t.trim().to_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

pub fn text_diff(local: &LocalText, remote: &RemoteVideo) -> TextDiff {
    TextDiff {
        title: local.title.trim() != remote.title.trim(),
        description: norm(&local.description) != norm(&remote.description),
        tags: norm_tags(&local.tags) != norm_tags(&remote.tags),
    }
}

/// The parts of `youtube.json` this crate reads (the API crate owns the
/// file and writes the rest).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Saved {
    video_id: Option<String>,
    remote: Option<RemoteVideo>,
}

/// The project's video on YouTube, for the gallery.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Badge {
    pub video_id: String,
    /// `None` until the video was read from YouTube.
    pub views: Option<u64>,
    pub privacy: Option<String>,
    /// The fields where the project and YouTube's last snapshot differ.
    pub differs: TextDiff,
    /// The last snapshot, `None` until the video was read from YouTube.
    pub remote: Option<RemoteVideo>,
    /// Its numbers each time they were read, oldest first.
    pub history: Vec<crate::ytstats::Sample>,
}

impl Badge {
    pub fn url(&self) -> String {
        format!("https://youtu.be/{}", self.video_id)
    }
}

/// The badge of the project in `dir`, `None` when it is not linked to a
/// video.
pub fn badge(dir: &Path, project: &Project) -> Option<Badge> {
    let bytes = std::fs::read(state_path(dir)).ok()?;
    let saved: Saved = serde_json::from_slice(&bytes).ok()?;
    let video_id = saved.video_id.filter(|v| !v.is_empty())?;
    let differs = saved
        .remote
        .as_ref()
        .map(|r| text_diff(&local_text(dir, project), r))
        .unwrap_or_default();
    Some(Badge {
        video_id,
        views: saved.remote.as_ref().map(|r| r.views),
        privacy: saved.remote.as_ref().map(|r| r.privacy.clone()),
        differs,
        history: crate::ytstats::with_snapshot(crate::ytstats::load(dir), saved.remote.as_ref()),
        remote: saved.remote,
    })
}

/// `1.2K`, `34K`, `1.5M` views.
pub fn short_count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..10_000 => format!("{:.1}K", n as f64 / 1e3),
        10_000..1_000_000 => format!("{}K", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote() -> RemoteVideo {
        RemoteVideo {
            id: "abc".into(),
            title: "Ogre - Spirit of Brightvale - 3".into(),
            description: "Links.\r\n\r\nTags: eq".into(),
            tags: vec!["EQ".into()],
            ..RemoteVideo::default()
        }
    }

    #[test]
    fn line_ends_case_and_trailing_space_do_not_count_as_changes() {
        let local = LocalText {
            title: "Ogre - Spirit of Brightvale - 3".into(),
            description: "Links.  \n\nTags: eq\n".into(),
            tags: vec!["eq".into()],
        };
        assert!(!text_diff(&local, &remote()).any());
        let reordered = RemoteVideo {
            tags: vec!["shaman".into(), "EQ".into()],
            ..remote()
        };
        let same_tags = LocalText {
            tags: vec!["eq".into(), "Shaman".into()],
            ..local.clone()
        };
        assert!(
            !text_diff(&same_tags, &reordered).any(),
            "YouTube sorts the tags"
        );
        let changed = LocalText {
            title: "Ogre Fight - Spirit of Brightvale - 3".into(),
            tags: vec!["eq".into(), "shaman".into()],
            ..local
        };
        let d = text_diff(&changed, &remote());
        assert_eq!(d.names(), vec!["title", "tags"]);
    }

    #[test]
    fn a_linked_project_has_a_badge_and_others_none() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let mut p = Project::new(vodsmith_core::model::ProjectSettings::new(
            vodsmith_core::time::FrameRate::new(60, 1),
            1920,
            1080,
        ));
        p.metadata.title = "Ogre - Spirit of Brightvale - 3".into();
        assert_eq!(badge(dir, &p), None);
        std::fs::create_dir_all(ProjectPaths::new(dir).state_dir()).unwrap();
        std::fs::write(state_path(dir), r#"{"video_id":"abc"}"#).unwrap();
        let b = badge(dir, &p).unwrap();
        assert_eq!((b.url().as_str(), b.views), ("https://youtu.be/abc", None));
        assert!(!b.differs.any(), "nothing to compare with yet");
        let saved = serde_json::json!({
            "video_id": "abc",
            "remote": { "id": "abc", "title": "Old title", "views": 1234 },
        });
        std::fs::write(state_path(dir), saved.to_string()).unwrap();
        let b = badge(dir, &p).unwrap();
        assert_eq!(b.views, Some(1234));
        assert!(b.differs.title);
        assert_eq!(short_count(1234), "1.2K");
        assert_eq!(short_count(56_000), "56K");
    }
}
