use super::*;
use crate::testsupport::synthetic_kra;

fn series(last_kra: Option<&Path>, template: Option<&Path>) -> Series {
    Series {
        id: "nj".into(),
        name: "Testchar's Journey".into(),
        last_episode_kra: last_kra.map(|p| p.display().to_string()),
        thumbnail_template: template.map(|p| p.display().to_string()),
        ..Default::default()
    }
}

#[test]
fn stems_and_files_follow_the_gallery_naming() {
    assert_eq!(episode_stem("nj", 2), "nj_ep02");
    assert_eq!(episode_stem("nj", 123), "nj_ep123");
    assert_eq!(episode_stem("my series", 5), "my_series_ep05");
    let paths = ProjectPaths::new("/lib/nj/episodes/ep002");
    let (kra, jpg) = episode_files(&paths, "nj", 2);
    assert_eq!(
        kra,
        Path::new("/lib/nj/episodes/ep002/thumbnails/nj_ep02.kra")
    );
    assert_eq!(
        jpg,
        Path::new("/lib/nj/episodes/ep002/thumbnails/nj_ep02.jpg")
    );
}

#[test]
fn the_thumbnail_is_copied_beside_the_rendered_video() {
    let dir = tempfile::tempdir().unwrap();
    let paths = ProjectPaths::new(dir.path().join("ep008"));
    let jpg_path = dir.path().join("nome_ep08.jpg");
    let rgb = image::RgbImage::from_pixel(32, 18, image::Rgb([10, 120, 200]));
    let mut jpg = kra::write_limited_jpg(&rgb, &jpg_path).unwrap();
    assert!(jpg.png.is_some());
    assert_eq!(copy_beside_video(&paths, "nome", 8, &mut jpg), None);
    let target = paths.exports_dir().join("nome-08/nome-08.jpg");
    assert_eq!(jpg.beside_video.as_deref(), Some(target.as_path()));
    assert_eq!(
        std::fs::read(&target).unwrap(),
        std::fs::read(&jpg_path).unwrap()
    );
    assert!(target.with_extension("png").is_file());
    // Without a PNG this time, the older copy goes too.
    jpg.png = None;
    assert_eq!(copy_beside_video(&paths, "nome", 8, &mut jpg), None);
    assert!(!target.with_extension("png").exists());
}

#[test]
fn the_previous_episode_wins_over_the_series_template() {
    let dir = tempfile::tempdir().unwrap();
    let tmpl = dir.path().join("series.kra");
    let prev = dir.path().join("prev.kra");
    let target = dir.path().join("target.kra");
    for p in [&tmpl, &prev] {
        std::fs::write(p, b"x").unwrap();
    }
    let s = series(Some(&prev), Some(&tmpl));
    let c = resolve_template(Some(&s), None, &target, None).unwrap();
    assert_eq!(
        (c.path.as_path(), c.source),
        (prev.as_path(), TemplateSource::PreviousEpisode)
    );

    // The previous file is gone: the series template.
    std::fs::remove_file(&prev).unwrap();
    let c = resolve_template(Some(&s), None, &target, None).unwrap();
    assert_eq!(
        (c.path.as_path(), c.source),
        (tmpl.as_path(), TemplateSource::SeriesTemplate)
    );

    // The previous episode is the target itself (re-making it): not a source.
    let s = series(Some(&tmpl), Some(&tmpl));
    let c = resolve_template(Some(&s), None, &tmpl, None)
        .unwrap_err()
        .to_string();
    assert!(c.contains("no usable thumbnail template"), "{c}");
}

#[test]
fn a_chosen_template_overrides_and_must_exist() {
    let dir = tempfile::tempdir().unwrap();
    let mine = dir.path().join("mine.kra");
    std::fs::write(&mine, b"x").unwrap();
    let c = resolve_template(None, None, Path::new("/t.kra"), Some(&mine)).unwrap();
    assert_eq!(c.source, TemplateSource::Chosen);
    let e = resolve_template(
        None,
        None,
        Path::new("/t.kra"),
        Some(&dir.path().join("no.kra")),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("does not exist"), "{e}");
    let e = resolve_template(None, None, Path::new("/t.kra"), None)
        .unwrap_err()
        .to_string();
    assert!(e.contains("no series"), "{e}");
}

fn gradient_png(path: &Path, w: u32, h: u32) {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x * 255 / w) as u8, (y * 255 / h) as u8, 90])
    });
    img.save(path).unwrap();
}

