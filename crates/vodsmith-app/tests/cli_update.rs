//! `vodsmith update` outside an AppImage: it says who updates this build
//! and succeeds, without asking GitHub (these tests never reach the
//! network).

mod common;

use std::process::Command;

fn not_appimage() -> Command {
    let mut c = common::vodsmith();
    c.env_remove("APPIMAGE").env_remove("VODSMITH_APPDIR");
    c
}

#[test]
fn update_outside_an_appimage_reports_and_succeeds() {
    for args in [&["update"][..], &["update", "--check"]] {
        let out = not_appimage().args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("not running as an AppImage"), "{text}");
        assert!(text.contains("built or packaged"), "{text}");
    }
}

#[test]
fn update_json_outside_an_appimage() {
    let out = not_appimage()
        .args(["update", "--check", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["status"], "not_appimage");
    assert_eq!(v["current"], env!("CARGO_PKG_VERSION"));
    // A test build has no `transcribe-cuda` (the GPU build takes `cuda`).
    assert!(v["flavor"] == "cpu" || v["flavor"] == "cuda", "{v}");
    assert!(v.get("latest").is_none());
}

/// `$APPIMAGE` alone (an AppImage's runtime, but not VODsmith's `AppRun`)
/// is not the VODsmith AppImage.
#[test]
fn appimage_without_its_apprun_is_not_updated() {
    let fake = tempfile::NamedTempFile::new().unwrap();
    let out = not_appimage()
        .env("APPIMAGE", fake.path())
        .args(["update", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["status"], "not_appimage");
}
