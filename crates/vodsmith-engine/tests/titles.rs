//! Titles: a `TitleClip` on the overlay layer renders in the final
//! file at the right frames, leaves the frame codes alone, and edits to it
//! sync into the built timeline without a rebuild.
//! Set `VODSMITH_SHOT_DIR` to keep a rendered frame as a PNG.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use ges::prelude::*;
use vodsmith_core::edit::{Edge, EditCommand, Executor};
use vodsmith_core::model::{Author, ClipId, Project, TitlePreset, TitleStyle};
use vodsmith_core::testutil::{O1, secs};
use vodsmith_core::time::Range;
use vodsmith_engine::{
    EncoderPolicy, MediaResolver, MediaStream, Mode, RenderSettings, SyncOutcome, build,
    proxy_resolver, render,
};
use vodsmith_media::require_fixtures;
use vodsmith_media::testsupport::read_code;

mod common;
use common::*;

const W: usize = 640;
const H: usize = 360;

fn render_resolver(fixtures: &Path) -> MediaResolver {
    let fixtures = fixtures.to_path_buf();
    let proxy_root = proxies(&fixtures);
    Arc::new(move |asset, stream| {
        let file = match stream {
            MediaStream::Video => fixtures.join(format!("{}.mov", asset.cache_key)),
            MediaStream::Audio(n) => proxy_root
                .join(&asset.cache_key)
                .join(format!("audio_{n}.wav")),
        };
        ges::glib::filename_to_uri(file, None)
            .ok()
            .map(|u| u.to_string())
    })
}

fn exec(p: &mut Project, cmd: EditCommand) {
    Executor::execute(p, cmd, Author::User).expect("command");
}

fn add_title(p: &mut Project, from: i64, to: i64, text: &str, preset: TitlePreset) {
    exec(
        p,
        EditCommand::AddTitle {
            track: O1,
            range: Range::new(secs(from), secs(to)),
            text: text.into(),
            style: TitleStyle {
                preset,
                size: 72,
                place: None,
            },
        },
    );
}

