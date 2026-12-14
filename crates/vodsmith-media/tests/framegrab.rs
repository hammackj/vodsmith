//! The frame grabbed at a timeline time is the frame the timeline
//! shows there, also after cuts and on a clip with a source offset.

use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{AudioRole, Author, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::time::{FrameRate, Range};
use vodsmith_media::framegrab::{GrabOptions, grab_frames};
use vodsmith_media::ingest::{self, IngestOptions};
use vodsmith_media::require_fixtures;
use vodsmith_media::testsupport::read_code;

const BASE: u32 = 100_000; // a.mov frame codes

fn code_of(jpg: &std::path::Path) -> u32 {
    let rgba = image::open(jpg).unwrap().to_rgba8();
    read_code(
        rgba.as_raw(),
        rgba.width() as usize,
        rgba.width() as usize * 4,
    )
}

#[test]
fn the_grabbed_frame_is_the_frame_on_the_timeline() {
    let fx = require_fixtures!();
    let dir = tempfile::tempdir().unwrap();
    let mut s = ProjectSession::create(
        dir.path().join("p"),
        ProjectSettings::new(FrameRate::new(60, 1), 640, 360),
    )
    .unwrap();
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    let mut roles = vec![AudioRole::Unused; a.probe.audio.len()];
    roles[0] = AudioRole::Game;
    ingest::place(&mut s, &a, &roles, &IngestOptions::default()).unwrap();
    let t = |frames: i64| FrameRate::new(60, 1).frame_to_ns(frames);
    // Cut the first half second (the clip now starts at source 0.5 s: a
    // source offset), then a second out of the middle.
    for range in [Range::new(t(0), t(30)), Range::new(t(60), t(120))] {
        s.execute(
            EditCommand::RippleDelete { range },
            Author::User,
            None,
            None,
        )
        .unwrap();
    }
    let paths = s.paths().clone();
    let project = s.project().clone();

    let out = dir.path().join("frames");
    let opts = GrabOptions {
        out: Some(out.clone()),
    };
    // timeline frame -> source frame: f + 30 before the cut at 60, f + 90 after.
    let cases: [(i64, i64); 5] = [(0, 30), (1, 31), (59, 89), (60, 150), (61, 151)];
    for (tl, src) in cases {
        let got = grab_frames(&project, &paths, &[t(tl)], &opts).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(
            code_of(&got[0].path),
            BASE + src as u32,
            "timeline frame {tl} should show source frame {src}"
        );
        assert_eq!(got[0].info.timeline_ns, t(tl).0);
        assert_eq!(got[0].info.source_ns, t(src).0);
        assert_eq!((got[0].info.width, got[0].info.height), (640, 360));
    }
    // The second of these is not on a frame boundary: it snaps.
    let mid = vodsmith_core::time::Ns(t(10).0 + 3_000_000);
    let got = grab_frames(&project, &paths, &[mid], &opts).unwrap();
    assert_eq!(code_of(&got[0].path), BASE + 40);

    // Names carry the time and are never overwritten; a sidecar sits next to each.
    let again = grab_frames(&project, &paths, &[t(0)], &opts).unwrap();
    let name = again[0]
        .path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(name, "p_00-00-00-00-2.jpg");
    assert!(out.join("p_00-00-00-00.jpg").is_file());
    let side: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&again[0].sidecar).unwrap()).unwrap();
    assert_eq!(side["timeline_ns"], 0);
    assert_eq!(side["asset"], project.clips[0].asset.to_string());
    assert_eq!(side["project_revision"], project.revision);
    assert!(side["source"].as_str().unwrap().ends_with("a.mov"));

    // Default folder: <project>/thumbnails/frames.
    let def = grab_frames(&project, &paths, &[t(5), t(6)], &GrabOptions::default()).unwrap();
    assert_eq!(def.len(), 2);
    assert!(
        def[0]
            .path
            .starts_with(paths.root().join("thumbnails/frames"))
    );

    // An explicit file name; several times with a file name is an error.
    let file = dir.path().join("one.jpg");
    let one = grab_frames(
        &project,
        &paths,
        &[t(2)],
        &GrabOptions {
            out: Some(file.clone()),
        },
    )
    .unwrap();
    assert_eq!(one[0].path, file);
    assert!(
        grab_frames(
            &project,
            &paths,
            &[t(2), t(3)],
            &GrabOptions { out: Some(file) }
        )
        .is_err()
    );

    // A gap or past the end is refused, and nothing is written for it.
    let end = project.timeline_duration();
    let e = grab_frames(&project, &paths, &[end], &opts).unwrap_err();
    assert!(e.to_string().contains("nothing on the video"), "{e}");
}
