use super::*;
use crate::testsupport::synthetic_kra;

/// `maindoc.xml` of a real thumbnail template, shortened (names and order as in
/// `testchars_journey.kra`).
const MAINDOC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE DOC PUBLIC '-//KDE//DTD krita 2.0//EN' 'http://www.calligra.org/DTD/krita-2.0.dtd'>
<DOC xmlns="http://www.calligra.org/DTD/krita" kritaVersion="5.3.4.1" editor="Krita" syntaxVersion="2.0">
 <IMAGE width="1920" name="trials_of_testchar_ep00" colorspacename="RGBA" height="1080" mime="application/x-kra" description="a &amp; b">
  <layers>
   <layer opacity="255" visible="1" nodetype="shapelayer" name="Vector Layer 3" filename="layer2" x="0"/>
   <layer visible="0" nodetype="paintlayer" name="ChatGPT Image Jul 27, 2026, 09_46_32 AM.png" filename="layer3"/>
   <layer visible="1" nodetype="paintlayer" name="EverQuest Logo" filename="layer4"/>
   <layer name="Spirit of Brightvale_ Stone Wolf Emblem.png" nodetype="paintlayer" filename="layer6" visible="1"/>
   <layer visible="1" nodetype="paintlayer" name="EQ000052.jpg" filename="layer7"/>
   <layer visible="1" nodetype="paintlayer" name="EQ000051.jpg" filename="layer8"/>
   <layer visible="1" nodetype="paintlayer" name="Base" filename="layer13"/>
   <layer visible="1" nodetype="paintlayer" name="Background" filename="layer14"/>
  </layers>
  <animation><framerate value="24" type="value"/></animation>
 </IMAGE>
</DOC>"#;

const SVG: &str = r##"<?xml version="1.0" standalone="no"?>
<svg xmlns="http://www.w3.org/2000/svg" width="1920pt" height="1080pt" viewBox="0 0 1920 1080">
<defs/>
<text id="shape0" krita:textVersion="3" transform="translate(1868, 182)" fill="#ffffff" text-anchor="end" style="font-family: TikTok Sans;font-size: 200;white-space: pre-wrap;">1</text>
</svg>"##;

#[test]
fn maindoc_gives_size_and_the_layer_stack_top_first() {
    let d = parse_maindoc(MAINDOC).unwrap();
    assert_eq!(d.image, "trials_of_testchar_ep00");
    assert_eq!((d.width, d.height), (1920, 1080));
    assert_eq!(d.colorspace, "RGBA");
    let names: Vec<&str> = d.layers.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names[0], "Vector Layer 3");
    assert_eq!(names[4], "EQ000052.jpg");
    assert_eq!(names.len(), 8);
    assert_eq!(d.layers[0].nodetype, "shapelayer");
    assert_eq!(d.layers[0].filename.as_deref(), Some("layer2"));
    assert!(!d.layers[1].visible);
}

#[test]
fn nested_group_layers_are_not_top_level() {
    let xml = r#"<DOC><IMAGE width="10" height="10" name="x"><layers>
        <layer name="Group" nodetype="grouplayer" filename="layer2"><layers>
          <layer name="Inner.jpg" nodetype="paintlayer" filename="layer3"/>
        </layers></layer>
        <layer name="Top" nodetype="paintlayer" filename="layer4"/>
      </layers></IMAGE></DOC>"#;
    let d = parse_maindoc(xml).unwrap();
    let names: Vec<&str> = d.layers.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Group", "Top"]);
}

#[test]
fn entities_in_layer_names_are_decoded() {
    let xml = r#"<DOC><IMAGE width="10" height="10" name="a&amp;b"><layers>
        <layer name="Tom &amp; &quot;Jerry&quot; &#65;" nodetype="paintlayer" filename="l"/>
      </layers></IMAGE></DOC>"#;
    let d = parse_maindoc(xml).unwrap();
    assert_eq!(d.image, "a&b");
    assert_eq!(d.layers[0].name, "Tom & \"Jerry\" A");
}

#[test]
fn a_document_without_image_is_refused() {
    assert!(parse_maindoc("<DOC/>").is_err());
}

