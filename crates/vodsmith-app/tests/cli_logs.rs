//! `vodsmith logs`: folders, finding and auto-attaching a game log.
//! The log lines are synthetic, in the EverQuest log format. Media tests skip
//! without `scripts/gen-fixtures.sh` output.

#![cfg(feature = "eq-logs")]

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

    fn fail(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(!out.status.success(), "vodsmith {args:?} should fail");
        String::from_utf8(out.stderr).unwrap()
    }
}

const LINES: &str = "\
[Fri Oct 23 12:00:00 2026] You slash a training golem for 10 points of damage.
[Fri Oct 23 12:00:01 2026] You have slain a training golem!
[Fri Oct 23 12:00:02 2026] --You have looted a Plain Cloak from a training golem's corpse.--
";

#[test]
fn folder_setting_round_trips() {
    let e = Env::new();
    let logs = e.dir.path().join("Logs");
    std::fs::create_dir(&logs).unwrap();
    e.ok(&["logs", "folder", "eql", "--set", logs.to_str().unwrap()]);
    let out = e.ok(&["logs", "folder", "eql"]);
    assert!(
        out.contains(logs.to_str().unwrap()) && !out.contains("(default)"),
        "{out}"
    );
    e.ok(&["logs", "folder", "eql", "--reset"]);
    let out = e.ok(&["logs", "folder", "eql", "--json"]);
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(v[0]["configured"].is_null(), "{v}");
    assert!(
        e.fail(&["logs", "folder", "eql", "--set", "/no/such/dir"])
            .contains("not a folder")
    );
}

#[test]
fn find_and_auto_attach_by_wall_clock_time() {
    let fixtures = require_fixtures!();
    let a = fixtures.join("a.mov");
    if !a.exists() {
        eprintln!("skipping: a.mov missing");
        return;
    }
    let e = Env::new();
    // The OBS style file name gives the recording start: 12:00:00 local.
    let rec = e.dir.path().join("2026-10-23 12-00-00.mov");
    std::fs::copy(&a, &rec).unwrap();
    let logs = e.dir.path().join("Logs");
    std::fs::create_dir(&logs).unwrap();
    std::fs::write(logs.join("eqlog_Alice_srv.txt"), LINES).unwrap();
    let late = LINES.replace("12:00:0", "18:00:0");
    std::fs::write(logs.join("eqlog_Cleo_srv.txt"), late).unwrap();
    let (rec, logs) = (rec.to_str().unwrap(), logs.to_str().unwrap());

    e.ok(&["new", "proj"]);
    e.ok(&["add", "--no-wait", rec, "-p", "proj"]);

    let out = e.ok(&[
        "logs", "find", "--game", "eql", "--dir", logs, "-p", "proj", "--json",
    ]);
    let v: Value = serde_json::from_str(&out).unwrap();
    let m = v["assets"][0]["matches"].as_array().unwrap();
    assert_eq!(m.len(), 1, "{v}");
    assert_eq!(m[0]["character"], "Alice");
    assert_eq!(m[0]["game"], "eql");

    e.ok(&[
        "logs", "attach", "--auto", "--game", "eql", "--dir", logs, "-p", "proj",
    ]);
    let status = e.ok(&["events", "-p", "proj", "--json"]);
    let ev: Value = serde_json::from_str(&status).unwrap();
    let kinds: Vec<&str> = ev["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["kind"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"fight") && kinds.contains(&"loot"),
        "{kinds:?}"
    );
    // Attaching again changes nothing.
    assert!(
        e.fail(&[
            "logs", "attach", "--auto", "--game", "eql", "--dir", logs, "-p", "proj"
        ])
        .contains("already attached")
    );
}

#[test]
fn auto_attach_lists_candidates_when_several_cover_the_recording() {
    let fixtures = require_fixtures!();
    let a = fixtures.join("a.mov");
    if !a.exists() {
        eprintln!("skipping: a.mov missing");
        return;
    }
    let e = Env::new();
    let rec = e.dir.path().join("2026-10-23 12-00-00.mov");
    std::fs::copy(&a, &rec).unwrap();
    let logs = e.dir.path().join("Logs");
    std::fs::create_dir(&logs).unwrap();
    std::fs::write(logs.join("eqlog_Alice_srv.txt"), LINES).unwrap();
    std::fs::write(logs.join("eqlog_Bob_srv.txt"), LINES).unwrap();
    let (rec, logs) = (rec.to_str().unwrap(), logs.to_str().unwrap());
    e.ok(&["new", "proj"]);
    e.ok(&["add", "--no-wait", rec, "-p", "proj"]);

    let err = e.fail(&[
        "logs", "attach", "--auto", "--game", "eq", "--dir", logs, "-p", "proj",
    ]);
    assert!(
        err.contains("Alice") && err.contains("Bob") && err.contains("--character"),
        "{err}"
    );
    e.ok(&[
        "logs",
        "attach",
        "--auto",
        "--game",
        "eq",
        "--dir",
        logs,
        "--character",
        "bob",
        "-p",
        "proj",
    ]);
}
