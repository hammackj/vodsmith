//! Decision Q9: the first recording added to a project whose settings were
//! never chosen sets the project fps and size.

use vodsmith_core::model::{AudioRole, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::time::FrameRate;
use vodsmith_media::ingest::{self, IngestOptions};
use vodsmith_media::require_fixtures;

fn roles(p: &ingest::Prepared) -> Vec<AudioRole> {
    let mut r = vec![AudioRole::Unused; p.probe.audio.len()];
    if let Some(first) = r.first_mut() {
        *first = AudioRole::Game;
    }
    r
}

fn session(settings: ProjectSettings) -> (tempfile::TempDir, ProjectSession) {
    let dir = tempfile::tempdir().unwrap();
    let s = ProjectSession::create(dir.path().join("p"), settings).unwrap();
    (dir, s)
}

#[test]
fn first_add_sets_settings_in_the_same_undo_step_and_second_add_only_notes() {
    let fx = require_fixtures!();
    let (_dir, mut s) = session(ProjectSettings::new(FrameRate::new(30, 1), 2560, 1440));
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    let v = a.probe.video.clone().unwrap();
    let opts = IngestOptions::default();

    let it = ingest::place(&mut s, &a, &roles(&a), &opts).unwrap();
    let st = &s.project().settings;
    assert_eq!((st.width, st.height), (v.width & !1, v.height & !1));
    assert_eq!(st.fps, v.fps.reduced());
    assert!(
        !st.explicit,
        "adopted settings stay replaceable by the user"
    );
    let want = format!(
        "project set to {}x{} @ 60 fps from a.mov",
        v.width, v.height
    );
    assert!(it.notes.contains(&want), "{:?}", it.notes);
    assert_eq!(s.stack().undo_steps(), 1);

    // A second recording at another fps does not change the settings.
    let mut other = ingest::prepare(&fx.join("b.mov")).unwrap();
    other.probe.video.as_mut().unwrap().fps = FrameRate::new(30, 1);
    let before = s.project().settings.clone();
    let it2 = ingest::place(&mut s, &other, &roles(&other), &opts).unwrap();
    assert_eq!(s.project().settings, before);
    assert!(
        it2.notes
            .iter()
            .any(|n| n.contains("b.mov is") && n.contains("@ 30 fps") && n.contains("@ 60 fps")),
        "{:?}",
        it2.notes
    );
    assert!(!it2.notes.iter().any(|n| n.starts_with("project set to")));

    // Undo the second add, then the first: the original settings return.
    s.undo().unwrap();
    s.undo().unwrap();
    assert_eq!(
        s.project().settings,
        ProjectSettings::new(FrameRate::new(30, 1), 2560, 1440)
    );
    assert!(s.project().clips.is_empty());
}

#[test]
fn explicit_settings_are_never_replaced() {
    let fx = require_fixtures!();
    let (_dir, mut s) = session(ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080).explicit());
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    let it = ingest::place(&mut s, &a, &roles(&a), &IngestOptions::default()).unwrap();
    assert_eq!(s.project().settings.width, 1920);
    assert_eq!(s.project().settings.fps, FrameRate::new(30, 1));
    assert!(it.notes.iter().any(|n| n.contains("scaled and retimed")));
    assert!(!it.notes.iter().any(|n| n.starts_with("project set to")));
}

#[test]
fn batch_adopts_from_the_first_file_only() {
    let fx = require_fixtures!();
    let (_dir, mut s) = session(ProjectSettings::new(FrameRate::new(24, 1), 1280, 720));
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    let mut b = ingest::prepare(&fx.join("b.mov")).unwrap();
    b.probe.video.as_mut().unwrap().fps = FrameRate::new(30, 1);
    let files = vec![(a.clone(), roles(&a)), (b.clone(), roles(&b))];
    let done = ingest::place_all(&mut s, &files, &IngestOptions::default()).unwrap();
    assert_eq!(s.project().settings.fps, FrameRate::new(60, 1));
    assert!(
        done[0]
            .notes
            .iter()
            .any(|n| n.starts_with("project set to"))
    );
    assert!(done[1].notes.iter().any(|n| n.contains("retimed to fit")));
    assert_eq!(s.stack().undo_steps(), 1);
}

#[test]
fn mismatch_note_names_only_what_differs() {
    let fx = require_fixtures!();
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    let v = a.probe.video.clone().unwrap();
    let fps = v.fps.reduced();
    let note = |settings: ProjectSettings| {
        let (_dir, mut s) = session(settings.explicit());
        let it = ingest::place(&mut s, &a, &roles(&a), &IngestOptions::default()).unwrap();
        assert!(
            it.skipped.iter().all(|n| !n.contains("fit")),
            "{:?}",
            it.skipped
        );
        it.notes.join("\n")
    };
    let n = note(ProjectSettings::new(fps, 1920, 1080));
    assert!(n.contains("it is scaled to fit"), "{n}");
    let n = note(ProjectSettings::new(
        FrameRate::new(30, 1),
        v.width & !1,
        v.height & !1,
    ));
    assert!(n.contains("it is retimed to fit"), "{n}");
}

/// A first recording at another fps than the new project's default, whose
/// length is a whole number of default-fps frames but not of its own: the
/// length is rounded at its fps, which the project takes on. (It was
/// rounded at the old fps and refused as "not on a frame boundary".)
#[test]
fn a_first_recording_at_another_fps_is_cut_to_its_own_frames() {
    let fx = require_fixtures!();
    let (_dir, mut s) = session(ProjectSettings::new(FrameRate::new(60, 1), 2560, 1440));
    let mut a = ingest::prepare(&fx.join("a.mov")).unwrap();
    a.probe.video.as_mut().unwrap().fps = FrameRate::new(30, 1);
    // 2.023 s: 121 frames at 60 fps (2.0167 s), 60 at 30 fps (2 s).
    a.probe.duration = vodsmith_core::time::Ns(2_023_000_000);
    let it = ingest::place(&mut s, &a, &roles(&a), &IngestOptions::default()).unwrap();
    assert_eq!(s.project().settings.fps, FrameRate::new(30, 1));
    assert_eq!(it.duration, vodsmith_core::time::Ns(2_000_000_000));
}
