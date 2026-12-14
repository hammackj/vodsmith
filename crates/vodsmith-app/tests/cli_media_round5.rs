//! Round-5 media/add fixes (V02, V03, V07, V09, V10, V11, V21, V22).

mod common;

use std::process::Output;

use serde_json::Value;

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
        let text = self.ok(args);
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("bad JSON {e}: {text}"))
    }

    fn fail(&self, args: &[&str]) -> (String, String) {
        let out = self.cmd(args);
        assert!(!out.status.success(), "vodsmith {args:?} should fail");
        (
            String::from_utf8(out.stdout).unwrap(),
            String::from_utf8(out.stderr).unwrap(),
        )
    }
}

fn fixture_a() -> Option<String> {
    let a = vodsmith_media::testsupport::fixtures_dir()?.join("a.mov");
    a.exists().then(|| a.to_str().unwrap().to_string())
}

#[test]
fn v03_unknown_asset_is_not_found() {
    let e = Env::new();
    e.ok(&["new", "p"]);
    e.ok(&["new", "q"]);
    let (stdout, _) = e.fail(&["add-streams", "-p", "p", "a99", "--json"]);
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["error"]["code"], "not_found", "{v}");
}

#[test]
fn v09_unused_is_rejected_in_only_roles() {
    let e = Env::new();
    let (_, err) = e.fail(&["add", "--only-roles", "mic,unused", "x.mov"]);
    assert!(err.contains("unused"), "{err}");
    assert!(err.contains("--only-roles"), "{err}");
}

#[test]
fn v07_non_media_file_has_a_plain_message() {
    let e = Env::new();
    std::fs::write(e.dir.path().join("notmedia.txt"), "not media\n").unwrap();
    e.ok(&["new", "m"]);
    let (_, err) = e.fail(&["add", "-p", "m", "--no-wait", "notmedia.txt"]);
    assert!(err.contains("not a media file"), "{err}");
    assert!(!err.contains("Could not determine type"), "{err}");
}

#[test]
fn v02_v09_v10_v11_v21_v22_add_and_add_streams() {
    let Some(a) = fixture_a() else {
        eprintln!("skipping: a.mov missing");
        return;
    };
    let e = Env::new();
    let a2 = e.dir.path().join("a2.mov");
    std::fs::copy(&a, &a2).unwrap();
    let a2 = a2.to_str().unwrap().to_string();

    // V10: singular wording.
    e.ok(&["new", "r"]);
    let (_, err) = e.fail(&["add", "-p", "r", "--no-wait", "--roles", "mic", &a]);
    assert!(err.contains("1 role given"), "{err}");
    assert!(!err.contains("1 roles"), "{err}");

    // V22 + V21: notes are separate from skipped; the verb follows the difference.
    e.ok(&["new", "p", "--size", "1920x1080"]);
    let added = e.json(&["add", "-p", "p", "--no-wait", "--json", &a]);
    let f = &added["files"][0];
    assert!(f["skipped"].as_array().unwrap().is_empty(), "{f}");
    let notes: Vec<&str> = f["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_str().unwrap())
        .collect();
    assert!(!notes.is_empty(), "{f}");
    e.ok(&["undo", "-p", "p"]);

    // V09 note + V02: leave streams out, then add them to two assets at once.
    e.ok(&["new", "o"]);
    let roles = ["--roles", "mix,game,mic"];
    let mut first = vec![
        "add",
        "-p",
        "o",
        "--no-wait",
        "--json",
        "--only-roles",
        "mic",
    ];
    first.extend(roles);
    first.push(&a);
    let r1 = e.json(&first);
    assert_eq!(r1["files"][0]["clips"].as_array().unwrap().len(), 2);
    let mut second = vec![
        "add",
        "-p",
        "o",
        "--no-wait",
        "--json",
        "--only-roles",
        "mic",
    ];
    second.extend(roles);
    second.push(&a2);
    e.json(&second);
    let before = e.json(&["status", "-p", "o", "--json"]);
    let out = e.ok(&["add-streams", "-p", "o", "--no-wait"]);
    // V11: basenames and plurals.
    assert!(out.contains("a.mov: added 2 clips for streams"), "{out}");
    assert!(out.contains("a2.mov: added 2 clips for streams"), "{out}");
    let after = e.json(&["status", "-p", "o", "--json"]);
    assert_eq!(
        after["undo_depth"].as_u64().unwrap(),
        before["undo_depth"].as_u64().unwrap() + 1,
        "{after}"
    );
    e.ok(&["undo", "-p", "o"]);
    let undone = e.json(&["status", "-p", "o", "--json"]);
    assert_eq!(undone["clips"], before["clips"], "{undone}");

    // A role with no matching stream is explained.
    e.ok(&["new", "n"]);
    let r = e.json(&[
        "add",
        "-p",
        "n",
        "--no-wait",
        "--json",
        "--only-roles",
        "music",
        "--roles",
        "mix,game,mic",
        &a,
    ]);
    let notes = r["files"][0]["notes"].to_string();
    assert!(
        notes.contains("no audio stream matched --only-roles music"),
        "{notes}"
    );
}