/// All frames of the file as RGBA.
fn frames(file: &Path) -> Vec<Vec<u8>> {
    let mut child = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(file)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough"])
        .args(["-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("ffmpeg");
    let mut out = child.stdout.take().unwrap();
    let mut all = Vec::new();
    let mut buf = vec![0u8; W * H * 4];
    while out.read_exact(&mut buf).is_ok() {
        all.push(buf.clone());
    }
    assert!(child.wait().unwrap().success());
    all
}

/// Mean absolute difference over the pixel rows `y0..y1`.
fn region_diff(a: &[u8], b: &[u8], y0: usize, y1: usize) -> f64 {
    let (s, e) = (y0 * W * 4, y1 * W * 4);
    let sum: u64 = a[s..e]
        .iter()
        .zip(&b[s..e])
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    sum as f64 / (e - s) as f64
}

fn render_to(fixtures: &Path, p: &Project, out: PathBuf) {
    let mut s = RenderSettings::h264(out, W as u32, H as u32, 8_000);
    s.encoder_policy = EncoderPolicy::SoftwareOnly;
    render(Arc::new(p.clone()), render_resolver(fixtures), s)
        .expect("start")
        .wait()
        .expect("render");
}

fn save_png(src: &Path, frame: usize, name: &str) {
    let Ok(dir) = std::env::var("VODSMITH_SHOT_DIR") else {
        return;
    };
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(src)
        .args(["-vf", &format!("select=eq(n\\,{frame})"), "-vframes", "1"])
        .arg(Path::new(&dir).join(name))
        .status()
        .expect("ffmpeg");
    assert!(status.success());
}

#[test]
fn title_renders_at_the_right_frames_and_codes_stay() {
    let fixtures = require_fixtures!();
    vodsmith_engine::init().unwrap();
    if Command::new("ffmpeg").arg("-version").output().is_err()
        || gst::ElementFactory::find("x264enc").is_none()
    {
        eprintln!("skipping: needs ffmpeg and x264enc");
        return;
    }
    let _g = serial();
    // The bundled Inter, as the app registers it.
    let inter = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../vodsmith-app/assets/fonts/Inter-SemiBold.ttf");
    assert!(vodsmith_engine::register_font_file(&inter));
    let dir = tempfile::tempdir().unwrap();
    let plain = project((0, 1), (0, 2), 3, 3);
    let mut titled = plain.clone();
    // Frames 60..120 at 60 fps.
    add_title(&mut titled, 1, 2, "BOSS FIGHT", TitlePreset::LowerThird);
    add_title(&mut titled, 4, 5, "Top text", TitlePreset::Top);

    let (a, b) = (dir.path().join("plain.mp4"), dir.path().join("titled.mp4"));
    render_to(&fixtures, &plain, a.clone());
    render_to(&fixtures, &titled, b.clone());
    let (fa, fb) = (frames(&a), frames(&b));
    assert_eq!((fa.len(), fb.len()), (360, 360));

    save_png(&b, 90, "title-lower-third.png");
    save_png(&b, 270, "title-top.png");
    // Frame codes (top-left strip) are intact everywhere.
    // (The top title is drawn over the strip on purpose: skip its frames.)
    for (n, (x, y)) in fa.iter().zip(&fb).enumerate() {
        if (240..300).contains(&n) {
            continue;
        }
        assert_eq!(read_code(x, W, W * 4), read_code(y, W, W * 4), "frame {n}");
    }
    // Lower third: the title changes the bottom rows only while it is shown.
    let low = (H * 3 / 4, H);
    for n in [65, 90, 115] {
        let d = region_diff(&fa[n], &fb[n], low.0, low.1);
        assert!(d > 2.0, "frame {n}: no title in the lower third (diff {d})");
        let top = region_diff(&fa[n], &fb[n], 0, H / 2);
        assert!(top < 1.5, "frame {n}: top half changed by {top}");
    }
    for n in [10, 50, 125, 200, 300] {
        let d = region_diff(&fa[n], &fb[n], low.0, low.1);
        assert!(d < 1.0, "frame {n}: unexpected change {d}");
    }
    // The top preset draws in the upper rows.
    let d = region_diff(&fa[270], &fb[270], 0, H / 4);
    assert!(d > 2.0, "frame 270: no top title (diff {d})");
}

#[test]
fn title_edits_sync_without_a_rebuild() {
    let fixtures = require_fixtures!();
    let _g = serial();
    let mut p = project((0, 1), (0, 2), 3, 3);
    let mut gt = build(&p, proxy_resolver(proxies(&fixtures)), Mode::Preview).expect("build");
    let before = p.clone();
    add_title(&mut p, 1, 2, "One", TitlePreset::Center);
    let id = p.clips.iter().find(|c| c.is_title()).unwrap().id;
    let SyncOutcome::Applied(s) = gt.sync(&before, &p).expect("sync add") else {
        panic!("add should apply");
    };
    assert_eq!((s.added, s.readded), (1, 0));
    let text = |gt: &vodsmith_engine::GesTimeline, id: ClipId| {
        gt.clips[&id]
            .child_property("text")
            .and_then(|v| v.get::<String>().ok())
    };
    assert_eq!(text(&gt, id).as_deref(), Some("One"));

    // Text and style edit in place.
    let before = p.clone();
    exec(
        &mut p,
        EditCommand::EditTitle {
            clip: id,
            text: Some("Two".into()),
            style: Some(TitleStyle {
                preset: TitlePreset::Top,
                size: 40,
                place: None,
            }),
        },
    );
    let SyncOutcome::Applied(s) = gt.sync(&before, &p).expect("sync edit") else {
        panic!("edit should apply");
    };
    assert_eq!((s.added, s.removed, s.readded, s.updated), (0, 0, 0, 1));
    assert_eq!(text(&gt, id).as_deref(), Some("Two"));

    // Move and trim keep the GES clip and follow the project.
    let before = p.clone();
    exec(
        &mut p,
        EditCommand::MoveClips {
            ids: vec![id],
            delta: secs(1),
            to_track: None,
        },
    );
    exec(
        &mut p,
        EditCommand::Trim {
            clip: id,
            edge: Edge::Out,
            to: secs(4),
            ripple: false,
        },
    );
    let SyncOutcome::Applied(s) = gt.sync(&before, &p).expect("sync move") else {
        panic!("move should apply");
    };
    assert_eq!((s.readded, s.updated), (0, 1));
    let c = p.clip(id).unwrap();
    assert_eq!(gt.clips[&id].start().nseconds() as i64, c.timeline_start.0);
    assert_eq!(gt.clips[&id].duration().nseconds() as i64, c.duration.0);

    // Removing it.
    let before = p.clone();
    exec(&mut p, EditCommand::RemoveClips { ids: vec![id] });
    let SyncOutcome::Applied(s) = gt.sync(&before, &p).expect("sync remove") else {
        panic!("remove should apply");
    };
    assert_eq!(s.removed, 1);
    assert!(!gt.clips.contains_key(&id));
}
