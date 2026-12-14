//! `vodsmith gain`: list the presets, apply one to clips or a track
//! as the user (one undo step), with the built-in and a user preset.

mod common;

use std::path::Path;
use std::process::Output;

use serde_json::Value;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ClipId, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::{A1, GAME, clip, project_with_assets};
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
    let mut c = clip(10, A1, Ns::ZERO, Ns(5_000_000_000));
    c.asset = GAME;
    s.execute(
        EditCommand::InsertClips { clips: vec![c] },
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

    fn gain(&self) -> f64 {
        let s = ProjectSession::open(self.dir()).unwrap();
        s.project().clip(ClipId(10)).unwrap().gain
    }
}

#[test]
fn lists_both_units_then_applies_twice_as_the_user() {
    let e = Env::new();
    let text = String::from_utf8(e.cmd(&["gain"]).stdout).unwrap();
    assert!(text.contains("Lower music"), "{text}");
    assert!(text.contains("-5.19 dB / -45 %"), "{text}");
    assert!(text.contains("+1.00 dB / +12.2 %"), "{text}");

    let out = e.json(&["gain", "c10", "--preset", "Lower music", "--json"]);
    assert_eq!(out["applied"], true);
    assert_eq!(out["changes"][0], "c10: 0.00 dB -> -5.19 dB");
    assert!((e.gain() - 0.55).abs() < 1e-12);
    e.json(&["gain", "c10", "--preset", "lower music", "--json"]);
    assert!((e.gain() - 0.3025).abs() < 1e-12);
    {
        let s = ProjectSession::open(e.dir()).unwrap();
        assert_eq!(s.stack().entries().last().unwrap().author, Author::User);
    }
    e.json(&["undo", "--json"]);
    assert!((e.gain() - 0.55).abs() < 1e-12);
}

#[test]
fn a_track_a_user_preset_and_bad_input() {
    let e = Env::new();
    std::fs::write(
        e.config.path().join("gain-presets.json"),
        r#"{"user":[{"name":"Half","gain":0.5}]}"#,
    )
    .unwrap();
    let out = e.json(&["gain", "--track", "t3", "--preset", "Half", "--json"]);
    assert_eq!(out["preset"]["name"], "Half");
    let s = ProjectSession::open(e.dir()).unwrap();
    assert_eq!(
        s.project()
            .track(vodsmith_core::model::TrackId(3))
            .unwrap()
            .gain,
        0.5
    );
    drop(s);

    for args in [
        &["gain", "c10", "--preset", "Nope"][..],
        &["gain", "--preset", "Half"],
        &["gain", "c10", "--track", "t3", "--preset", "Half"],
        &["gain", "c99", "--preset", "Half"],
        &["gain", "c1", "--preset", "Half"], // not a clip that exists
    ] {
        assert!(!e.cmd(args).status.success(), "{args:?} should fail");
    }
    assert!((e.gain() - 1.0).abs() < 1e-12);
}