#[test]
fn the_new_layer_goes_above_the_top_background() {
    let d = parse_maindoc(MAINDOC).unwrap();
    // Above EQ000052.jpg (index 4), under the logos.
    assert_eq!(insertion_point(&d), Some(4));
}

#[test]
fn insertion_falls_back_to_base_then_the_bottom() {
    let mut d = parse_maindoc(MAINDOC).unwrap();
    d.layers.retain(|l| !is_background_name(&l.name));
    assert_eq!(d.layers[insertion_point(&d).unwrap()].name, "Base");
    d.layers.retain(|l| l.name != "Base");
    assert_eq!(d.layers[insertion_point(&d).unwrap()].name, "Background");
    d.layers.clear();
    assert_eq!(insertion_point(&d), None);
}

#[test]
fn a_previous_vodsmith_frame_counts_as_a_background() {
    let mut d = parse_maindoc(MAINDOC).unwrap();
    d.layers.insert(
        4,
        KraLayer {
            name: "ep035_00-12-05-30.jpg".into(),
            nodetype: "paintlayer".into(),
            filename: Some("layer99".into()),
            visible: true,
        },
    );
    assert_eq!(insertion_point(&d), Some(4));
    assert!(is_background_name("EQ000052.jpg"));
    assert!(is_background_name("shot.JPEG"));
    assert!(!is_background_name("EverQuest Logo"));
    assert!(!is_background_name("Spirit of Brightvale Stone Logo.png"));
}

#[test]
fn layer_names_keep_jpg_names_and_get_a_jpg_suffix_otherwise() {
    assert_eq!(layer_name_for(Path::new("/x/EQ000053.jpg")), "EQ000053.jpg");
    assert_eq!(
        layer_name_for(Path::new("/x/boss kill.png")),
        "boss kill.jpg"
    );
    assert_eq!(
        layer_name_for(Path::new("/x/a_00-00-01-00.jpg")),
        "a_00-00-01-00.jpg"
    );
}

#[test]
fn the_number_is_the_only_text() {
    assert_eq!(svg_number(SVG), Some(1));
    assert_eq!(
        svg_number(&SVG.replace(">1</text>", ">12</text>")),
        Some(12)
    );
    assert_eq!(
        svg_number(&SVG.replace(">1</text>", ">Episode 1</text>")),
        None
    );
    assert_eq!(svg_number(&SVG.replace(">1</text>", "></text>")), None);
    // Two text elements: not "the" number.
    let two = SVG.replace("</svg>", "<text>2</text></svg>");
    assert_eq!(svg_number(&two), None);
    assert_eq!(svg_number("<svg><textPath>1</textPath></svg>"), None);
    assert_eq!(svg_number("<svg/>"), None);
}

#[test]
fn the_number_is_replaced_in_place() {
    let (svg, old) = set_svg_number(SVG, 2).unwrap();
    assert_eq!(old, 1);
    assert_eq!(svg_number(&svg), Some(2));
    assert!(svg.contains("translate(1868, 182)"));
    assert!(
        svg.contains("font-size: 200"),
        "digits in attributes are untouched"
    );
    assert_eq!(svg.len(), SVG.len());
    let (svg, _) = set_svg_number(&svg, 10).unwrap();
    assert!(svg.contains(">10</text>"));
    // Inside a tspan.
    let ts = SVG.replace(">1</text>", "><tspan x=\"1\" y=\"2\">7</tspan></text>");
    let (out, old) = set_svg_number(&ts, 8).unwrap();
    assert_eq!(old, 7);
    assert!(out.contains("<tspan x=\"1\" y=\"2\">8</tspan>"));
    assert!(set_svg_number("<svg/>", 3).is_none());
}

#[test]
fn quality_goes_down_until_the_file_fits() {
    let mut tried = Vec::new();
    let (jpg, q) = search_quality(92, 1000, |q| {
        tried.push(q);
        Ok(vec![0; usize::from(q) * 20])
    })
    .unwrap();
    // 92*20 = 1840, 88*20 = 1760 ... first <= 1000 is q = 48 (960).
    assert_eq!(q, 48);
    assert_eq!(jpg.len(), 960);
    assert_eq!(tried.first(), Some(&92));
    assert!(tried.windows(2).all(|w| w[0] > w[1]));
    // Fits at once.
    let (_, q) = search_quality(92, 10_000, |_| Ok(vec![0; 5])).unwrap();
    assert_eq!(q, 92);
    // Never fits.
    assert!(search_quality(92, 10, |_| Ok(vec![0; 100])).is_err());
}

