//! Wave-9B v2 Red-Green TDD Gate Tests for `crates/morf`.

use morf::raw::Focus as _;
use morf::prelude::*;
use morf::raw::*;

fn click_at(pos: Vec2) -> (Input, Input) {
    let down = Input::from(PointerInput {
        pos: Some(pos),
        down: Buttons::PRIMARY,
        pressed: Some(Button::Primary),
        ..PointerInput::default()
    });
    let up = Input::from(PointerInput {
        pos: Some(pos),
        down: Buttons::default(),
        released: Some(Button::Primary),
        ..PointerInput::default()
    });
    (down, up)
}

#[test]
fn hidpi_2x_880x312_full_canvas_rendering_and_aligned_click_hit_test() {
    let mut ui = Ui::new(Look::StudioDark);
    let logical = Size::new(440.0, 156.0);
    let (red, blue) = (
        Color::from_rgb8(230, 50, 50),
        Color::from_rgb8(40, 110, 240),
    );
    let build = || {
        col![
            row![spacer(), block(80.0, 40.0).fill(blue).id("br_btn")]
                .full_w()
                .grow(1.0)
                .align(Align::End)
        ]
        .full()
        .pad(16.0)
        .fill(red)
    };

    ui.begin_frame(Input::default(), logical, 0.016);
    let frame = ui.end_frame(build());
    let mut pm = Pixmap::new(880, 312);
    let mut r = SoftwareRenderer::new(880, 312);
    r.set_scale(2.0);
    r.render_scene(frame.scene, &mut pm);

    let bg_far = pm.pixel(860, 300);
    assert!(
        bg_far[0] > 180 && bg_far[2] < 90,
        "expected 2x red bg at (860,300), got {bg_far:?}"
    );
    let btn_rect = ui.rect("br_btn").unwrap();
    let (px, py) = (
        ((btn_rect.x + btn_rect.w * 0.5) * 2.0) as u32,
        ((btn_rect.y + btn_rect.h * 0.5) * 2.0) as u32,
    );
    let btn_px = pm.pixel(px, py);
    assert!(
        btn_px[2] > 180 && btn_px[0] < 90,
        "expected 2x blue btn at ({px},{py}), got {btn_px:?}"
    );

    let (down, up) = click_at(Vec2::new(px as f32 / 2.0, py as f32 / 2.0));
    ui.begin_frame(down, logical, 0.016);
    assert!(ui.active("br_btn"));
    let _ = ui.end_frame(build());
    ui.begin_frame(up, logical, 0.016);
    assert!(ui.clicked("br_btn"));
    let _ = ui.end_frame(build());
}

