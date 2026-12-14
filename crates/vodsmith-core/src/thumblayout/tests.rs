use proptest::prelude::*;

use super::*;

fn img_slot(anchor: Anchor, offset: (f64, f64), width: f64) -> Slot {
    slot(
        "x",
        SlotKind::Image(AssetRef::SeriesLogo),
        anchor,
        offset,
        width,
        0,
    )
}

#[test]
fn bottom_right_zero_offset_touches_the_corner() {
    let s = img_slot(Anchor::BottomRight, (0.0, 0.0), 0.2);
    let r = s.rect((1920, 1080), Some(2.0));
    assert!((r.x + r.w - 1920.0).abs() < 1e-9);
    assert!((r.y + r.h - 1080.0).abs() < 1e-9);
    let (x, y, w, h) = r.to_px();
    assert_eq!((x + i64::from(w), y + i64::from(h)), (1920, 1080));
}

proptest! {
    #[test]
    fn anchor_point_lands_on_canvas_point(
        ai in 0usize..9,
        ox in -0.5f64..0.5,
        oy in -0.5f64..0.5,
        width in 0.01f64..1.0,
        aspect in 0.2f64..5.0,
        cw in 160u32..3840,
        ch in 90u32..2160,
    ) {
        let a = Anchor::ALL[ai];
        let s = img_slot(a, (ox, oy), width);
        let r = s.rect((cw, ch), Some(aspect));
        let (fx, fy) = a.fraction();
        let (cwf, chf) = (f64::from(cw), f64::from(ch));
        // The slot's own anchor point sits on the canvas anchor point + offset.
        prop_assert!((r.x + fx * r.w - (fx * cwf + ox * cwf)).abs() < 1e-6);
        prop_assert!((r.y + fy * r.h - (fy * chf + oy * chf)).abs() < 1e-6);
        // Width and aspect are honoured.
        prop_assert!((r.w - width * cwf).abs() < 1e-6);
        prop_assert!((r.w / r.h - aspect).abs() < 1e-6);
    }

    #[test]
    fn corner_anchor_without_offset_stays_inside(
        ai in 0usize..9,
        width in 0.01f64..1.0,
        aspect in 0.2f64..5.0,
        cw in 160u32..3840,
    ) {
        let ch = cw * 9 / 16;
        let s = img_slot(Anchor::ALL[ai], (0.0, 0.0), width);
        let r = s.rect((cw, ch), Some(aspect));
        prop_assert!(r.x >= -1e-6 && r.x + r.w <= f64::from(cw) + 1e-6);
        if r.h <= f64::from(ch) {
            prop_assert!(r.y >= -1e-6 && r.y + r.h <= f64::from(ch) + 1e-6);
        }
    }
}

#[test]
fn presets_scale_exactly_between_sizes() {
    for p in Preset::ALL {
        let l = p.build(AssetRef::Font("f.ttf".into()));
        for s in &l.slots {
            let a = s.rect((1920, 1080), Some(1.5));
            let b = s.rect((1280, 720), Some(1.5));
            let k = 1280.0 / 1920.0;
            for (big, small) in [(a.x, b.x), (a.y, b.y), (a.w, b.w), (a.h, b.h)] {
                assert!((big * k - small).abs() < 1e-9, "{:?} {}", p, s.id);
            }
        }
    }
}

#[test]
fn presets_stay_on_the_canvas() {
    for p in Preset::ALL {
        let l = p.build(AssetRef::Font("f.ttf".into()));
        for s in &l.slots {
            let r = s.rect((1920, 1080), Some(1.5));
            assert!(r.x >= -0.5 && r.y >= -0.5, "{:?} {} {r:?}", p, s.id);
            assert!(
                r.x + r.w <= 1920.5 && r.y + r.h <= 1080.5,
                "{:?} {} {r:?}",
                p,
                s.id
            );
        }
    }
}

