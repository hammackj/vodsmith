//! `vodsmith jobs` on a saved `.vodsmith/jobs.json`, no editor open.
//! Temp project and config only.

mod common;

use std::process::Output;

use serde_json::{Value, json};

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
        e.ok(&["new", "."]);
        e
    }

    fn cmd(&self, args: &[&str]) -> Output {
        common::vodsmith()
            .args(args)
            .current_dir(self.dir.path())
            .env("VODSMITH_CONFIG_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
            .env("VODSMITH_LIBRARY_DIR", self.config.path().join("lib"))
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

    fn saved(&self) -> Value {
        let p = self.dir.path().join(".vodsmith/jobs.json");
        serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap()
    }

    fn write(&self, jobs: Value) {
        let p = self.dir.path().join(".vodsmith/jobs.json");
        std::fs::write(p, json!({ "version": 1, "jobs": jobs }).to_string()).unwrap();
    }
}

fn rec(kind: &str, error: Option<&str>) -> Value {
    json!({
        "spec": { "kind": kind, "asset": "deadbeef", "params": null },
        "requested_at": 1,
        "attempts": 2,
        "error": error,
    })
}

#[test]
fn list_cancel_and_retry_the_saved_jobs() {
    let e = Env::new();
    assert_eq!(e.ok(&["jobs"]).trim(), "no jobs");
    e.write(json!([rec("proxy", None), rec("waveform", Some("boom"))]));

    let v = e.json(&["jobs", "--json"]);
    assert_eq!(v["source"], "saved");
    let jobs = v["jobs"].as_array().unwrap();
    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0]["kind"], "proxy");
    assert_eq!(jobs[0]["state"], "saved");
    assert_eq!(jobs[1]["state"], "failed");
    assert_eq!(jobs[1]["error"], "boom");
    let text = e.ok(&["jobs"]);
    assert!(text.contains("proxy") && text.contains("boom"), "{text}");

    // Retry clears the error and the attempts: the next open runs it.
    e.ok(&["jobs", "retry", "2"]);
    let saved = e.saved();
    assert_eq!(saved["jobs"][1]["error"], Value::Null);
    assert_eq!(saved["jobs"][1]["attempts"], 0);

    // Cancel removes it for good.
    e.ok(&["jobs", "cancel", "1"]);
    let saved = e.saved();
    assert_eq!(saved["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(saved["jobs"][0]["spec"]["kind"], "waveform");

    let out = e.cmd(&["jobs", "cancel", "9"]);
    assert!(!out.status.success());
}

#[test]
fn resume_reports_jobs_whose_recording_is_gone() {
    let e = Env::new();
    e.write(json!([rec("proxy", None)]));
    let out = e.cmd(&["jobs", "resume"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("no longer in the project"), "{err}");
    // It stays, as a failed job, for the user to dismiss or fix.
    let saved = e.saved();
    assert_eq!(saved["jobs"].as_array().unwrap().len(), 1);
    assert!(saved["jobs"][0]["error"].is_string());
}
