//! `vodsmith transcribe`.

mod common;

use std::process::Output;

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
}

#[cfg(not(feature = "transcribe"))]
#[test]
fn not_built_in_is_a_clear_error() {
    let e = Env::new();
    let out = e.cmd(&["transcribe"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(
            "transcription not built in; rebuild with --features transcribe or transcribe-cuda"
        ),
        "{err}"
    );
    let out = e.cmd(&["transcribe", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["error"]["code"], "bad_request", "{v}");
}

#[cfg(feature = "transcribe")]
#[test]
fn transcribes_the_mic_track_and_skips_when_cached() {
    let Some(fixtures) = vodsmith_media::testsupport::fixtures_dir() else {
        eprintln!("skipping: no fixtures");
        return;
    };
    let a = fixtures.join("a.mov");
    // Looked up without moving any folder of the user's.
    let models = std::env::var_os("VODSMITH_MODELS_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| vodsmith_media::dirs::peek_data_dir().map(|d| d.join("models")))
        .map(|d| d.join("ggml-tiny.en.bin"))
        .filter(|p| p.exists());
    if !a.exists() || models.is_none() {
        eprintln!("skipping: needs target/fixtures/a.mov and the tiny.en model");
        return;
    }
    let e = Env::new();
    let run = |args: &[&str]| {
        let out = e.cmd(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap()
    };
    let ok = |args: &[&str]| {
        let out = e.cmd(args);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    ok(&["new", "p"]);
    ok(&[
        "add",
        "-p",
        "p",
        "--no-wait",
        "--roles",
        "mix,game,mic",
        a.to_str().unwrap(),
    ]);

    let v = run(&["transcribe", "-p", "p", "--model", "tiny.en", "--json"]);
    assert_eq!(v["model"], "tiny.en");
    assert_eq!(v["assets"][0]["outcome"], "done", "{v}");
    assert!(v["assets"][0]["audio_seconds"].as_f64().unwrap() > 0.0);
    let id = v["assets"][0]["asset"].as_str().unwrap().to_string();

    let v = run(&["transcribe", "-p", "p", "--model", "tiny.en", "--json"]);
    assert_eq!(v["assets"][0]["outcome"], "cached", "{v}");
    let v = run(&[
        "transcribe",
        "-p",
        "p",
        &id,
        "--model",
        "tiny.en",
        "--force",
        "--json",
    ]);
    assert_eq!(v["assets"][0]["outcome"], "done", "{v}");

    let out = e.cmd(&["transcribe", "-p", "p", "--model", "nope"]);
    assert!(!out.status.success());
    let out = e.cmd(&["transcribe", "-p", "p", "a9", "--model", "tiny.en"]);
    assert!(!out.status.success());
}
