//! Comprehensive tests verifying every overhauled `crates/morf` capability:
//! tree-ordered paint (solid, gradient, stroke, radius, overlays), exact-pixel
//! direct layout (`pad`, `gap`, `grow`, `shrink`, `pct`), real `FontFace` shaping,
//! `canvas_unit`/`canvas_sized`, zero-lag `begin_frame`, and `morf::host::Driver`.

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
fn box_fill_gradient_stroke_radius_paint_real_pixels_in_tree_order() {
    let mut ui = Ui::new(Look::StudioDark);
    let red = Color::from_rgb8(230, 40, 40);
    let green = Color::from_rgb8(40, 220, 60);
    let blue = Color::from_rgb8(40, 100, 240);
    let grad = Gradient::linear(
        morf_geometry::Point::new(0.0, 0.0),
        morf_geometry::Point::new(60.0, 0.0),
        vec![
            ColorStop {
                offset: 0.0,
                rgba: [1.0, 0.0, 0.0, 1.0],
            },
            ColorStop {
                offset: 1.0,
                rgba: [0.0, 0.0, 1.0, 1.0],
            },
        ],
    );

    let root = stack![
        // Base red box with blue stroke and radius 8.0
        block(80.0, 80.0).fill(red).stroke(blue, 2.0).radius(8.0),
        // Later child painted on top: gradient box at (20..80, 20..60)
        col![block(60.0, 40.0).fill_gradient(grad)].pad((20.0, 20.0)),
        // Even later child: green box at (30..50, 30..50)
        col![block(20.0, 20.0).fill(green)].pad((30.0, 30.0)),
    ];

    let frame = ui
        .frame(root, Some(Size::new(100.0, 100.0)), Input::default(), 0.016)
        .unwrap();
    let mut pm = Pixmap::new(100, 100);
    let mut r = SoftwareRenderer::new(100, 100);
    r.render_scene(frame.scene, &mut pm);

    // Outer border at (40, 1) should be blue (from stroke)
    let border_px = pm.pixel(40, 1);
    assert!(
        border_px[2] > border_px[0] + 40,
        "expected blue stroke, got {border_px:?}"
    );

    // Inside red box at (10, 40) should be red
    let red_px = pm.pixel(10, 40);
    assert!(
        red_px[0] > 180 && red_px[1] < 100,
        "expected red fill, got {red_px:?}"
    );

    // Corner at (0, 0) is rounded away by radius(8.0) -> dark clear color, not red/blue
    let corner_px = pm.pixel(0, 0);
    assert!(
        corner_px[0] < 80 && corner_px[2] < 80,
        "expected rounded corner clear, got {corner_px:?}"
    );

    // Gradient right side at (72, 40) should be blue-dominant
    let grad_right = pm.pixel(72, 40);
    assert!(
        grad_right[2] > grad_right[0] + 40,
        "expected blue end of gradient, got {grad_right:?}"
    );

    // Topmost green box at (40, 40) paints over gradient & red in exact tree order!
    let top_px = pm.pixel(40, 40);
    assert!(
        top_px[1] > 180 && top_px[0] < 100,
        "expected green on top, got {top_px:?}"
    );
}

#[test]
fn unstyled_block_fits_canvas_do_not_paint_backgrounds() {
    let mut ui = Ui::new(Look::StudioDark);
    let root = col![block(40.0, 20.0), fits![block(30.0, 20.0)], canvas(vec![]),];
    let frame = ui
        .frame(root, Some(Size::new(100.0, 100.0)), Input::default(), 0.016)
        .unwrap();
    assert!(
        frame.scene.commands.is_empty(),
        "unstyled Block/Fits/Canvas must not emit background PaintCmds, got {:?}",
        frame.scene.commands
    );
}

