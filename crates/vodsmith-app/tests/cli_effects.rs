//! `vodsmith effect ...`: kinds, list, add, edit, keys, move and
//! remove, with the project in a file and open in an editor.

mod common;

use std::path::Path;
use std::process::Output;

use serde_json::Value;
use vodsmith_api::{ApiConfig, ApiServer, SharedSession};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::effect::{EffectOwner, EffectParam, EffectParams};
use vodsmith_core::model::{Author, ClipId, ProjectSettings, TrackId};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::{A1, GAME, V1, clip, project_with_assets};
use vodsmith_core::time::{FrameRate, Ns};

/// c10 on the audio track t3 (5 s), c11 on the video track t1.
fn project(dir: &Path) {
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
    let mut audio = clip(10, A1, Ns::ZERO, Ns(5_000_000_000));
    audio.asset = GAME;
    s.execute(
        EditCommand::InsertClips {
            clips: vec![audio, clip(11, V1, Ns::ZERO, Ns(5_000_000_000))],
        },
        Author::User,
        None,
        None,
    )
    .unwrap();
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
        project(&e.dir());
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

    fn text(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "vodsmith {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn fails(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(!out.status.success(), "{args:?} should fail");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn open(&self) -> ProjectSession {
        ProjectSession::open(self.dir()).unwrap()
    }
}

/// The id in `Add gain effect to c10 (e7)`.
fn new_id(add: &Value) -> String {
    let s = add["summary"].as_str().unwrap();
    s.rsplit_once('(')
        .and_then(|(_, r)| r.strip_suffix(')'))
        .unwrap_or_else(|| panic!("no id in {s:?}"))
        .to_string()
}

#[test]
fn kinds_come_from_the_registry() {
    let e = Env::new();
    let out = e.json(&["effect", "kinds", "--json"]);
    let kinds = out["kinds"].as_array().unwrap();
    assert_eq!(kinds.len(), vodsmith_core::effect::EffectKind::ALL.len());
    let gain = kinds.iter().find(|k| k["name"] == "gain").unwrap();
    assert_eq!(gain["params"][0]["name"], "gain");
    assert_eq!(gain["params"][0]["neutral"], 1.0);
    assert_eq!(gain["defaults"]["kind"], "gain");
    let text = e.text(&["effect", "kinds"]);
    assert!(
        text.contains("gain: on audio; gain 0..4 (neutral 1)"),
        "{text}"
    );
}

#[test]
fn add_edit_key_move_and_remove_in_direct_mode() {
    let e = Env::new();
    assert!(e.text(&["effect", "list"]).contains("no effects"));

    let add = e.json(&[
        "effect", "add", "gain", "--clip", "c10", "--set", "gain=0.5", "--json",
    ]);
    let id = new_id(&add);
    {
        let s = e.open();
        let fx = &s.project().effects;
        assert_eq!(fx.len(), 1);
        assert_eq!(fx[0].id.to_string(), id);
        assert_eq!(fx[0].owner, EffectOwner::Clip(ClipId(10)));
        assert_eq!(fx[0].params.static_value(EffectParam::Gain), Some(0.5));
        assert_eq!(s.stack().entries().last().unwrap().author, Author::User);
    }

    // A second one, placed first, as the agent.
    let add2 = e.json(&[
        "effect", "add", "gain", "--clip", "c10", "--index", "0", "--agent", "--json",
    ]);
    let id2 = new_id(&add2);
    assert_eq!(e.open().project().effects[0].id.to_string(), id2);
    assert_eq!(
        e.open().stack().entries().last().unwrap().author,
        Author::Agent
    );

    e.json(&[
        "effect",
        "edit",
        &id,
        "--disable",
        "--set",
        "gain=2",
        "--json",
    ]);
    {
        let s = e.open();
        let fx = s.project().effect(id.parse().unwrap()).unwrap();
        assert!(!fx.enabled);
        assert_eq!(fx.params.static_value(EffectParam::Gain), Some(2.0));
    }

    // Keys: plain seconds and a clock; clip times are relative to the clip.
    e.json(&[
        "effect",
        "keys",
        &id,
        "--key",
        "gain@1=1",
        "--key",
        "gain@0:03.5=0",
        "--json",
    ]);
    {
        let s = e.open();
        let keys = s
            .project()
            .effect(id.parse().unwrap())
            .unwrap()
            .keys_of(EffectParam::Gain)
            .unwrap()
            .to_vec();
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0].at, Ns(1_000_000_000));
        assert_eq!(keys[1].at, Ns(3_500_000_000));
        assert_eq!(keys[1].value, 0.0);
    }
    let list = e.json(&["effect", "list", "--clip", "c10", "--json"]);
    assert_eq!(list["effects"].as_array().unwrap().len(), 2);
    assert_eq!(list["effects"][0]["id"], id2.as_str());
    assert_eq!(
        list["effects"][1]["keys"][0]["keys"][1]["at"],
        "0:00:03.500"
    );
    let text = e.text(&["effect", "list"]);
    assert!(text.contains(&id) && text.contains("gain 2 keys"), "{text}");

    e.json(&["effect", "keys", &id, "--clear", "gain", "--json"]);
    assert!(e.open().project().effects[1].keys.is_empty());

    e.json(&["effect", "move", &id, "0", "--json"]);
    assert_eq!(e.open().project().effects[0].id.to_string(), id);
    e.json(&["effect", "remove", &id, "--json"]);
    assert_eq!(e.open().project().effects.len(), 1);
    e.json(&["undo", "--json"]);
    assert_eq!(e.open().project().effects.len(), 2);
}

