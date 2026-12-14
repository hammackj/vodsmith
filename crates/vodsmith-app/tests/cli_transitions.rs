//! `vodsmith transition` and `vodsmith fade`: the same script in
//! direct file mode and through a running app, with the same output, and the
//! live session showing the result.

mod common;

use std::path::{Path, PathBuf};

use serde_json::Value;
use vodsmith_api::{ApiConfig, ApiServer, SharedSession};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, LinkId, ProjectSettings, TransitionKind};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::{A1, V1, clip, project_with_assets, secs};
use vodsmith_core::time::FrameRate;

/// V1: c10 = source 0..30 at 0, c11 = source 40..50 at 30 (handles of 30 s
/// and 40 s at the cut); A1: c12 = source 0..30 at 0, linked to c10.
fn create(dir: &Path) -> ProjectSession {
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
    let mut first = clip(10, V1, secs(0), secs(30));
    first.link_group = Some(LinkId(1));
    let mut second = clip(11, V1, secs(30), secs(10));
    second.source_in = secs(40);
    let mut audio = clip(12, A1, secs(0), secs(30));
    audio.link_group = Some(LinkId(1));
    s.execute(
        EditCommand::InsertClips {
            clips: vec![first, second, audio],
        },
        Author::User,
        None,
        None,
    )
    .unwrap();
    s
}

fn vodsmith(dir: &Path, tmp: &Path, args: &[&str]) -> Result<String, String> {
    let out = common::vodsmith()
        .args(args)
        .arg("-p")
        .arg(dir)
        .env("VODSMITH_CONFIG_DIR", tmp.join("config"))
        .env("XDG_CONFIG_HOME", tmp.join("xdg"))
        .env("VODSMITH_LIBRARY_DIR", tmp.join("library"))
        .env("RUST_LOG", "warn")
        .output()
        .expect("spawn vodsmith");
    if out.status.success() {
        Ok(String::from_utf8(out.stdout).unwrap())
    } else {
        Err(String::from_utf8(out.stderr).unwrap())
    }
}

const SCRIPT: &[&[&str]] = &[
    &[
        "transition",
        "add",
        "--at",
        "30s",
        "--duration",
        "2s",
        "--json",
    ],
    &["transition", "list", "--json"],
    &["transition", "list"],
    &["timeline"],
    &["status"],
    &[
        "transition",
        "set",
        "x13",
        "--kind",
        "dip",
        "--duration",
        "15f",
        "--json",
    ],
    &["transition", "list", "--json"],
    &[
        "fade", "c10", "--in", "1s", "--out", "2s", "--json", "--agent",
    ],
    &["timeline", "--json"],
    &["transition", "remove", "x13", "--json"],
    &["transition", "list"],
    &["undo", "--json"],
    &["transition", "list", "--json"],
];

fn run_script(dir: &Path, tmp: &Path) -> Vec<String> {
    SCRIPT
        .iter()
        .map(|args| match vodsmith(dir, tmp, args) {
            Ok(out) => out.replace(&dir.display().to_string(), "<proj>"),
            Err(e) => format!("ERROR {e}"),
        })
        .collect()
}

