//! In / Out marks: a view-state range on the timeline (not part of the
//! project, so not an `EditCommand`). Pure logic plus its on-disk form.
//!
//! Persisted per project in `<project>/.vodsmith/view.json`, written
//! atomically. See [`load`] and [`save`].

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Clip, Project, TrackKind};
use vodsmith_core::time::{FrameRate, Ns, Range};

use super::selection::Selection;
use crate::ui::keymap::MarkOp;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marks {
    pub start: Option<Ns>,
    pub end: Option<Ns>,
}

impl Marks {
    /// The marked range when both ends are set and ordered.
    pub fn range(self) -> Option<Range> {
        match (self.start, self.end) {
            (Some(a), Some(b)) if b > a => Some(Range::new(a, b)),
            _ => None,
        }
    }

    /// Applies `op` at `playhead`. Returns false when nothing changed
    /// (nothing to clear, or no clip under the playhead for X).
    pub fn apply(
        &mut self,
        op: MarkOp,
        playhead: Ns,
        fps: FrameRate,
        project: &Project,
        sel: &Selection,
    ) -> bool {
        let before = *self;
        let at = fps.snap(playhead.max(Ns::ZERO));
        match op {
            MarkOp::SetIn => {
                self.start = Some(at);
                // An In at or after the Out leaves a range that cannot exist.
                if self.end.is_some_and(|e| e <= at) {
                    self.end = None;
                }
            }
            MarkOp::SetOut => {
                self.end = Some(at);
                if self.start.is_some_and(|s| s >= at) {
                    self.start = None;
                }
            }
            MarkOp::ClearIn => self.start = None,
            MarkOp::ClearOut => self.end = None,
            MarkOp::ClearBoth => *self = Marks::default(),
            MarkOp::MarkClip => {
                if let Some(c) = clip_under(project, sel, playhead) {
                    self.start = Some(c.timeline_start);
                    self.end = Some(c.timeline_end_on(fps));
                }
            }
        }
        *self != before
    }
}

/// The clip X marks: a selected clip under the playhead, else a video-track
/// clip there, else any clip there.
pub fn clip_under<'a>(project: &'a Project, sel: &Selection, t: Ns) -> Option<&'a Clip> {
    let under = |c: &&Clip| c.timeline_start <= t && t < c.timeline_end();
    let kind = |c: &Clip| {
        project
            .tracks
            .iter()
            .find(|tr| tr.id == c.track)
            .map(|tr| tr.kind)
    };
    project.clips.iter().filter(under).min_by_key(|c| {
        (
            !sel.clips.contains(&c.id),
            kind(c) != Some(TrackKind::Video),
        )
    })
}

fn file(paths: &ProjectPaths) -> PathBuf {
    paths.state_dir().join("view.json")
}

/// The saved marks, or none if the file is missing or unreadable.
pub fn load(paths: &ProjectPaths) -> Marks {
    std::fs::read(file(paths))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| serde_json::from_value(v.get("marks")?.clone()).ok())
        .unwrap_or_default()
}

/// Writes the marks atomically (see [`vodsmith_media::library::write_atomic`]).
pub fn save(paths: &ProjectPaths, marks: Marks) -> std::io::Result<()> {
    let json = serde_json::json!({ "marks": marks });
    vodsmith_media::library::write_atomic(&file(paths), &serde_json::to_vec_pretty(&json)?)
        .map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::timeline::testing::project_with_clips;

    fn fps() -> FrameRate {
        FrameRate::new(30, 1)
    }
    fn s(n: i64) -> Ns {
        Ns(n * 1_000_000_000)
    }
    fn run(m: &mut Marks, op: MarkOp, at: Ns) -> bool {
        m.apply(op, at, fps(), &project_with_clips(3), &Selection::default())
    }

    #[test]
    fn set_and_clear() {
        let mut m = Marks::default();
        assert!(run(&mut m, MarkOp::SetIn, s(2)));
        assert!(run(&mut m, MarkOp::SetOut, s(5)));
        assert_eq!(m.range(), Some(Range::new(s(2), s(5))));
        assert!(run(&mut m, MarkOp::ClearIn, s(0)));
        assert_eq!(m.range(), None);
        assert!(!run(&mut m, MarkOp::ClearIn, s(0)), "nothing to clear");
        assert_eq!(m.end, Some(s(5)));
        assert!(run(&mut m, MarkOp::SetIn, s(1)));
        assert!(run(&mut m, MarkOp::ClearBoth, s(0)));
        assert_eq!(m, Marks::default());
        assert!(!run(&mut m, MarkOp::ClearBoth, s(0)), "nothing to clear");
    }

    #[test]
    fn crossing_marks_drop_the_other_end() {
        let mut m = Marks {
            start: Some(s(2)),
            end: Some(s(5)),
        };
        run(&mut m, MarkOp::SetIn, s(6));
        assert_eq!(
            m,
            Marks {
                start: Some(s(6)),
                end: None
            }
        );
        run(&mut m, MarkOp::SetOut, s(3));
        assert_eq!(
            m,
            Marks {
                start: None,
                end: Some(s(3))
            }
        );
    }

    #[test]
    fn marks_snap_to_frames_and_clamp() {
        let mut m = Marks::default();
        run(&mut m, MarkOp::SetIn, Ns(-5));
        assert_eq!(m.start, Some(Ns::ZERO));
        run(&mut m, MarkOp::SetOut, Ns(1_000_000_000 + 1_000));
        assert_eq!(m.end, Some(fps().snap(Ns(1_000_000_000 + 1_000))));
    }

    #[test]
    fn mark_clip_uses_the_clip_under_the_playhead() {
        let mut m = Marks::default();
        assert!(run(&mut m, MarkOp::MarkClip, Ns(1_500_000_000)));
        assert_eq!(m.range(), Some(Range::new(s(1), s(2))));
        let mut m = Marks::default();
        assert!(!run(&mut m, MarkOp::MarkClip, s(10)), "no clip there");
    }

    #[test]
    fn persists_atomically() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(tmp.path());
        assert_eq!(load(&paths), Marks::default());
        let m = Marks {
            start: Some(s(1)),
            end: Some(s(4)),
        };
        save(&paths, m).unwrap();
        assert_eq!(load(&paths), m);
        assert!(vodsmith_media::library::no_temp_files(&paths.state_dir()));
    }
}
