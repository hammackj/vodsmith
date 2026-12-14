//! `vodsmith short ...`: add, crop, edit, remove, render and the
//! highlight suggestions, with and without an editor holding the project.

mod common;

use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use serde_json::Value;
use vodsmith_api::{ApiConfig, ApiServer, SharedSession, ShortRenderHook};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::{V1, clip, project_with_assets, secs};
use vodsmith_core::time::{FrameRate, Ns, Range};
use vodsmith_media::highlights::Highlight;

/// 120 s on the timeline: the 60 s test recording twice.
fn project(dir: &Path) -> ProjectSession {
    let mut s =
        ProjectSession::create(dir, ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080))
            .unwrap();
    s.execute(
        EditCommand::AddAsset {
            asset: project_with_assets().assets[0].clone(),
        },
        Author::User,
        None,
        None,
    )
    .unwrap();
    s.execute(
        EditCommand::InsertClips {
            clips: vec![
                clip(10, V1, secs(0), secs(60)),
                clip(11, V1, secs(60), secs(60)),
            ],
        },
        Author::User,
        None,
        None,
    )
    .unwrap();
    s
}

struct Env {
    root: tempfile::TempDir,
    config: tempfile::TempDir,
    runtime: tempfile::TempDir,
}

impl Env {
    fn new() -> Env {
        let e = Env {
            root: tempfile::tempdir().unwrap(),
            config: tempfile::tempdir().unwrap(),
            runtime: tempfile::tempdir().unwrap(),
        };
        drop(project(&e.dir()));
        e
    }

    fn dir(&self) -> std::path::PathBuf {
        self.root.path().join("proj")
    }

