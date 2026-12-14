//! `vodsmith frame` and `vodsmith thumbnail make|export` on the small
//! fixtures. The Krita part needs `kritarunner` and is skipped without it.
//! Temp config, home and library folders; the real library is never read.

mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::Value;
use vodsmith_media::require_fixtures;

struct Env {
    dir: tempfile::TempDir,
    config: tempfile::TempDir,
    lib: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        Env {
            dir: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
            lib: tempfile::tempdir().unwrap(),
        }
    }

    fn cmd(&self, args: &[&str]) -> Output {
        common::vodsmith()
            .args(args)
            .current_dir(self.dir.path())
            .env("HOME", self.config.path())
            .env("VODSMITH_CONFIG_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
            .env("VODSMITH_LIBRARY_DIR", self.lib.path())
            .env("RUST_LOG", "warn")
            .output()
            .expect("spawn vodsmith")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "vodsmith {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn fail(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(!out.status.success(), "vodsmith {args:?} should fail");
        String::from_utf8(out.stderr).unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.path().join(rel)
    }
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// A project `proj` with `a.mov` on the timeline.
fn project(e: &Env) {
    let fx = vodsmith_media::testsupport::fixtures_dir().unwrap();
    e.ok(&["new", "proj", "--fps", "60", "--size", "640x360"]);
    e.ok(&["add", s(&fx.join("a.mov")), "-p", "proj"]);
}

#[test]
fn frame_writes_a_jpg_with_a_sidecar_and_never_overwrites() {
    let _fx = require_fixtures!();
    let e = Env::new();
    project(&e);

    let v = e.json(&["frame", "1s", "-p", "proj", "--json"]);
    let f = &v["frames"][0];
    let path = PathBuf::from(f["path"].as_str().unwrap());
    assert_eq!(
        path,
        e.path("proj")
            .canonicalize()
            .unwrap()
            .join("thumbnails/frames/proj_00-00-01-00.jpg")
    );
    assert_eq!(
        (f["width"].as_u64(), f["height"].as_u64()),
        (Some(640), Some(360))
    );
    assert_eq!(f["timeline_ns"], 1_000_000_000i64);
    assert_eq!(f["source_ns"], 1_000_000_000i64);
    assert!(f["project_revision"].is_u64());
    assert!(path.is_file() && path.with_extension("json").is_file());
    let img = image::open(&path).unwrap();
    assert_eq!((img.width(), img.height()), (640, 360));

    // The same time again: a -2 suffix, the first file stays.
    let v = e.json(&["frame", "1s", "-p", "proj", "--json"]);
    let second = PathBuf::from(v["frames"][0]["path"].as_str().unwrap());
    assert!(second.ends_with("proj_00-00-01-00-2.jpg"), "{second:?}");
    assert!(path.is_file());

    // Several times, an explicit folder, text output.
    let out_dir = e.path("grabs");
    let text = e.ok(&["frame", "0.5s", "2s", "-o", s(&out_dir), "-p", "proj"]);
    assert!(
        text.contains("proj_00-00-00-30.jpg") && text.contains("proj_00-00-02-00.jpg"),
        "{text}"
    );
    assert!(out_dir.join("proj_00-00-00-30.jpg").is_file());

    // An explicit file for one time.
    let one = e.path("one.jpg");
    e.ok(&["frame", "3s", "-o", s(&one), "-p", "proj"]);
    assert!(one.is_file());

    // Not on the timeline, and flags that only mean something with --marker.
    let err = e.fail(&["frame", "600s", "-p", "proj"]);
    assert!(err.contains("nothing on the video"), "{err}");
    let err = e.fail(&["frame", "1s", "--agent", "-p", "proj"]);
    assert!(err.contains("--marker"), "{err}");
}

#[test]
fn frame_marker_is_one_undo_step() {
    let _fx = require_fixtures!();
    let e = Env::new();
    project(&e);
    let markers = |e: &Env| -> Vec<Value> {
        e.json(&["timeline", "-p", "proj", "--json"])["markers"]
            .as_array()
            .unwrap()
            .clone()
    };
    assert!(markers(&e).is_empty());
    let v = e.json(&["frame", "1s", "3s", "--marker", "-p", "proj", "--json"]);
    assert_eq!(v["frames"].as_array().unwrap().len(), 2);
    let m = markers(&e);
    assert_eq!(m.len(), 2);
    assert!(m.iter().all(|m| m["kind"] == "thumbnail"));
    // Both markers went in as one step: one undo takes both away.
    e.ok(&["undo", "-p", "proj"]);
    assert!(markers(&e).is_empty());
    // The frames stay.
    assert!(
        e.path("proj/thumbnails/frames/proj_00-00-01-00.jpg")
            .is_file()
    );
}

fn kritarunner_missing() -> bool {
    if vodsmith_media::kra::kritarunner().is_none() {
        eprintln!("skipping: kritarunner is not installed");
        return true;
    }
    false
}

#[test]
fn make_thumbnail_from_a_frame_uses_the_series_template_and_carries_forward() {
    let _fx = require_fixtures!();
    if kritarunner_missing() {
        return;
    }
    let e = Env::new();
    project(&e);
    let template = e.path("series.kra");
    vodsmith_media::testsupport::synthetic_kra(&template, 640, 360, 1);
    let template_bytes = std::fs::read(&template).unwrap();
    e.ok(&[
        "series",
        "add",
        "nj",
        "--name",
        "NJ",
        "--thumbnail-template",
        s(&template),
    ]);
    e.ok(&["episode", "--series", "nj", "--number", "2", "-p", "proj"]);

    let v = e.json(&[
        "thumbnail",
        "make",
        "--from-frame",
        "1s",
        "-p",
        "proj",
        "--json",
    ]);
    assert_eq!(v["episode"], 2);
    assert_eq!(v["episode_assumed"], false);
    assert!(v["layer"].as_str().unwrap().ends_with("_00-00-01-00.jpg"));
    assert_eq!(v["above"], "EQ000002.jpg");
    assert_eq!(v["number"]["old"], 1);
    assert_eq!(v["number"]["new"], 2);
    assert_eq!(v["template"]["source"], "series_template");
    assert_eq!(v["series_recorded"], true);
    let jpg = PathBuf::from(v["jpg"]["path"].as_str().unwrap());
    let kra = PathBuf::from(v["kra"].as_str().unwrap());
    assert!(jpg.ends_with("proj/thumbnails/nj_ep02.jpg"), "{jpg:?}");
    assert!(kra.ends_with("proj/thumbnails/nj_ep02.kra"), "{kra:?}");
    assert_eq!(v["jpg"]["width"], 640);
    assert!(v["jpg"]["bytes"].as_u64().unwrap() <= 2_000_000);
    assert!(image::open(&jpg).is_ok());
    assert!(PathBuf::from(v["frame"]["path"].as_str().unwrap()).is_file());
    // The series file is only read.
    assert_eq!(std::fs::read(&template).unwrap(), template_bytes);

    // The counter moved and the next episode starts from this .kra.
    let list = e.json(&["series", "list", "--json"]);
    assert_eq!(list[0]["last_episode"], 2);
    assert_eq!(list[0]["last_episode_kra"], kra.display().to_string());

    // The episode .kra exists: refused, then replaced on request.
    let err = e.fail(&["thumbnail", "make", "--image", s(&jpg), "-p", "proj"]);
    assert!(err.contains("already exists"), "{err}");
    let v = e.json(&[
        "thumbnail",
        "make",
        "--image",
        s(&jpg),
        "--replace",
        "-p",
        "proj",
        "--json",
    ]);
    assert_eq!(v["layer"], "nj_ep02.jpg");
    // Re-making episode 2 does not take its own file as the base.
    assert_eq!(v["template"]["source"], "series_template");

    // Export again from the .kra: no Krita involved.
    let v = e.json(&["thumbnail", "export", "-p", "proj", "--json"]);
    assert_eq!(v["width"], 640);
    assert_eq!(PathBuf::from(v["path"].as_str().unwrap()), jpg);

    // Argument errors.
    let err = e.fail(&["thumbnail", "make", "-p", "proj"]);
    assert!(err.contains("--from-frame"), "{err}");
    let err = e.fail(&[
        "thumbnail",
        "make",
        "--image",
        s(&jpg),
        "--replace",
        "--template",
        "/nope.kra",
        "-p",
        "proj",
    ]);
    assert!(err.contains("does not exist"), "{err}");
}

#[test]
fn without_an_episode_the_template_number_plus_one_is_offered() {
    let _fx = require_fixtures!();
    if kritarunner_missing() {
        return;
    }
    let e = Env::new();
    project(&e);
    let template = e.path("t.kra");
    vodsmith_media::testsupport::synthetic_kra(&template, 640, 360, 4);
    let frame = e.ok(&["frame", "1s", "-p", "proj", "--json"]);
    let frame: Value = serde_json::from_str(&frame).unwrap();
    let frame = frame["frames"][0]["path"].as_str().unwrap().to_string();

    let v = e.json(&[
        "thumbnail",
        "make",
        "--image",
        &frame,
        "--template",
        s(&template),
        "-p",
        "proj",
        "--json",
    ]);
    assert_eq!(
        (v["episode"].as_u64(), v["episode_assumed"].as_bool()),
        (Some(5), Some(true))
    );
    assert_eq!(v["episode_saved"], false);
    assert!(PathBuf::from(v["jpg"]["path"].as_str().unwrap()).ends_with("proj_ep05.jpg"));
    let ep = e.json(&["episode", "-p", "proj", "--json"]);
    assert!(ep["episode"].is_null());

    // Again, saving the number to the project as the user.
    let v = e.json(&[
        "thumbnail",
        "make",
        "--image",
        &frame,
        "--template",
        s(&template),
        "--replace",
        "--save-episode",
        "-p",
        "proj",
        "--json",
    ]);
    assert_eq!(v["episode_saved"], true);
    let ep = e.json(&["episode", "-p", "proj", "--json"]);
    assert_eq!(ep["episode"], 5);
    e.ok(&["undo", "-p", "proj"]);
    let ep = e.json(&["episode", "-p", "proj", "--json"]);
    assert!(ep["episode"].is_null());
}
