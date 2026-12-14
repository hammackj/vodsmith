//! `vodsmith outro list|new|link|unlink|members|status|
//! render`, the library's outros and the monthly refresh from the command
//! line. Made-up members only; the outro project is made small (640x360) so
//! the render stays quick.

mod common;

use std::path::PathBuf;
use std::process::Output;
use std::sync::atomic::AtomicBool;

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
            .env("HOME", self.config.path())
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
}

#[test]
fn the_monthly_refresh_runs_end_to_end_from_the_cli() {
    let env = Env::new();
    env.json(&["series", "add", "nome", "--name", "Nome", "--json"]);
    // An outro, small.
    let mut list = vodsmith_media::outros::OutroList::load_from(env.lib.path()).unwrap();
    list.add(vodsmith_media::outros::Outro {
        id: "eq".into(),
        name: "EverQuest".into(),
        ..Default::default()
    })
    .unwrap();
    let dir = list.dir_of("eq");
    vodsmith_media::outro::create_sized(
        &vodsmith_media::outro::project_of(&dir),
        None,
        (640, 360),
        vodsmith_core::time::FrameRate::new(60, 1),
        &|_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    // `outro new` refuses a taken id.
    assert!(
        !env.cmd(&["outro", "new", "eq", "--name", "Again"])
            .status
            .success()
    );

    let csv = env.dir.path().join("Your members.csv");
    std::fs::write(
        &csv,
        "Member,Current level,Price\nAmy Example,Member,$4.99\nBo Example,Small,$0.99\n",
    )
    .unwrap();
    let csv = csv.to_string_lossy().into_owned();
    let v = env.json(&["outro", "members", "eq", &csv, "--json"]);
    let r = &v["data"]["report"];
    assert_eq!(r["members"], 2, "{v}");
    assert_eq!(r["tiers"][0][0], "MEMBER");
    assert!(dir.join("members/Your members.csv").is_file());

    let v = env.json(&["outro", "status", "eq", "--json"]);
    assert_eq!(v["roll"]["members"], 2, "{v}");
    assert!(env.cmd(&["outro", "status", "nope"]).status.code() != Some(0));

    let masters = env.dir.path().join("Rendered Outros");
    let m = masters.to_string_lossy().into_owned();
    let v = env.json(&["outro", "render", "eq", "--copy-to", &m, "--json"]);
    let current = PathBuf::from(v["outro"].as_str().unwrap());
    assert_eq!(current, dir.join("outro.mp4"), "{v}");
    assert!(current.is_file());
    assert!(PathBuf::from(v["output"].as_str().unwrap()).starts_with(dir.join("renders")));
    assert_eq!(std::fs::read_dir(&masters).unwrap().count(), 1);

    // A plain export of the whole outro is named after it and becomes the
    // outro too (a user may use Export, not Render…, and the videos kept the
    // old one).
    let presets = env.config.path().join("vodsmith/presets.json");
    std::fs::create_dir_all(presets.parent().unwrap()).unwrap();
    std::fs::write(
        &presets,
        r#"[{"name":"tiny","width":640,"height":360,"codec":"h264","bitrate_kbps":800,"audio_kbps":128}]"#,
    )
    .unwrap();
    let project = vodsmith_media::outro::project_of(&dir);
    let p = project.to_string_lossy().into_owned();
    let v = env.json(&["render", "-p", &p, "--preset", "tiny", "--json"]);
    let exported = PathBuf::from(v["output"].as_str().unwrap());
    assert_eq!(
        exported.file_name().unwrap(),
        "eq-outro.mp4",
        "named after the outro: {v}"
    );
    assert_eq!(v["outro"], current.to_string_lossy().as_ref(), "{v}");
    assert_eq!(
        std::fs::read(&current).unwrap(),
        std::fs::read(&exported).unwrap()
    );

    // Linked to the series: it uses the render.
    let v = env.json(&["outro", "link", "eq", "--series", "nome", "--json"]);
    assert_eq!(v["series"][0], "nome", "{v}");
    assert!(
        !env.cmd(&["outro", "link", "eq", "--series", "nope"])
            .status
            .success()
    );
    let v = env.json(&["outro", "list", "--json"]);
    assert_eq!(v[0]["id"], "eq", "{v}");
    assert_eq!(v[0]["current"], current.to_string_lossy().as_ref());
    let series = vodsmith_media::series::SeriesList::load_from(env.lib.path()).unwrap();
    let linked = vodsmith_media::outros::OutroList::load_from(env.lib.path())
        .unwrap()
        .linked_for(series.get("nome").unwrap())
        .unwrap();
    assert_eq!(linked.file, Some(current));
    let v = env.json(&["outro", "unlink", "eq", "--series", "nome", "--json"]);
    assert_eq!(v["series"].as_array().unwrap().len(), 0, "{v}");
}

#[test]
fn outro_new_makes_an_outro_in_the_library() {
    let env = Env::new();
    let v = env.json(&[
        "outro",
        "new",
        "ff14",
        "--name",
        "FF14 members",
        "--game",
        "ff14",
        "--json",
    ]);
    let dir = PathBuf::from(v["project"].as_str().unwrap());
    assert_eq!(dir, env.lib.path().join("outros/ff14/project"), "{v}");
    assert!(dir.join("project.vodsmith.json").is_file());
    assert!(vodsmith_media::outro::is_outro_project(&dir));
    // No export given: said so.
    assert!(
        v["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("no credit roll"))
    );
    let list = vodsmith_media::outros::OutroList::load_from(env.lib.path()).unwrap();
    let o = list.get("ff14").unwrap();
    assert_eq!(o.name, "FF14 members");
    assert_eq!(o.games, vec!["ff14".to_string()]);
    // A bad id makes nothing.
    assert!(
        !env.cmd(&["outro", "new", "Bad Id", "--name", "x"])
            .status
            .success()
    );
    assert!(!env.lib.path().join("outros/Bad Id").exists());
}