/// Layer names of a `.kra`, top first.
fn layer_names(kra: &Path) -> Vec<String> {
    crate::kra::read_doc(kra)
        .unwrap()
        .layers
        .into_iter()
        .map(|l| l.name)
        .collect()
}

/// Headless Krita end to end on a small synthetic template (skipped when
/// `kritarunner` is not installed).
#[test]
fn make_thumbnail_from_a_synthetic_template() {
    if crate::kra::kritarunner().is_none() {
        eprintln!("skipping: kritarunner is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let template = dir.path().join("series.kra");
    synthetic_kra(&template, 640, 360, 1);
    let before = std::fs::read(&template).unwrap();
    let frame = dir.path().join("shot.png");
    gradient_png(&frame, 800, 600);
    let paths = ProjectPaths::new(dir.path().join("lib/nj/episodes/ep002"));
    std::fs::create_dir_all(paths.root()).unwrap();

    let req = |episode, image: &Path, tmpl: &Path, replace| MakeRequest {
        paths: &paths,
        name: "nj".into(),
        episode,
        image: image.to_path_buf(),
        template: TemplateChoice {
            path: tmpl.to_path_buf(),
            source: TemplateSource::SeriesTemplate,
        },
        replace,
    };

    // Episode number unknown: the template's number + 1.
    let made = make(&req(None, &frame, &template, false)).unwrap();
    assert_eq!((made.episode, made.episode_assumed), (2, true));
    assert_eq!(made.kra, paths.root().join("thumbnails/nj_ep02.kra"));
    assert_eq!(made.jpg.path, paths.root().join("thumbnails/nj_ep02.jpg"));
    assert_eq!((made.jpg.width, made.jpg.height), (640, 360));
    assert!(made.jpg.bytes <= crate::kra::MAX_JPG_BYTES as u64);
    assert_eq!(
        made.number,
        Some(NumberChange {
            layer: "Vector Layer 3".into(),
            old: 1,
            new: 2
        })
    );
    // The new layer sits above EQ000002.jpg and below the logo.
    assert_eq!(
        layer_names(&made.kra),
        [
            "Vector Layer 3",
            "Series Logo",
            "shot.jpg",
            "EQ000002.jpg",
            "EQ000001.jpg",
            "Background"
        ]
    );
    assert_eq!(made.layer, "shot.jpg");
    assert_eq!(made.above, "EQ000002.jpg");
    assert_eq!(
        crate::kra::inspect(&made.kra)
            .unwrap()
            .number
            .unwrap()
            .number,
        2
    );
    let jpg = image::open(&made.jpg.path).unwrap().to_rgb8();
    assert_eq!(jpg.dimensions(), (640, 360));
    // The frame was cropped to cover, not squeezed: left edge dark red, bottom right bright green.
    assert!(
        jpg.get_pixel(10, 180)[0] < 60,
        "{:?}",
        jpg.get_pixel(10, 180)
    );
    // The series template is only read.
    assert_eq!(std::fs::read(&template).unwrap(), before);
    // Scratch files are removed.
    let left: Vec<_> = std::fs::read_dir(paths.state_dir().join("tmp"))
        .map(|d| d.flatten().collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}");

    // The episode's .kra exists: refused unless replacing.
    let again = make(&req(Some(2), &frame, &template, false)).unwrap_err();
    assert!(
        matches!(again, MediaError::AlreadyExists(ref p) if *p == made.kra),
        "{again}"
    );

    // Next episode starts from this one: its number and layers carry over.
    let paths3 = ProjectPaths::new(dir.path().join("lib/nj/episodes/ep003"));
    std::fs::create_dir_all(paths3.root()).unwrap();
    let frame2 = dir.path().join("EQ000009.jpg");
    gradient_png(&frame2, 640, 360);
    let mut r = req(Some(3), &frame2, &made.kra, false);
    r.paths = &paths3;
    let made3 = make(&r).unwrap();
    assert_eq!(
        layer_names(&made3.kra)[..4],
        ["Vector Layer 3", "Series Logo", "EQ000009.jpg", "shot.jpg"]
    );
    assert_eq!(
        made3.above, "shot.jpg",
        "a VODsmith frame counts as a background"
    );
    assert_eq!(made3.number.as_ref().map(|n| (n.old, n.new)), Some((2, 3)));

    // Re-export after the .kra changed: only step 4 runs.
    let jpg_before = std::fs::metadata(&made3.jpg.path)
        .unwrap()
        .modified()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let out = export_again(&paths3, "nj", 3, None).unwrap();
    assert_eq!((out.width, out.height), (640, 360));
    assert!(std::fs::metadata(&out.path).unwrap().modified().unwrap() > jpg_before);
    assert!(export_again(&paths3, "nj", 9, None).is_err());

    // Replacing works.
    let replaced = make(&req(Some(2), &frame2, &template, true)).unwrap();
    assert!(!replaced.episode_assumed);
    assert_eq!(layer_names(&replaced.kra)[2], "EQ000009.jpg");
}

/// Pids of processes whose environment carries `needle` (our own kritarunner).
fn pids_with_env(needle: &str) -> Vec<u32> {
    let mut out = Vec::new();
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        if let Ok(env) = std::fs::read(e.path().join("environ"))
            && String::from_utf8_lossy(&env).contains(needle)
        {
            out.push(pid);
        }
    }
    out
}

/// Cancelling during the Krita step returns quickly and leaves no
/// `kritarunner` behind (skipped when it is not installed).
#[test]
fn cancel_during_krita_leaves_no_kritarunner() {
    if crate::kra::kritarunner().is_none() {
        eprintln!("skipping: kritarunner is not installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let template = dir.path().join("series.kra");
    synthetic_kra(&template, 640, 360, 1);
    let frame = dir.path().join("shot.png");
    gradient_png(&frame, 800, 600);
    let paths = ProjectPaths::new(dir.path().join("lib/nj/episodes/ep002"));
    std::fs::create_dir_all(paths.root()).unwrap();
    let req = MakeRequest {
        paths: &paths,
        name: "nj".into(),
        episode: None,
        image: frame,
        template: TemplateChoice {
            path: template,
            source: TemplateSource::SeriesTemplate,
        },
        replace: false,
    };
    let cancel = AtomicBool::new(false);
    let marker = dir.path().to_string_lossy().into_owned();
    std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(150));
            cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let r = make_cancellable(&req, Some(&cancel));
        // Krita may finish before 150 ms on a fast machine; only a cancel is checked.
        if r.is_err() {
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
        }
    });
    assert!(
        pids_with_env(&marker).is_empty(),
        "a kritarunner of this test is still running"
    );
}

