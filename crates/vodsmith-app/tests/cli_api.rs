//! CLI over the API: the same script runs against a project file
//! (direct mode) and against a project a running app has open (an `ApiServer`
//! in this process, reached through the lock file and token); the outputs
//! must match, and in API mode the edits must show up in the live session,
//! journaled with the author the command line asked for.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use vodsmith_api::{ApiConfig, ApiServer, SharedSession};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::{A1, V1, clip, project_with_assets, secs};
use vodsmith_core::time::FrameRate;

/// V1: c10 = source 0..30 at 0, c11 = source 40..50 at 30; A1: c12 at 0..30.
fn seed(session: &mut ProjectSession) {
    session
        .execute(
            EditCommand::AddAsset {
                asset: project_with_assets().assets[0].clone(),
            },
            Author::User,
            None,
            None,
        )
        .unwrap();
    let mut second = clip(11, V1, secs(30), secs(10));
    second.source_in = secs(40);
    session
        .execute(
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
}

fn create(dir: &Path) -> ProjectSession {
    let mut s =
        ProjectSession::create(dir, ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080))
            .unwrap();
    seed(&mut s);
    s
}

fn vodsmith(dir: &Path, config: &Path, args: &[&str]) -> Result<String, String> {
    let out = common::vodsmith()
        .args(args)
        .arg("-p")
        .arg(dir)
        .env("VODSMITH_CONFIG_DIR", config)
        .env("XDG_CONFIG_HOME", config)
        .env("RUST_LOG", "warn")
        .output()
        .expect("spawn vodsmith");
    if out.status.success() {
        Ok(String::from_utf8(out.stdout).unwrap())
    } else {
        Err(String::from_utf8(out.stderr).unwrap())
    }
}

/// The script both modes run. `--json` for everything; `--agent` on some.
const SCRIPT: &[&[&str]] = &[
    &["status", "--json"],
    &["timeline", "--json"],
    &["split", "10s", "--json"],
    &["cut", "5s", "8s", "--json", "--agent"],
    &["marker", "add", "3s", "boss", "--json"],
    &["chapter", "add", "1s", "Intro", "--json", "--agent"],
    &["volume", "t3", "-6db", "--json"],
    &["mute", "t3", "--json"],
    &["trim", "c11", "in", "28s", "--json"],
    &["undo", "--json"],
    &["redo", "--json"],
    &["undo", "--json"],
    &["status", "--json"],
    &["timeline", "--json"],
    &["cuts", "--json"],
    &["find", "boss", "--json"],
    &["status"],
    &["timeline"],
    &["split", "10s"],
];

/// Drops machine-specific paths so two project directories compare equal.
fn normalize(mut v: Value, dir: &Path) -> Value {
    fn walk(v: &mut Value, dir: &str) {
        match v {
            Value::String(s) => *s = s.replace(dir, "<proj>"),
            Value::Array(a) => a.iter_mut().for_each(|x| walk(x, dir)),
            Value::Object(m) => m.values_mut().for_each(|x| walk(x, dir)),
            _ => {}
        }
    }
    walk(&mut v, &dir.display().to_string());
    v
}

fn run_script(dir: &Path, config: &Path) -> Vec<String> {
    SCRIPT
        .iter()
        .map(|args| match vodsmith(dir, config, args) {
            Ok(out) => out.replace(&dir.display().to_string(), "<proj>"),
            Err(e) => format!("ERROR {e}"),
        })
        .collect()
}

struct App {
    _server: ApiServer,
    shared: SharedSession,
    _rt: tokio::runtime::Runtime,
}

fn start_app(dir: &Path) -> App {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let shared = SharedSession::new(ProjectSession::open(dir).unwrap());
    let server = ApiServer::start(rt.handle(), shared.clone(), &ApiConfig::default()).unwrap();
    App {
        _server: server,
        shared,
        _rt: rt,
    }
}

