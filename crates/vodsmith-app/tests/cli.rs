//! CLI integration tests: spawn the built `vodsmith` binary in temp dirs.
//! Tests needing media skip cleanly without `scripts/gen-fixtures.sh` output.

mod common;

use std::path::PathBuf;
use std::process::{Command, Output};

use serde_json::Value;
use vodsmith_media::cache::CacheDb;
use vodsmith_media::require_fixtures;
use vodsmith_media::waveform::Waveform;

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

    fn proj(&self) -> PathBuf {
        self.dir.path().join("proj")
    }

    fn cmd(&self, args: &[&str]) -> Output {
        common::vodsmith()
            .args(args)
            .current_dir(self.dir.path())
            .env("VODSMITH_CONFIG_DIR", self.config.path())
            // Never touch the real ~/.config/vodsmith.
            .env("XDG_CONFIG_HOME", self.config.path())
            .env("RUST_LOG", "warn")
            .output()
            .expect("spawn vodsmith")
    }

    /// Runs `args` expecting success; returns stdout.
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
        let text = self.ok(args);
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("bad JSON {e}: {text}"))
    }

    fn fail(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(!out.status.success(), "vodsmith {args:?} should fail");
        String::from_utf8(out.stderr).unwrap()
    }
}

fn clips_of<'a>(timeline: &'a Value, track: &str) -> &'a Vec<Value> {
    timeline["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == track)
        .unwrap_or_else(|| panic!("no track {track}"))["items"]
        .as_array()
        .unwrap()
}

#[test]
fn help_lists_subcommands() {
    // No arguments opens the editor window, so the CLI surface is checked
    // through --help instead.
    let e = Env::new();
    let out = e.ok(&["--help"]);
    for cmd in ["new", "status", "timeline", "add", "split", "cut", "undo"] {
        assert!(out.contains(cmd), "--help is missing {cmd}:\n{out}");
    }
}

#[test]
fn new_then_status_json() {
    let e = Env::new();
    e.ok(&["new", "proj", "--fps", "60", "--size", "1920x1080"]);
    let s = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(s["revision"], 0);
    assert_eq!(s["tracks"].as_array().unwrap().len(), 4);
    assert_eq!(s["clips"], 0);
    assert_eq!(s["width"], 1920);
    assert_eq!(s["undo_depth"], 0);

    // The project is found by walking up from a subdirectory (via -p) and
    // from the current directory.
    std::fs::create_dir_all(e.proj().join("sub/deeper")).unwrap();
    let s = e.json(&["status", "-p", "proj/sub/deeper", "--json"]);
    assert_eq!(s["revision"], 0);
    let out = common::vodsmith()
        .args(["status", "--json"])
        .current_dir(e.proj().join("sub"))
        .output()
        .unwrap();
    assert!(out.status.success());

    // Human output is plain aligned text.
    let text = e.ok(&["status", "-p", "proj"]);
    assert!(text.contains("revision  0"), "{text}");
    assert!(text.contains("V1 Gameplay"), "{text}");
}

/// A project from before the rename to VODsmith (`project.cutline.json` and
/// `.cutline/`) is found the same ways, edited in place and never renamed.
#[test]
fn a_legacy_project_is_found_and_edited_in_place() {
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let p = e.proj();
    std::fs::rename(
        p.join("project.vodsmith.json"),
        p.join("project.cutline.json"),
    )
    .unwrap();
    std::fs::rename(p.join(".vodsmith"), p.join(".cutline")).unwrap();
    std::fs::create_dir_all(p.join("sub")).unwrap();
    for at in ["proj", "proj/sub", "proj/project.cutline.json"] {
        let s = e.json(&["status", "-p", at, "--json"]);
        assert_eq!(s["revision"], 0, "{at}");
    }
    e.ok(&[
        "title",
        "add",
        "0s",
        "Hello",
        "--duration",
        "2s",
        "-p",
        "proj/sub",
    ]);
    assert_eq!(e.json(&["status", "-p", "proj", "--json"])["revision"], 1);
    assert!(!p.join("project.vodsmith.json").exists());
    assert!(!p.join(".vodsmith").exists());
    let raw = std::fs::read_to_string(p.join("project.cutline.json")).unwrap();
    assert!(raw.contains("Hello"), "{raw}");
    assert!(p.join(".cutline/journal.jsonl").is_file());
    // Not a project inside its state folder, under either name.
    assert!(
        e.fail(&["new", "proj/.cutline/x"])
            .contains("state directory")
    );
}

#[test]
fn title_add_and_edit() {
    let e = Env::new();
    e.ok(&["new", "proj"]);
    // Titles.
    let add = e.json(&[
        "title",
        "add",
        "0s",
        "Hello",
        "--duration",
        "2s",
        "--style",
        "center",
        "--size",
        "90",
        "-p",
        "proj",
        "--json",
        "--agent",
    ]);
    assert!(
        add["diff"]["clips"]["added"].as_array().unwrap().len() == 1,
        "{add}"
    );
    let tl = e.json(&["timeline", "-p", "proj", "--json"]);
    let title = tl["tracks"][1]["items"][0].clone();
    assert_eq!(title["label"], "title: Hello");
    let id = title["id"].as_str().unwrap().to_string();
    e.ok(&[
        "title", "edit", &id, "--text", "Bye", "--style", "top", "-p", "proj",
    ]);
    assert!(
        e.fail(&["title", "add", "1s", "x", "-p", "proj"])
            .contains("--end"),
    );
    assert!(!e.fail(&["title", "edit", &id, "-p", "proj"]).is_empty());
    let tl = e.json(&["timeline", "-p", "proj", "--json"]);
    assert!(tl.to_string().contains("Bye"), "{tl}");
}

#[test]
fn title_ideas_are_offered_shown_and_cleared() {
    let e = Env::new();
    e.ok(&["new", "proj"]);
    e.ok(&[
        "episode",
        "-p",
        "proj",
        "--title-idea",
        "Ogre Hunting",
        "--title-idea",
        " A Long Night, Then the Ogre ",
    ]);
    let v = e.json(&["episode", "-p", "proj", "--json"]);
    assert_eq!(
        v["title_ideas"],
        serde_json::json!(["Ogre Hunting", "A Long Night, Then the Ogre"]),
        "{v}"
    );
    assert!(
        e.ok(&["episode", "-p", "proj"])
            .contains("idea 2    A Long Night")
    );
    e.ok(&["episode", "-p", "proj", "--clear-title-ideas"]);
    let v = e.json(&["episode", "-p", "proj", "--json"]);
    assert!(v.get("title_ideas").is_none(), "{v}");
}

#[test]
fn errors_are_clear() {
    let e = Env::new();
    assert!(e.fail(&["status"]).contains("no project found"));
    e.ok(&["new", "proj"]);
    assert!(e.fail(&["new", "proj"]).contains("cannot create"));
    assert!(
        e.fail(&["split", "-p", "proj", "banana"])
            .contains("invalid time")
    );
    // A project held by a live process names its pid.
    let paths = vodsmith_core::io::ProjectPaths::new(e.proj());
    let guard = vodsmith_core::lock::acquire(&paths, Some(4242)).unwrap();
    let err = e.fail(&["mute", "-p", "proj", "t1"]);
    assert!(
        err.contains(&format!("pid {}", std::process::id())),
        "{err}"
    );
    assert!(err.contains("4242"), "{err}");
    drop(guard);
    e.ok(&["mute", "-p", "proj", "t1"]);
}

