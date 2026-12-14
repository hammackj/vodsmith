//! `vodsmith roles`: list and change the audio track roles, with and
//! without an editor holding the project, as the user or the agent, and
//! remembering the roles as the default for the layout.

mod common;

use std::path::Path;
use std::process::Output;

use serde_json::Value;
use vodsmith_api::{ApiConfig, ApiServer, SharedSession};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{AudioRole, Author, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::project_with_assets;
use vodsmith_core::time::FrameRate;

/// A project with the two test recordings: a5 has a mic and a game track
/// (untitled), a6 has one mic track.
fn project(dir: &Path) -> ProjectSession {
    let mut s =
        ProjectSession::create(dir, ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080))
            .unwrap();
    for asset in project_with_assets().assets {
        s.execute(EditCommand::AddAsset { asset }, Author::User, None, None)
            .unwrap();
    }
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

    fn roles_file(&self) -> std::path::PathBuf {
        self.config.path().join("track-roles.json")
    }
}

fn roles_of(dir: &Path, asset: usize) -> Vec<AudioRole> {
    let s = ProjectSession::open(dir).unwrap();
    s.project().assets[asset]
        .audio
        .iter()
        .map(|a| a.role)
        .collect()
}

#[test]
fn lists_then_sets_the_mic_as_the_user_in_one_undo_step() {
    let e = Env::new();
    let listing = e.json(&["roles", "--json"]);
    assert_eq!(listing["applied"], false);
    assert_eq!(listing["assets"].as_array().unwrap().len(), 2);
    let text = String::from_utf8(e.cmd(&["roles", "a5"]).stdout).unwrap();
    assert!(text.contains("track 1: mic"), "{text}");
    assert!(text.contains("track 2: game"), "{text}");

    let out = e.json(&["roles", "a5", "--set", "1=game", "--set", "2=mic", "--json"]);
    assert_eq!(out["applied"], true);
    assert_eq!(out["mic_changed"], true);
    assert_eq!(out["remembered"], false);
    assert!(!e.roles_file().exists(), "nothing is remembered unasked");
    assert_eq!(roles_of(&e.dir(), 0), [AudioRole::Game, AudioRole::Mic]);
    {
        let s = ProjectSession::open(e.dir()).unwrap();
        assert_eq!(s.stack().entries().last().unwrap().author, Author::User);
    }

    // One undo step puts both back.
    e.json(&["undo", "--json"]);
    assert_eq!(roles_of(&e.dir(), 0), [AudioRole::Mic, AudioRole::Game]);
}

#[test]
fn the_agent_flag_and_bad_input() {
    let e = Env::new();
    e.json(&["roles", "a5", "--set", "2=music", "--agent", "--json"]);
    let s = ProjectSession::open(e.dir()).unwrap();
    assert_eq!(s.stack().entries().last().unwrap().author, Author::Agent);
    drop(s);

    for args in [
        // Several recordings, none named.
        &["roles", "--set", "1=game"][..],
        &["roles", "a5", "--set", "9=mic"],
        &["roles", "a5", "--set", "0=mic"],
        &["roles", "a5", "--set", "2=drums"],
        &["roles", "a5", "--set", "mic"],
        &["roles", "a5", "--set", "2=music"], // already that
        &["roles", "a9", "--set", "2=mic"],
        &["roles", "a5", "--remember"], // nothing to remember
    ] {
        let out = e.cmd(args);
        assert!(!out.status.success(), "{args:?} should fail");
    }
    assert_eq!(roles_of(&e.dir(), 0), [AudioRole::Mic, AudioRole::Music]);
}

#[test]
fn remember_saves_the_roles_for_the_layout() {
    let e = Env::new();
    let out = e.json(&[
        "roles",
        "a5",
        "--set",
        "1=unused",
        "--set",
        "2=mic",
        "--remember",
        "--json",
    ]);
    assert_eq!(out["remembered"], true, "{out}");
    let saved: Value = serde_json::from_slice(&std::fs::read(e.roles_file()).unwrap()).unwrap();
    let layouts = saved["layouts"].as_object().unwrap();
    assert_eq!(layouts.len(), 1);
    let (_, roles) = layouts.iter().next().unwrap();
    assert_eq!(roles, &serde_json::json!(["unused", "mic"]));
}

#[test]
fn with_the_project_open_in_an_editor_the_change_is_live() {
    let e = Env::new();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let shared = SharedSession::new(ProjectSession::open(e.dir()).unwrap());
    let _server = ApiServer::start(rt.handle(), shared.clone(), &ApiConfig::default()).unwrap();
    let mut changes = shared.subscribe();
    let base = shared.revision();

    // Listing needs no write; the change goes through the running app.
    let listing = e.json(&["roles", "a5", "--json"]);
    assert_eq!(listing["assets"][0]["tracks"][0]["role"], "mic");
    let out = e.json(&["roles", "a5", "--set", "2=mic", "--set", "1=game", "--json"]);
    assert_eq!(out["applied"], true);
    let c = changes.try_recv().expect("the editor is told");
    assert_eq!(c.author, Author::User);
    assert_eq!(shared.revision(), base + 1);
    let a = shared.snapshot().assets[0].clone();
    assert_eq!(a.audio[1].role, AudioRole::Mic);

    // --agent is recorded as the agent.
    e.json(&["roles", "a5", "--set", "1=music", "--agent", "--json"]);
    let c = changes.try_recv().expect("the editor is told");
    assert_eq!(c.author, Author::Agent);
}