#[test]
fn the_same_script_gives_the_same_output_in_both_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let direct: PathBuf = tmp.path().join("direct");
    let live: PathBuf = tmp.path().join("live");
    drop(create(&direct));
    drop(create(&live));

    let direct_out = run_script(&direct, config.path());

    let app = start_app(&live);
    let live_out = run_script(&live, config.path());

    for (i, (a, b)) in direct_out.iter().zip(&live_out).enumerate() {
        assert_eq!(a, b, "script step {i}: {:?}", SCRIPT[i]);
    }
    // The script really ran (not two identical errors).
    assert!(!direct_out[2].starts_with("ERROR"), "{}", direct_out[2]);
    let v: Value = serde_json::from_str(&direct_out[3]).unwrap();
    assert!(!v["summary"].as_str().unwrap().is_empty());
    assert!(direct_out[18].starts_with("Split"), "{}", direct_out[18]);

    // The live session holds the result; no direct run touched the file
    // behind its back.
    let direct_end = normalize(serde_json::from_str(&direct_out[12]).unwrap(), &direct);
    let live_status: Value = serde_json::from_str(&live_out[12]).unwrap();
    assert_eq!(normalize(live_status, &live), direct_end);
    // ... plus the final text-mode split.
    assert_eq!(
        app.shared.snapshot().revision,
        direct_end["revision"].as_u64().unwrap() + 1
    );
}

#[test]
fn api_mode_edits_show_up_live_with_the_right_author() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    drop(create(&dir));
    let app = start_app(&dir);
    let mut changes = app.shared.subscribe();
    let base = app.shared.revision();
    let depth = || app.shared.read(|s| s.stack().entries().len());
    let before = depth();

    // A user edit: journaled as the user, ungrouped, announced to the editor.
    vodsmith(&dir, config.path(), &["split", "10s"]).unwrap();
    let c = changes.try_recv().expect("the editor is told of the edit");
    assert_eq!(c.author, Author::User);
    assert_eq!(c.revision, base + 1);
    assert_eq!(app.shared.snapshot().clips.len(), 5);

    // An agent edit: journaled as the agent, in a group of its own.
    vodsmith(
        &dir,
        config.path(),
        &["chapter", "add", "2s", "Start", "--agent"],
    )
    .unwrap();
    let c = changes.try_recv().unwrap();
    assert_eq!(c.author, Author::Agent);
    assert_eq!(app.shared.snapshot().markers.len(), 1);

    let (users, agents) = app.shared.read(|s| {
        let e = &s.stack().entries()[before..];
        (
            e.iter().filter(|e| e.author == Author::User).count(),
            e.iter()
                .filter(|e| e.author == Author::Agent)
                .collect::<Vec<_>>()
                .len(),
        )
    });
    assert_eq!((users, agents), (1, 1));
    assert!(
        app.shared
            .read(|s| s.stack().entries()[before + 1].group.is_some())
    );
    assert!(
        app.shared
            .read(|s| s.stack().entries()[before].group.is_none())
    );

    // Undo from the command line steps the live journal.
    let out = vodsmith(&dir, config.path(), &["undo", "--json"]).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["revision"], app.shared.revision());
    assert!(app.shared.snapshot().markers.is_empty());

    // Stale revisions are refused and nothing changes.
    let rev = app.shared.revision();
    let err = vodsmith(
        &dir,
        config.path(),
        &["split", "20s", "--expected-revision", "1"],
    )
    .unwrap_err();
    assert!(err.contains("revision"), "{err}");
    assert_eq!(app.shared.revision(), rev);
}

#[test]
fn without_a_running_app_the_cli_edits_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    drop(create(&dir));
    vodsmith(&dir, config.path(), &["split", "10s"]).unwrap();
    let s = ProjectSession::open(&dir).unwrap();
    assert_eq!(s.project().clips.len(), 5);
    assert_eq!(s.stack().entries().last().unwrap().author, Author::User);
}

