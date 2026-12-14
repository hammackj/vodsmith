//! Builders shared by tests in this crate and (via the `testutil` feature) in
//! other crates. Everything is deterministic: ids are fixed, never random.
//!
//! Layout of [`project_with_assets`]: the default tracks from
//! `Project::new` ([`V1`], [`O1`], [`A1`], [`A2`]), two assets ([`GAME`] and
//! [`BROLL`]) and `next_id == 7`. The project runs at 30 fps, so whole
//! seconds and [`frames`] are always frame-aligned.

use crate::edit::{Applied, EditCommand, Executor};
use crate::model::{
    Asset, AssetId, AudioRole, AudioStreamInfo, Author, Clip, ClipId, Project, ProjectSettings,
    TrackId, VideoStreamInfo,
};
use crate::query::check_invariants;
use crate::time::{FrameRate, Ns};

pub const V1: TrackId = TrackId(1);
pub const O1: TrackId = TrackId(2);
pub const A1: TrackId = TrackId(3);
pub const A2: TrackId = TrackId(4);

/// 60 s of video plus two audio streams (0 = mic, 1 = game).
pub const GAME: AssetId = AssetId(5);
/// 30 s of video plus one audio stream.
pub const BROLL: AssetId = AssetId(6);

pub const FPS: FrameRate = FrameRate::new(30, 1);

pub fn settings() -> ProjectSettings {
    ProjectSettings::new(FPS, 1920, 1080)
}

/// `n` whole seconds.
pub fn secs(n: i64) -> Ns {
    Ns(n * 1_000_000_000)
}

/// `n` frames at [`FPS`].
pub fn frames(n: i64) -> Ns {
    FPS.frame_to_ns(n)
}

fn asset(id: AssetId, name: &str, seconds: i64, audio_streams: u32) -> Asset {
    Asset {
        id,
        path: format!("/media/{name}.mkv").into(),
        cache_key: format!("key-{name}"),
        duration: secs(seconds),
        video: Some(VideoStreamInfo {
            width: 1920,
            height: 1080,
            fps: FPS,
            codec: "h264".into(),
        }),
        audio: (0..audio_streams)
            .map(|index| AudioStreamInfo {
                index,
                title: None,
                channels: 2,
                sample_rate: 48_000,
                role: if index == 0 {
                    AudioRole::Mic
                } else {
                    AudioRole::Game
                },
            })
            .collect(),
        recorded_at: None,
        content_key: None,
        size: None,
        recorded_start: None,
    }
}

/// A project with the default tracks and the two assets, built directly
/// (not through commands) so tests start from a known state.
pub fn project_with_assets() -> Project {
    let mut p = Project::new(settings());
    p.assets.push(asset(GAME, "game", 60, 2));
    p.assets.push(asset(BROLL, "broll", 30, 1));
    p.next_id = 7;
    p
}

/// A clip of [`GAME`] on `track`, from source time 0, unlinked, unity gain.
/// Audio tracks get stream 0 on [`A1`] and stream 1 on [`A2`]. Use struct
/// update syntax for variations: `Clip { source_in: secs(5), ..clip(..) }`.
pub fn clip(id: u64, track: TrackId, start: Ns, dur: Ns) -> Clip {
    Clip {
        id: ClipId(id),
        track,
        asset: GAME,
        stream_index: match track {
            A1 => Some(0),
            A2 => Some(1),
            _ => None,
        },
        source_in: Ns::ZERO,
        duration: dur,
        timeline_start: start,
        gain: 1.0,
        fade_in: Ns::ZERO,
        fade_out: Ns::ZERO,
        link_group: None,
        label: None,
        content: crate::model::ClipContent::Media,
        speed: Default::default(),
        speed_audio: Default::default(),
        jl: Default::default(),
    }
}

/// Executes `cmd` as the user, panicking on error.
pub fn run(p: &mut Project, cmd: EditCommand) -> Applied {
    Executor::execute(p, cmd, Author::User).expect("command should succeed")
}

/// Inserts clips as the user, panicking on error.
pub fn insert(p: &mut Project, clips: Vec<Clip>) {
    run(p, EditCommand::InsertClips { clips });
}

/// Equality for round-trip tests: ignores `revision` (always bumped) and
/// `next_id` (a high-water mark that undo deliberately leaves alone).
pub fn same_content(a: &Project, b: &Project) -> bool {
    let norm = |p: &Project| Project {
        revision: 0,
        next_id: 0,
        ..p.clone()
    };
    norm(a) == norm(b)
}

/// Applies `cmd` then its inverse through the executor and asserts the project
/// is back to its original content and that invariants held at every step.
/// Returns the project as it was right after `cmd`.
pub fn assert_round_trip(p: &Project, cmd: EditCommand) -> Project {
    let mut work = p.clone();
    let applied = Executor::execute(&mut work, cmd, Author::User).expect("apply");
    check_invariants(&work).expect("invariants after apply");
    let after = work.clone();
    Executor::execute(&mut work, applied.inverse, Author::User).expect("undo");
    check_invariants(&work).expect("invariants after undo");
    assert!(same_content(&work, p), "undo did not restore the project");
    assert_eq!(work.revision, p.revision + 2);
    after
}
