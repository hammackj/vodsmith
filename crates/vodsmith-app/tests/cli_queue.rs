//! `vodsmith queue add|list|remove|run`. Two small projects are
//! queued with `vodsmith render`'s options and rendered one after another;
//! `run` refuses while another runner holds the queue. Temp dirs only.

mod common;

use std::path::PathBuf;
use std::process::Output;

use serde_json::Value;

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
            .env("VODSMITH_CONFIG_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
            .env("VODSMITH_LIBRARY_DIR", self.lib.path())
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

    fn ok(&self, args: &[&str]) {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "vodsmith {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn fixture_a() -> Option<String> {
    let a = vodsmith_media::testsupport::fixtures_dir()?.join("a.mov");
    a.exists().then(|| a.to_str().unwrap().to_string())
}

#[test]
fn projects_are_queued_listed_and_rendered_one_after_another() {
    let Some(a) = fixture_a() else {
        eprintln!("skipping: a.mov missing");
        return;
    };
    let e = Env::new();
    for p in ["one", "two"] {
        e.ok(&["new", p, "--size", "640x360"]);
        e.ok(&["add", "-p", p, &a]);
        e.ok(&["proxies", "-p", p]);
    }
    let out = |p: &str| e.dir.path().join(format!("out/{p}.mp4"));
    let o1 = out("one").to_string_lossy().into_owned();
    let o2 = out("two").to_string_lossy().into_owned();
    let v = e.json(&[
        "queue", "add", "-p", "one", "--to", "1s", "-o", &o1, "--json",
    ]);
    assert_eq!(v["label"], "one", "{v}");
    let first = v["id"].as_str().unwrap().to_string();
    e.ok(&["queue", "add", "-p", "two", "--to", "1s", "-o", &o2]);
    // Queued again: replaced, not doubled.
    e.ok(&["queue", "add", "-p", "one", "--to", "1s", "-o", &o1]);
    let list = e.json(&["queue", "list", "--json"]);
    assert_eq!(list.as_array().unwrap().len(), 2, "{list}");
    assert!(
        list.as_array()
            .unwrap()
            .iter()
            .all(|x| x["state"] == "waiting")
    );
    assert!(
        !list
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["id"] == first.as_str()),
        "the first entry was replaced"
    );
    assert!(!PathBuf::from(&o1).exists(), "adding renders nothing");

    // Another runner holds the queue: run refuses.
    let qdir = e.config.path().join("render-queue");
    let held =
        vodsmith_core::lock::acquire(&vodsmith_core::io::ProjectPaths::new(&qdir), None).unwrap();
    let refused = e.cmd(&["queue", "run"]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("being rendered"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    drop(held);

    let v = e.json(&["queue", "run", "--json"]);
    assert_eq!(v["rendered"].as_array().unwrap().len(), 2, "{v}");
    assert!(PathBuf::from(&o1).is_file() && PathBuf::from(&o2).is_file());
    // Both finished, so both left the queue by themselves.
    let list = e.json(&["queue", "list", "--json"]);
    assert!(list.as_array().unwrap().is_empty(), "{list}");
}