#[test]
fn export_text_writes_chapters_and_description_in_both_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    drop(create(&dir));
    let script: &[&[&str]] = &[
        &["chapter", "add", "0s", "Start"],
        &["chapter", "add", "12s", "Boss"],
        &["chapter", "add", "25s", "Loot"],
        &["marker", "add", "5s", "just a note"],
    ];
    let run = |out: &Path| {
        vodsmith(
            &dir,
            config.path(),
            &["export-text", "--json", "--out", out.to_str().unwrap()],
        )
        .unwrap()
    };

    // Direct mode.
    for args in script {
        vodsmith(&dir, config.path(), args).unwrap();
    }
    let a = tmp.path().join("a");
    let v: Value = serde_json::from_str(&run(&a)).unwrap();
    assert_eq!(v["chapter_count"], 3);
    assert_eq!(v["warnings"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(
        std::fs::read_to_string(a.join("chapters.txt")).unwrap(),
        "0:00 Start\n0:12 Boss\n0:25 Loot\n"
    );

    // Through the running app: set the description there, then export.
    let app = start_app(&dir);
    vodsmith(
        &dir,
        config.path(),
        &["chapter", "add", "28s", "Late", "--agent"],
    )
    .unwrap();
    app.shared
        .execute(
            EditCommand::SetMetadata {
                title: None,
                description: Some("A run.".into()),
                tags: Some(vec!["wow".into()]),
            },
            Author::User,
            None,
            None,
        )
        .unwrap();
    let b = tmp.path().join("b");
    let v: Value = serde_json::from_str(&run(&b)).unwrap();
    assert_eq!(v["chapter_count"], 4);
    // 25 s -> 28 s is under ten seconds, and so is the last one to the end.
    assert!(!v["warnings"].as_array().unwrap().is_empty(), "{v}");
    assert_eq!(
        std::fs::read_to_string(b.join("description.md")).unwrap(),
        "A run.\n\n0:00 Start\n0:12 Boss\n0:25 Loot\n0:28 Late\n\nTags: wow\n"
    );
}

// ----------------------------------------------------- ingest over the API

fn journal(app: &App) -> Vec<(Author, bool)> {
    app.shared.read(|s| {
        s.stack()
            .entries()
            .iter()
            .map(|e| (e.author, e.group.is_some()))
            .collect()
    })
}

fn new_empty(dir: &Path) {
    drop(
        ProjectSession::create(dir, ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080))
            .unwrap(),
    );
}

#[test]
fn add_add_streams_and_proxies_go_through_the_running_app() {
    let fixtures = vodsmith_media::require_fixtures!();
    let a = fixtures.join("a.mov");
    if !a.exists() {
        eprintln!("skipping: a.mov missing");
        return;
    }
    let a = a.to_str().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    new_empty(&dir);
    let app = start_app(&dir);
    let mut changes = app.shared.subscribe();

    // A stale revision is refused by the app and changes nothing.
    let err = vodsmith(
        &dir,
        config.path(),
        &["add", a, "--no-wait", "--expected-revision", "99"],
    )
    .unwrap_err();
    assert!(err.contains("revision"), "{err}");
    assert!(app.shared.snapshot().clips.is_empty());

    // add --agent --only-roles mic: placed on the app's session as the agent,
    // proxies and waveforms built (the CLI waited for them).
    let out = vodsmith(
        &dir,
        config.path(),
        &["add", a, "--json", "--agent", "--only-roles", "mic"],
    )
    .unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["revision"], app.shared.revision(), "{v}");
    assert_eq!(v["jobs_run"], true);
    assert_eq!(v["job_failures"].as_array().unwrap().len(), 0, "{v}");
    let c = changes.try_recv().expect("the editor is told of the add");
    assert_eq!(c.author, Author::Agent);
    let clips_after_add = app.shared.snapshot().clips.len();
    assert!(clips_after_add >= 2, "video + mic");
    assert_eq!(journal(&app).last().unwrap().0, Author::Agent);
    let key = v["files"][0]["cache_key"].as_str().unwrap();
    let paths = vodsmith_core::io::ProjectPaths::new(&dir);
    assert!(vodsmith_media::proxy::proxy_dir(&paths, key).is_dir());

    // add-streams fills in the streams that were left out, as the user.
    let out = vodsmith(&dir, config.path(), &["add-streams", "--json"]).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(
        v["assets"][0]["clips"].as_array().unwrap().len() >= 2,
        "{v}"
    );
    assert!(app.shared.snapshot().clips.len() > clips_after_add);
    let (author, grouped) = *journal(&app).last().unwrap();
    assert_eq!(author, Author::User);
    assert!(!grouped || author == Author::User);
    // Nothing left to add: a message, no new revision.
    let rev = app.shared.revision();
    let out = vodsmith(&dir, config.path(), &["add-streams", "--json", "--agent"]).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert!(v["assets"][0]["message"].is_string(), "{v}");
    assert_eq!(app.shared.revision(), rev);

    // proxies: the app (re)submits the jobs; nothing here takes the lock.
    let out = vodsmith(&dir, config.path(), &["proxies", "--json"]).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["assets"], 1);
    assert_eq!(v["failures"].as_array().unwrap().len(), 0, "{v}");
    assert_eq!(app.shared.revision(), rev);
}