#[test]
fn add_two_fixtures_and_edit_script() {
    let fixtures = require_fixtures!();
    let (a, b) = (fixtures.join("a.mov"), fixtures.join("b.mov"));
    if !a.exists() || !b.exists() {
        eprintln!("skipping: a.mov/b.mov missing");
        return;
    }
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());
    let e = Env::new();
    e.ok(&["new", "proj"]);

    // add: two linked groups back to back, proxies and waveforms cached.
    let added = e.json(&["add", a, b, "-p", "proj", "--json"]);
    assert_eq!(added["revision"], 1, "one undo step for the batch: {added}");
    let files = added["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["roles"], serde_json::json!(["mix", "game", "mic"]));
    // Video plus every stream: mix, game, mic.
    assert_eq!(files[0]["clips"].as_array().unwrap().len(), 4);
    assert_ne!(files[0]["link_group"], files[1]["link_group"]);
    assert_eq!(added["job_failures"].as_array().unwrap().len(), 0);

    let tl = e.json(&["timeline", "-p", "proj", "--json"]);
    let v1 = clips_of(&tl, "t1");
    assert_eq!(v1.len(), 2);
    assert_eq!(v1[0]["start_ns"], 0);
    assert_eq!(v1[0]["end_ns"], v1[1]["start_ns"]);
    assert_eq!(v1[0]["link_group"], files[0]["link_group"]);
    assert_eq!(v1[1]["link_group"], files[1]["link_group"]);
    assert_eq!(clips_of(&tl, "t3").len(), 2, "Mic track");
    assert_eq!(clips_of(&tl, "t4").len(), 2, "Game track");
    assert_eq!(clips_of(&tl, "t5").len(), 2, "Mix track, created muted");
    let st = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(st["tracks"][4]["name"], "Mix");
    assert_eq!(st["tracks"][4]["muted"], true);
    assert_eq!(st["tracks"][3]["muted"], false);
    let first_end = v1[0]["end_ns"].as_i64().unwrap();
    assert!(
        (5_900_000_000..=6_000_000_000).contains(&first_end),
        "{first_end}"
    );

    // Cache: proxy directory plus a waveform per used stream.
    let paths = vodsmith_core::io::ProjectPaths::new(e.proj());
    let db = CacheDb::open(&paths).unwrap();
    for f in files {
        let key = f["cache_key"].as_str().unwrap();
        assert!(vodsmith_media::proxy::proxy_dir(&paths, key).is_dir());
        for stream in [0, 1, 2] {
            assert!(
                Waveform::load(&db, key, stream).unwrap().is_some(),
                "waveform {key} stream {stream}"
            );
        }
    }

    // A waveform that stops short of its WAV (read while the WAV was still
    // being written) is found on open and built again.
    let key = files[0]["cache_key"].as_str().unwrap();
    let wav = vodsmith_media::proxy::audio_path(&vodsmith_media::proxy::proxy_dir(&paths, key), 0);
    let mut short = Waveform::load(&db, key, 0).unwrap().unwrap().levels;
    for l in &mut short {
        l.bins.truncate(l.bins.len() / 2);
    }
    vodsmith_media::waveform::store_waveform(&db, key, 0, &short).unwrap();
    assert!(vodsmith_media::waveform::is_short(&db, key, 0, &wav));
    let project = vodsmith_core::io::load(&paths).unwrap();
    let gaps = vodsmith_media::ingest::waveform_gaps(&project, &paths, &db);
    assert_eq!(
        gaps.iter().map(|g| g.key.as_str()).collect::<Vec<_>>(),
        [key]
    );
    e.ok(&["proxies", "-p", "proj"]);
    assert!(!vodsmith_media::waveform::is_short(&db, key, 0, &wav));
    assert!(vodsmith_media::ingest::waveform_gaps(&project, &paths, &db).is_empty());
    drop(db);

    // Adding the same file again reuses the asset.
    let again = e.json(&["add", a, "-p", "proj", "--json", "--no-wait"]);
    assert_eq!(again["files"][0]["asset_added"], false);
    assert_eq!(again["jobs_run"], false);
    e.ok(&["undo", "-p", "proj"]);

    // new -> add -> split -> cut -> undo -> status, asserting the JSON.
    let s0 = e.json(&["status", "-p", "proj", "--json"]);
    let rev0 = s0["revision"].as_u64().unwrap();
    assert_eq!(s0["clips"], 8);

    let split = e.json(&["split", "2s", "-p", "proj", "--json"]);
    assert_eq!(split["revision"].as_u64().unwrap(), rev0 + 1);
    assert_eq!(split["diff"]["clips"]["added"].as_array().unwrap().len(), 4);
    let s1 = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(s1["clips"], 12);

    let cut = e.json(&["cut", "1s", "1.5s", "-p", "proj", "--json", "--agent"]);
    assert_eq!(cut["revision"].as_u64().unwrap(), rev0 + 2);
    let dur_before = s1["duration_ns"].as_i64().unwrap();
    assert_eq!(
        cut["diff"]["duration_after"].as_i64().unwrap(),
        dur_before - 500_000_000
    );
    assert!(
        e.fail(&["cut", "0s", "1s", "-p", "proj", "--expected-revision", "1"])
            .contains("revision mismatch")
    );

    let undo = e.json(&["undo", "-p", "proj", "--json"]);
    assert_eq!(undo["revision"].as_u64().unwrap(), rev0 + 3);
    assert_eq!(undo["diff"]["duration_after"].as_i64().unwrap(), dur_before);
    let s2 = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(s2["duration_ns"].as_i64().unwrap(), dur_before);
    assert_eq!(s2["clips"], 12);
    assert_eq!(s2["undo_depth"], s1["undo_depth"]);
    assert_eq!(s2["redo_depth"], 1);

    let redo = e.json(&["redo", "-p", "proj", "--json"]);
    assert_eq!(
        redo["diff"]["duration_after"].as_i64().unwrap(),
        dur_before - 500_000_000
    );

    // Other commands: markers, chapters, mix, trim, volume.
    e.ok(&["marker", "add", "0:00:03", "boss", "-p", "proj"]);
    e.ok(&["chapter", "add", "5s", "Intro", "-p", "proj"]);
    let tl = e.json(&["timeline", "-p", "proj", "--json"]);
    assert_eq!(tl["markers"].as_array().unwrap().len(), 2);
    let mid = tl["markers"][0]["id"].as_str().unwrap().to_string();
    e.ok(&["marker", "rename", &mid, "x", "-p", "proj"]);
    e.ok(&["marker", "rm", &mid, "-p", "proj"]);
    e.ok(&["mute", "t4", "-p", "proj"]);
    e.ok(&["volume", "t3", "-6db", "-p", "proj"]);
    let st = e.json(&["status", "-p", "proj", "--json"]);
    let t4 = &st["tracks"][3];
    assert_eq!(t4["muted"], true);
    let g = st["tracks"][2]["gain"].as_f64().unwrap();
    assert!((g - 0.501).abs() < 0.01, "{g}");
    e.ok(&["unmute", "t4", "-p", "proj"]);
    let cid = clips_of(&tl, "t1")[0]["id"].as_str().unwrap().to_string();
    let human = e.ok(&["lift", &cid, "-p", "proj"]);
    assert!(human.contains("revision"), "{human}");
}

fn have_nvenc() -> bool {
    Command::new("gst-inspect-1.0")
        .arg("nvh264enc")
        .output()
        .is_ok_and(|o| o.status.success())
        && Command::new("ffmpeg").arg("-version").output().is_ok()
}

fn ffprobe_video(file: &std::path::Path) -> (String, i64) {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-count_packets",
            "-show_entries",
            "stream=width,height,nb_read_packets",
            "-of",
            "csv=p=0",
        ])
        .arg(file)
        .output()
        .expect("ffprobe");
    let text = String::from_utf8(out.stdout).unwrap();
    let f: Vec<&str> = text.trim().split(',').collect();
    (format!("{}x{}", f[0], f[1]), f[2].parse().unwrap())
}

#[test]
fn render_errors_are_clear() {
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let err = e.fail(&["render", "-p", "proj"]);
    assert!(err.contains("timeline is empty"), "{err}");
}

