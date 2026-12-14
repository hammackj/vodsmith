//! Series intro and outro: placed at the start and end of a new
//! episode in one undo step, footage added later lands between them and is
//! joined by the series transition, and they can be removed and replaced.

use std::path::Path;
use std::process::Command;

use vodsmith_core::model::{
    AudioRole, Author, BookendTransition, ProjectSettings, TrackKind, TransitionKind,
};
use vodsmith_core::series::Series;
use vodsmith_core::session::ProjectSession;
use vodsmith_core::time::{FrameRate, Ns};
use vodsmith_media::bookends::{self, Sides};
use vodsmith_media::ingest::{self, IngestOptions};
use vodsmith_media::roles::RoleDefaults;

fn make_video(path: &Path, secs: u32) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let ok = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc=size=640x360:rate=30:duration={secs}"))
        .args(["-f", "lavfi", "-i"])
        .arg(format!("sine=frequency=440:duration={secs}"))
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
        .arg(path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(ok, "ffmpeg could not make {}", path.display());
}

fn have_ffmpeg() -> bool {
    Command::new("ffmpeg")
        .arg("-version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn video_clips(s: &ProjectSession) -> Vec<(i64, i64)> {
    let p = s.project();
    let track = p
        .tracks
        .iter()
        .find(|t| t.kind == TrackKind::Video)
        .unwrap()
        .id;
    let mut v: Vec<(i64, i64)> = p
        .clips
        .iter()
        .filter(|c| c.track == track)
        .map(|c| (c.timeline_start.0 / 1_000_000, c.duration.0 / 1_000_000))
        .collect();
    v.sort();
    v
}

struct Fx {
    _dir: tempfile::TempDir,
    series_dir: std::path::PathBuf,
    series: Series,
    session: ProjectSession,
}

fn fx() -> Fx {
    let dir = tempfile::tempdir().unwrap();
    let series_dir = dir.path().join("series");
    make_video(&series_dir.join("assets/video/intro.mp4"), 1);
    make_video(&series_dir.join("assets/video/outro.mp4"), 2);
    let series = Series {
        id: "s".into(),
        name: "S".into(),
        intro: Some("intro.mp4".into()),
        outro: Some("outro.mp4".into()),
        intro_transition: Some(BookendTransition {
            kind: TransitionKind::DipToBlack,
            duration: FrameRate::new(30, 1).frame_to_ns(6),
        }),
        ..Series::default()
    };
    let session = ProjectSession::create(
        dir.path().join("ep"),
        ProjectSettings::new(FrameRate::new(30, 1), 640, 360).explicit(),
    )
    .unwrap();
    Fx {
        _dir: dir,
        series_dir,
        series,
        session,
    }
}

#[test]
fn new_episode_gets_intro_and_outro_in_one_undo_step() {
    if !have_ffmpeg() {
        eprintln!("skipping: no ffmpeg");
        return;
    }
    let mut f = fx();
    let defaults = RoleDefaults::in_memory();
    let placed = bookends::apply(
        &mut f.session,
        &f.series_dir,
        &f.series,
        None,
        Sides::BOTH,
        &defaults,
        Author::User,
    )
    .unwrap();
    assert_eq!(placed.ingested.len(), 2);
    assert_eq!(video_clips(&f.session), vec![(0, 1000), (1000, 2000)]);
    let (intro, outro) = bookends::current(f.session.project());
    assert!(!intro.is_empty() && !outro.is_empty());
    // Audio clips of both are recorded too.
    assert!(intro.len() >= 2);

    // One undo removes both and the record.
    f.session.undo().unwrap();
    assert!(f.session.project().clips.is_empty());
    assert!(f.session.project().bookends.intro.is_empty());
    f.session.redo().unwrap();
    assert_eq!(video_clips(&f.session).len(), 2);
}

#[test]
fn footage_added_later_goes_between_and_is_joined() {
    if !have_ffmpeg() {
        eprintln!("skipping: no ffmpeg");
        return;
    }
    let mut f = fx();
    let defaults = RoleDefaults::in_memory();
    bookends::apply(
        &mut f.session,
        &f.series_dir,
        &f.series,
        None,
        Sides::BOTH,
        &defaults,
        Author::User,
    )
    .unwrap();
    let game = f.series_dir.join("game.mp4");
    make_video(&game, 4);
    let prepared = ingest::prepare(&game).unwrap();
    let roles = vec![AudioRole::Game; prepared.probe.audio.len()];
    ingest::place(&mut f.session, &prepared, &roles, &IngestOptions::default()).unwrap();

    assert_eq!(
        video_clips(&f.session),
        vec![(0, 1000), (1000, 4000), (5000, 2000)]
    );
    // Both cuts have the series transition (dip to black needs no handles).
    let p = f.session.project();
    assert_eq!(p.transitions.len(), 2);
    assert!(
        p.transitions
            .iter()
            .all(|t| t.kind == TransitionKind::DipToBlack)
    );
    // The outro is still the outro: it starts at the end of the footage.
    let (_, outro) = bookends::current(p);
    assert!(
        outro
            .iter()
            .all(|id| p.clip(*id).unwrap().timeline_start == Ns(5_000_000_000))
    );
}

#[test]
fn remove_and_update_work_on_a_populated_episode() {
    if !have_ffmpeg() {
        eprintln!("skipping: no ffmpeg");
        return;
    }
    let mut f = fx();
    let defaults = RoleDefaults::in_memory();
    bookends::apply(
        &mut f.session,
        &f.series_dir,
        &f.series,
        None,
        Sides::BOTH,
        &defaults,
        Author::User,
    )
    .unwrap();
    let game = f.series_dir.join("game.mp4");
    make_video(&game, 4);
    let prepared = ingest::prepare(&game).unwrap();
    let roles = vec![AudioRole::Game; prepared.probe.audio.len()];
    ingest::place(&mut f.session, &prepared, &roles, &IngestOptions::default()).unwrap();

    // Toggle the intro off: footage ripples to the start, one undo step.
    bookends::remove(&mut f.session, Sides::INTRO, Author::User).unwrap();
    assert_eq!(video_clips(&f.session), vec![(0, 4000), (4000, 2000)]);
    assert!(bookends::current(f.session.project()).0.is_empty());
    assert_eq!(f.session.project().transitions.len(), 1);
    f.session.undo().unwrap();
    assert_eq!(
        video_clips(&f.session),
        vec![(0, 1000), (1000, 4000), (5000, 2000)]
    );
    assert_eq!(f.session.project().transitions.len(), 2);

    // The series asset changes (a longer intro): update replaces both.
    make_video(&f.series_dir.join("assets/video/intro.mp4"), 3);
    bookends::apply(
        &mut f.session,
        &f.series_dir,
        &f.series,
        None,
        Sides::BOTH,
        &defaults,
        Author::User,
    )
    .unwrap();
    assert_eq!(
        video_clips(&f.session),
        vec![(0, 3000), (3000, 4000), (7000, 2000)]
    );
    assert_eq!(f.session.project().transitions.len(), 2);
    // Nothing of the old intro is left.
    let p = f.session.project();
    let (intro, outro) = bookends::current(p);
    assert_eq!(p.clips.len(), intro.len() + outro.len() + 2);
    f.session.undo().unwrap();
    assert_eq!(
        video_clips(&f.session),
        vec![(0, 1000), (1000, 4000), (5000, 2000)]
    );
}

#[test]
fn a_missing_asset_changes_nothing() {
    if !have_ffmpeg() {
        eprintln!("skipping: no ffmpeg");
        return;
    }
    let mut f = fx();
    f.series.intro = Some("nope.mp4".into());
    let before = f.session.revision();
    let err = bookends::apply(
        &mut f.session,
        &f.series_dir,
        &f.series,
        None,
        Sides::BOTH,
        &RoleDefaults::in_memory(),
        Author::User,
    )
    .unwrap_err();
    assert!(err.to_string().contains("nope.mp4"), "{err}");
    assert_eq!(f.session.revision(), before);
}

/// An outro resolved from a link is placed; without one the
/// series' own outro file is.
#[test]
fn a_linked_outro_is_placed_and_else_the_series_file() {
    if !have_ffmpeg() {
        eprintln!("skipping: no ffmpeg");
        return;
    }
    let mut f = fx();
    let linked = f.series_dir.parent().unwrap().join("outro/outro.mp4");
    make_video(&linked, 3);
    let defaults = RoleDefaults::in_memory();
    let mut series = f.series.clone();
    series.outro = None;
    bookends::apply(
        &mut f.session,
        &f.series_dir,
        &series,
        Some(&linked),
        Sides::OUTRO,
        &defaults,
        Author::User,
    )
    .unwrap();
    let (_, outro) = bookends::current(f.session.project());
    assert!(!outro.is_empty(), "the linked outro is placed");
    assert_eq!(
        video_clips(&f.session),
        vec![(0, 3000)],
        "the 3 s linked file"
    );
    // No link: the series' own outro.
    bookends::apply(
        &mut f.session,
        &f.series_dir,
        &f.series,
        None,
        Sides::OUTRO,
        &defaults,
        Author::User,
    )
    .unwrap();
    assert_eq!(
        video_clips(&f.session),
        vec![(0, 2000)],
        "the series' 2 s outro"
    );
}

/// The role of the track the outro's audio is on.
fn outro_audio_roles(s: &ProjectSession) -> Vec<Option<AudioRole>> {
    let p = s.project();
    let (_, outro) = bookends::current(p);
    outro
        .iter()
        .filter_map(|id| p.clip(*id))
        .filter_map(|c| p.track(c.track))
        .filter(|t| t.kind == TrackKind::Audio)
        .map(|t| t.role)
        .collect()
}

/// The outro's one audio stream is its music: it goes on the Music track
/// (not Mix, which episodes often keep muted), also when the file was
/// appended before as Mix.
#[test]
fn the_outro_audio_goes_on_the_music_track() {
    if !have_ffmpeg() {
        eprintln!("skipping: no ffmpeg");
        return;
    }
    let mut f = fx();
    let linked = f.series_dir.parent().unwrap().join("outro/outro.mp4");
    make_video(&linked, 3);
    let defaults = RoleDefaults::in_memory();
    let apply = |f: &mut Fx| {
        bookends::apply(
            &mut f.session,
            &f.series_dir,
            &f.series,
            Some(&linked),
            Sides::OUTRO,
            &defaults,
            Author::User,
        )
        .unwrap();
    };
    apply(&mut f);
    assert_eq!(outro_audio_roles(&f.session), vec![Some(AudioRole::Music)]);

    // As an earlier build left it: the outro's file in the project as Mix.
    let asset = f
        .session
        .project()
        .assets
        .iter()
        .find(|a| a.path == linked)
        .unwrap()
        .id;
    f.session
        .execute(
            vodsmith_core::edit::EditCommand::SetAssetRoles {
                asset,
                roles: vec![(0, AudioRole::Mix)],
            },
            Author::User,
            None,
            None,
        )
        .unwrap();
    apply(&mut f);
    assert_eq!(
        outro_audio_roles(&f.session),
        vec![Some(AudioRole::Music)],
        "appended again, it moves to Music"
    );
}