#[test]
fn bgra_covers_and_swaps_channels() {
    // A 4x2 image, red on the left half and blue on the right, to 2x2.
    let mut img = image::RgbaImage::new(4, 2);
    for (x, _, p) in img.enumerate_pixels_mut() {
        *p = if x < 2 {
            image::Rgba([255, 0, 0, 255])
        } else {
            image::Rgba([0, 0, 255, 255])
        };
    }
    let out = cover_bgra(&image::DynamicImage::ImageRgba8(img), 4, 2);
    assert_eq!(out.len(), 4 * 2 * 4);
    assert_eq!(&out[0..4], &[0, 0, 255, 255], "red is B=0 G=0 R=255");
    assert_eq!(&out[12..16], &[255, 0, 0, 255], "blue is B=255");
    // Wider target: the image is cropped, not squeezed.
    let tall = image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        10,
        20,
        image::Rgba([1, 2, 3, 255]),
    ));
    assert_eq!(cover_bgra(&tall, 16, 9).len(), 16 * 9 * 4);
}

#[test]
fn a_kra_zip_is_read_and_its_number_edited_without_touching_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("t.kra");
    synthetic_kra(&src, 640, 360, 1);
    let info = inspect(&src).unwrap();
    assert_eq!((info.doc.width, info.doc.height), (640, 360));
    let n = info.number.clone().unwrap();
    assert_eq!((n.layer_name.as_str(), n.number), ("Vector Layer 3", 1));
    assert_eq!(insertion_point(&info.doc), Some(2));

    let dst = dir.path().join("o.kra");
    copy_with_number(&src, &dst, Some((&n, 12))).unwrap();
    let out = inspect(&dst).unwrap();
    assert_eq!(out.number.unwrap().number, 12);
    assert_eq!(out.doc, info.doc);
    // The source is untouched and `mimetype` is still the first, stored entry.
    assert_eq!(inspect(&src).unwrap().number.unwrap().number, 1);
    let mut z = open_zip(&dst).unwrap();
    let first = z.by_index(0).unwrap();
    assert_eq!(first.name().unwrap(), "mimetype");
    assert_eq!(first.compression(), CompressionMethod::Stored);
    drop(first);
    assert_eq!(z.len(), open_zip(&src).unwrap().len());

    // Without a number change the copy is the same document.
    let same = dir.path().join("same.kra");
    copy_with_number(&src, &same, None).unwrap();
    assert_eq!(inspect(&same).unwrap().number.unwrap().number, 1);
}

#[test]
fn not_a_kra_is_a_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("x.kra");
    std::fs::write(&p, b"not a zip").unwrap();
    let e = inspect(&p).unwrap_err().to_string();
    assert!(e.contains("not a .kra"), "{e}");
    assert!(inspect(&dir.path().join("missing.kra")).is_err());
}

// ------------------------------------------------------- the Krita child

fn pid_alive(pid: u32) -> bool {
    // A zombie (not yet reaped) still has a /proc entry; a reaped one does not.
    Path::new(&format!("/proc/{pid}")).exists()
}

fn sleeper() -> Command {
    let mut c = Command::new("sleep");
    c.arg("60").stdin(Stdio::null());
    c
}

#[test]
fn the_guard_kills_and_reaps_the_child_on_drop() {
    let child = sleeper().spawn().unwrap();
    let pid = child.id();
    let guard = ChildGuard(Some(child));
    assert!(pid_alive(pid));
    drop(guard);
    assert!(!pid_alive(pid), "child {pid} survived the guard");
}

#[test]
fn the_guard_kills_the_child_when_the_caller_panics() {
    let child = sleeper().spawn().unwrap();
    let pid = child.id();
    let r = std::panic::catch_unwind(move || {
        let _guard = ChildGuard(Some(child));
        panic!("boom");
    });
    assert!(r.is_err());
    assert!(!pid_alive(pid), "child {pid} survived a panic");
}