#[test]
fn per_corner_radii_squircle_shadow_and_weld_render_distinct_pixels() {
    let mut ui = Ui::new(Look::StudioDark);
    let (white, shadow_col) = (
        Color::from_rgb8(240, 240, 240),
        Color::from_rgba8(200, 30, 30, 220),
    );
    let mut renderer = SoftwareRenderer::new(60, 40);
    renderer.set_clear_color(Color::from_rgb8(0, 0, 0));

    let f = ui
        .frame(
            col![block(60.0, 40.0).fill(white).radii(0.0, 16.0, 0.0, 0.0)],
            Some(Size::new(60.0, 40.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    let mut pm = Pixmap::new(60, 40);
    renderer.render_scene(f.scene, &mut pm);
    assert!(pm.pixel(1, 1)[0] > 180 && pm.pixel(58, 1)[0] < 60);

    let f = ui
        .frame(
            col![
                block(40.0, 40.0)
                    .fill(white)
                    .radius(10.0)
                    .squircle(4.0)
                    .shadow(6.0, 6.0, 4.0, 0.0, shadow_col)
            ]
            .pad(10.0),
            Some(Size::new(80.0, 80.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    let mut pm2 = Pixmap::new(80, 80);
    renderer.render_scene_scaled(f.scene, 1.0, &mut pm2);
    let sh = pm2.pixel(53, 53);
    assert!(
        sh[0] > 40 && sh[0] > sh[2] + 20,
        "expected red shadow at (53,53), got {sh:?}"
    );

    let f = ui
        .frame(
            row![block(30.0, 30.0).radius(4.0), block(30.0, 30.0).radius(4.0)]
                .gap(4.0)
                .pad(10.0)
                .weld(10.0)
                .fill(white),
            Some(Size::new(90.0, 60.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    let mut pm3 = Pixmap::new(90, 60);
    renderer.render_scene_scaled(f.scene, 1.0, &mut pm3);
    assert!(pm3.pixel(42, 25)[0] > 100, "expected welded bridge pixel");
}

#[test]
fn smart_align_stretch_default_and_default_shrink_and_helpers() {
    let mut ui = Ui::new(Look::StudioDark);
    let root = col![
        row![text("Hi")].id("inner_row"),
        text("Short").id("leaf_txt"),
        block(60.0, 20.0).id("leaf_blk")
    ];
    let _ = ui
        .frame(root, Some(Size::new(200.0, 120.0)), Input::default(), 0.016)
        .unwrap();
    assert!(
        (ui.rect("inner_row").unwrap().w - 200.0).abs() < 0.5
            && ui.rect("leaf_txt").unwrap().w < 100.0
            && (ui.rect("leaf_blk").unwrap().w - 60.0).abs() < 0.5
    );

    let row_root = row![
        block(100.0, 20.0).id("auto_shrink"),
        block(100.0, 20.0).fixed().id("no_shrink")
    ];
    let _ = ui
        .frame(
            row_root,
            Some(Size::new(140.0, 40.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    assert!(
        (ui.rect("no_shrink").unwrap().w - 100.0).abs() < 0.5
            && (ui.rect("auto_shrink").unwrap().w - 40.0).abs() < 0.5
    );

    let flex_root = row![
        block(0.0, 20.0).flex(1.0).id("f1"),
        block(0.0, 20.0).flex(2.0).id("f2"),
        block(40.0, Len::Fit)
            .aspect(2.0)
            .fixed()
            .align_self(Align::End)
            .id("asp")
    ];
    let _ = ui
        .frame(
            flex_root,
            Some(Size::new(190.0, 80.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    let asp = ui.rect("asp").unwrap();
    assert!(
        (ui.rect("f1").unwrap().w - 50.0).abs() < 0.5
            && (ui.rect("f2").unwrap().w - 100.0).abs() < 0.5
    );
    assert!((asp.w - 40.0).abs() < 0.5 && (asp.h - 20.0).abs() < 0.5 && (asp.y - 60.0).abs() < 0.5);
}

#[test]
fn min_size_floor_fits_with_fill_candidate_and_row_wrap() {
    let mut ui = Ui::new(Look::StudioDark);
    let _ = ui
        .frame(
            row![
                block(100.0, 30.0).min_w(80.0).min_h(30.0),
                block(100.0, 40.0).fixed()
            ]
            .gap(10.0)
            .pad(12.0),
            Some(Size::new(400.0, 100.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    assert!(
        ui.min_size().w >= 213.5
            && ui.min_size().h >= 63.5
            && ui.preferred_size().w >= ui.min_size().w
    );

    let fits_root = fits![
        row![block(150.0, 20.0).fixed(), block(150.0, 20.0).fixed()]
            .full_w()
            .id("wide"),
        block(80.0, 20.0).id("compact")
    ];
    let _ = ui
        .frame(
            fits_root,
            Some(Size::new(200.0, 60.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    assert!(ui.rect("compact").is_some() && ui.rect("wide").is_none());

    let wrap_root = row![
        block(60.0, 20.0).fixed().id("w1"),
        block(60.0, 20.0).fixed().id("w2"),
        block(60.0, 20.0).fixed().id("w3")
    ]
    .gap(10.0)
    .wrap();
    let _ = ui
        .frame(
            wrap_root,
            Some(Size::new(140.0, 100.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    assert!(
        (ui.rect("w1").unwrap().y - 0.0).abs() < 0.5
            && (ui.rect("w3").unwrap().y - 30.0).abs() < 0.5
    );
}

#[test]
fn scroll_container_and_text_align_and_lines_ellipsis() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(200.0, 100.0);
    let make = || {
        col![
            block(180.0, 60.0).id("i0"),
            block(180.0, 60.0),
            block(180.0, 60.0),
            block(180.0, 60.0)
        ]
        .id("sc")
        .scroll()
        .size(200.0, 100.0)
    };
    let f1 = ui.frame(make(), Some(vp), Input::default(), 0.016).unwrap();
    assert!(
        f1.scene
            .commands
            .iter()
            .any(|c| matches!(c, PaintCmd::PushClip(_)))
    );
    assert!(
        f1.scene
            .commands
            .iter()
            .any(|c| matches!(c, PaintCmd::Quad { rect, .. } if rect.w <= 8.0 && rect.x > 180.0))
    );
    let mut winp = Input::from(PointerInput {
        pos: Some(Vec2::new(50.0, 50.0)),
        ..PointerInput::default()
    });
    winp.wheel = Vec2::new(0.0, 50.0);
    let _ = ui.frame(make(), Some(vp), winp, 0.016).unwrap();
    assert!(ui.scroll_y("sc") > 0.0 && ui.rect("i0").unwrap().y < 0.0);

    let white = Color::from_rgb8(255, 255, 255);
    let f = ui
        .frame(
            col![
                text("A")
                    .w(100.0)
                    .text_size(14.0)
                    .text_align(TextAlign::End)
                    .fill(white),
                text("A very long string that truncates")
                    .w(80.0)
                    .text_size(14.0)
                    .lines(1)
                    .fill(white)
            ],
            Some(Size::new(100.0, 60.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    let (mut pm, mut r) = (Pixmap::new(100, 60), SoftwareRenderer::new(100, 60));
    r.set_clear_color(Color::from_rgb8(0, 0, 0));
    r.render_scene(f.scene, &mut pm);
    assert_eq!(
        (0..18)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .filter(|&(x, y)| pm.pixel(x, y)[0] > 80)
            .count(),
        0
    );
    assert!(
        (0..18)
            .flat_map(|y| (80..100).map(move |x| (x, y)))
            .filter(|&(x, y)| pm.pixel(x, y)[0] > 80)
            .count()
            > 5
    );
}

#[test]
fn host_view_zoom_request_resize_claims_key_and_drain_all_inputs() {
    struct ZView {
        clicks: usize,
        resized: Option<(u32, u32)>,
        rescaled: Option<f64>,
    }
    impl View for ZView {
        fn build(&mut self, ui: &mut Ui) -> El {
            if ui.clicked("go") {
                self.clicks += 1;
            }
            col![block(120.0, 40.0).fixed().focusable().id("go")]
                .min_w(300.0)
                .min_h(120.0)
        }
        fn user_scale_override(&self) -> Option<f32> {
            Some(2.0)
        }
        fn request_resize(&mut self, w: u32, h: u32) -> bool {
            self.resized = Some((w, h));
            true
        }
        fn rescaled(&mut self, scale: f64, _: (u32, u32)) {
            self.rescaled = Some(scale);
        }
        fn claims_key(&self, key: &Key, mods: Mods) -> bool {
            mods.ctrl && *key == Key::Char('z')
        }
    }
    let mut drv = Driver::new(
        ZView {
            clicks: 0,
            resized: None,
            rescaled: None,
        },
        Ui::new(Look::StudioDark),
        Size::new(200.0, 100.0),
        1.5,
    );
    assert!(drv.advance(0.016).is_some());
    assert!((drv.ui_scale() - 3.0).abs() < 1e-6 && drv.view().resized == Some((600, 240)));
    assert!(
        drv.claims_key(
            &Key::Char('z'),
            Mods {
                ctrl: true,
                ..Mods::default()
            }
        ) && !drv.claims_key(&Key::Space, Mods::default())
    );
    drv.resize(600.0, 240.0, 2.0);
    assert_eq!(drv.view().rescaled, Some(2.0));
    let (d, u) = click_at(Vec2::new(20.0, 20.0));
    drv.push_input(d);
    drv.push_input(u);
    assert!(drv.advance(0.016).is_some() && drv.view().clicks == 1);
}

#[test]
fn tab_escape_drag_threshold_and_dialog_scrim() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(300.0, 200.0);
    let pad = |id: &str| block(100.0, 40.0).focusable().id(id);
    let _ = ui
        .frame(
            col![pad("freq"), pad("under")].gap(8.0),
            Some(vp),
            Input::default(),
            0.016,
        )
        .unwrap();
    ui.focus("freq");

    // Tab -> focus "under", Escape -> blur
    ui.begin_frame(
        Input {
            keys: vec![KeyPress {
                key: Key::Tab,
                mods: Mods::default(),
            }],
            ..Input::default()
        },
        vp,
        0.016,
    );
    assert!(ui.focused("under"));
    let t = col![pad("freq"), pad("under")].gap(8.0);
    let _ = ui.end_frame(t);
    ui.begin_frame(
        Input {
            keys: vec![KeyPress {
                key: Key::Escape,
                mods: Mods::default(),
            }],
            ..Input::default()
        },
        vp,
        0.016,
    );
    assert!(!ui.focused("under"));
    let t = stack![
        pad("under"),
        dialog(&mut ui, "dlg", "Confirm", true, text("Sure?"))
    ];
    let _ = ui.end_frame(t);

    // Modal dialog scrim blocks clicks to "under"
    let ur = ui.rect("under").unwrap();
    let (down, up) = click_at(Vec2::new(ur.x + 10.0, ur.y + 10.0));
    ui.begin_frame(down, vp, 0.016);
    let t = stack![
        pad("under"),
        dialog(&mut ui, "dlg", "Confirm", true, text("Sure?"))
    ];
    let _ = ui.end_frame(t);
    ui.begin_frame(up, vp, 0.016);
    assert!(!ui.clicked("under"));
    let t = stack![
        pad("under"),
        dialog(&mut ui, "dlg", "Confirm", true, text("Sure?"))
    ];
    let _ = ui.end_frame(t);

    // Drag > DRAG_THRESHOLD (4px) does not fire clicked
    let t = col![block(80.0, 30.0).focusable().id("btn")];
    let _ = ui.frame(t, Some(vp), Input::default(), 0.016).unwrap();
    ui.begin_frame(click_at(Vec2::new(10.0, 10.0)).0, vp, 0.016);
    let t = col![block(80.0, 30.0).focusable().id("btn")];
    let _ = ui.end_frame(t);
    ui.begin_frame(click_at(Vec2::new(25.0, 10.0)).1, vp, 0.016);
    assert!(!ui.clicked("btn"), "drag > 4px must not fire clicked");
}

#[test]
fn wave10_view_still_suppresses_hover_and_drained_click_preserves_edits_and_zoom_pointer() {
    struct StillView {
        clicks: usize,
        builds: usize,
    }
    impl View for StillView {
        fn build(&mut self, ui: &mut Ui) -> El {
            self.builds += 1;
            if ui.clicked("go") {
                self.clicks += 1;
            }
            col![block(100.0, 40.0).fixed().focusable().id("go")]
        }
        fn user_scale_override(&self) -> Option<f32> {
            Some(2.0)
        }
        fn still(&self, _: &Ui) -> bool {
            true
        }
    }
    let mut drv = Driver::new(
        StillView {
            clicks: 0,
            builds: 0,
        },
        Ui::new(Look::StudioDark),
        Size::new(400.0, 200.0),
        1.0,
    );
    assert!(drv.advance(0.016).is_some());
    let builds_after_first = drv.view().builds;

    // Pure pointer hover must be suppressed when View::still returns true
    drv.push_input(Input::from(PointerInput {
        pos: Some(Vec2::new(50.0, 20.0)),
        ..PointerInput::default()
    }));
    assert!(
        drv.advance(0.016).is_none(),
        "View::still must suppress redundant hover redraws"
    );
    assert_eq!(drv.view().builds, builds_after_first);

    // Drained press+release at zoomed window coords (160, 40) -> logical (80, 20) inside 100x40 button
    let (d, u) = click_at(Vec2::new(160.0, 40.0));
    drv.push_input(d);
    drv.push_input(u);
    let f = drv.advance(0.016).expect("click must wake Driver");
    assert!(
        f.edits
            .iter()
            .any(|(id, e)| id == "go" && *e == Edit::Begin),
        "drained press+release must preserve Edit::Begin, got {:?}",
        f.edits
    );
    assert!(
        f.edits.iter().any(|(id, e)| id == "go" && *e == Edit::End),
        "drained press+release must preserve Edit::End, got {:?}",
        f.edits
    );
    assert_eq!(drv.view().clicks, 1);
}

#[test]
fn wave10_own_width_text_wrap_row_wrap_and_explicit_align_stretch() {
    let mut ui = Ui::new(Look::StudioDark);
    let root = col![
        text("one two three four five six seven")
            .w(60.0)
            .text_size(14.0)
            .wrap_text()
            .id("wrapped_txt"),
        row![
            block(60.0, 20.0).fixed(),
            block(60.0, 20.0).fixed(),
            block(60.0, 20.0).fixed()
        ]
        .gap(10.0)
        .w(140.0)
        .wrap()
        .id("wrapped_row"),
    ]
    .gap(8.0);
    let _ = ui
        .frame(root, Some(Size::new(300.0, 300.0)), Input::default(), 0.016)
        .unwrap();
    let tr = ui.rect("wrapped_txt").unwrap();
    assert!(
        (tr.w - 60.0).abs() < 0.5 && tr.h > 30.0,
        "text.w(60).wrap_text() must wrap to multi-line height inside 300px parent, got {tr:?}"
    );
    let rr = ui.rect("wrapped_row").unwrap();
    assert!(
        (rr.w - 140.0).abs() < 0.5 && rr.h >= 49.5,
        "row.w(140).wrap() must wrap to multi-line height inside 300px parent, got {rr:?}"
    );

    // Explicit .align(Align::Stretch) stretches a block (non-container leaf)
    let stretch_root = col![block(Len::Fit, 20.0).id("stretched_blk")].align(Align::Stretch);
    let _ = ui
        .frame(
            stretch_root,
            Some(Size::new(200.0, 80.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    let br = ui.rect("stretched_blk").unwrap();
    assert!(
        (br.w - 200.0).abs() < 0.5,
        "explicit .align(Align::Stretch) must stretch a block, got {br:?}"
    );
}
