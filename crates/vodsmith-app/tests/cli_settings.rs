//! `vodsmith settings` and the first-recording rule (decision Q9).

mod common;

use std::process::Output;

use serde_json::Value;
use vodsmith_media::require_fixtures;

struct Env {
    dir: tempfile::TempDir,
    config: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        Env {
            dir: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
        }
    }

    fn cmd(&self, args: &[&str]) -> Output {
        common::vodsmith()
            .args(args)
            .current_dir(self.dir.path())
            .env("VODSMITH_CONFIG_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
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

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_str(&self.ok(args)).unwrap()
    }

    fn fail(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(!out.status.success(), "vodsmith {args:?} should fail");
        String::from_utf8(out.stderr).unwrap()
    }
}

#[test]
fn settings_show_and_change_with_undo() {
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let s = e.json(&["settings", "-p", "proj", "--json"]);
    assert_eq!(
        (s["width"].as_u64(), s["fps"]["num"].as_u64()),
        (Some(2560), Some(60))
    );
    assert_eq!(s["explicit"], false);

    e.ok(&[
        "settings",
        "-p",
        "proj",
        "--fps",
        "30000/1001",
        "--size",
        "1920x1080",
        "--agent",
    ]);
    let s = e.json(&["settings", "-p", "proj", "--json"]);
    assert_eq!(s["width"], 1920);
    assert_eq!(s["fps"]["num"], 30000);
    assert_eq!(s["explicit"], true);
    let st = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(st["undo_depth"], 1);

    e.ok(&["undo", "-p", "proj"]);
    let s = e.json(&["settings", "-p", "proj", "--json"]);
    assert_eq!(
        (s["width"].as_u64(), s["explicit"].as_bool()),
        (Some(2560), Some(false))
    );

    // Same values: nothing to do; bad values are rejected by the parser.
    assert!(
        e.fail(&[
            "settings",
            "-p",
            "proj",
            "--size",
            "2560x1440",
            "--fps",
            "60",
            "--expected-revision",
            "9"
        ])
        .contains("revision")
    );
    assert!(
        e.fail(&["settings", "-p", "proj", "--size", "1921x1080"])
            .contains("even")
    );
    assert!(
        e.fail(&["settings", "-p", "proj", "--fps", "500"])
            .contains("maximum")
    );
    // Flags that only apply to changes are refused on a plain show.
    e.fail(&["settings", "-p", "proj", "--agent"]);
}

#[test]
fn new_with_flags_is_explicit_and_add_keeps_it() {
    let fixtures = require_fixtures!();
    let a = fixtures.join("a.mov");
    let a = a.to_str().unwrap();
    let e = Env::new();
    e.ok(&["new", "keep", "--size", "1920x1080"]);
    let s = e.json(&["settings", "-p", "keep", "--json"]);
    assert_eq!(s["explicit"], true);
    e.ok(&["add", a, "-p", "keep", "--no-wait"]);
    let s = e.json(&["settings", "-p", "keep", "--json"]);
    assert_eq!(s["width"], 1920);
    // Clips on the timeline: the fps is locked, the size is not.
    let err = e.fail(&["settings", "-p", "keep", "--fps", "24"]);
    assert!(err.contains("no clips or markers"), "{err}");
    e.ok(&["settings", "-p", "keep", "--size", "1280x720"]);

    // A default project adopts the first recording, in the add's undo step.
    e.ok(&["new", "auto"]);
    let out = e.ok(&["add", a, "-p", "auto", "--no-wait"]);
    assert!(
        out.contains("project set to 640x360 @ 60 fps from a.mov"),
        "{out}"
    );
    let s = e.json(&["settings", "-p", "auto", "--json"]);
    assert_eq!(
        (s["width"].as_u64(), s["height"].as_u64()),
        (Some(640), Some(360))
    );
    assert_eq!(s["explicit"], false);
    e.ok(&["undo", "-p", "auto"]);
    let s = e.json(&["settings", "-p", "auto", "--json"]);
    assert_eq!(s["width"], 2560);
}