#[test]
fn the_same_script_gives_the_same_output_in_both_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let direct: PathBuf = tmp.path().join("direct");
    let live: PathBuf = tmp.path().join("live");
    drop(create(&direct));
    drop(create(&live));

    let direct_out = run_script(&direct, tmp.path());

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let shared = SharedSession::new(ProjectSession::open(&live).unwrap());
    let _server = ApiServer::start(rt.handle(), shared.clone(), &ApiConfig::default()).unwrap();
    let live_out = run_script(&live, tmp.path());

    for (i, (a, b)) in direct_out.iter().zip(&live_out).enumerate() {
        assert_eq!(a, b, "script step {i}: {:?}", SCRIPT[i]);
    }
    for (i, out) in direct_out.iter().enumerate() {
        assert!(!out.starts_with("ERROR"), "step {i}: {out}");
    }

    // The JSON list.
    let v: Value = serde_json::from_str(&direct_out[1]).unwrap();
    let t = &v[0];
    assert_eq!(t["id"], "x13");
    assert_eq!(t["kind"], "dissolve");
    assert_eq!(t["left"], "c10");
    assert_eq!(t["right"], "c11");
    assert_eq!(t["at_ns"], 30_000_000_000i64);
    assert_eq!(t["duration_ns"], 2_000_000_000i64);
    assert_eq!(t["left_handle_ns"], 30_000_000_000i64);
    // Text outputs show it.
    assert!(direct_out[2].contains("dissolve") && direct_out[2].contains("c10 -> c11"));
    assert!(
        direct_out[3].contains("transition x13"),
        "{}",
        direct_out[3]
    );
    assert!(direct_out[4].contains("transitions 1"), "{}", direct_out[4]);
    // Set, then the fade (linked audio too), shown in the timeline.
    let v: Value = serde_json::from_str(&direct_out[6]).unwrap();
    assert_eq!(v[0]["kind"], "dip_to_black");
    assert_eq!(v[0]["duration_ns"], 500_000_000i64);
    let tl: Value = serde_json::from_str(&direct_out[8]).unwrap();
    assert_eq!(tl["transitions"].as_array().unwrap().len(), 1);
    let fades: Vec<(String, i64)> = tl["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|t| t["items"].as_array().unwrap())
        .filter_map(|c| {
            Some((
                c["id"].as_str()?.to_string(),
                c.get("fade_in_ns")?.as_i64()?,
            ))
        })
        .collect();
    assert!(fades.contains(&("c10".into(), 1_000_000_000)), "{fades:?}");
    assert!(fades.contains(&("c12".into(), 1_000_000_000)), "{fades:?}");
    // Remove, then undo brings it back.
    assert!(
        direct_out[10].contains("no transitions"),
        "{}",
        direct_out[10]
    );
    let v: Value = serde_json::from_str(&direct_out[12]).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 1);

    // The running editor holds the result, authors included.
    let p = shared.snapshot();
    assert_eq!(p.transitions.len(), 1);
    assert_eq!(p.transitions[0].kind, TransitionKind::DipToBlack);
    let direct_p = ProjectSession::open(&direct).unwrap();
    assert_eq!(direct_p.project().transitions, p.transitions);
    shared.read(|s| {
        let e = s.stack().entries();
        assert!(e.iter().any(|e| e.author == Author::Agent));
    });
}

#[test]
fn errors_are_clear_in_both_modes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("proj");
    drop(create(&dir));
    let t = tmp.path();

    let e = vodsmith(&dir, t, &["transition", "add", "--at", "12s"]).unwrap_err();
    assert!(e.contains("nearest cuts") && e.contains("c10"), "{e}");
    let e = vodsmith(
        &dir,
        t,
        &["transition", "add", "--at", "30s", "--track", "t3"],
    )
    .unwrap_err();
    assert!(e.contains("not a video track"), "{e}");
    let e = vodsmith(&dir, t, &["transition", "remove", "x99"]).unwrap_err();
    assert!(e.contains("unknown transition"), "{e}");
    let e = vodsmith(&dir, t, &["transition", "set", "x99", "--duration", "1s"]).unwrap_err();
    assert!(e.contains("unknown transition"), "{e}");
    let e = vodsmith(&dir, t, &["fade", "c10"]).unwrap_err();
    assert!(e.contains("fade_in"), "{e}");
    let e = vodsmith(&dir, t, &["fade", "c12", "--in", "1s"]).unwrap_err();
    assert!(e.contains("audio"), "{e}");
    let e = vodsmith(&dir, t, &["transition", "add", "--at", "banana"]).unwrap_err();
    assert!(!e.is_empty());

    // No handle after c10: a dissolve is refused and dip to black is named.
    vodsmith(&dir, t, &["slip", "c10", "30s"]).unwrap();
    let e = vodsmith(&dir, t, &["transition", "add", "--at", "30s"]).unwrap_err();
    assert!(e.contains("dip_to_black"), "{e}");
    vodsmith(
        &dir,
        t,
        &["transition", "add", "--at", "30s", "--kind", "dip"],
    )
    .unwrap();
    assert_eq!(
        ProjectSession::open(&dir)
            .unwrap()
            .project()
            .transitions
            .len(),
        1
    );
}
