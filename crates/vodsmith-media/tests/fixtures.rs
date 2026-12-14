use std::process::Command;

use vodsmith_media::require_fixtures;
use vodsmith_media::testsupport::read_code;

/// Decode frame `n` of `path` to raw RGBA via ffmpeg.
fn frame_rgba(path: &std::path::Path, n: u32, w: usize, h: usize) -> Vec<u8> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-vf", &format!("select=eq(n\\,{n})"), "-frames:v", "1"])
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .output()
        .expect("run ffmpeg");
    assert!(out.status.success(), "ffmpeg failed");
    assert_eq!(out.stdout.len(), w * h * 4);
    out.stdout
}

#[test]
fn a_mov_frame_codes() {
    let dir = require_fixtures!();
    let a = dir.join("a.mov");
    assert_eq!(
        read_code(&frame_rgba(&a, 0, 640, 360), 640, 640 * 4),
        100_000
    );
    assert_eq!(
        read_code(&frame_rgba(&a, 123, 640, 360), 640, 640 * 4),
        100_123
    );
}

#[test]
fn b_mov_frame_code() {
    let dir = require_fixtures!();
    let b = dir.join("b.mov");
    assert_eq!(
        read_code(&frame_rgba(&b, 0, 640, 360), 640, 640 * 4),
        300_000
    );
}
