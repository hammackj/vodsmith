//! A failed multi-file add leaves no trace (R02), and duplicate Mic/Game
//! roles are rejected (R03).

use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{AudioRole, Author, ProjectSettings};
use vodsmith_core::session::ProjectSession;
use vodsmith_core::time::{FrameRate, Ns};
use vodsmith_media::ingest::{self, IngestError, IngestOptions};
use vodsmith_media::require_fixtures;

#[test]
fn failed_batch_leaves_no_trace() {
    let fx = require_fixtures!();
    let dir = tempfile::tempdir().unwrap();
    let mut s = ProjectSession::create(
        dir.path().join("p"),
        ProjectSettings::new(FrameRate::new(60, 1), 2560, 1440),
    )
    .unwrap();
    let opts = IngestOptions::default();

    // History: one edit, undone, so there is a redo step to protect.
    s.execute(
        EditCommand::AddMarker {
            at: Ns::ZERO,
            name: "m".into(),
            kind: vodsmith_core::model::MarkerKind::Note,
        },
        Author::User,
        None,
        None,
    )
    .unwrap();
    s.undo().unwrap();
    let (revision, redo) = (s.revision(), s.stack().redo_steps());
    assert_eq!(redo, 1);
    let journal = std::fs::read(s.paths().journal_file()).unwrap();

    // The same file twice, the second claiming to be longer than the asset:
    // fails only when its clips are placed.
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    // One role per audio stream: first Game, the rest Unused.
    let mut roles = vec![AudioRole::Unused; a.probe.audio.len()];
    roles[0] = AudioRole::Game;
    let mut longer = a.clone();
    longer.probe.duration = Ns(a.probe.duration.0 + 10_000_000_000);
    let files = vec![(a, roles.clone()), (longer, roles)];
    let err = ingest::place_all(&mut s, &files, &opts).unwrap_err();
    assert!(matches!(err, IngestError::Session(_)), "{err}");

    assert_eq!(s.revision(), revision);
    assert_eq!(s.stack().redo_steps(), redo, "redo history survives");
    assert!(s.project().clips.is_empty());
    assert_eq!(std::fs::read(s.paths().journal_file()).unwrap(), journal);
}

#[test]
fn duplicate_roles_each_get_their_own_track() {
    let fx = require_fixtures!();
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    let n = a.probe.audio.len();
    if n < 2 {
        eprintln!("skipping: a.mov has fewer than two audio streams");
        return;
    }
    // Any role may repeat: the roles check passes.
    for role in [AudioRole::Mic, AudioRole::Game, AudioRole::Mix] {
        let mut roles = vec![AudioRole::Unused; n];
        roles[0] = role;
        roles[1] = role;
        assert!(ingest::check_roles(&a, &roles).is_ok());
    }
    // Two Game streams: the second goes on a new "Game 2" track right below
    // "Game", and the clips are linked with the video.
    let dir = tempfile::tempdir().unwrap();
    let mut s = ProjectSession::create(
        dir.path().join("p"),
        ProjectSettings::new(FrameRate::new(60, 1), 2560, 1440),
    )
    .unwrap();
    let mut roles = vec![AudioRole::Unused; n];
    roles[0] = AudioRole::Game;
    roles[1] = AudioRole::Game;
    let it = ingest::place(&mut s, &a, &roles, &IngestOptions::default()).unwrap();
    assert_eq!(it.clips.len(), 3);
    let names: Vec<_> = s.project().tracks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["V1 Gameplay", "O1 Overlay", "A1 Mic", "A2 Game", "Game 2"]
    );
}

#[test]
fn every_role_is_placed_in_order_with_mix_muted_and_old_projects_can_catch_up() {
    let fx = require_fixtures!();
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    let n = a.probe.audio.len();
    if n < 3 {
        eprintln!("skipping: a.mov has fewer than three audio streams");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut s = ProjectSession::create(
        dir.path().join("p"),
        ProjectSettings::new(FrameRate::new(60, 1), 2560, 1440),
    )
    .unwrap();
    let mut roles = vec![AudioRole::Unused; n];
    roles[0] = AudioRole::Mix;
    roles[1] = AudioRole::Mic;
    roles[2] = AudioRole::Music;

    // Old behaviour: only the Mic stream.
    let only = IngestOptions {
        only_roles: Some(vec![AudioRole::Mic, AudioRole::Game]),
        ..IngestOptions::default()
    };
    let it = ingest::place(&mut s, &a, &roles, &only).unwrap();
    assert_eq!(it.clips.len(), 2, "video + mic");
    assert_eq!(s.project().tracks.len(), 4);

    // Catch up: Music and Mix appear (Mix last, muted), linked to the video.
    let added = ingest::add_missing_streams(&mut s, it.asset, Author::User).unwrap();
    assert_eq!(added.clips.len(), 2);
    assert_eq!(
        added.new_tracks,
        ["Mix", "Music"],
        "created in stream order, placed in role order"
    );
    let names: Vec<_> = s.project().tracks.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "V1 Gameplay",
            "O1 Overlay",
            "A1 Mic",
            "A2 Game",
            "Music",
            "Mix"
        ]
    );
    let mix = s.project().tracks.last().unwrap();
    assert!(mix.muted);
    assert!(!s.project().tracks[4].muted);
    let video = s
        .project()
        .clips
        .iter()
        .find(|c| c.stream_index.is_none())
        .unwrap();
    assert_eq!(s.project().linked(video.id).len(), 4);
    for c in &s.project().clips {
        assert_eq!(
            (c.timeline_start, c.source_in, c.duration),
            (video.timeline_start, video.source_in, video.duration)
        );
    }

    // One undo step takes all of it back; doing it twice finds nothing.
    s.undo().unwrap();
    assert_eq!(s.project().clips.len(), 2);
    assert_eq!(s.project().tracks.len(), 4);
    s.redo().unwrap();
    assert!(matches!(
        ingest::add_missing_streams(&mut s, it.asset, Author::User),
        Err(IngestError::NothingMissing(_))
    ));
}

#[test]
fn default_places_everything() {
    let fx = require_fixtures!();
    let a = ingest::prepare(&fx.join("a.mov")).unwrap();
    let n = a.probe.audio.len();
    let dir = tempfile::tempdir().unwrap();
    let mut s = ProjectSession::create(
        dir.path().join("p"),
        ProjectSettings::new(FrameRate::new(60, 1), 640, 360),
    )
    .unwrap();
    let roles = vec![AudioRole::Music; n];
    let it = ingest::place(&mut s, &a, &roles, &IngestOptions::default()).unwrap();
    assert_eq!(it.clips.len(), 1 + n);
    assert!(it.skipped.is_empty());
}