#[test]
fn a_track_effect_keys_in_timeline_time() {
    let e = Env::new();
    let add = e.json(&["effect", "add", "gain", "--track", "t3", "--json"]);
    let id = new_id(&add);
    e.json(&[
        "effect",
        "keys",
        &id,
        "--key",
        "gain@30s=0.5",
        "--key",
        "gain@45s=1",
        "--json",
    ]);
    let s = e.open();
    let fx = s.project().effect(id.parse().unwrap()).unwrap();
    assert_eq!(fx.owner, EffectOwner::Track(TrackId(3)));
    assert_eq!(
        fx.keys_of(EffectParam::Gain).unwrap()[0].at,
        Ns(30_000_000_000)
    );
}

#[test]
fn bad_input_is_refused_with_the_schema_and_changes_nothing() {
    let e = Env::new();
    let id = new_id(&e.json(&["effect", "add", "gain", "--clip", "c10", "--json"]));
    let before = e.open().revision();

    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec!["effect", "add", "wobble", "--clip", "c10"], "gain"),
        (
            vec![
                "effect", "add", "gain", "--clip", "c10", "--set", "volume=1",
            ],
            "gain 0..4",
        ),
        (
            vec!["effect", "add", "gain", "--clip", "c10", "--set", "gain=9"],
            "gain 0..4",
        ),
        (
            vec!["effect", "add", "gain", "--clip", "c10", "--set", "gain"],
            "NAME=VALUE",
        ),
        (vec!["effect", "add", "gain", "--clip", "c11"], "audio"),
        (vec!["effect", "add", "gain", "--clip", "c99"], "c99"),
        (vec!["effect", "add", "gain"], "required"),
        (
            vec![
                "effect",
                "add",
                "gain",
                "--params",
                "{\"kind\":\"nope\"}",
                "--clip",
                "c10",
            ],
            "params",
        ),
        (vec!["effect", "edit", &id], "nothing to change"),
        (vec!["effect", "edit", "e999", "--disable"], "e999"),
        (
            vec!["effect", "keys", &id, "--key", "gain@1s"],
            "PARAM@TIME=VALUE",
        ),
        (
            vec!["effect", "keys", &id, "--key", "gain@1s=9"],
            "gain 0..4",
        ),
        (vec!["effect", "keys", &id, "--key", "gain@60s=1"], "clip"),
        (
            vec!["effect", "keys", &id, "--key", "pitch@1s=1"],
            "gain 0..4",
        ),
        (vec!["effect", "move", &id, "5"], "position"),
    ];
    for (args, want) in cases {
        let err = e.fails(&args);
        assert!(err.contains(want), "{args:?}: {err}");
    }
    assert_eq!(e.open().revision(), before);
    assert_eq!(e.open().project().effects.len(), 1);
}

#[test]
fn with_the_project_open_in_an_editor_it_is_live() {
    let e = Env::new();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let shared = SharedSession::new(ProjectSession::open(e.dir()).unwrap());
    let _server = ApiServer::start(rt.handle(), shared.clone(), &ApiConfig::default()).unwrap();
    let mut changes = shared.subscribe();

    let add = e.json(&[
        "effect", "add", "gain", "--clip", "c10", "--set", "gain=0.8", "--agent", "--json",
    ]);
    let id = new_id(&add);
    let c = changes.try_recv().expect("the editor is told");
    assert_eq!(c.author, Author::Agent);
    let snap = shared.snapshot();
    assert_eq!(snap.effects.len(), 1);
    assert!(matches!(
        snap.effects[0].params,
        EffectParams::Gain(g) if g.gain == 0.8
    ));

    e.json(&[
        "effect",
        "keys",
        &id,
        "--key",
        "gain@0s=1",
        "--key",
        "gain@2s=0",
        "--json",
    ]);
    let c = changes.try_recv().expect("the editor is told");
    assert_eq!(c.author, Author::User);
    assert_eq!(shared.snapshot().effects[0].keys.len(), 1);

    let list = e.json(&["effect", "list", "--json"]);
    assert_eq!(list["effects"][0]["id"], id.as_str());
    e.json(&["effect", "remove", &id, "--json"]);
    assert!(shared.snapshot().effects.is_empty());
}