    fn cmd(&self, args: &[&str]) -> Output {
        common::vodsmith()
            .args(args)
            .arg("-p")
            .arg(self.dir())
            .current_dir(self.root.path())
            .env("VODSMITH_CONFIG_DIR", self.config.path())
            .env("VODSMITH_LIBRARY_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
            .env("XDG_RUNTIME_DIR", self.runtime.path())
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

    fn fails(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(!out.status.success(), "{args:?} should fail");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }
}

#[test]
fn add_crop_edit_remove_in_direct_mode() {
    let e = Env::new();
    let out = e.json(&[
        "short",
        "add",
        "Boss kill",
        "--from",
        "10s",
        "--to",
        "30s",
        "--captions",
        "--json",
    ]);
    assert!(
        out["summary"].as_str().unwrap().contains("Boss kill"),
        "{out}"
    );
    let list = e.json(&["short", "list", "--json"]);
    let s = &list["shorts"][0];
    assert_eq!(s["name"], "Boss kill");
    assert_eq!(s["duration_ns"], 20_000_000_000i64);
    assert_eq!(s["captions"]["lines"], 2);
    assert_eq!(s["created_by"], "user");
    let id = s["id"].as_str().unwrap().to_string();

    e.json(&[
        "short", "crop", &id, "--key", "0s=0.3", "--key", "10s=0.7", "--agent", "--json",
    ]);
    let list = e.json(&["short", "list", "--json"]);
    assert_eq!(list["shorts"][0]["crop"].as_array().unwrap().len(), 2);
    assert_eq!(list["shorts"][0]["crop"][1]["at_ns"], 10_000_000_000i64);
    {
        let s = ProjectSession::open(e.dir()).unwrap();
        assert_eq!(s.stack().entries().last().unwrap().author, Author::Agent);
    }

    e.json(&[
        "short",
        "edit",
        &id,
        "--to",
        "35s",
        "--no-captions",
        "--hide-titles",
        "--name",
        "Boss kill 2",
        "--json",
    ]);
    let text = String::from_utf8(e.cmd(&["short", "list"]).stdout).unwrap();
    assert!(text.contains("Boss kill 2"), "{text}");
    assert!(
        text.contains("no captions") && text.contains("titles hidden"),
        "{text}"
    );
    assert!(text.contains("2 crop keys"), "{text}");

    e.json(&["short", "crop", &id, "--clear", "--json"]);
    let list = e.json(&["short", "list", "--json"]);
    assert!(list["shorts"][0]["crop"].as_array().unwrap().is_empty());
    // Each was one undo step: undo the clear, the edit, the crop and the add.
    for _ in 0..4 {
        e.json(&["undo", "--json"]);
    }
    let list = e.json(&["short", "list", "--json"]);
    assert!(list["shorts"].as_array().unwrap().is_empty());

    e.json(&["short", "add", "--from", "1:00", "--to", "1:20", "--json"]);
    let list = e.json(&["short", "list", "--json"]);
    let id = list["shorts"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(list["shorts"][0]["name"], "Short 0-01-00.000");
    e.json(&["short", "remove", &id, "--json"]);
    let list = e.json(&["short", "list", "--json"]);
    assert!(list["shorts"].as_array().unwrap().is_empty());
}

#[test]
fn bad_input_changes_nothing() {
    let e = Env::new();
    let base = ProjectSession::open(e.dir()).unwrap().revision();
    e.json(&["short", "add", "A", "--from", "0s", "--to", "10s", "--json"]);
    let after_add = base + 1;
    for args in [
        // Over the limit, backwards, past the end, bad name, bad captions.
        &["short", "add", "B", "--from", "0s", "--to", "90s"][..],
        &["short", "add", "B", "--from", "20s", "--to", "10s"],
        &["short", "add", "B", "--from", "100s", "--to", "130s"],
        &["short", "add", "a/b", "--from", "0s", "--to", "10s"],
        &[
            "short",
            "add",
            "B",
            "--from",
            "0s",
            "--to",
            "10s",
            "--caption-size",
            "5",
        ],
        &[
            "short",
            "add",
            "B",
            "--from",
            "0s",
            "--to",
            "10s",
            "--captions",
            "--no-captions",
        ],
        // Unknown short, nothing to change, bad keys.
        &["short", "edit", "h99", "--name", "x"],
        &["short", "edit", "h13"],
        &["short", "crop", "h13"],
        &["short", "crop", "h13", "--key", "0s"],
        &["short", "crop", "h13", "--key", "0s=abc"],
        &["short", "crop", "h13", "--key", "50s=0.5"],
        &["short", "remove", "h99"],
        &["short", "remove", "nope"],
        &["short", "accept", "g1"],
        &["short", "accept"],
        &["short", "reject", "--all"],
    ] {
        let out = e.cmd(args);
        assert!(!out.status.success(), "{args:?} should fail");
    }
    assert_eq!(ProjectSession::open(e.dir()).unwrap().revision(), after_add);
}

#[test]
fn suggest_without_signals_prints_why_and_accept_needs_the_editor() {
    let e = Env::new();
    let out = e.cmd(&["short", "suggest"]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("(no suggestions)"), "{text}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("nothing to score"), "{err}");
    let err = e.fails(&["short", "accept", "g1"]);
    assert!(err.contains("running editor"), "{err}");
    // Rendering a short that is not there, and one that cannot be rendered
    // (the recording is not on this disk), fail with a reason.
    let err = e.fails(&["short", "render", "h99"]);
    assert!(err.contains("h99"), "{err}");
    e.json(&["short", "add", "A", "--from", "0s", "--to", "10s", "--json"]);
    let id = e.json(&["short", "list", "--json"])["shorts"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let err = e.fails(&["short", "render", &id]);
    assert!(err.contains(&id), "{err}");
}

/// A renderer that makes a tiny real video with ffmpeg (so the cover can be
/// grabbed); `None` when there is no ffmpeg.
fn fake_hook(export: std::path::PathBuf) -> Option<ShortRenderHook> {
    std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .ok()?;
    let renderer: vodsmith_media::shorts::ShortRenderer = Arc::new(|req, _ctx| {
        std::fs::create_dir_all(req.out.parent().unwrap()).unwrap();
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("color=c=blue:s=64x64:d=2:r=10")
            .args(["-pix_fmt", "yuv420p"])
            .arg(&req.out)
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            Ok(())
        } else {
            Err(vodsmith_media::jobs::JobError::Failed(
                "ffmpeg failed".into(),
            ))
        }
    });
    Some(ShortRenderHook {
        renderer,
        export_dir: Arc::new(move |_| export.clone()),
    })
}

#[test]
fn with_the_project_open_in_an_editor_it_is_live_and_suggestions_are_accepted() {
    let e = Env::new();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let shared = SharedSession::new(ProjectSession::open(e.dir()).unwrap());
    let export = e.root.path().join("exports");
    let config = ApiConfig {
        jobs: Some(vodsmith_media::jobs::JobQueue::new(
            rt.handle().clone(),
            None,
        )),
        short_render: fake_hook(export.clone()),
        ..ApiConfig::default()
    };
    let _server = ApiServer::start(rt.handle(), shared.clone(), &config).unwrap();
    let mut changes = shared.subscribe();

    e.json(&[
        "short", "add", "Live", "--from", "5s", "--to", "25s", "--json",
    ]);
    let c = changes.try_recv().expect("the editor is told");
    assert_eq!(c.author, Author::User);
    assert_eq!(shared.snapshot().shorts.len(), 1);
    let id = shared.snapshot().shorts[0].id.to_string();
    e.json(&["short", "crop", &id, "--key", "0s=0.4", "--agent", "--json"]);
    let c = changes.try_recv().expect("the editor is told");
    assert_eq!(c.author, Author::Agent);
    assert_eq!(shared.snapshot().shorts[0].crop.len(), 1);

    // Suggestions the editor holds are listed and can be accepted.
    shared.replace_short_suggestions(
        vec![Highlight {
            range: Range::new(Ns(40_000_000_000), Ns(60_000_000_000)),
            score: 5.0,
            reason: "1 death".into(),
        }],
        shared.revision(),
    );
    let list = e.json(&["short", "list", "--json"]);
    assert_eq!(list["suggestions"][0]["id"], "g1");
    let text = String::from_utf8(e.cmd(&["short", "list"]).stdout).unwrap();
    assert!(
        text.contains("suggestions:") && text.contains("1 death"),
        "{text}"
    );
    let out = e.json(&["short", "accept", "g1", "--name", "From g1", "--json"]);
    assert_eq!(out["accepted"][0], "g1");
    assert_eq!(shared.snapshot().shorts.len(), 2);
    assert!(shared.short_suggestions().is_empty());
    e.fails(&["short", "reject", "g1"]);

    // Rendering is queued on the editor's queue and the CLI waits for it.
    if config.short_render.is_some() {
        let out = e.json(&["short", "render", &id, "--json"]);
        assert_eq!(out["state"], "done", "{out}");
        assert!(Path::new(out["video"].as_str().unwrap()).is_file());
        assert!(Path::new(out["cover"].as_str().unwrap()).is_file());
        assert!(
            out["video"]
                .as_str()
                .unwrap()
                .starts_with(export.to_str().unwrap())
        );
    }
}
