//! `vodsmith thumbnail --template|layout`: the thumbnail from the
//! series' layout. Temp library, series, project, config and runtime folders;
//! nothing is launched. With an editor holding the project the CLI calls the
//! same `/v1/thumbnail/*` endpoints, which the API crate's tests cover (an
//! in-process editor here would read the user's real series library).

mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use serde_json::Value;
use vodsmith_core::model::ProjectSettings;
use vodsmith_core::series::Series;
use vodsmith_core::session::ProjectSession;
use vodsmith_core::thumblayout::{Anchor, AssetRef, Preset, Slot, SlotKind, ThumbLayout};
use vodsmith_core::time::FrameRate;
use vodsmith_media::series::SeriesList;
use vodsmith_media::thumbepisode::{self, EpisodeThumb};

fn frame_layout() -> ThumbLayout {
    ThumbLayout {
        size: (320, 180),
        slots: vec![Slot {
            id: "frame".into(),
            kind: SlotKind::Frame,
            anchor: Anchor::Center,
            offset: (0.0, 0.0),
            width: 1.0,
            height: Some(1.0),
            z: 0,
            visible: true,
        }],
        background: [0, 0, 0, 255],
    }
}

struct Env {
    root: tempfile::TempDir,
    config: tempfile::TempDir,
    runtime: tempfile::TempDir,
    lib: PathBuf,
    /// `<library>/brightvale/ep001`
    proj: PathBuf,
}

impl Env {
    fn new(layout: Option<ThumbLayout>) -> Env {
        let root = tempfile::tempdir().unwrap();
        let lib = root.path().join("library");
        let mut list = SeriesList::load_from(&lib).unwrap();
        list.add(Series {
            id: "brightvale".into(),
            name: "Spirit of Brightvale".into(),
            thumbnail_layout: layout,
            ..Default::default()
        })
        .unwrap();
        let proj = list.dir_of("brightvale").unwrap().join("ep001");
        drop(
            ProjectSession::create(
                &proj,
                ProjectSettings::new(FrameRate::new(30, 1), 1920, 1080),
            )
            .unwrap(),
        );
        let e = Env {
            root,
            config: tempfile::tempdir().unwrap(),
            runtime: tempfile::tempdir().unwrap(),
            lib,
            proj,
        };
        e.ok(&[
            "episode",
            "--series",
            "brightvale",
            "--number",
            "3",
            "--subtitle",
            "The Hunt",
        ]);
        e
    }

    fn cmd(&self, args: &[&str]) -> Output {
        common::vodsmith()
            .args(args)
            .arg("-p")
            .arg(&self.proj)
            .current_dir(self.root.path())
            .env("HOME", self.config.path())
            .env("VODSMITH_CONFIG_DIR", self.config.path())
            .env("XDG_CONFIG_HOME", self.config.path())
            .env("VODSMITH_LIBRARY_DIR", &self.lib)
            .env("XDG_RUNTIME_DIR", self.runtime.path())
            .env("RUST_LOG", "warn")
            .output()
            .expect("spawn vodsmith")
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

    fn frame(&self, colour: [u8; 4]) -> String {
        let p = self.root.path().join("frame.png");
        image::RgbaImage::from_pixel(64, 36, image::Rgba(colour))
            .save(&p)
            .unwrap();
        p.display().to_string()
    }

    /// The JPG the editor's window would export for the same inputs.
    fn editor_jpg(&self, frame: &str, title: Option<&str>) -> Vec<u8> {
        let paths = vodsmith_core::io::ProjectPaths::new(self.proj.clone());
        let mut list = SeriesList::for_project_in(&self.lib, &self.proj).unwrap();
        let done = thumbepisode::export_episode(
            &mut list,
            &EpisodeThumb {
                paths: &paths,
                series_id: "brightvale",
                episode: 3,
                title: Some("The Hunt"),
                title_override: title,
                frame: Path::new(frame),
                placement: Default::default(),
            },
        )
        .unwrap();
        std::fs::read(done.layout.jpg.path).unwrap()
    }

    fn jpg(&self) -> PathBuf {
        self.proj.join("thumbnails/brightvale_ep03.jpg")
    }
}

#[test]
fn template_renders_the_same_jpg_as_the_editor_and_moves_the_counter() {
    let e = Env::new(Some(frame_layout()));
    let frame = e.frame([200, 30, 30, 255]);
    let v = e.json(&[
        "thumbnail",
        "--template",
        "--frame",
        &frame,
        "--title",
        "Big fight",
        "--json",
    ]);
    assert_eq!(v["route"], "layout", "{v}");
    assert_eq!(v["title"], "Big fight");
    assert_eq!(
        (v["jpg"]["width"].as_u64(), v["jpg"]["height"].as_u64()),
        (Some(320), Some(180))
    );
    assert_eq!(v["series_recorded"], true);
    let made = std::fs::read(e.jpg()).unwrap();
    assert_eq!(&made[..2], [0xFF, 0xD8], "a JPG");
    assert!(made.len() <= 2_000_000);
    assert!(
        e.proj
            .join("thumbnails/brightvale_ep03.thumb.json")
            .is_file()
    );
    let list = SeriesList::load_from(&e.lib).unwrap();
    assert_eq!(list.get("brightvale").unwrap().last_episode, 3);
    assert_eq!(made, e.editor_jpg(&frame, Some("Big fight")));

    // Text output names the file; the saved frame and title are reused.
    let text = e.ok(&["thumbnail", "--template"]);
    assert!(
        text.contains("brightvale_ep03.jpg") && text.contains("Big fight"),
        "{text}"
    );
    assert_eq!(std::fs::read(e.jpg()).unwrap(), made);
}

#[test]
fn layout_subcommand_lists_the_slots_or_says_there_is_none() {
    let font = AssetRef::Font("Impact.ttf".into());
    let e = Env::new(Some(Preset::CornerBadge.build(font)));
    let v = e.json(&["thumbnail", "layout", "--json"]);
    assert_eq!(v["has_layout"], true, "{v}");
    assert_eq!(v["preset"], "corner_badge");
    assert_eq!(v["slots"].as_array().unwrap().len(), 4);
    let text = e.ok(&["thumbnail", "layout"]);
    assert!(
        text.contains("number") && text.contains("Impact.ttf"),
        "{text}"
    );
    assert!(
        text.contains("MISSING"),
        "the font file is not there: {text}"
    );

    let none = Env::new(None);
    let v = none.json(&["thumbnail", "layout", "--json"]);
    assert_eq!(v["has_layout"], false, "{v}");
    assert!(
        none.ok(&["thumbnail", "layout"])
            .contains("no thumbnail layout")
    );
}

#[test]
fn bad_input_and_a_series_without_a_layout() {
    let none = Env::new(None);
    let frame = none.frame([0, 0, 0, 255]);
    let err = none.fail(&["thumbnail", "--template", "--frame", &frame]);
    assert!(err.contains("no thumbnail layout"), "{err}");
    assert!(!none.jpg().exists());

    let e = Env::new(Some(frame_layout()));
    // Nothing to do, no frame to start from, a missing file, bad flag combos.
    assert!(e.fail(&["thumbnail"]).contains("--template"));
    assert!(e.fail(&["thumbnail", "--template"]).contains("frame"));
    e.fail(&["thumbnail", "--template", "--frame", "/nonexistent.png"]);
    e.fail(&["thumbnail", "--template", "--krita", "--frame", &frame]);
    e.fail(&["thumbnail", "--template", "--agent", "--frame", &frame]);
    // The old subcommands still parse.
    e.fail(&["thumbnail", "make"]);
}