#[test]
fn render_thumbnails_and_roughcut_run_beside_the_editor() {
    let fixtures = vodsmith_media::require_fixtures!();
    let a = fixtures.join("a.mov");
    if !a.exists() {
        eprintln!("skipping: a.mov missing");
        return;
    }
    let a = a.to_str().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    new_empty(&dir);
    vodsmith(&dir, config.path(), &["add", a]).unwrap();
    let app = start_app(&dir);
    let rev = app.shared.revision();

    // Thumbnails and a roughcut dry run only read the project.
    let thumbs = tmp.path().join("thumbs");
    vodsmith(
        &dir,
        config.path(),
        &["thumbnails", "-n", "2", "-o", thumbs.to_str().unwrap()],
    )
    .unwrap();
    assert!(thumbs.is_dir());
    let out = vodsmith(&dir, config.path(), &["roughcut", "--dry-run", "--json"]).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["applied"], false);
    assert_eq!(app.shared.revision(), rev);

    // A real roughcut analyses here and proposes through the app, as asked.
    let out = vodsmith(&dir, config.path(), &["roughcut", "--json", "--agent"]).unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    if v["applied"] == true {
        assert_eq!(v["revision"], app.shared.revision(), "{v}");
        assert!(app.shared.revision() > rev);
        assert_eq!(journal(&app).last().unwrap().0, Author::Agent);
        assert!(!app.shared.snapshot().suggested_cuts.is_empty());
    } else {
        assert_eq!(app.shared.revision(), rev, "{v}");
    }

    // Render reads a snapshot too: it must get past opening the project while
    // the app holds the lock (it may stop later without an NVENC encoder).
    let out_file = tmp.path().join("out.mp4");
    let r = common::vodsmith()
        .args(["render", "-p"])
        .arg(&dir)
        .arg("-o")
        .arg(&out_file)
        .env("VODSMITH_CONFIG_DIR", config.path())
        .env("XDG_CONFIG_HOME", config.path())
        .env("RUST_LOG", "warn")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&r.stderr);
    assert!(
        !stderr.contains("lock_held") && !stderr.contains("running VODsmith"),
        "{stderr}"
    );
    if have_nvenc() {
        assert!(r.status.success(), "{stderr}");
        assert!(out_file.exists());
    }
}

fn have_nvenc() -> bool {
    Command::new("gst-inspect-1.0")
        .arg("nvh264enc")
        .output()
        .is_ok_and(|o| o.status.success())
        && Command::new("ffmpeg").arg("-version").output().is_ok()
}