#[test]
fn split_frame_is_the_right_sixty_percent() {
    let l = Preset::Split.build(AssetRef::Font("f.ttf".into()));
    let f = l.slots.iter().find(|s| s.id == "frame").unwrap();
    let r = f.rect((1920, 1080), None);
    assert_eq!(r.to_px(), (768, 0, 1152, 1080));
}

#[test]
fn draw_order_is_by_z_and_skips_hidden() {
    let mut l = Preset::BigTitle.build(AssetRef::Font("f.ttf".into()));
    l.slots[1].visible = false;
    let order = l.draw_order();
    assert!(order.windows(2).all(|w| w[0].z <= w[1].z));
    assert!(order.iter().all(|s| s.id != "series_logo"));
}

#[test]
fn text_expands_placeholders() {
    let series = Series {
        name: "Tanaan".into(),
        game: Some("eq".into()),
        ..Series::default()
    };
    let l = Preset::BigTitle.build(AssetRef::Font("f.ttf".into()));
    let t = |id: &str| match &l.slots.iter().find(|s| s.id == id).unwrap().kind {
        SlotKind::Text(t) => t.clone(),
        _ => panic!(),
    };
    let v = EpisodeValues {
        episode: Some(7),
        title: Some("Big fight".into()),
    };
    assert_eq!(t("title").expand(&series, &v), "BIG FIGHT");
    assert_eq!(t("number").expand(&series, &v), "7");
    let none = EpisodeValues::default();
    assert_eq!(t("title").expand(&series, &none), "");
}

#[test]
fn assets_used_lists_logos_images_and_fonts_once() {
    let l = Preset::CornerBadge.build(AssetRef::Font("f.ttf".into()));
    assert_eq!(
        l.assets_used(),
        vec![
            AssetRef::SeriesLogo,
            AssetRef::GameLogo,
            AssetRef::Font("f.ttf".into())
        ]
    );
}

#[test]
fn layout_round_trips_through_series_json() {
    for p in Preset::ALL {
        let s = Series {
            id: "a".into(),
            thumbnail_layout: Some(p.build(AssetRef::Font("f.ttf".into()))),
            ..Series::default()
        };
        let json = serde_json::to_string(&s).unwrap();
        let back: Series = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
    }
}

#[test]
fn series_without_the_field_loads_unchanged() {
    let s: Series = serde_json::from_str(r#"{"id":"a","name":"A","last_episode":3}"#).unwrap();
    assert_eq!(s.thumbnail_layout, None);
    assert_eq!(s.last_episode, 3);
}

#[test]
fn title_game_stacks_two_left_lines_under_a_big_game_logo() {
    let l = Preset::TitleGame.build(AssetRef::Font("f.ttf".into()));
    let get = |id: &str| l.slots.iter().find(|s| s.id == id).unwrap();
    let logo = get("game_logo");
    assert_eq!((logo.anchor, logo.width), (Anchor::TopLeft, 0.30));
    let (title, game) = (get("title"), get("game"));
    let (tr, gr) = (
        title.rect((1920, 1080), None),
        game.rect((1920, 1080), None),
    );
    assert!(
        (tr.y + tr.h - gr.y).abs() < 1e-6,
        "the title sits on the game line"
    );
    assert!((tr.x - gr.x).abs() < 1e-9);
    let number = ThumbLayout::clean(AssetRef::Font("f.ttf".into()));
    let SlotKind::Text(n) = &number.slots[1].kind else {
        panic!()
    };
    for s in [title, game] {
        let SlotKind::Text(t) = &s.kind else { panic!() };
        assert_eq!(t.align, Align::Left);
        assert_eq!(t.shadow, n.shadow, "{}", s.id);
        assert!((t.outline.0 / t.size - n.outline.0 / n.size).abs() < 1e-12);
    }
    assert_eq!(
        (title_pattern(&l, "title"), title_pattern(&l, "game")),
        ("{ep_title}", "{game}")
    );
}

fn title_pattern<'a>(l: &'a ThumbLayout, id: &str) -> &'a str {
    match &l.slots.iter().find(|s| s.id == id).unwrap().kind {
        SlotKind::Text(t) => &t.pattern,
        _ => "",
    }
}
