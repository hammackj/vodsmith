//! `vodsmith series logo`. Temp config and library folders only.

mod common;

use std::path::Path;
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

    fn ok(&self, args: &[&str]) -> Value {
        let out = self.cmd(args);
        assert!(
            out.status.success(),
            "vodsmith {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn fail(&self, args: &[&str]) -> String {
        let out = self.cmd(args);
        assert!(!out.status.success(), "vodsmith {args:?} should fail");
        String::from_utf8(out.stderr).unwrap()
    }

    fn png(&self, name: &str) -> String {
        let p = self.dir.path().join(name);
        image::RgbaImage::from_pixel(32, 16, image::Rgba([10, 120, 200, 255]))
            .save(&p)
            .unwrap();
        p.to_string_lossy().into_owned()
    }
}

fn exists(e: &Env, rel: &str) -> bool {
    Path::new(e.lib.path()).join(rel).is_file()
}

#[test]
fn logo_attach_replace_clear_and_game_default() {
    let e = Env::new();
    e.ok(&[
        "series", "add", "nj", "--name", "NJ", "--game", "eq", "--json",
    ]);
    let logo = e.png("a.png");
    let v = e.ok(&[
        "series",
        "logo",
        "nj",
        "--series-logo",
        &logo,
        "--game-logo",
        &logo,
        "--json",
    ]);
    assert_eq!(v["series_logo"], "logos/series.png");
    assert_eq!(v["game_logo"], "logos/game.png");
    assert!(exists(&e, "nj/logos/series.png") && exists(&e, "nj/logos/game.png"));

    // A second series of the same game starts with the game logo.
    let v = e.ok(&[
        "series", "add", "sh", "--name", "SH", "--game", "eq", "--json",
    ]);
    assert_eq!(v["game_logo"], "logos/game.png");
    assert!(exists(&e, "sh/logos/game.png"));
    assert!(v["series_logo"].is_null());

    let v = e.ok(&["series", "logo", "nj", "--clear", "series", "--json"]);
    assert!(v["series_logo"].is_null());
    assert!(!exists(&e, "nj/logos/series.png"));
    assert!(exists(&e, "nj/logos/game.png"));

    // Refusals leave things alone.
    let txt = e.dir.path().join("t.png");
    std::fs::write(&txt, "hello").unwrap();
    let err = e.fail(&[
        "series",
        "logo",
        "nj",
        "--series-logo",
        txt.to_str().unwrap(),
    ]);
    assert!(err.contains("not a PNG"), "{err}");
    let svg = e.dir.path().join("l.svg");
    std::fs::write(&svg, "<svg/>").unwrap();
    assert!(
        e.fail(&["series", "logo", "nj", "--game-logo", svg.to_str().unwrap()])
            .contains("SVG")
    );
    e.fail(&["series", "logo", "nj"]);
    e.fail(&["series", "logo", "nope", "--series-logo", &logo]);
}