#[test]
fn cancel_stops_the_child_within_a_second() {
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    let setter = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        c2.store(true, Ordering::Relaxed);
    });
    let started = Instant::now();
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "echo $$ > \"$0\"; exec sleep 60"]);
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("pid");
    cmd.arg(&pidfile).stdin(Stdio::null());
    let exit = run_child(cmd, Path::new("sh"), Some(&cancel), Duration::from_secs(30)).unwrap();
    setter.join().unwrap();
    assert_eq!(exit, Exit::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(1));
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!pid_alive(pid), "child {pid} survived the cancel");
}

#[test]
fn a_timeout_kills_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("pid");
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "echo $$ > \"$0\"; exec sleep 60"])
        .arg(&pidfile)
        .stdin(Stdio::null());
    let exit = run_child(cmd, Path::new("sh"), None, Duration::from_millis(300)).unwrap();
    assert_eq!(exit, Exit::TimedOut);
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!pid_alive(pid));
}

#[test]
fn krita_gets_its_own_xdg_dirs_and_no_display() {
    let work = tempfile::tempdir().unwrap();
    let xdg = KritaDirs::create(work.path()).unwrap();
    for d in [&xdg.config, &xdg.data, &xdg.cache] {
        assert!(d.is_dir());
        assert!(d.starts_with(work.path()));
    }
    let cmd = krita_command(
        Path::new("kritarunner"),
        SCRIPT_MODULE,
        std::ffi::OsStr::new("/py"),
        Path::new("/job.json"),
        &xdg,
    );
    let envs: std::collections::HashMap<_, _> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_owned())))
        .collect();
    let get = |k: &str| envs.get(k).cloned().flatten();
    assert_eq!(
        get("XDG_CONFIG_HOME").as_deref(),
        Some(xdg.config.as_os_str())
    );
    assert_eq!(get("XDG_DATA_HOME").as_deref(), Some(xdg.data.as_os_str()));
    assert_eq!(
        get("XDG_CACHE_HOME").as_deref(),
        Some(xdg.cache.as_os_str())
    );
    assert_eq!(
        get("XDG_RUNTIME_DIR").as_deref(),
        Some(xdg.runtime.as_os_str())
    );
    assert!(
        envs.get("DBUS_SESSION_BUS_ADDRESS")
            .is_some_and(|v| v.is_none())
    );
    assert_eq!(
        get("QT_QPA_PLATFORM").as_deref(),
        Some("offscreen".as_ref())
    );
    // removed variables show up as None
    assert!(envs.get("DISPLAY").is_some_and(|v| v.is_none()));
    assert!(envs.get("WAYLAND_DISPLAY").is_some_and(|v| v.is_none()));
}

/// A PNG beside the thumbnail when it fits in 2 MB; a busy
/// picture whose PNG would not fit gets the JPG only, and an older PNG goes.
#[test]
fn a_png_is_kept_beside_the_jpg_only_when_it_fits() {
    let dir = tempfile::tempdir().unwrap();
    let jpg = dir.path().join("nome_ep08.jpg");
    let flat = image::RgbImage::from_pixel(1280, 720, image::Rgb([20, 90, 160]));
    let out = write_limited_jpg(&flat, &jpg).unwrap();
    assert_eq!(
        out.png.as_deref(),
        Some(dir.path().join("nome_ep08.png").as_path())
    );
    assert!(
        std::fs::metadata(dir.path().join("nome_ep08.png"))
            .unwrap()
            .len()
            <= MAX_JPG_BYTES as u64
    );

    // Noise does not compress: 1920x1080 RGB is about 6 MB as a PNG.
    let mut x: u32 = 1;
    let noisy = image::RgbImage::from_fn(1920, 1080, |_, _| {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        image::Rgb([x as u8, (x >> 8) as u8, (x >> 16) as u8])
    });
    let out = write_limited_jpg(&noisy, &jpg).unwrap();
    assert_eq!(out.png, None);
    assert!(
        !dir.path().join("nome_ep08.png").exists(),
        "the old PNG went"
    );
    assert!(out.bytes <= MAX_JPG_BYTES as u64);
}
