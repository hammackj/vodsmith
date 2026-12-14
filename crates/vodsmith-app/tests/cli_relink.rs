//! Offline media and relink through the CLI. Works on copies of the
//! small fixtures in temp folders; the media search folders are set to none
//! in a temp config dir so no real folder (e.g. ~/Videos) is ever searched.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use vodsmith_media::require_fixtures;

struct Env {
    dir: tempfile::TempDir,
    config: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        let e = Env {
            dir: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
        };
        e.ok(&["media", "folders", "--none"]);
        e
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

    /// Stderr of a command that must fail.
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

fn have_nvenc() -> bool {
    Command::new("gst-inspect-1.0")
        .arg("nvh264enc")
        .output()
        .is_ok_and(|o| o.status.success())
        && Command::new("ffmpeg").arg("-version").output().is_ok()
}

/// A project with a copy of a.mov added from `orig/`, then moved to `moved/`.
fn project_with_moved_copy(e: &Env) -> (PathBuf, PathBuf) {
    let fixtures = require_fixtures_path();
    let orig = e.path("orig/a.mov");
    std::fs::create_dir_all(orig.parent().unwrap()).unwrap();
    std::fs::copy(fixtures.join("a.mov"), &orig).unwrap();
    e.ok(&["new", "proj", "--fps", "60", "--size", "640x360"]);
    e.ok(&["add", s(&orig), "-p", "proj"]);
    let moved = e.path("moved/a.mov");
    std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
    std::fs::rename(&orig, &moved).unwrap();
    (orig, moved)
}

fn asset_id(e: &Env) -> String {
    let st = e.json(&["media", "status", "-p", "proj", "--json"]);
    st["assets"][0]["asset"].as_str().unwrap().to_string()
}

fn require_fixtures_path() -> PathBuf {
    vodsmith_media::testsupport::fixtures_dir().expect("fixtures checked by the caller")
}

#[test]
fn moved_copy_goes_offline_then_relinks_and_undoes() {
    let _fixtures = require_fixtures!();
    let e = Env::new();
    let (orig, moved) = project_with_moved_copy(&e);

    // Opens, plays from proxies (they exist), reports offline.
    let st = e.json(&["media", "status", "-p", "proj", "--json"]);
    assert_eq!(st["offline"], 1, "{st}");
    assert_eq!(st["assets"][0]["state"], "offline");
    assert_eq!(st["assets"][0]["has_proxy"], true);
    let text = e.ok(&["media", "status", "-p", "proj"]);
    assert!(
        text.contains("offline") && text.contains("proxies"),
        "{text}"
    );

    // Render refuses once, naming the file.
    let err = e.fail(&["render", "-p", "proj"]);
    assert!(
        err.contains("cannot render") && err.contains(s(&orig)),
        "{err}"
    );
    // So does a proxy rebuild.
    let err = e.fail(&["proxies", "-p", "proj"]);
    assert!(
        err.contains("rebuild proxies") && err.contains(s(&orig)),
        "{err}"
    );

    // Dry run changes nothing.
    let dry = e.json(&[
        "relink",
        "-p",
        "proj",
        "--search",
        s(moved.parent().unwrap()),
        "--dry-run",
        "--json",
    ]);
    assert_eq!(dry["applied"], false);
    assert_eq!(dry["matches"][0]["by"], "content key", "{dry}");
    assert_eq!(
        e.json(&["media", "status", "-p", "proj", "--json"])["offline"],
        1
    );

    // The real thing.
    let rev_before = e.json(&["status", "-p", "proj", "--json"])["revision"]
        .as_u64()
        .unwrap();
    let r = e.json(&[
        "relink",
        "-p",
        "proj",
        "--search",
        s(moved.parent().unwrap()),
        "--json",
    ]);
    assert_eq!(r["applied"], true, "{r}");
    assert_eq!(r["matches"][0]["asset"], asset_id(&e));
    assert_eq!(
        r["matches"][0]["new_path"],
        s(&std::fs::canonicalize(&moved).unwrap())
    );
    assert!(r["revision"].as_u64().unwrap() > rev_before);
    let st = e.json(&["media", "status", "-p", "proj", "--json"]);
    assert_eq!(st["offline"], 0, "{st}");

    // Render no longer refuses for the original (it may fail later without
    // NVENC, but never with the offline message).
    let out = e.cmd(&["render", "-p", "proj", "-o", s(&e.path("out.mp4"))]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("offline"), "{err}");
    if have_nvenc() {
        assert!(out.status.success(), "{err}");
        assert!(e.path("out.mp4").is_file());
    }

    // Undo restores the old path; the keys never changed.
    e.ok(&["undo", "-p", "proj"]);
    let st = e.json(&["media", "status", "-p", "proj", "--json"]);
    assert_eq!(st["assets"][0]["state"], "offline");
    assert_eq!(
        st["assets"][0]["path"],
        s(&std::fs::canonicalize(e.path("orig")).unwrap().join("a.mov"))
    );
}

#[test]
fn a_different_file_with_the_same_name_and_size_is_refused() {
    let _fixtures = require_fixtures!();
    let e = Env::new();
    let (_orig, moved) = project_with_moved_copy(&e);
    // Same name, same size, different bytes (the fixtures differ from b.mov).
    let fake = e.path("fake/a.mov");
    std::fs::create_dir_all(fake.parent().unwrap()).unwrap();
    let mut bytes = std::fs::read(&moved).unwrap();
    let n = bytes.len();
    bytes[n / 2] ^= 0xff; // the middle is hashed
    bytes[0] ^= 0xff;
    std::fs::write(&fake, &bytes).unwrap();
    std::fs::remove_file(&moved).unwrap();

    let err = e.fail(&["relink", &asset_id(&e), s(&fake), "-p", "proj"]);
    assert!(
        err.contains("content key") || err.contains("not accepted"),
        "{err}"
    );
    let err = e.fail(&[
        "relink",
        "-p",
        "proj",
        "--search",
        s(fake.parent().unwrap()),
    ]);
    assert!(
        err.contains("refused") && err.contains("content key"),
        "{err}"
    );
    assert_eq!(
        e.json(&["media", "status", "-p", "proj", "--json"])["offline"],
        1
    );

    // Only on purpose.
    let r = e.json(&[
        "relink",
        &asset_id(&e),
        s(&fake),
        "-p",
        "proj",
        "--force",
        "--json",
    ]);
    assert_eq!(r["matches"][0]["by"], "forced", "{r}");
    assert_eq!(
        e.json(&["media", "status", "-p", "proj", "--json"])["offline"],
        0
    );
}

#[test]
fn media_folders_setting_round_trips_and_is_searched() {
    let _fixtures = require_fixtures!();
    let e = Env::new();
    let (_orig, moved) = project_with_moved_copy(&e);
    // None configured: nothing found, so a bare relink is an error.
    let err = e.fail(&["relink", "-p", "proj"]);
    assert!(err.contains("no recording was relinked"), "{err}");

    let folder = moved.parent().unwrap();
    e.ok(&["media", "folders", "--set", s(folder)]);
    let f = e.json(&["media", "folders", "--json"]);
    assert_eq!(f["configured"], true);
    assert_eq!(f["dirs"][0], s(folder));
    let r = e.json(&["relink", "-p", "proj", "--json"]);
    assert_eq!(r["applied"], true, "{r}");

    e.ok(&["media", "folders", "--reset"]);
    assert_eq!(e.json(&["media", "folders", "--json"])["configured"], false);
}
