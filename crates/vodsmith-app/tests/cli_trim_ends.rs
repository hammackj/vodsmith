//! `vodsmith trim-ends` on a project whose Mic silence is cached.

mod common;

use std::path::Path;
use std::process::Output;

use serde_json::Value;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::io::ProjectPaths;
use vodsmith_core::model::{Author, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::{A1, V1, clip, project_with_assets, secs};
use vodsmith_core::time::{FrameRate, Ns, Range};
use vodsmith_media::cache::{Artifact, ArtifactKind, CacheDb};
use vodsmith_media::settings::AnalysisSettings;
use vodsmith_media::silence::SilenceResult;

/// V1: c10 = source 0..30 at 0, c11 = source 40..50 at 30; A1: c12 at 0..30.
/// The Mic is silent 0-5 s and 20-60 s of the source: speech 5-20 s.
fn project(dir: &Path) {
    let mut s =
        ProjectSession::create(dir, ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080))
            .unwrap();
    let asset = project_with_assets().assets[0].clone();
    s.execute(
        EditCommand::AddAsset {
            asset: asset.clone(),
        },
        Author::User,
        None,
        None,
    )
    .unwrap();
    let mut second = clip(11, V1, secs(30), secs(10));
    second.source_in = secs(40);
    s.execute(
        EditCommand::InsertClips {
            clips: vec![
                clip(10, V1, secs(0), secs(30)),
                second,
                clip(12, A1, secs(0), secs(30)),
            ],
        },
        Author::User,
        None,
        None,
    )
    .unwrap();
    drop(s);
    let db = CacheDb::open(&ProjectPaths::new(dir)).unwrap();
    let sil = SilenceResult {
        window: Ns(50_000_000),
        ranges: vec![
            Range::new(Ns::ZERO, secs(5)),
            Range::new(secs(20), secs(60)),
        ],
        rms_db: vec![],
    };
    db.put_artifact(&Artifact::ready(
        &asset.cache_key,
        ArtifactKind::Silence,
        &AnalysisSettings::default().mic_params().hash(0),
        None,
        Some(sil.encode()),
    ))
    .unwrap();
}

struct Env {
    root: tempfile::TempDir,
    config: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        let e = Env {
            root: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
        };
        project(&e.root.path().join("proj"));
        e
    }

    fn cmd(&self, args: &[&str]) -> Output {
        common::vodsmith()
            .args(args)
            .current_dir(self.root.path())
            .env("VODSMITH_CONFIG_DIR", self.config.path())
            .env("VODSMITH_LIBRARY_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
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
}

#[test]
fn dry_run_prints_the_ranges_and_changes_nothing_then_apply_and_undo() {
    let e = Env::new();
    let before = e.json(&["status", "-p", "proj", "--json"]);

    let d = e.json(&["trim-ends", "-p", "proj", "--dry-run", "--json"]);
    assert_eq!(d["applied"], false, "{d}");
    assert_eq!(d["head"]["end_ns"], 4_500_000_000i64);
    assert_eq!(d["tail"]["start_ns"], 21_000_000_000i64);
    assert_eq!(d["speech"][0]["first_ns"], 5_000_000_000i64);
    assert_eq!(d["speech"][0]["last_ns"], 20_000_000_000i64);
    let after = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(before["revision"], after["revision"]);

    // Human output names the ranges.
    let out = e.cmd(&["trim-ends", "-p", "proj", "--dry-run"]);
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("remove start"), "{text}");
    assert!(
        text.contains("Would trim 4.5 s from the start and 19.0 s"),
        "{text}"
    );

    // Apply with a custom margin, as the agent: one undo step.
    let a = e.json(&[
        "trim-ends",
        "-p",
        "proj",
        "--agent",
        "--lead-in",
        "1s",
        "--tail-out",
        "2s",
        "--json",
    ]);
    assert_eq!(a["applied"], true, "{a}");
    assert_eq!(
        a["summary"],
        "Trimmed 4.0 s from the start and 18.0 s from the end"
    );
    let st = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(
        st["undo_depth"].as_i64().unwrap(),
        before["undo_depth"].as_i64().unwrap() + 1
    );
    e.cmd(&["undo", "-p", "proj"]);
    let st = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(st["undo_depth"], before["undo_depth"]);
}

#[test]
fn already_tight_is_nothing_to_do() {
    let e = Env::new();
    let ok = e.cmd(&["trim-ends", "-p", "proj"]);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let again = e.cmd(&["trim-ends", "-p", "proj", "--json"]);
    assert!(!again.status.success());
    // With --json the coded error is on stdout.
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&again.stdout),
        String::from_utf8_lossy(&again.stderr)
    );
    assert!(text.contains("nothing_to_do"), "{text}");
    assert!(text.contains("already starts within"), "{text}");
}
