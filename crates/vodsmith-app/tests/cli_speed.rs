//! `vodsmith speed`: play clips, a range or dead-air suggestions at
//! a constant speed as the user (one undo step).

mod common;

use std::path::Path;
use std::process::Output;

use serde_json::Value;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ClipId, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::{A1, V1, clip, project_with_assets};
use vodsmith_core::time::{FrameRate, Ns};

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
    // c10 on V1 and c11 on A1 (the first audio track), both 10 s of GAME,
    // then c12 on V1 from 10 s of BROLL.
    let tracks = s.project().tracks.clone();
    let on = |kind| tracks.iter().find(|t| t.kind == kind).unwrap().id;
    let s10 = Ns(10_000_000_000);
    let mut v = clip(10, V1, Ns::ZERO, s10);
    v.track = on(vodsmith_core::model::TrackKind::Video);
    let mut a = clip(11, A1, Ns::ZERO, s10);
    a.track = on(vodsmith_core::model::TrackKind::Audio);
    let mut b = clip(12, V1, s10, Ns(5_000_000_000));
    b.track = v.track;
    v.link_group = Some(vodsmith_core::model::LinkId(90));
    a.link_group = v.link_group;
    s.execute(
        EditCommand::InsertClips {
            clips: vec![v, a, b],
        },
        Author::User,
        None,
        None,
    )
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

    fn duration_of(&self, id: u64) -> i64 {
        let s = ProjectSession::open(self.dir()).unwrap();
        s.project().clip(ClipId(id)).unwrap().duration.0
    }
}

#[test]
fn four_times_is_a_quarter_as_long_as_the_user_and_undoes() {
    let e = Env::new();
    let out = e.json(&["speed", "4x", "c10", "--json"]);
    assert_eq!(out["speed"], "4x");
    assert_eq!(out["changes"][0], "c10: 4x, 10.000 s -> 2.500 s");
    assert_eq!(out["duration_before_ns"], 15_000_000_000_i64);
    assert_eq!(out["duration_after_ns"], 7_500_000_000_i64);
    assert_eq!(e.duration_of(10), 2_500_000_000);
    assert_eq!(e.duration_of(11), 2_500_000_000, "linked audio follows");
    {
        let s = ProjectSession::open(e.dir()).unwrap();
        assert_eq!(s.stack().entries().last().unwrap().author, Author::User);
        assert_eq!(
            s.project().clip(ClipId(12)).unwrap().timeline_start,
            Ns(2_500_000_000)
        );
    }
    let text = String::from_utf8(e.cmd(&["speed", "normal", "c10"]).stdout).unwrap();
    assert!(text.contains("timeline"), "{text}");
    assert_eq!(e.duration_of(10), 10_000_000_000);
    e.json(&["speed", "2x", "c10", "--audio", "keep", "--json"]);
    assert_eq!(e.duration_of(10), 5_000_000_000);
    e.json(&["undo", "--json"]);
    assert_eq!(e.duration_of(10), 10_000_000_000);
}

#[test]
fn a_range_and_bad_input() {
    let e = Env::new();
    let out = e.json(&["speed", "4", "--start", "2s", "--end", "6s", "--json"]);
    assert_eq!(out["duration_after_ns"], 12_000_000_000_i64);

    let e = Env::new();
    for args in [
        &["speed", "17x", "c10"][..],
        &["speed", "fast", "c10"],
        &["speed", "2x"],
        &["speed", "2x", "c99"],
        &["speed", "2x", "c10", "--start", "1s", "--end", "2s"],
        &["speed", "2x", "--start", "1s"],
        &["speed", "2x", "--start", "3s", "--end", "2s"],
        &["speed", "1x", "c10"],
    ] {
        assert!(!e.cmd(args).status.success(), "{args:?} should fail");
    }
    assert_eq!(e.duration_of(10), 10_000_000_000);
}