#[test]
fn render_fixtures_to_mp4() {
    let fixtures = require_fixtures!();
    if !have_nvenc() {
        eprintln!("skipping: needs nvh264enc and ffmpeg");
        return;
    }
    let (a, b) = (fixtures.join("a.mov"), fixtures.join("b.mov"));
    if !a.exists() || !b.exists() {
        eprintln!("skipping: a.mov/b.mov missing");
        return;
    }
    let e = Env::new();
    // Without proxies the render says what to do.
    e.ok(&["new", "bare", "--fps", "60", "--size", "640x360"]);
    e.ok(&["add", a.to_str().unwrap(), "-p", "bare", "--no-wait"]);
    let err = e.fail(&["render", "-p", "bare"]);
    assert!(
        err.contains("no audio proxy") && err.contains("vodsmith proxies"),
        "{err}"
    );

    e.ok(&["new", "proj", "--fps", "60", "--size", "640x360"]);
    e.ok(&[
        "add",
        a.to_str().unwrap(),
        b.to_str().unwrap(),
        "-p",
        "proj",
    ]);
    let out = e.dir.path().join("out/render.mp4");
    let r = e.json(&[
        "render",
        "-p",
        "proj",
        "-o",
        out.to_str().unwrap(),
        "--preset",
        "1080p60-h264",
        "--json",
    ]);
    assert_eq!(r["encoder"], "nvh264enc");
    assert_eq!(
        (r["width"].as_u64(), r["height"].as_u64()),
        (Some(1920), Some(1080))
    );
    assert_eq!(r["bitrate_kbps"], 12_000);
    assert_eq!(r["preset"], "1080p60-h264");
    let frames = r["total_frames"].as_i64().unwrap();
    assert!((718..=722).contains(&frames), "two 6 s clips: {frames}");
    let wall = r["wall_seconds"].as_f64().unwrap();
    let rt = r["realtime_factor"].as_f64().unwrap();
    assert!(wall > 0.0 && rt > 0.0, "{r}");
    eprintln!("CLI render: {wall:.2} s wall, {rt:.2}x real time");
    assert!(r["file_bytes"].as_u64().unwrap() > 10_000);
    let (size, packets) = ffprobe_video(&out);
    assert_eq!(size, "1920x1080");
    assert_eq!(packets, frames, "output frame count");

    // Default output path: .vodsmith/exports/<project>/<project>.mp4, human summary.
    let text = e.ok(&["render", "-p", "proj", "--bitrate", "4000"]);
    assert!(
        text.contains("nvh264enc") && text.contains("real time"),
        "{text}"
    );
    assert!(e.proj().join(".vodsmith/exports/proj/proj.mp4").is_file());
}

// ---- P6 CLI matrix regressions ----

#[test]
fn project_flag_with_a_plain_file_is_a_clear_error() {
    // B02
    let e = Env::new();
    std::fs::write(e.dir.path().join("afile"), "x").unwrap();
    let err = e.fail(&["status", "-p", "afile"]);
    assert!(
        err.contains("is not a project directory or project file"),
        "{err}"
    );
    assert!(!err.contains("cannot open \n"), "{err}");
}

#[test]
fn new_rejects_absurd_size_and_fps() {
    // B07
    let e = Env::new();
    assert!(
        e.fail(&["new", "p1", "--size", "99999x99999"])
            .contains("maximum")
    );
    assert!(
        e.fail(&["new", "p2", "--fps", "1000000"])
            .contains("maximum")
    );
    e.ok(&["new", "p3", "--size", "7680x4320", "--fps", "240"]);
}

#[test]
fn json_mode_errors_are_json_on_stdout() {
    // B08
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let out = e.cmd(&["mute", "-p", "proj", "t99", "--json"]);
    assert!(!out.status.success());
    let v: Value = serde_json::from_slice(&out.stdout).expect("JSON error on stdout");
    assert!(v["error"]["code"].is_string(), "{v}");
    assert!(
        v["error"]["message"].as_str().unwrap().contains("t99"),
        "{v}"
    );
    // Without --json: a one-line human message, no "Caused by" chain.
    let err = e.fail(&["mute", "-p", "proj", "t99"]);
    assert!(err.starts_with("Error: "), "{err}");
    assert!(!err.contains("Caused by"), "{err}");
}

#[test]
fn closed_stdout_does_not_panic() {
    // B17
    let e = Env::new();
    e.ok(&["new", "proj"]);
    for _ in 0..5 {
        let mut child = common::vodsmith()
            .args(["timeline", "-p", "proj"])
            .current_dir(e.dir.path())
            .env("VODSMITH_CONFIG_DIR", e.config.path())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!err.contains("panicked"), "{err}");
        assert_ne!(out.status.code(), Some(101));
    }
}

fn write_lock(e: &Env, kind: &str) {
    let dir = e.proj().join(".vodsmith");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lock"),
        format!(
            "{{\"pid\":{},\"port\":null,\"started_at\":1,\"kind\":\"{kind}\"}}\n",
            std::process::id()
        ),
    )
    .unwrap();
}

#[test]
fn reads_ignore_the_lock_and_writes_name_the_holder() {
    // B18, B19
    let e = Env::new();
    e.ok(&["new", "proj"]);
    write_lock(&e, "mcp");
    // Read-only commands work while the project is held.
    e.ok(&["status", "-p", "proj"]);
    e.ok(&["timeline", "-p", "proj", "--json"]);
    e.ok(&["export-text", "-p", "proj", "--out", "txt"]);
    // A write is refused and names `vodsmith mcp`.
    let err = e.fail(&["mute", "-p", "proj", "t1"]);
    assert!(err.contains("vodsmith mcp"), "{err}");

    // A short-lived CLI holder is waited for, then named.
    write_lock(&e, "cli");
    let t = std::time::Instant::now();
    let err = e.fail(&["mute", "-p", "proj", "t1"]);
    assert!(t.elapsed() >= std::time::Duration::from_secs(2), "no retry");
    assert!(err.contains("another vodsmith command"), "{err}");
}

#[test]
fn export_text_range_errors_name_the_flag() {
    // B23
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let err = e.fail(&["export-text", "-p", "proj", "--from=-2s"]);
    assert!(err.contains("--from") && err.contains("negative"), "{err}");
    let err = e.fail(&["export-text", "-p", "proj", "--from", "100s"]);
    assert!(
        err.contains("--from") && err.contains("end of the timeline"),
        "{err}"
    );
    let err = e.fail(&["export-text", "-p", "proj", "--to=-1s"]);
    assert!(err.contains("--to") && err.contains("negative"), "{err}");
}

#[test]
fn roughcut_flag_errors_are_separate() {
    // B28
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let err = e.fail(&["roughcut", "-p", "proj", "--min-cut", "0"]);
    assert!(
        err.contains("--min-cut") && !err.contains("--threshold"),
        "{err}"
    );
    let err = e.fail(&["roughcut", "-p", "proj", "--threshold", "2"]);
    assert!(
        err.contains("--threshold") && !err.contains("--min-cut"),
        "{err}"
    );
}

#[test]
fn add_is_atomic_and_roles_are_checked() {
    // B03, B04, B05
    let fixtures = require_fixtures!();
    let a = fixtures.join("a.mov");
    if !a.exists() {
        eprintln!("skipping: a.mov missing");
        return;
    }
    let a = a.to_str().unwrap();
    let e = Env::new();
    e.ok(&["new", "proj"]);

    // B03: a later bad file leaves the project untouched.
    let err = e.fail(&["add", "-p", "proj", "--no-wait", a, "/nonexistent/x.mov"]);
    assert!(err.contains("/nonexistent/x.mov"), "{err}");
    let s = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(
        (s["revision"].as_u64(), s["clips"].as_u64()),
        (Some(0), Some(0))
    );

    // B05: too few roles is an error, and nothing is remembered.
    let roles_file = e.config.path().join("track-roles.json");
    let err = e.fail(&["add", "-p", "proj", "--no-wait", "--roles", "mic", a]);
    assert!(err.contains("role given"), "{err}");
    assert!(!roles_file.exists());

    // B04: roles are remembered once placed...
    e.ok(&[
        "add",
        "-p",
        "proj",
        "--no-wait",
        "--roles",
        "mix,game,mic",
        a,
    ]);
    let saved = std::fs::read_to_string(&roles_file).unwrap();
    // ...and a re-add of the same file does not overwrite them.
    let out = e.ok(&[
        "add",
        "-p",
        "proj",
        "--no-wait",
        "--roles",
        "mic,game,mix",
        a,
    ]);
    assert!(out.contains("existing roles are kept"), "{out}");
    assert_eq!(std::fs::read_to_string(&roles_file).unwrap(), saved);
}

