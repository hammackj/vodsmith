//! Round-5 CLI output fixes (V01..V43): messages and JSON shapes.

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

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "vodsmith {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    fn json(&self, args: &[&str]) -> Value {
        serde_json::from_slice(&self.ok(args).stdout).unwrap()
    }

    fn fail(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(!out.status.success(), "vodsmith {args:?} should fail");
        String::from_utf8(out.stderr).unwrap()
    }
}

#[test]
fn fps_messages_by_class() {
    let e = Env::new();
    for v in ["0", "0/1", "-60/-1", "-5"] {
        let err = e.fail(&["new", "fps/x", &format!("--fps={v}")]);
        assert!(err.contains("below the minimum"), "{v}: {err}");
    }
    for v in ["abc", "--", "-", "--5"] {
        let err = e.fail(&["new", "fps/x", &format!("--fps={v}")]);
        assert!(err.contains("invalid frame rate"), "{v}: {err}");
    }
}

#[test]
fn new_json_has_absolute_path_and_notes() {
    let e = Env::new();
    e.ok(&["new", "p1"]);
    let v = e.json(&["new", "p1/sub", "--json"]);
    let path = v["path"].as_str().unwrap();
    assert!(std::path::Path::new(path).is_absolute(), "{path}");
    let notes = v["notes"].as_array().unwrap();
    assert!(
        notes[0].as_str().unwrap().contains("is inside the project"),
        "{v}"
    );
}

#[test]
fn title_args_and_timeline_json() {
    let e = Env::new();
    e.ok(&["new", "tp"]);
    // Negative values reach the parsers instead of clap's "unexpected argument".
    for args in [
        vec!["title", "add", "6s", "x", "--duration", "-1s"],
        vec!["title", "add", "-5s", "x", "--duration", "1s"],
        vec![
            "title",
            "add",
            "6s",
            "x",
            "--duration",
            "1s",
            "--size",
            "-1",
        ],
    ] {
        let mut a = vec!["-p", "tp"];
        a.extend(args);
        let err = e.fail(&a);
        assert!(!err.contains("unexpected argument"), "{a:?}: {err}");
    }
    let err = e.fail(&["-p", "tp", "title", "add", "6s", "x"]);
    assert!(err.contains("--end") && err.contains("--duration"), "{err}");

    e.ok(&["-p", "tp", "title", "add", "0s", "Hi", "--end", "3s"]);
    let t = e.json(&["-p", "tp", "timeline", "--json"]);
    let item = t["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|tr| tr["items"].as_array().unwrap().iter())
        .find(|i| i["text"] == "Hi")
        .expect("title item");
    assert!(item["asset"].is_null(), "{item}");
    assert_eq!(item["style"], "lower_third");
    assert_eq!(item["size"], 64);
    assert_eq!(
        item["duration_ns"].as_i64().unwrap(),
        item["end_ns"].as_i64().unwrap() - item["start_ns"].as_i64().unwrap()
    );
}

#[test]
fn slip_accepts_by_option() {
    let e = Env::new();
    e.ok(&["new", "sp"]);
    let err = e.fail(&["-p", "sp", "slip", "c8", "--by", "1s"]);
    assert!(!err.contains("unexpected argument"), "{err}");
    let err = e.fail(&["-p", "sp", "slip", "c8", "--by=-1s"]);
    assert!(!err.contains("unexpected argument"), "{err}");
}

#[test]
fn export_text_clamps_to_and_rejects_file_out() {
    let e = Env::new();
    e.ok(&["new", "xp"]);
    e.ok(&["-p", "xp", "title", "add", "0s", "T", "--end", "12s"]);
    e.ok(&["-p", "xp", "chapter", "add", "1s", "One"]);
    let out = e.ok(&["-p", "xp", "export-text", "--out", "o", "--to", "20s"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("past the end") && err.contains("using the end"),
        "{err}"
    );
    std::fs::write(e.dir.path().join("afile.txt"), "hi").unwrap();
    let err = e.fail(&["-p", "xp", "export-text", "--out", "afile.txt"]);
    assert!(err.contains("is not a directory"), "{err}");
}

#[test]
fn thumbnails_empty_project_hint_and_absolute_path() {
    let e = Env::new();
    e.ok(&["new", "tn"]);
    let v = e.json(&["-p", "tn", "thumbnails", "-o", "out/emp", "--json"]);
    assert!(v["hint"].as_str().unwrap().contains("no recordings"), "{v}");
}