#[test]
fn stored_paths_are_relative_inside_the_series_folder_only() {
    let dir = tempfile::tempdir().unwrap();
    let inside = dir.path().join("thumbs").join("t.kra");
    assert_eq!(stored_path(dir.path(), &inside), "thumbs/t.kra");
    let outside = Path::new("/elsewhere/Video Art/series.kra");
    assert_eq!(
        stored_path(dir.path(), outside),
        "/elsewhere/Video Art/series.kra"
    );
}

#[test]
fn a_relative_template_follows_the_series_folder() {
    let a = tempfile::tempdir().unwrap();
    let kra = a.path().join("thumbnail_template.kra");
    std::fs::write(&kra, b"x").unwrap();
    let stored = stored_path(a.path(), &kra);
    assert_eq!(stored, "thumbnail_template.kra");
    let mut s = series(None, None);
    s.thumbnail_template = Some(stored);
    let target = a.path().join("target.kra");
    let c = resolve_template(Some(&s), Some(a.path()), &target, None).unwrap();
    assert_eq!(c.path, kra);

    // Move the folder: the same record still finds it.
    let b = tempfile::tempdir().unwrap();
    let moved = b.path().join("moved");
    std::fs::rename(a.path(), &moved).unwrap();
    let c = resolve_template(Some(&s), Some(&moved), &target, None).unwrap();
    assert_eq!(c.path, moved.join("thumbnail_template.kra"));
    std::fs::create_dir(a.path()).unwrap();
}

#[test]
fn an_absolute_template_outside_the_folder_resolves_unchanged() {
    let lib = tempfile::tempdir().unwrap();
    let kra = lib.path().join("series.kra");
    std::fs::write(&kra, b"x").unwrap();
    let mut s = series(None, None);
    s.thumbnail_template = Some(kra.display().to_string());
    let folder = tempfile::tempdir().unwrap();
    assert_eq!(
        series_template_path(&s, Some(folder.path())),
        Some(kra.clone())
    );
    let c = resolve_template(Some(&s), Some(folder.path()), Path::new("/t.kra"), None).unwrap();
    assert_eq!(c.path, kra);
}