#[test]
fn render_validates_flags_and_roughcut_thumbnails_behave() {
    // B24, B25, B30-B35
    let fixtures = require_fixtures!();
    let a = fixtures.join("a.mov");
    if !a.exists() {
        eprintln!("skipping: a.mov missing");
        return;
    }
    let a = a.to_str().unwrap();
    let e = Env::new();
    e.ok(&["new", "proj"]);
    e.ok(&["add", "-p", "proj", a]);

    let err = e.fail(&["render", "-p", "proj", "--bitrate", "99999999"]);
    assert!(err.contains("--bitrate"), "{err}");
    let err = e.fail(&["render", "-p", "proj", "--from=-1s", "--to", "1s"]);
    assert!(err.contains("--from") && err.contains("negative"), "{err}");
    let err = e.fail(&["render", "-p", "proj", "--from", "1s", "--to", "9999s"]);
    assert!(
        err.contains("--to") && err.contains("past the end"),
        "{err}"
    );
    let err = e.fail(&["render", "-p", "proj", "--from", "2s", "--to", "1s"]);
    assert!(err.contains("--to must be after --from"), "{err}");
    // --lufs implies --normalize, so its range is checked.
    let err = e.fail(&["render", "-p", "proj", "--lufs=-100"]);
    assert!(err.contains("--lufs"), "{err}");

    // B30: a relative -o works.
    let out = e.cmd(&[
        "render",
        "-p",
        "proj",
        "--from",
        "0s",
        "--to",
        "1s",
        "--encoder",
        "software",
        "-o",
        "out/rel.mp4",
    ]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("not an absolute path"), "{stderr}");
    assert!(out.status.success(), "{stderr}");
    assert!(e.dir.path().join("out/rel.mp4").exists());

    // B24/B25: not a dry run, and the second run does not say it analyzed.
    e.ok(&["roughcut", "-p", "proj", "--no-analyze"]);
    let first = e.cmd(&["roughcut", "-p", "proj"]);
    let text = String::from_utf8_lossy(&first.stdout);
    assert!(!text.contains("dry run"), "{text}");
    let second = e.cmd(&["roughcut", "-p", "proj"]);
    assert!(
        !String::from_utf8_lossy(&second.stderr).contains("analyzed:"),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );

    // B34: stale candidates from an earlier run are removed.
    let tp = e.dir.path().join("tp");
    std::fs::create_dir_all(&tp).unwrap();
    let stale = tp.join("09-peak-00h00m00s.png");
    std::fs::write(&stale, b"x").unwrap();
    e.ok(&[
        "thumbnails",
        "-p",
        "proj",
        "-n",
        "2",
        "-o",
        tp.to_str().unwrap(),
    ]);
    assert!(!stale.exists());
}