#[test]
fn exact_pixel_pad_gap_grow_shrink_and_pct_layout() {
    let mut ui = Ui::new(Look::StudioDark);

    // Exact pad: 7.0, gap: 5.0, grow 1 vs 2, pct(25.0)
    let root = row![
        block(pct(25.0), 20.0).id("p25"),
        block(10.0, 20.0).grow(1.0).id("g1"),
        block(10.0, 20.0).grow(2.0).id("g2"),
    ]
    .pad(7.0)
    .gap(5.0);

    // Viewport width = 214.0 -> inner_w = 214 - 14 = 200.0
    // p25 = 25% of 200 = 50.0; gaps = 2 * 5.0 = 10.0; bases = 50 + 10 + 10 = 70; free = 120.0
    // g1 = 10 + 40 = 50.0; g2 = 10 + 80 = 90.0
    let _ = ui
        .frame(root, Some(Size::new(214.0, 60.0)), Input::default(), 0.016)
        .unwrap();
    let r_p25 = ui.rect("p25").unwrap();
    let r_g1 = ui.rect("g1").unwrap();
    let r_g2 = ui.rect("g2").unwrap();

    assert!(
        (r_p25.x - 7.0).abs() < 1e-3
            && (r_p25.y - 7.0).abs() < 1e-3
            && (r_p25.w - 50.0).abs() < 1e-3
    );
    assert!((r_g1.x - 62.0).abs() < 1e-3 && (r_g1.w - 50.0).abs() < 1e-3);
    assert!((r_g2.x - 117.0).abs() < 1e-3 && (r_g2.w - 90.0).abs() < 1e-3);

    // Shrink test: two 100px boxes with shrink(1.0) and shrink(3.0) in 120px row (overflow = 80px)
    let shrink_root = row![
        block(100.0, 20.0).shrink(1.0).id("s1"),
        block(100.0, 20.0).shrink(3.0).id("s3"),
    ];
    let _ = ui
        .frame(
            shrink_root,
            Some(Size::new(120.0, 40.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    assert!((ui.rect("s1").unwrap().w - 80.0).abs() < 1e-3);
    assert!((ui.rect("s3").unwrap().w - 40.0).abs() < 1e-3);
}

fn build_synthetic_ttf() -> Vec<u8> {
    let num_glyphs: u16 = 3; // 0=.notdef, 1='A', 2='B'
    let (mut head, mut hhea, mut maxp, mut hmtx) =
        (vec![0u8; 54], vec![0u8; 36], vec![0u8; 6], Vec::new());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());
    maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());
    // glyph 0: 500, glyph 1 ('A'): 750, glyph 2 ('B'): 500
    for adv in [500u16, 750, 500] {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&20i16.to_be_bytes());
    }
    let groups: &[(u32, u32, u32)] = &[('A' as u32, 'A' as u32, 1), ('B' as u32, 'B' as u32, 2)];
    let mut sub = Vec::new();
    for v in [12u16, 0] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for v in [(16 + groups.len() * 12) as u32, 0, groups.len() as u32] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for &(st, en, g) in groups {
        for v in [st, en, g] {
            sub.extend_from_slice(&v.to_be_bytes());
        }
    }
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 10] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);

    let mut g1 = Vec::new();
    for v in [1i16, 100, 0, 500, 800] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    for v in [2u16, 0] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    g1.extend_from_slice(&[0x01, 0x01, 0x01]);
    for v in [100i16, 400, -200, 0, 0, 800] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    while g1.len() % 4 != 0 {
        g1.push(0);
    }
    let (mut glyf, mut loca) = (Vec::new(), Vec::new());
    loca.extend_from_slice(&0u32.to_be_bytes());
    for _ in 1..num_glyphs {
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        glyf.extend_from_slice(&g1);
    }
    loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());

    let mut tables = vec![
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
    ];
    tables.sort_by_key(|(t, _)| *t);
    let n = tables.len() as u16;
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    for v in [n, 16u16, 0, 0] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    let mut off = 12 + usize::from(n) * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(off as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        off += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

#[test]
fn real_font_face_measurement_matches_shape_text_width() {
    let ttf = build_synthetic_ttf();
    let font = Font::from_bytes("Synth", &ttf)
        .expect("parse synth ttf")
        .with_size(20.0);
    let face = font.face.as_ref().unwrap();
    let shaped = face.shape_text("AAB", 20.0, &[]);
    let expected_w = shaped.last().map_or(0.0, |g| g.x_offset + g.x_advance);
    // (750 + 750 + 500) / 1000 * 20 = 40.0
    assert!((expected_w - 40.0).abs() < 1e-3);

    let mut ui = Ui::new(Look::StudioDark);
    ui.set_default_font(font);
    let root = row![text("AAB").text_size(20.0).id("lbl")];
    let _ = ui
        .frame(root, Some(Size::new(200.0, 60.0)), Input::default(), 0.016)
        .unwrap();
    let rect = ui.rect("lbl").unwrap();
    assert!(
        (rect.w - expected_w).abs() < 1e-3,
        "expected {}, got {}",
        expected_w,
        rect.w
    );
}

#[test]
fn canvas_unit_and_canvas_sized_scale_to_laid_out_rect() {
    let mut ui = Ui::new(Look::StudioDark);
    let mut unit_sq = Path::new();
    unit_sq.rect(morf_geometry::Rect {
        x: 0.0,
        y: 0.0,
        w: 1.0,
        h: 1.0,
    });

    let root = row![
        canvas_unit(vec![Draw::fill(
            unit_sq,
            Paint::Solid([0.0, 1.0, 0.0, 1.0])
        )])
        .size(40.0, 30.0),
        canvas_sized(|r| {
            let mut p = Path::new();
            p.rect(morf_geometry::Rect {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
            });
            vec![Draw::fill(p, Paint::Solid([0.0, 0.0, 1.0, 1.0]))]
        })
        .size(40.0, 30.0),
    ]
    .pad(10.0)
    .gap(10.0);

    let frame = ui
        .frame(root, Some(Size::new(120.0, 60.0)), Input::default(), 0.016)
        .unwrap();
    let mut pm = Pixmap::new(120, 60);
    let mut r = SoftwareRenderer::new(120, 60);
    r.render_scene(frame.scene, &mut pm);

    // First canvas_unit covers (10..50, 10..40) in green
    let g_px = pm.pixel(30, 25);
    assert!(
        g_px[1] > 200 && g_px[0] < 50,
        "expected green canvas_unit pixel, got {g_px:?}"
    );

    // Second canvas_sized covers (60..100, 10..40) in blue
    let b_px = pm.pixel(80, 25);
    assert!(
        b_px[2] > 200 && b_px[0] < 50,
        "expected blue canvas_sized pixel, got {b_px:?}"
    );
}

#[test]
fn begin_frame_zero_lag_click_drag_double_click_wheel_and_local_pos() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(200.0, 100.0);

    // Initial frame lays out "pad" at (10, 10, 80, 40)
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(col![block(80.0, 40.0).id("pad")].pad(10.0));

    // Wheel + local_pos on the very frame begin_frame runs
    let mut wheel_in = Input::default();
    wheel_in.pointer.pos = Some(Vec2::new(25.0, 20.0));
    wheel_in.wheel = Vec2::new(0.0, -2.5);
    ui.begin_frame(wheel_in, vp, 0.016);
    assert_eq!(ui.local_pos("pad"), Some(Vec2::new(15.0, 10.0)));
    assert_eq!(ui.wheel_over("pad"), Vec2::new(0.0, -2.5));
    let _ = ui.end_frame(col![block(80.0, 40.0).id("pad")].pad(10.0));

    // Drag past DRAG_THRESHOLD then release back at origin -> classified as drag, not click.
    let (down1, up1) = click_at(Vec2::new(25.0, 20.0));
    ui.begin_frame(down1, vp, 0.05);
    assert!(ui.active("pad"));
    let _ = ui.end_frame(col![block(80.0, 40.0).id("pad")].pad(10.0));

    let drag = Input::from(PointerInput {
        pos: Some(Vec2::new(37.0, 15.0)),
        down: Buttons::PRIMARY,
        ..PointerInput::default()
    });
    ui.begin_frame(drag, vp, 0.05);
    assert_eq!(ui.drag_delta_px("pad"), Vec2::new(12.0, -5.0));
    let _ = ui.end_frame(col![block(80.0, 40.0).id("pad")].pad(10.0));

    ui.begin_frame(up1, vp, 0.05);
    assert!(!ui.clicked("pad"));
    let _ = ui.end_frame(col![block(80.0, 40.0).id("pad")].pad(10.0));

    // Clean click #1 (down + up within DRAG_THRESHOLD) -> clicked immediately on same frame.
    let (c_down1, c_up1) = click_at(Vec2::new(25.0, 20.0));
    ui.begin_frame(c_down1, vp, 0.05);
    assert!(ui.active("pad"));
    let _ = ui.end_frame(col![block(80.0, 40.0).id("pad")].pad(10.0));
    ui.begin_frame(c_up1, vp, 0.05);
    assert!(ui.clicked("pad"));
    let _ = ui.end_frame(col![block(80.0, 40.0).id("pad")].pad(10.0));

    // Second primary press within 350ms & <= 6px -> double_clicked immediately!
    let (down2, _) = click_at(Vec2::new(27.0, 21.0));
    ui.begin_frame(down2, vp, 0.10);
    assert!(ui.double_click("pad"));
    let _ = ui.end_frame(col![block(80.0, 40.0).id("pad")].pad(10.0));
}

