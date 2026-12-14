//! `vodsmith audio-cut`: J and L cuts as the user, one undo step.

mod common;

use std::path::Path;
use std::process::Output;

use serde_json::Value;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ClipId, LinkId, ProjectSettings, TrackKind};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::{A1, V1, clip, project_with_assets};
use vodsmith_core::time::{FrameRate, Ns};

const S: i64 = 1_000_000_000;

/// c10/c11 (V1/A1, linked, 0..10 s of GAME) then c12/c13 (10..20 s, source
/// from 20 s, linked).
fn project(dir: &Path) {
    let mut s =
        ProjectSession::create(dir, ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080))
            .unwrap();
    s.execute(
        EditCommand::AddAsset {
            asset: project_with_assets().assets[0].clone(),
        },
        Author::User,
        None,
        None,
    )
    .unwrap();
    let tracks = s.project().tracks.clone();
    let on = |kind| tracks.iter().find(|t| t.kind == kind).unwrap().id;
    let mut clips = Vec::new();
    for (i, (id, start, src, link)) in [(10, 0, 0, 90), (12, 10, 20, 91)].into_iter().enumerate() {
        let _ = i;
        let mut v = clip(id, V1, Ns(start * S), Ns(10 * S));
        v.track = on(TrackKind::Video);
        v.source_in = Ns(src * S);
        let mut a = clip(id + 1, A1, Ns(start * S), Ns(10 * S));
        a.track = on(TrackKind::Audio);
        a.source_in = Ns(src * S);
        v.link_group = Some(LinkId(link));
        a.link_group = v.link_group;
        clips.extend([v, a]);
    }
    s.execute(EditCommand::InsertClips { clips }, Author::User, None, None)
        .unwrap();
}

struct Env {
    root: tempfile::TempDir,
    config: tempfile::TempDir,
    runtime: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        let e = Env {
            root: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
            runtime: tempfile::tempdir().unwrap(),
        };
        project(&e.dir());
        e
    }

    fn dir(&self) -> std::path::PathBuf {
        self.root.path().join("proj")
    }

    fn cmd(&self, args: &[&str]) -> Output {
        common::vodsmith()
            .args(args)
            .arg("-p")
            .arg(self.dir())
            .current_dir(self.root.path())
            .env("VODSMITH_CONFIG_DIR", self.config.path())
            .env("VODSMITH_LIBRARY_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
            .env("XDG_RUNTIME_DIR", self.runtime.path())
            .env("RUST_LOG", "warn")
            .output()
            .expect("spawn vodsmith")
    }

    fn json(&self, args: &[&str]) -> Value {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "vodsmith {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// `(start, duration, lead, tail)` of a clip.
    fn range_of(&self, id: u64) -> (i64, i64, i64, i64) {
        let s = ProjectSession::open(self.dir()).unwrap();
        let c = s.project().clip(ClipId(id)).unwrap().clone();
        (c.timeline_start.0, c.duration.0, c.jl.lead.0, c.jl.tail.0)
    }
}

#[test]
fn an_l_cut_through_the_video_clip_and_undo() {
    let e = Env::new();
    let out = e.json(&["audio-cut", "c10", "--tail", "1s", "--json"]);
    assert_eq!(out["clips"][0], "c11: lead 0.000 s, tail 1.000 s");
    assert_eq!(e.range_of(11), (0, 11 * S, 0, S));
    assert_eq!(e.range_of(13), (11 * S, 9 * S, -S, 0));
    assert_eq!(e.range_of(10).1, 10 * S, "the video does not move");
    {
        let s = ProjectSession::open(e.dir()).unwrap();
        assert_eq!(s.stack().entries().last().unwrap().author, Author::User);
    }
    e.json(&["undo", "--json"]);
    assert_eq!(e.range_of(11), (0, 10 * S, 0, 0));
    assert_eq!(e.range_of(13), (10 * S, 10 * S, 0, 0));
}

#[test]
fn a_j_cut_on_the_audio_clip_and_back_to_zero() {
    let e = Env::new();
    e.json(&["audio-cut", "c13", "--lead", "30f", "--json"]);
    assert_eq!(e.range_of(13), (9 * S, 11 * S, S, 0));
    e.json(&["audio-cut", "c13", "--lead", "0", "--json"]);
    assert_eq!(e.range_of(13), (10 * S, 10 * S, 0, 0));
}

#[test]
fn bad_input_changes_nothing() {
    let e = Env::new();
    for args in [
        &["audio-cut", "c10"][..],
        &["audio-cut", "c99", "--lead", "1s"],
        &["audio-cut", "c10", "--lead", "soon"],
        &["audio-cut", "c10", "--lead", "0"],
    ] {
        assert!(!e.cmd(args).status.success(), "{args:?} should fail");
    }
    assert_eq!(e.range_of(11), (0, 10 * S, 0, 0));
}