#[test]
fn undo_and_redo_take_agent_and_expected_revision() {
    let e = Env::new();
    e.ok(&["new", "proj"]);
    e.ok(&["marker", "add", "0:00:00", "m", "-p", "proj"]);
    let rev = e.json(&["status", "-p", "proj", "--json"])["revision"]
        .as_u64()
        .unwrap();
    assert!(
        e.fail(&["undo", "-p", "proj", "--expected-revision", "99"])
            .contains("revision mismatch")
    );
    assert!(
        e.fail(&["redo", "-p", "proj", "--expected-revision", "99"])
            .contains("revision mismatch")
    );
    let u = e.json(&[
        "undo",
        "-p",
        "proj",
        "--json",
        "--agent",
        "--expected-revision",
        &rev.to_string(),
    ]);
    assert_eq!(u["revision"].as_u64().unwrap(), rev + 1);
    // The journal records who undid it.
    let journal =
        std::fs::read_to_string(e.proj().join(".vodsmith").join("journal.jsonl")).unwrap();
    assert!(
        journal
            .lines()
            .any(|l| l.contains(r#""type":"undo""#) && l.contains(r#""author":"agent""#)),
        "{journal}"
    );
    e.ok(&["redo", "-p", "proj", "--agent"]);
}

// ---- P6 CLI matrix round 2 ----

fn fixture_a() -> Option<String> {
    let a = require_fixtures_opt()?.join("a.mov");
    a.exists().then(|| a.to_str().unwrap().to_string())
}

fn require_fixtures_opt() -> Option<PathBuf> {
    vodsmith_media::testsupport::fixtures_dir()
}

#[test]
fn roles_flag_is_validated() {
    // R04: the empty entry is named by position (no media needed).
    let e = Env::new();
    let err = e.fail(&["add", "--roles", "mix,,mic", "x.mov"]);
    assert!(err.contains("empty role at position 2"), "{err}");
    let err = e.fail(&["add", "--roles", "mix,loud", "x.mov"]);
    assert!(
        err.contains("unknown role") && err.contains("position 2"),
        "{err}"
    );

    // Any role may repeat: each stream gets its own track.
    let Some(a) = fixture_a() else {
        eprintln!("skipping: a.mov missing");
        return;
    };
    e.ok(&["new", "proj"]);
    let added = e.json(&[
        "add",
        "-p",
        "proj",
        "--no-wait",
        "--json",
        "--roles",
        "game,game,unused",
        &a,
    ]);
    assert_eq!(added["files"][0]["clips"].as_array().unwrap().len(), 3);
    let s = e.json(&["status", "-p", "proj", "--json"]);
    assert_eq!(s["tracks"][4]["name"], "Game 2");

    // --only-roles places just those roles; --all-audio is accepted.
    e.ok(&["new", "proj2"]);
    let added = e.json(&[
        "add",
        "-p",
        "proj2",
        "--no-wait",
        "--json",
        "--roles",
        "mix,game,mic",
        "--only-roles",
        "mic,game",
        &a,
    ]);
    assert_eq!(added["files"][0]["clips"].as_array().unwrap().len(), 3);
    e.fail(&[
        "add",
        "-p",
        "proj2",
        "--no-wait",
        "--only-roles",
        "mic",
        "--all-audio",
        &a,
    ]);

    // add-streams places what --only-roles left out, as one undo step.
    let rev = e.json(&["status", "-p", "proj2", "--json"])["revision"]
        .as_u64()
        .unwrap();
    let fix = e.json(&["add-streams", "-p", "proj2", "--no-wait", "--json"]);
    assert_eq!(fix["assets"][0]["clips"].as_array().unwrap().len(), 1);
    assert_eq!(fix["revision"].as_u64().unwrap(), rev + 1);
    let again = e.json(&["add-streams", "-p", "proj2", "--no-wait", "--json"]);
    assert!(again["assets"][0]["message"].is_string(), "{again}");
    assert_eq!(again["revision"].as_u64().unwrap(), rev + 1);
}

/// `add --no-wait` only plans the edit: no proxy, WAV or waveform is built.
/// `proxies --rebuild` later builds them for the streams the recording
/// already uses and leaves its roles and clips as they are.
#[test]
fn no_wait_add_builds_nothing_and_a_rebuild_keeps_the_streams() {
    let Some(a) = fixture_a() else {
        eprintln!("skipping: a.mov missing");
        return;
    };
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let added = e.json(&[
        "add",
        "-p",
        "proj",
        "--no-wait",
        "--json",
        "--roles",
        "game,mic,unused",
        &a,
    ]);
    assert_eq!(added["jobs_run"], false);
    let key = added["files"][0]["cache_key"].as_str().unwrap().to_string();
    let paths = vodsmith_core::io::ProjectPaths::new(e.proj());
    let dir = vodsmith_media::proxy::proxy_dir(&paths, &key);
    assert!(
        !vodsmith_media::proxy::audio_path(&dir, 0).exists(),
        "no-wait built an audio WAV"
    );
    assert!(vodsmith_core::io::find_video_proxy(&dir).is_none());
    {
        let db = CacheDb::open(&paths).unwrap();
        for stream in [0, 1, 2] {
            assert!(Waveform::load(&db, &key, stream).unwrap().is_none());
        }
    }
    let before = vodsmith_core::io::load(&paths).unwrap();
    assert_eq!(
        vodsmith_media::ingest::missing_media(&before, &paths).len(),
        1,
        "the no-wait recording is missing its editing copies"
    );

    let out = e.json(&["proxies", "-p", "proj", "--rebuild", "--json"]);
    assert_eq!(out["assets"], 1, "{out}");
    assert_eq!(out["failures"].as_array().unwrap().len(), 0, "{out}");

    let after = vodsmith_core::io::load(&paths).unwrap();
    let roles = |p: &vodsmith_core::model::Project| {
        p.assets[0]
            .audio
            .iter()
            .map(|s| (s.index, s.role))
            .collect::<Vec<_>>()
    };
    assert_eq!(roles(&after), roles(&before));
    assert_eq!(after.clips.len(), before.clips.len());
    assert!(vodsmith_media::ingest::missing_media(&after, &paths).is_empty());
    let db = CacheDb::open(&paths).unwrap();
    for stream in [0, 1] {
        assert!(
            Waveform::load(&db, &key, stream).unwrap().is_some(),
            "waveform of used stream {stream}"
        );
    }
    assert!(
        Waveform::load(&db, &key, 2).unwrap().is_none(),
        "the unused stream got a waveform"
    );
}

#[test]
fn closed_stdout_releases_the_project_lock() {
    // R05
    let e = Env::new();
    e.ok(&["new", "proj"]);
    for i in 0..5 {
        let mut child = common::vodsmith()
            .args(["marker", "add", "-p", "proj", "0s", &format!("m{i}")])
            .current_dir(e.dir.path())
            .env("VODSMITH_CONFIG_DIR", e.config.path())
            .env("XDG_CONFIG_HOME", e.config.path())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        let out = child.wait_with_output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!e.proj().join(".vodsmith/lock").exists(), "stale lock left");
    }
    // The next command sees no stale-lock warning.
    let out = e.cmd(&["marker", "add", "-p", "proj", "0s", "ok"]);
    assert!(out.status.success());
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn json_mode_covers_usage_errors_and_specific_codes() {
    // R11, R18
    let e = Env::new();
    e.ok(&["new", "proj"]);
    for args in [
        &["cut", "-p", "proj", "1s", "--json"][..],
        &["mute", "-p", "proj", "c7", "--json"],
        &[
            "marker",
            "add",
            "-p",
            "proj",
            "5s",
            "x",
            "--expected-revision",
            "abc",
            "--json",
        ],
    ] {
        let out = e.cmd(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let v: Value = serde_json::from_slice(&out.stdout)
            .unwrap_or_else(|_| panic!("JSON on stdout for {args:?}"));
        assert_eq!(v["error"]["code"], "usage", "{v}");
        assert!(v["error"]["message"].is_string());
    }
    // Without --json clap's own text is unchanged.
    assert!(e.fail(&["cut", "-p", "proj", "1s"]).contains("required"));
    // --help still works.
    assert!(e.ok(&["--json", "--help"]).contains("Usage"));

    let code = |args: &[&str]| -> String {
        let out = e.cmd(args);
        assert!(!out.status.success(), "{args:?}");
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        v["error"]["code"].as_str().unwrap().to_string()
    };
    assert_eq!(code(&["mute", "-p", "proj", "t99", "--json"]), "not_found");
    assert_eq!(
        code(&[
            "marker",
            "add",
            "-p",
            "proj",
            "5s",
            "x",
            "--expected-revision",
            "3",
            "--json"
        ]),
        "revision_mismatch"
    );
    assert_eq!(code(&["status", "-p", "nowhere", "--json"]), "not_found");
    assert_eq!(
        code(&["split", "-p", "proj", "1s", "--json"]),
        "nothing_to_do"
    );
    write_lock(&e, "mcp");
    assert_eq!(
        code(&["marker", "add", "-p", "proj", "1s", "x", "--json"]),
        "lock_held"
    );
}

#[test]
fn slip_delta_does_not_swallow_flags_and_volume_overflow_is_named() {
    // R12, R13
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let err = e.fail(&["slip", "-p", "proj", "c7", "--foo"]);
    assert!(err.contains("unexpected argument"), "{err}");
    assert!(!err.contains("invalid time"), "{err}");
    // V25: `--by` is accepted like `move --by` (it fails later: no such clip).
    let err = e.fail(&["slip", "-p", "proj", "c7", "--by", "1s"]);
    assert!(!err.contains("unexpected argument"), "{err}");
    // A negative delta is still a delta (it fails later: no such clip).
    let err = e.fail(&["slip", "-p", "proj", "c7", "-30f"]);
    assert!(!err.contains("unexpected argument"), "{err}");
    for t in ["t99999999999999999999", "c99999999999999999999"] {
        let err = e.fail(&["volume", "-p", "proj", t, "0.5"]);
        assert!(err.contains("too large"), "{err}");
    }
}

#[test]
fn roughcut_and_thumbnail_hints_are_accurate() {
    // R20, R24, R25
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let err = e.fail(&["roughcut", "-p", "proj", "--dry-run", "--min-cut=inf"]);
    assert!(err.contains("finite"), "{err}");
    let err = e.fail(&["roughcut", "-p", "proj", "--dry-run", "--min-cut=0"]);
    assert!(err.contains("above zero"), "{err}");
    let err = e.fail(&["thumbnails", "-p", "proj", "-n", "0"]);
    assert!(err.contains('0') && err.contains("at least 1"), "{err}");

    let out = e.cmd(&["thumbnails", "-p", "proj", "--no-analyze", "-o", "t"]);
    let text = String::from_utf8_lossy(&out.stdout);
    // V38: an empty timeline says so before anything else.
    assert!(text.contains("no recordings"), "{text}");

    let Some(a) = fixture_a() else {
        eprintln!("skipping: a.mov missing");
        return;
    };
    e.ok(&["add", "-p", "proj", "--no-wait", &a]);
    let out = e.cmd(&["roughcut", "-p", "proj", "--dry-run"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("vodsmith proxies"), "{err}");
    assert!(!err.contains("vodsmith add"), "{err}");
    assert!(!err.contains('\x1b'), "no ANSI off a terminal: {err:?}");
    let out = e.cmd(&["thumbnails", "-p", "proj", "-o", "t2"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("vodsmith proxies"), "{text}");

    // The remedy works: after `proxies` there is nothing to warn about.
    e.ok(&["proxies", "-p", "proj"]);
    let out = e.cmd(&["roughcut", "-p", "proj", "--dry-run"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("no proxy"), "{err}");
}

#[test]
fn render_presets_output_path_and_json_fields() {
    // R26, R27, R28, R29
    let Some(a) = fixture_a() else {
        eprintln!("skipping: a.mov missing");
        return;
    };
    let e = Env::new();
    e.ok(&["new", "proj", "--size", "640x360"]);
    e.ok(&["add", "-p", "proj", "--no-wait", &a]);

    // R26: an invalid custom preset and one shadowed by a built-in.
    let presets = e.config.path().join("vodsmith/presets.json");
    std::fs::create_dir_all(presets.parent().unwrap()).unwrap();
    std::fs::write(
        &presets,
        r#"[{"name":"odd","width":641,"height":360,"codec":"h264","bitrate_kbps":2000,"audio_kbps":256},
            {"name":"1080p60-h264","width":1280,"height":720,"codec":"h264","bitrate_kbps":2000,"audio_kbps":256}]"#,
    )
    .unwrap();
    let err = e.fail(&["render", "-p", "proj", "--preset", "odd", "-o", "o.mp4"]);
    assert!(
        err.contains("custom preset `odd`") && err.contains("even"),
        "{err}"
    );
    assert!(err.contains("presets.json"), "{err}");
    assert!(err.contains("same name"), "{err}");

    // R28, R29: caught before any encoding.
    let err = e.fail(&["render", "-p", "proj", "-o", "x.mkv"]);
    assert!(err.contains(".mp4"), "{err}");
    std::fs::create_dir_all(e.dir.path().join("outdir")).unwrap();
    let err = e.fail(&["render", "-p", "proj", "-o", "outdir"]);
    assert!(err.contains("is a directory"), "{err}");
    std::fs::remove_file(&presets).unwrap();
    e.ok(&["proxies", "-p", "proj"]);

    // R27: captions and warnings are fields of the result (no transcript, so
    // the captions are not written and the warning says why).
    let out = e.cmd(&[
        "render",
        "-p",
        "proj",
        "--from",
        "0s",
        "--to",
        "1s",
        "--encoder",
        "software",
        "--srt",
        "-o",
        "out/c.mp4",
        "--json",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["captions"].is_null(), "{v}");
    assert!(
        v["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("captions not written")),
        "{v}"
    );
}

fn err_json(e: &Env, args: &[&str]) -> (String, String) {
    let out = e.cmd(args);
    assert!(!out.status.success(), "{args:?} should fail");
    let v: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|_| panic!("JSON on stdout for {args:?}"));
    (
        v["error"]["code"].as_str().unwrap().to_string(),
        v["error"]["message"].as_str().unwrap().to_string(),
    )
}

#[test]
fn round3_size_bounds_are_orientation_independent_and_even() {
    // T05
    let e = Env::new();
    e.ok(&["new", "portrait", "--size", "4320x7680"]);
    let err = e.fail(&["new", "odd", "--size", "1921x1080"]);
    assert!(err.contains("even"), "{err}");
    let err = e.fail(&["new", "big", "--size", "7680x7680"]);
    assert!(err.contains("above the maximum"), "{err}");
}

#[test]
fn round3_json_error_codes_share_one_vocabulary() {
    // T06, T19
    let e = Env::new();
    e.ok(&["new", "proj"]);
    std::fs::write(e.dir.path().join("afile.txt"), "hi").unwrap();
    let code = |args: &[&str]| err_json(&e, args).0;
    assert_eq!(code(&["status", "-p", "afile.txt", "--json"]), "not_found");
    assert_eq!(code(&["new", "proj", "--json"]), "already_exists");
    assert_eq!(
        code(&["volume", "-p", "proj", "t3", "abc", "--json"]),
        "bad_request"
    );
    assert_eq!(
        code(&["split", "-p", "proj", "abc", "--json"]),
        "bad_request"
    );
    assert_eq!(
        code(&["roughcut", "-p", "proj", "--threshold", "2", "--json"]),
        "bad_request"
    );
    assert_eq!(
        code(&["roughcut", "-p", "proj", "--min-cut", "0", "--json"]),
        "bad_request"
    );
    assert_eq!(
        code(&["cuts", "-p", "proj", "--status", "bogus", "--json"]),
        "bad_request"
    );
    // Corrupt project JSON.
    std::fs::write(e.proj().join("project.vodsmith.json"), "{not json").unwrap();
    assert_eq!(code(&["status", "-p", "proj", "--json"]), "invalid_project");
}

#[test]
fn round3_read_errors_use_flag_names_and_lone_end_names_itself() {
    // T19, T15
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let err = e.fail(&["cuts", "-p", "proj", "--status", "bogus"]);
    assert!(err.contains("--status") && !err.contains('`'), "{err}");
    let err = e.fail(&["cuts", "-p", "proj", "--limit", "0"]);
    assert!(err.contains("--limit"), "{err}");
    let err = e.fail(&["transcript", "-p", "proj", "--start", "5s", "--end", "2s"]);
    assert!(err.contains("--end must be after --start"), "{err}");
    let err = e.fail(&["find", "-p", "proj", ""]);
    assert!(err.contains("search text"), "{err}");
    let err = e.fail(&["transcript", "-p", "proj", "--end", "0s"]);
    assert!(
        err.contains("--end must be after the start of the timeline"),
        "{err}"
    );
    let err = e.fail(&["export-text", "-p", "proj", "--out", "exp", "--to", "0s"]);
    assert!(err.contains("--to") && !err.contains("--from"), "{err}");
}

#[test]
fn round3_slip_by_is_accepted_as_an_option() {
    // T08, superseded by V25
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let err = e.fail(&["slip", "-p", "proj", "c7", "--by", "1s"]);
    assert!(!err.contains("unexpected argument"), "{err}");
    assert!(!err.contains("invalid value"), "{err}");
}

#[test]
fn round3_roughcut_checks_expected_revision_up_front() {
    // T16 (no recordings needed: the check comes first)
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let (code, msg) = err_json(
        &e,
        &[
            "roughcut",
            "-p",
            "proj",
            "--no-analyze",
            "--dry-run",
            "--expected-revision",
            "999",
            "--json",
        ],
    );
    assert_eq!(code, "revision_mismatch", "{msg}");
}

#[test]
fn round3_thumbnails_output_must_be_a_directory() {
    // T23
    let e = Env::new();
    e.ok(&["new", "proj"]);
    std::fs::write(e.dir.path().join("afile"), "x").unwrap();
    let err = e.fail(&["thumbnails", "-p", "proj", "--no-analyze", "-o", "afile"]);
    assert!(err.contains("not a directory"), "{err}");
    assert!(!err.contains("os error 17"), "{err}");
}

#[test]
fn round3_add_reports_where_roles_came_from_and_roughcut_uses_timeline_time() {
    // T02, T03, T17, T18, T20, T21, T22
    let Some(a) = fixture_a() else {
        eprintln!("skipping: a.mov missing");
        return;
    };
    let e = Env::new();
    e.ok(&["new", "p1"]);
    e.ok(&["new", "p2"]);
    let v = e.json(&[
        "add",
        "-p",
        "p1",
        "--no-wait",
        "--roles",
        "mix,game,mic",
        &a,
        "--json",
    ]);
    assert_eq!(v["files"][0]["roles_source"], "explicit");
    // Second project: the layout is remembered.
    let out = e.ok(&["add", "-p", "p2", "--no-wait", &a]);
    assert!(
        out.contains(
            "using roles remembered for this stream layout: mix,game,mic (pass --roles to override)"
        ),
        "{out}"
    );
    let v = e.json(&["add", "-p", "p2", "--no-wait", &a, "--json"]);
    assert_eq!(v["files"][0]["asset_added"], false);
    // T03: the same roles again are not "ignored".
    let out = e.ok(&[
        "add",
        "-p",
        "p2",
        "--no-wait",
        "--roles",
        "mix,game,mic",
        &a,
    ]);
    assert!(!out.contains("--roles ignored"), "{out}");
    let out = e.ok(&[
        "add",
        "-p",
        "p2",
        "--no-wait",
        "--roles",
        "mix,mic,game",
        &a,
    ]);
    assert!(out.contains("--roles ignored"), "{out}");

    // T18: no cache.
    let out = e.cmd(&["roughcut", "-p", "p1", "--no-analyze", "--dry-run"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("run without --no-analyze"), "{err}");

    // T20: no raw tracing lines; warnings are in --json.
    let out = e.cmd(&[
        "thumbnails",
        "-p",
        "p1",
        "--no-analyze",
        "-o",
        "th",
        "--json",
    ]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("WARN"), "{err}");
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["warnings"].is_array() && v["thumbnails"].is_array(),
        "{v}"
    );

    // T21 / T22
    let err = e.fail(&[
        "render", "-p", "p1", "--from", "1s", "--to", "1.001s", "-o", "t.mp4",
    ]);
    assert!(
        err.contains("--from 1s --to 1.001s is shorter than one frame"),
        "{err}"
    );
    assert!(!err.contains("invalid project"), "{err}");
    let err = e.fail(&[
        "render",
        "-p",
        "p1",
        "--from",
        "0s",
        "--to",
        "1s",
        "-o",
        "/proc/x.mp4",
    ]);
    assert!(err.contains("cannot write to /proc"), "{err}");
}

#[test]
fn round3_timeline_json_clip_ends_are_on_the_frame_grid() {
    // T01 (CLI side): hevc.mkv x3 + a.mov, no overlap, ends on the grid.
    let Some(dir) = require_fixtures_opt() else {
        return;
    };
    let (hevc, a) = (dir.join("hevc.mkv"), dir.join("a.mov"));
    if !hevc.exists() || !a.exists() {
        return;
    }
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let paths = [&hevc, &hevc, &hevc, &a];
    for f in paths {
        e.ok(&["add", "-p", "proj", "--no-wait", f.to_str().unwrap()]);
    }
    let t = e.json(&["timeline", "-p", "proj", "--json"]);
    let fps = &t["fps"];
    let (n, d) = (fps["num"].as_i64().unwrap(), fps["den"].as_i64().unwrap());
    let frame_of = |ns: i64| {
        (ns as i128 * n as i128 + (d as i128 * 500_000_000)) / (d as i128 * 1_000_000_000)
    };
    let on_grid = |ns: i64| {
        let f = frame_of(ns);
        ((f * d as i128 * 1_000_000_000 + n as i128 / 2) / n as i128 - ns as i128).abs() <= 1
            && ns as i128 == (f * d as i128 * 1_000_000_000 + n as i128 / 2) / n as i128
    };
    for tr in t["tracks"].as_array().unwrap() {
        let mut last_end = 0;
        for c in tr["items"].as_array().unwrap() {
            let (s, en) = (
                c["start_ns"].as_i64().unwrap(),
                c["end_ns"].as_i64().unwrap(),
            );
            assert!(s >= last_end, "overlap: {c}");
            assert!(on_grid(s) && on_grid(en), "off grid: {c}");
            last_end = en;
        }
    }
}

// ---------------------------------------------------------------- round 4

fn code_of(e: &Env, args: &[&str]) -> String {
    let mut a = args.to_vec();
    a.push("--json");
    err_json(e, &a).0
}

#[test]
fn round4_slip_delta_is_a_required_single_positional() {
    // U01
    let e = Env::new();
    e.ok(&["new", "proj"]);
    for args in [
        &["slip", "-p", "proj", "c7"][..],
        &["slip", "-p", "proj", "c7", "--json"][..],
    ] {
        let out = e.cmd(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        let err = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
        assert!(!err.contains("panicked"), "{err}");
        assert!(err.contains("DELTA"), "{err}");
    }
    // Trailing global flags after the delta are accepted (the clip is
    // unknown, which is a runtime not_found, not a usage error).
    assert_eq!(
        err_json(&e, &["slip", "-p", "proj", "c7", "1s", "--json"]).0,
        "not_found"
    );
    assert_eq!(
        err_json(&e, &["slip", "c7", "1s", "--json", "-p", "proj"]).0,
        "not_found"
    );
    for delta in ["-2f", "-0.5s"] {
        assert_eq!(
            err_json(&e, &["slip", "-p", "proj", "c7", delta, "--json"]).0,
            "not_found",
            "{delta}"
        );
    }
    let err = e.fail(&["slip", "-p", "proj", "c7", "1s", "2s"]);
    assert!(err.contains("unexpected argument '2s'"), "{err}");
}

#[test]
fn round4_json_error_codes_are_never_the_generic_one() {
    // U02, U03
    let e = Env::new();
    e.ok(&["new", "proj"]);
    std::fs::write(e.dir.path().join("notmedia.txt"), "hello").unwrap();
    std::fs::create_dir(e.dir.path().join("adir")).unwrap();
    let cases: Vec<Vec<&str>> = vec![
        vec!["models", "download", "nosuch"],
        vec!["add", "-p", "proj", "--no-wait", "notmedia.txt"],
        vec!["add", "-p", "proj", "--no-wait", "adir"],
        vec!["add", "-p", "proj", "--no-wait", "/nonexistent/x.mov"],
        vec!["export-text", "-p", "proj", "--out", "gx", "--to", "0s"],
        vec!["export-text", "-p", "proj", "--out", "gx", "--from=-2s"],
        vec!["export-text", "-p", "proj", "--out", "gx", "--from", "abc"],
        vec![
            "render", "-p", "proj", "--from", "abc", "--to", "1s", "-o", "o/x.mp4",
        ],
        vec!["render", "-p", "proj", "--bitrate", "0", "-o", "o/x.mp4"],
        vec!["render", "-p", "proj", "-o", "o/x.mkv"],
        vec!["render", "-p", "proj", "--preset", "nosuch"],
        vec!["split", "-p", "proj", "abc"],
        vec!["volume", "-p", "proj", "t1", "0.5"],
        vec!["volume", "-p", "proj", "t3", "9"],
        vec!["thumbnails", "-p", "proj", "-o", "notmedia.txt"],
    ];
    for args in cases {
        let (code, msg) = err_json(
            &e,
            &args.iter().copied().chain(["--json"]).collect::<Vec<_>>(),
        );
        assert_ne!(code, "error", "{args:?}: {msg}");
    }
    assert_eq!(
        code_of(&e, &["models", "download", "nosuch"]),
        "bad_request"
    );
    assert_eq!(
        code_of(&e, &["add", "-p", "proj", "--no-wait", "notmedia.txt"]),
        "bad_request"
    );
    assert_eq!(
        code_of(
            &e,
            &["add", "-p", "proj", "--no-wait", "/nonexistent/x.mov"]
        ),
        "io"
    );
    let (_, msg) = err_json(&e, &["add", "-p", "proj", "--no-wait", "adir", "--json"]);
    assert!(msg.contains("is a directory"), "{msg}");
    assert!(!msg.starts_with("io "), "{msg}");
}

#[test]
fn round4_fps_accepts_decimals_and_rationals() {
    // U04, U05, U14, U15
    let e = Env::new();
    for (arg, num, den) in [
        ("60.0", 60, 1),
        ("24", 24, 1),
        ("119.88", 120000, 1001),
        ("23.976", 24000, 1001),
        ("59.94", 60000, 1001),
        ("30000/1001", 30000, 1001),
        ("480/2", 240, 1),
        ("30.5", 61, 2),
    ] {
        let name = format!("fps{}", arg.replace(['.', '/'], "_"));
        e.ok(&["new", &name, "--fps", arg]);
        let s = e.json(&["status", "-p", &name, "--json"]);
        assert_eq!(s["fps"]["num"], num, "{arg}: {s}");
        assert_eq!(s["fps"]["den"], den, "{arg}: {s}");
    }
    for (arg, want) in [
        ("0.001", "minimum"),
        ("1/1000", "minimum"),
        ("0.5", "minimum"),
        ("241", "maximum"),
        ("-30", "minimum"),
        ("abc", "invalid frame rate"),
    ] {
        let err = e.fail(&["new", "bad", "--fps", arg]);
        assert!(err.contains(want), "{arg}: {err}");
        assert!(!err.contains("unexpected argument"), "{arg}: {err}");
    }
    let err = e.fail(&["new", "bad", "--size", "0x100"]);
    assert!(err.contains("at least 2"), "{err}");
    let err = e.fail(&["new", "bad", "--size", "-5x5"]);
    assert!(err.contains("at least 2"), "{err}");
    e.ok(&["new", "proj"]);
    let err = e.fail(&["status", "-p", "proj", "undo", "--expected-revision", "-1"]);
    let _ = err;
    let err = e.fail(&["undo", "-p", "proj", "--expected-revision", "-1"]);
    assert!(err.contains("must not be negative"), "{err}");
}

#[test]
fn round4_volume_target_is_validated_by_clap() {
    // U22, U21
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let out = e.cmd(&["volume", "-p", "proj", "x5", "0.5"]);
    assert_eq!(out.status.code(), Some(2));
    let err = e.fail(&["volume", "-p", "proj", "t99999999999999999999", "0.5"]);
    assert!(err.contains("too large"), "{err}");
    // A video track is a bad_request, as is an audio target out of range.
    assert_eq!(
        code_of(&e, &["volume", "-p", "proj", "t1", "0.5"]),
        "bad_request"
    );
    let (_, msg) = err_json(&e, &["volume", "-p", "proj", "t3", "12.05db", "--json"]);
    assert!(msg.contains("+12.04 dB"), "{msg}");
}

#[test]
fn round4_status_shows_gain_in_db_for_audio_tracks_only() {
    // U20, U08
    let e = Env::new();
    e.ok(&["new", "proj"]);
    e.ok(&["volume", "-p", "proj", "t3", "-6db"]);
    let text = e.ok(&["status", "-p", "proj"]);
    let line = |id: &str| {
        text.lines()
            .find(|l| l.trim_start().starts_with(id))
            .unwrap_or_default()
            .to_string()
    };
    assert!(line("t3").contains("gain -6.00 dB"), "{text}");
    assert!(!line("t1").contains("gain"), "{text}");
    assert!(line("t1").contains("0 clips"), "{text}");
    let err = e.fail(&["volume", "-p", "proj", "t3", "-6db"]);
    assert!(err.contains("already -6.00 dB"), "{err}");
    // Nothing to redo: the JSON carries the message.
    let v = e.json(&["redo", "-p", "proj", "--json"]);
    assert!(v["notes"][0].as_str().unwrap().contains("nothing to redo"));
}

#[test]
fn round4_new_refuses_to_nest_inside_a_state_dir() {
    // U16
    let e = Env::new();
    e.ok(&["new", "p1"]);
    let err = e.fail(&["new", "p1/.vodsmith/inner"]);
    assert!(err.contains(".vodsmith"), "{err}");
    assert!(
        !e.proj()
            .parent()
            .unwrap()
            .join("p1/.vodsmith/inner")
            .exists()
    );
}

#[test]
fn round4_thumbnails_count_messages_and_json_hint() {
    // U23, U25
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let err = e.fail(&["thumbnails", "-p", "proj", "-n", "99999999999999999999"]);
    assert!(err.contains("too large"), "{err}");
    let v = e.json(&[
        "thumbnails",
        "-p",
        "proj",
        "--no-analyze",
        "-o",
        "out",
        "--json",
    ]);
    assert!(v["hint"].is_string(), "{v}");
}

#[test]
fn round4_dry_run_roughcut_without_analysis_takes_no_lock() {
    // U19
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let paths = vodsmith_core::io::ProjectPaths::new(e.proj());
    let guard = vodsmith_core::lock::acquire(&paths, Some(4242)).unwrap();
    let out = e.cmd(&["roughcut", "-p", "proj", "--dry-run", "--no-analyze"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("pid"), "{err}");
    assert!(err.contains("no recordings"), "{err}");
    drop(guard);
}

#[test]
fn round4_recordings_end_to_end() {
    // U06, U07, U09, U10
    let fixtures = require_fixtures!();
    let a = fixtures.join("a.mov");
    if !a.exists() {
        eprintln!("skipping: a.mov missing");
        return;
    }
    let a = a.to_str().unwrap();
    let e = Env::new();
    e.ok(&["new", "proj"]);
    let added = e.json(&["add", "-p", "proj", "--no-wait", a, "--json"]);
    assert!(added["files"][0]["roles_source"] != "existing");
    let again = e.json(&[
        "add",
        "-p",
        "proj",
        "--no-wait",
        a,
        "--roles",
        "mix,mic,game",
        "--json",
    ]);
    assert_eq!(again["files"][0]["asset_added"], false);
    assert_eq!(again["files"][0]["roles_source"], "existing");

    // U07: a repeated clip gain says why nothing happened.
    let tl = e.json(&["timeline", "-p", "proj", "--json"]);
    let clip = clips_of(&tl, "t3")[0]["id"].as_str().unwrap().to_string();
    e.ok(&["volume", "-p", "proj", &clip, "0.5"]);
    let err = e.fail(&["volume", "-p", "proj", &clip, "0.5"]);
    assert!(
        err.contains(&format!("clip {clip} audio is already")),
        "{err}"
    );

    // U09: two chapters in one second.
    e.ok(&["chapter", "add", "-p", "proj", "2s", "One"]);
    let err = e.fail(&["chapter", "add", "-p", "proj", "2.5s", "Half"]);
    assert!(err.contains("share a time"), "{err}");

    // U10: a hair past the end is the end; further is clamped.
    let s = e.json(&["status", "-p", "proj", "--json"]);
    let end = s["duration_ns"].as_i64().unwrap() as f64 / 1e9;
    let near = format!("{}s", end + 0.001);
    e.ok(&["export-text", "-p", "proj", "--out", "gx", "--to", &near]);
    let far = format!("{}s", end + 1.0);
    // V32: further past the end is clamped, with a warning.
    e.ok(&["export-text", "-p", "proj", "--out", "gx", "--to", &far]);
}

#[test]
fn sounds_are_listed_tuned_and_removed() {
    let e = Env::new();
    assert!(e.ok(&["sounds", "list"]).contains("No sounds yet"));
    assert_eq!(e.json(&["sounds", "list", "--json"]), serde_json::json!([]));
    assert!(
        e.fail(&["sounds", "edit", "ding", "--before", "1"])
            .contains("no sound")
    );
    // A cue as `sounds learn` leaves it (the clip beside it).
    let dir = e.config.path();
    std::fs::create_dir_all(dir.join("sounds")).unwrap();
    std::fs::write(
        dir.join("sounds.json"),
        r#"{"cues":[{"id":"ding","label":"Ding!","role":"game"}]}"#,
    )
    .unwrap();
    std::fs::write(dir.join("sounds/ding.wav"), b"not used here").unwrap();
    let c = e.json(&[
        "sounds",
        "edit",
        "ding",
        "--before",
        "1",
        "--after",
        "2.5",
        "--threshold",
        "0.7",
        "--json",
    ]);
    assert_eq!(
        (c["keep_before"].as_f64(), c["keep_after"].as_f64()),
        (Some(1.0), Some(2.5))
    );
    assert!((c["threshold"].as_f64().unwrap() - 0.7).abs() < 1e-6, "{c}");
    assert!(
        e.ok(&["sounds", "list"])
            .contains("keeps 1.0 s before and 2.5 s after")
    );
    assert!(
        e.fail(&["sounds", "edit", "ding", "--before", "99"])
            .contains("0 to 60")
    );
    // Finding needs a project.
    e.ok(&["new", "proj"]);
    let found = e.json(&["sounds", "find", "-p", "proj", "--json"]);
    assert_eq!(found["hits"], serde_json::json!([]), "{found}");
    e.ok(&["sounds", "remove", "ding"]);
    assert!(!dir.join("sounds/ding.wav").exists());
    assert_eq!(e.json(&["sounds", "list", "--json"]), serde_json::json!([]));
}
