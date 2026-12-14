//! `vodsmith overlay`: image overlays as the user (one undo step),
//! straight on the project file, with no editor open.

mod common;

use std::path::Path;
use std::process::Output;

use serde_json::Value;
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Author, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::testutil::{A1, V1, clip, project_with_assets};
use vodsmith_core::time::{FrameRate, Ns};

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
    // c10 on V1 and c11 on A1 (the first audio track), both 10 s of GAME,
    // then c12 on V1 from 10 s of BROLL.
    let tracks = s.project().tracks.clone();
    let on = |kind| tracks.iter().find(|t| t.kind == kind).unwrap().id;
    let s10 = Ns(10_000_000_000);
    let mut v = clip(10, V1, Ns::ZERO, s10);
    v.track = on(vodsmith_core::model::TrackKind::Video);
    let mut a = clip(11, A1, Ns::ZERO, s10);
    a.track = on(vodsmith_core::model::TrackKind::Audio);
    let mut b = clip(12, V1, s10, Ns(5_000_000_000));
    b.track = v.track;
    v.link_group = Some(vodsmith_core::model::LinkId(90));
    a.link_group = v.link_group;
    s.execute(
        EditCommand::InsertClips {
            clips: vec![v, a, b],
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

    fn png(&self) -> std::path::PathBuf {
        let p = self.root.path().join("logo.png");
        image::RgbaImage::from_pixel(40, 20, image::Rgba([255, 128, 0, 255]))
            .save(&p)
            .unwrap();
        p
    }

    fn overlays(&self) -> Vec<vodsmith_core::model::Clip> {
        let s = ProjectSession::open(self.dir()).unwrap();
        s.project()
            .clips
            .iter()
            .filter(|c| c.is_image())
            .cloned()
            .collect()
    }
}

#[test]
fn a_watermark_covers_the_timeline_as_the_user_and_undoes() {
    let e = Env::new();
    let png = e.png();
    let png = png.to_str().unwrap();
    let out = e.json(&[
        "overlay",
        "add",
        "watermark",
        png,
        "--corner",
        "bottom-left",
        "--json",
    ]);
    assert!(
        out["summary"].as_str().unwrap().contains("overlay"),
        "{out}"
    );
    let all = e.overlays();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].timeline_start, Ns::ZERO);
    assert_eq!(all[0].duration, Ns(15_000_000_000));
    {
        let s = ProjectSession::open(e.dir()).unwrap();
        assert_eq!(s.stack().entries().last().unwrap().author, Author::User);
    }
    // The timeline listing shows it.
    let t = e.json(&["timeline", "--json"]);
    assert!(t.to_string().contains("image: logo.png"), "{t}");
    e.json(&["undo", "--json"]);
    assert!(e.overlays().is_empty());
}

#[test]
fn a_card_slides_edits_and_a_busy_track_gets_a_new_one() {
    let e = Env::new();
    let png = e.png();
    let png = png.to_str().unwrap();
    e.json(&[
        "overlay",
        "add",
        "corner-card",
        png,
        "--start",
        "2s",
        "--duration",
        "5s",
        "--slide",
        "1s",
        "--json",
    ]);
    let c = e.overlays().remove(0);
    let vodsmith_core::model::ClipContent::Image { keys, .. } = &c.content else {
        panic!()
    };
    assert_eq!(keys.len(), 4);
    // The same time again: a second overlay track is made, in one step.
    let tracks = ProjectSession::open(e.dir())
        .unwrap()
        .project()
        .tracks
        .len();
    e.json(&["overlay", "add", "watermark", png, "--json"]);
    assert_eq!(
        ProjectSession::open(e.dir())
            .unwrap()
            .project()
            .tracks
            .len(),
        tracks + 1
    );
    e.json(&["undo", "--json"]);
    assert_eq!(
        ProjectSession::open(e.dir())
            .unwrap()
            .project()
            .tracks
            .len(),
        tracks
    );
    // Edit: opacity, and drop the slide.
    let id = c.id.to_string();
    e.json(&[
        "overlay",
        "edit",
        &id,
        "--opacity",
        "0.5",
        "--clear-keys",
        "--json",
    ]);
    let c = e
        .overlays()
        .into_iter()
        .find(|x| x.id.to_string() == id)
        .unwrap();
    let vodsmith_core::model::ClipContent::Image { keys, place, .. } = &c.content else {
        panic!()
    };
    assert!(keys.is_empty());
    assert_eq!(place.opacity, 0.5);
}

#[test]
fn bad_input_changes_nothing() {
    let e = Env::new();
    let png = e.png();
    let png = png.to_str().unwrap();
    for args in [
        &["overlay", "add", "watermark", "/no/such.png"][..],
        &["overlay", "add", "watermark", "logo.png"],
        &["overlay", "add", "corner-card", png],
        &["overlay", "add", "watermark", png, "--opacity", "3"],
        &["overlay", "add", "watermark", png, "--corner", "middle"],
        &["overlay", "edit", "c10", "--opacity", "0.5"],
    ] {
        let out = e.cmd(args);
        assert!(!out.status.success(), "{args:?} should fail");
    }
    assert!(e.overlays().is_empty());
}
