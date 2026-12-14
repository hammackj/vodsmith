//! `vodsmith series`, `vodsmith episode` and the series library
//! (`vodsmith library`, `vodsmith episode new`). Every command runs
//! with temp config, home and library folders.

mod common;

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

    /// Runs with `VODSMITH_LIBRARY_DIR` pointing at the temp library.
    fn cmd(&self, args: &[&str]) -> Output {
        self.cmd_with(args, Some(self.lib.path()))
    }

    /// `library`: `None` leaves the library to the setting in the temp config.
    fn cmd_with(&self, args: &[&str], library: Option<&std::path::Path>) -> Output {
        let mut c = common::vodsmith();
        c.args(args)
            .current_dir(self.dir.path())
            .env("HOME", self.config.path())
            .env("VODSMITH_CONFIG_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
            .env_remove("VODSMITH_LIBRARY_DIR")
            .env("RUST_LOG", "warn");
        if let Some(l) = library {
            c.env("VODSMITH_LIBRARY_DIR", l);
        }
        c.output().expect("spawn vodsmith")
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

    fn fail(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(!out.status.success(), "vodsmith {args:?} should fail");
        String::from_utf8(out.stderr).unwrap()
    }
}

#[test]
fn series_list_add_edit_in_the_library() {
    let e = Env::new();
    assert_eq!(e.json(&["series", "list", "--json"]), serde_json::json!([]));
    e.ok(&[
        "series",
        "add",
        "nj",
        "--name",
        "Testchar's Journey",
        "--game",
        "eq",
        "--title-pattern",
        "{series} #{ep}",
    ]);
    let file = e.lib.path().join("nj/series.vodsmith.json");
    assert!(file.is_file());
    assert!(!e.lib.path().join("nj/series.vodsmith.json.tmp").exists());
    let on_disk: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(on_disk["schema_version"], 1);
    assert_eq!(on_disk["name"], "Testchar's Journey");
    assert!(!e.config.path().join("series.json").exists());
    e.ok(&["series", "edit", "nj", "--last-episode", "3", "--game", ""]);
    let list = e.json(&["series", "list", "--json"]);
    assert_eq!(list[0]["id"], "nj");
    assert_eq!(list[0]["last_episode"], 3);
    assert_eq!(list[0]["game"], Value::Null);
    assert_eq!(list[0]["title_pattern"], "{series} #{ep}");

    // Duplicates and bad ids are refused.
    assert!(
        e.fail(&["series", "add", "nj", "--name", "x"])
            .contains("already exists")
    );
    e.fail(&["series", "add", "Bad Id", "--name", "x"]);
    e.fail(&["series", "edit", "missing", "--name", "x"]);
}

#[test]
fn episode_sets_title_and_undoes() {
    let e = Env::new();
    e.ok(&["new", "proj"]);
    e.ok(&[
        "series",
        "add",
        "nj",
        "--name",
        "Testchar's Journey",
        "--title-pattern",
        "{series} #{ep}: {subtitle}",
    ]);
    let s = e.json(&["episode", "-p", "proj", "--json"]);
    assert_eq!(s["series"], Value::Null);

    e.fail(&["episode", "-p", "proj", "--series", "nope", "--number", "1"]);

    e.ok(&[
        "episode",
        "-p",
        "proj",
        "--series",
        "nj",
        "--number",
        "2",
        "--subtitle",
        "Gnolls",
        "--agent",
    ]);
    let s = e.json(&["episode", "-p", "proj", "--json"]);
    assert_eq!(s["series"], "nj");
    assert_eq!(s["episode"], 2);
    assert_eq!(s["title"], "Testchar's Journey #2: Gnolls");
    assert_eq!(s["render_file_name"], "nj-02.mp4");
    let st = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(st["series"], "nj");
    assert_eq!(st["episode"], 2);
    assert_eq!(st["undo_depth"], 1, "title and episode are one step");
    assert!(e.ok(&["status", "-p", "proj"]).contains("nj #2"));

    // Only the episode changes: the title follows the pattern.
    e.ok(&["episode", "-p", "proj", "--number", "3"]);
    let s = e.json(&["episode", "-p", "proj", "--json"]);
    assert_eq!(s["title"], "Testchar's Journey #3: Gnolls");

    e.ok(&["undo", "-p", "proj"]);
    let s = e.json(&["episode", "-p", "proj", "--json"]);
    assert_eq!(s["episode"], 2);
    e.ok(&["undo", "-p", "proj"]);
    let s = e.json(&["episode", "-p", "proj", "--json"]);
    assert_eq!(s["series"], Value::Null);
    assert_eq!(s["title"], "");
}

#[test]
fn episode_new_makes_numbered_project_folders() {
    let e = Env::new();
    e.ok(&[
        "series",
        "add",
        "nj",
        "--name",
        "Testchar's Journey",
        "--title-pattern",
        "{series} #{ep}: {subtitle}",
    ]);
    let out = e.ok(&["episode", "new", "--series", "nj"]);
    let ep1 = e.lib.path().join("nj/episodes/ep001");
    assert_eq!(out.trim(), ep1.display().to_string());
    let j = e.json(&[
        "episode",
        "new",
        "--series",
        "nj",
        "--subtitle",
        "Gnolls",
        "--json",
    ]);
    let ep2 = e.lib.path().join("nj/episodes/ep002");
    assert_eq!(j["episode"], 2);
    assert_eq!(j["path"], ep2.display().to_string());
    assert_eq!(j["title"], "Testchar's Journey #2: Gnolls");

    for (dir, n) in [(&ep1, 1), (&ep2, 2)] {
        let s = e.json(&["episode", "-p", dir.to_str().unwrap(), "--json"]);
        assert_eq!(
            (s["series"].as_str(), s["episode"].as_u64()),
            (Some("nj"), Some(n))
        );
        let st = e.json(&["status", "-p", dir.to_str().unwrap(), "--json"]);
        assert_eq!(st["undo_depth"], 1, "SetEpisode and the title are one step");
    }

    // The next number follows the highest folder and the counter.
    std::fs::create_dir_all(e.lib.path().join("nj/episodes/ep009")).unwrap();
    e.ok(&["series", "edit", "nj", "--last-episode", "11"]);
    let j = e.json(&["episode", "new", "--series", "nj", "--json"]);
    assert_eq!(j["episode"], 12);

    // An existing folder, an unknown series and number 0 are refused.
    assert!(
        e.fail(&["episode", "new", "--series", "nj", "--number", "2"])
            .contains("already exists")
    );
    assert!(
        e.fail(&["episode", "new", "--series", "zz"])
            .contains("unknown series")
    );
    e.fail(&["episode", "new", "--series", "nj", "--number", "0"]);
}

#[test]
fn library_setting_and_moving_a_series_folder() {
    let e = Env::new();
    let first = e.dir.path().join("first");
    let second = e.dir.path().join("second");
    let set = |d: &std::path::Path| {
        let out = e.cmd_with(&["library", "--set", d.to_str().unwrap(), "--json"], None);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let run = |args: &[&str]| {
        let out = e.cmd_with(args, None);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };

    let v = set(&first);
    assert_eq!(v["library_dir"], first.display().to_string());
    assert_eq!(v["exists"], false);
    assert!(e.config.path().join("settings.json").is_file());

    run(&["series", "add", "nj", "--name", "NJ", "--last-episode", "1"]);
    run(&["episode", "new", "--series", "nj"]);
    assert!(
        first
            .join("nj/episodes/ep002/project.vodsmith.json")
            .is_file()
    );

    // Move the whole series folder and point the setting at the new place.
    std::fs::create_dir_all(&second).unwrap();
    std::fs::rename(first.join("nj"), second.join("nj")).unwrap();
    let v = set(&second);
    assert_eq!(v["series"], 1);
    let list: Value = serde_json::from_str(&run(&["series", "list", "--json"])).unwrap();
    assert_eq!(list[0]["id"], "nj");
    let out = run(&["episode", "new", "--series", "nj"]);
    assert_eq!(
        out.trim(),
        second.join("nj/episodes/ep003").display().to_string()
    );
    // A project in the moved folder still sees its series, from any library.
    let ep = second.join("nj/episodes/ep002");
    let s = e.cmd_with(
        &["episode", "-p", ep.to_str().unwrap(), "--json"],
        Some(&first),
    );
    assert!(s.status.success());
    let s: Value = serde_json::from_slice(&s.stdout).unwrap();
    assert_eq!(s["series_name"], "NJ");

    // A file is not a library folder.
    let file = e.dir.path().join("f.txt");
    std::fs::write(&file, "x").unwrap();
    let out = e.cmd_with(&["library", "--set", file.to_str().unwrap()], None);
    assert!(!out.status.success());
}

#[test]
fn the_export_folder_setting_is_set_shown_and_cleared() {
    let e = Env::new();
    let out_dir = e.dir.path().join("Rendered");
    let v = e.json(&["library", "--json"]);
    assert!(v["exports_dir"].is_null(), "{v}");
    let v = e.json(&["library", "--exports", out_dir.to_str().unwrap(), "--json"]);
    assert_eq!(v["exports_dir"], out_dir.display().to_string());
    // Kept beside the library setting, not instead of it.
    let settings: Value =
        serde_json::from_slice(&std::fs::read(e.config.path().join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["exports_dir"], out_dir.display().to_string());
    let v = e.json(&["library", "--exports-in-project", "--json"]);
    assert!(v["exports_dir"].is_null(), "{v}");
    // A file is not a folder.
    let file = e.dir.path().join("f.txt");
    std::fs::write(&file, "x").unwrap();
    assert!(
        !e.cmd_with(&["library", "--exports", file.to_str().unwrap()], None)
            .status
            .success()
    );
}

/// The default export preset: picked once, so it need not be set for each
/// export.
#[test]
fn the_default_preset_is_set_shown_and_cleared() {
    let e = Env::new();
    let v = e.json(&["library", "--json"]);
    assert_eq!(v["default_preset"], "1080p60-h264", "{v}");
    let v = e.json(&["library", "--preset", "2160p60-hevc-cq", "--json"]);
    assert_eq!(v["default_preset"], "2160p60-hevc-cq", "{v}");
    let settings: Value =
        serde_json::from_slice(&std::fs::read(e.config.path().join("settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["default_preset"], "2160p60-hevc-cq");
    let out = e.cmd_with(&["library", "--preset", "nope"], None);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown preset"));
    let v = e.json(&["library", "--preset", "", "--json"]);
    assert_eq!(v["default_preset"], "1080p60-h264", "{v}");
}

#[test]
fn old_series_json_is_imported_once() {
    let e = Env::new();
    std::fs::write(
        e.config.path().join("series.json"),
        r#"{"series":[{"id":"nj","name":"NJ","last_episode":3,"game":"eq"}]}"#,
    )
    .unwrap();
    let list = e.json(&["series", "list", "--json"]);
    assert_eq!(list[0]["id"], "nj");
    assert_eq!(list[0]["last_episode"], 3);
    assert!(e.lib.path().join("nj/series.vodsmith.json").is_file());
    assert!(!e.config.path().join("series.json").exists());
    assert!(e.config.path().join("series.json.imported").is_file());

    // Changes made since are not undone by a second start.
    e.ok(&["series", "edit", "nj", "--last-episode", "5"]);
    let list = e.json(&["series", "list", "--json"]);
    assert_eq!(list[0]["last_episode"], 5);
    assert_eq!(list.as_array().unwrap().len(), 1);
}

#[test]
fn title_pattern_is_validated_and_edit_apply_retitles_followers() {
    let e = Env::new();
    // An unknown placeholder is refused with the valid ones listed.
    let err = e.fail(&[
        "series",
        "add",
        "nj",
        "--name",
        "Testchar's Journey",
        "--title-pattern",
        "{ep_titel} - {series}",
    ]);
    assert!(
        err.contains("{ep_titel}") && err.contains("{ep_title}"),
        "{err}"
    );
    assert!(!e.lib.path().join("nj").exists());

    e.ok(&[
        "series",
        "add",
        "nj",
        "--name",
        "Testchar's Journey",
        "--title-pattern",
        "{series} #{ep}",
    ]);
    let err = e.fail(&["series", "edit", "nj", "--title-pattern", "{foo}"]);
    assert!(err.contains("{foo}"), "{err}");

    // Episode 1 follows the pattern, episode 2 was edited by hand.
    let one = e.json(&[
        "episode",
        "new",
        "--series",
        "nj",
        "--subtitle",
        "Dead End",
        "--json",
    ]);
    let two = e.json(&[
        "episode",
        "new",
        "--series",
        "nj",
        "--subtitle",
        "Other",
        "--json",
    ]);
    let (p1, p2) = (one["path"].as_str().unwrap(), two["path"].as_str().unwrap());
    assert_eq!(one["title"], "Testchar's Journey #1");
    {
        use vodsmith_core::edit::EditCommand;
        let mut session = vodsmith_core::session::ProjectSession::open(p2).unwrap();
        let cmd = EditCommand::SetMetadata {
            title: Some("By hand".into()),
            description: None,
            tags: None,
        };
        session
            .execute(cmd, vodsmith_core::model::Author::User, None, None)
            .unwrap();
    }

    // Without --apply the new pattern is saved and the followers are listed.
    let listed = e.ok(&[
        "series",
        "edit",
        "nj",
        "--title-pattern",
        "{ep_title} - {series} - {ep}",
    ]);
    assert!(listed.contains("episode 1"), "{listed}");
    assert!(!listed.contains("episode 2"), "{listed}");
    assert_eq!(
        e.json(&["episode", "-p", p1, "--json"])["title"],
        "Testchar's Journey #1"
    );

    // `series retitle` applies it later; the hand-edited one stays.
    let j = e.json(&[
        "series",
        "retitle",
        "nj",
        "--old-pattern",
        "{series} #{ep}",
        "--apply",
        "--json",
    ]);
    assert_eq!(j["episodes"].as_array().unwrap().len(), 1, "{j}");
    assert_eq!(j["episodes"][0]["state"], "updated", "{j}");
    assert_eq!(
        e.json(&["episode", "-p", p1, "--json"])["title"],
        "Dead End - Testchar's Journey - 1"
    );
    assert_eq!(e.json(&["episode", "-p", p2, "--json"])["title"], "By hand");

    // `--apply` on the edit itself does it in one step.
    let j = e.json(&[
        "series",
        "edit",
        "nj",
        "--title-pattern",
        "{subtitle} | {series} #{ep}",
        "--apply",
        "--json",
    ]);
    assert_eq!(j["episodes"][0]["state"], "updated", "{j}");
    assert_eq!(
        e.json(&["episode", "-p", p1, "--json"])["title"],
        "Dead End | Testchar's Journey #1"
    );
}

#[test]
fn a_series_takes_its_playlists_by_id_or_link() {
    let e = Env::new();
    e.ok(&["series", "add", "soh", "--name", "Spirit of Brightvale"]);
    let s = e.json(&[
        "series",
        "edit",
        "soh",
        "--playlist",
        "https://www.youtube.com/playlist?list=PLsoh123&si=x",
        "--shorts-playlist",
        "PLshorts",
        "--json",
    ]);
    assert_eq!(s["playlist"], "PLsoh123", "{s}");
    assert_eq!(s["shorts_playlist"], "PLshorts", "{s}");
    let text = e.ok(&["series", "edit", "soh", "--shorts-playlist", ""]);
    assert!(text.contains("playlist:        PLsoh123"), "{text}");
    assert!(!text.contains("shorts playlist"), "cleared: {text}");
    let err = e.fail(&["series", "edit", "soh", "--playlist", "not a list"]);
    assert!(err.contains("not a playlist id or link"), "{err}");
}