#[test]
fn host_driver_holds_idle_and_wakes_on_input() {
    struct TestView;
    impl morf::host::View for TestView {
        fn build(&mut self, _ui: &mut Ui) -> El {
            row([text("Gain")]).pad(8.0)
        }
    }
    let mut drv = morf::host::Driver::new(
        TestView,
        Ui::new(Look::StudioDark),
        Size::new(200.0, 100.0),
        1.0,
    );
    assert!(drv.advance(0.016).is_some());
    assert!(drv.advance(0.016).is_none());
    drv.push_input(Input::default());
    assert!(drv.advance(0.016).is_some());
    assert!(drv.advance(0.016).is_none());
}

#[test]
fn popover_and_dialog_render_in_deferred_overlay_pass() {
    let mut ui = Ui::new(Look::StudioDark);
    let red = Color::from_rgb8(220, 40, 40);
    let blue = Color::from_rgb8(40, 100, 240);
    // Popover appears BEFORE the blue base block in the tree, yet must paint AFTER it!
    let root = stack![
        popover(&mut ui, "pop", true, block(60.0, 60.0).fill(red)),
        block(60.0, 60.0).fill(blue),
    ];
    let frame = ui
        .frame(root, Some(Size::new(80.0, 80.0)), Input::default(), 0.016)
        .unwrap();
    let mut pm = Pixmap::new(80, 80);
    let mut r = SoftwareRenderer::new(80, 80);
    r.render_scene(frame.scene, &mut pm);
    let px = pm.pixel(30, 30);
    assert!(
        px[0] > 180 && px[2] < 100,
        "expected deferred overlay red on top of blue, got {px:?}"
    );
}

