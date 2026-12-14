use vodsmith_core::series::Series;
use vodsmith_core::thumblayout::{Anchor, Slot, SlotKind, ThumbLayout};

use super::*;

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

#[test]
fn export_writes_jpg_and_sidecar_and_moves_the_counter() {
    let t = tempfile::tempdir().unwrap();
    let mut list = SeriesList::load_from(&t.path().join("library")).unwrap();
    list.add(Series {
        id: "brightvale".into(),
        name: "Brightvale".into(),
        last_episode_kra: Some("/keep/me.kra".into()),
        thumbnail_layout: Some(frame_layout()),
        ..Default::default()
    })
    .unwrap();
    let paths = ProjectPaths::new(t.path().join("library/brightvale/episodes/ep03"));
    std::fs::create_dir_all(paths.root()).unwrap();
    let frame = t.path().join("frame.png");
    image::RgbaImage::from_pixel(64, 36, image::Rgba([200, 30, 30, 255]))
        .save(&frame)
        .unwrap();
    let placement = FramePlacement {
        zoom: 2.0,
        pan: (0.5, -0.25),
    };

    let done = export_episode(
        &mut list,
        &EpisodeThumb {
            paths: &paths,
            series_id: "brightvale",
            episode: 3,
            title: Some("Start"),
            title_override: Some("  Better  "),
            frame: &frame,
            placement,
        },
    )
    .unwrap();
    assert!(done.series_recorded);
    assert!(
        paths
            .root()
            .join("thumbnails/brightvale_ep03.jpg")
            .is_file()
    );
    let s = list.get("brightvale").unwrap();
    assert_eq!(s.last_episode, 3);
    // No .kra was made: the previous one stays the starting point.
    assert_eq!(s.last_episode_kra.as_deref(), Some("/keep/me.kra"));
    // The record is on disk.
    let again = SeriesList::load_from(&t.path().join("library")).unwrap();
    assert_eq!(again.get("brightvale").unwrap().last_episode, 3);

    let side = saved_choices(&paths, "brightvale", 3).unwrap();
    assert_eq!(side.frame, frame);
    assert_eq!(side.placement, placement);
    assert_eq!(side.title_override.as_deref(), Some("Better"));
    assert!(saved_choices(&paths, "brightvale", 4).is_none());

    // An older episode does not move the counter back.
    export_episode(
        &mut list,
        &EpisodeThumb {
            paths: &paths,
            series_id: "brightvale",
            episode: 2,
            title: None,
            title_override: None,
            frame: &frame,
            placement,
        },
    )
    .unwrap();
    assert_eq!(list.get("brightvale").unwrap().last_episode, 3);
}

#[test]
fn a_series_without_a_layout_is_an_error() {
    let t = tempfile::tempdir().unwrap();
    let mut list = SeriesList::load_from(&t.path().join("library")).unwrap();
    list.add(Series {
        id: "a".into(),
        name: "A".into(),
        ..Default::default()
    })
    .unwrap();
    let paths = ProjectPaths::new(t.path().join("p"));
    let err = export_episode(
        &mut list,
        &EpisodeThumb {
            paths: &paths,
            series_id: "a",
            episode: 1,
            title: None,
            title_override: None,
            frame: Path::new("/nope.png"),
            placement: FramePlacement::default(),
        },
    );
    assert!(err.is_err());
    assert_eq!(list.get("a").unwrap().last_episode, 0);
}