/// An explicit `min_w` replaces the content's floor, as CSS `min-width`
/// does: a strip of fixed controls marked `.min_w(0)` clips in a narrow
/// window instead of raising the window's minimum to its whole width.
#[test]
fn an_explicit_min_width_lowers_the_window_floor_below_fixed_content() {
    let blocks = |n: usize, w: f32| (0..n).map(|_| block(w, 10.0).shrink(0)).collect::<Vec<_>>();
    let (n, w, own) = (8, 50.0_f32, 30.0_f32);
    let floor = |strip_min: Option<f32>| {
        let strip = row(blocks(n, w));
        let strip = match strip_min {
            Some(m) => strip.min_w(m),
            None => strip,
        };
        let root = row([strip, block(own, 10.0).shrink(0)]);
        let mut ui = Ui::new(Look::StudioDark);
        let _ = ui
            .frame(root, Some(Size::new(100.0, 40.0)), Input::default(), 0.016)
            .unwrap();
        ui.min_size().w
    };
    // Unmarked, the floor holds every fixed block and the trailing one.
    assert_eq!(floor(None), n as f32 * w + own);
    // Marked `.min_w(m)`, the strip counts as `m` whatever it holds.
    for m in [0.0, w / 2.0] {
        assert_eq!(floor(Some(m)), m + own, "strip min {m}");
    }
}
