#![forbid(unsafe_code)]

use morf::prelude::*;
use morf::raw::Focus as _;
use morf::raw::*;

fn ptr_move(p: Vec2) -> Input {
    Input {
        pointer: PointerInput {
            pos: Some(p),
            ..PointerInput::default()
        },
        ..Input::default()
    }
}

#[test]
fn software_renderer_identical_frame_short_circuits_cleanly() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(120.0, 80.0);
    let tree = col![block(60.0, 40.0).fill(Color::from_rgba8(200, 60, 40, 255))];
    let frame = ui.frame(tree, Some(vp), Input::default(), 0.016).unwrap();

    let mut renderer = SoftwareRenderer::new(120, 80);
    let mut pix = Pixmap::new(120, 80);
    renderer.render_scene_scaled(frame.scene, 1.0, &mut pix);
    let h1 = renderer.last_scene_hash();
    let gen1 = pix.generation();
    let orig_px = [pix.data()[0], pix.data()[1]];
    assert!(h1.is_some());

    // Identical second frame with no intervening writes must short-circuit without touching pixmap.
    renderer.render_scene_scaled(frame.scene, 1.0, &mut pix);
    assert!(renderer.last_damage_rects().is_empty());
    assert_eq!(pix.generation(), gen1);
    assert_eq!(renderer.last_scene_hash(), h1);

    // An external mutable write bumps pixmap generation; identical scene must restore pixels.
    pix.data_mut()[0] = 42;
    pix.data_mut()[1] = 99;
    renderer.render_scene_scaled(frame.scene, 1.0, &mut pix);
    assert_eq!([pix.data()[0], pix.data()[1]], orig_px);

    // Changing the scene invalidates hash and re-renders.
    let tree2 = col![block(60.0, 40.0).fill(Color::from_rgba8(40, 180, 90, 255))];
    let frame2 = ui.frame(tree2, Some(vp), Input::default(), 0.016).unwrap();
    renderer.render_scene_scaled(frame2.scene, 1.0, &mut pix);
    assert_ne!(renderer.last_scene_hash(), h1);
    assert_ne!([pix.data()[0], pix.data()[1]], orig_px);
}

#[test]
fn backdrop_blur_and_glass_render_blurred_backdrop() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(100.0, 60.0);
    let seam_bg = row![
        block(50.0, 60.0).fill(Color::from_rgba8(240, 40, 40, 255)),
        block(50.0, 60.0).fill(Color::from_rgba8(20, 40, 240, 255)),
    ];
    let glass_card = block(60.0, 40.0)
        .fill(Color::from_rgba8(24, 28, 36, 175))
        .backdrop_blur(14.0)
        .radius(14.0)
        .overlay_at(20.0, 10.0);
    let tree = stack![seam_bg, glass_card];
    let frame = ui.frame(tree, Some(vp), Input::default(), 0.016).unwrap();

    assert!(
        frame
            .scene
            .commands
            .iter()
            .any(|c| matches!(c, PaintCmd::BackdropBlur { .. }))
    );
    assert!(
        frame
            .scene
            .commands
            .iter()
            .any(|c| matches!(c, PaintCmd::TopSpecular { .. }))
    );

    let mut renderer = SoftwareRenderer::new(100, 60);
    let mut pix = Pixmap::new(100, 60);
    renderer.render_scene_scaled(frame.scene, 1.0, &mut pix);

    // Left of seam inside glass card should have some blue blended in from the blur
    let left_inside = pix.pixel(48, 30);
    let right_inside = pix.pixel(52, 30);
    assert!(
        left_inside[2] > 40,
        "expected blurred blue bleed on left of seam: {left_inside:?}"
    );
    assert!(
        right_inside[0] > 40,
        "expected blurred red bleed on right of seam: {right_inside:?}"
    );
}

#[test]
fn min_col_grid_reflows_columns_when_viewport_narrows() {
    let mut ui = Ui::new(Look::StudioDark);
    let make_grid = || {
        grid!(1;
            block(Len::Fill, 30.0).id("c0"),
            block(Len::Fill, 30.0).id("c1"),
            block(Len::Fill, 30.0).id("c2"),
            block(Len::Fill, 30.0).id("c3"),
        )
        .min_col(100.0)
        .gap(10.0)
        .w(Len::Fill)
    };

    // Wide viewport (320px -> 3 columns)
    let _ = ui
        .frame(
            make_grid(),
            Some(Size::new(320.0, 300.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    let r0 = ui.rect("c0").unwrap();
    let r2 = ui.rect("c2").unwrap();
    let r3 = ui.rect("c3").unwrap();
    assert!(
        (r0.y - r2.y).abs() < 0.5,
        "c0 and c2 should share row 0 in 3-col layout"
    );
    assert!(r3.y > r0.y + 30.0, "c3 should wrap to row 1");

    // Narrow viewport (150px -> 1 column)
    let _ = ui
        .frame(
            make_grid(),
            Some(Size::new(150.0, 300.0)),
            Input::default(),
            0.016,
        )
        .unwrap();
    let n0 = ui.rect("c0").unwrap();
    let n1 = ui.rect("c1").unwrap();
    assert!(
        n1.y > n0.y + 30.0,
        "c1 should stack below c0 when viewport narrows"
    );
}

#[test]
fn pin_flips_above_when_near_bottom_edge() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(300.0, 120.0);

    let make_tree = |ui: &mut Ui| {
        col![
            spacer(),
            row![
                block(80.0, 24.0).id("anchor"),
                popover(ui, "pop", true, block(80.0, 50.0)).pin("anchor")
            ],
        ]
        .full()
        .pad(4.0)
    };

    // Frame 1 populates ui.rects["anchor"]; Frame 2 positions pinned overlay using ui.rect("anchor")
    let t1 = make_tree(&mut ui);
    let _ = ui.frame(t1, Some(vp), Input::default(), 0.016).unwrap();
    let t2 = make_tree(&mut ui);
    let _ = ui.frame(t2, Some(vp), Input::default(), 0.016).unwrap();

    let anchor = ui.rect("anchor").unwrap();
    let pop = ui.rect("pop").unwrap();
    assert!(
        pop.y + pop.h <= anchor.y + 0.5,
        "pinned overlay should flip above bottom anchor: anchor={anchor:?} pop={pop:?}"
    );
}

#[test]
fn reserve_locks_width_across_varying_text() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(300.0, 100.0);

    let _ = ui
        .frame(
            row![text("1.0 dB").id("readout").reserve("-00.0 dB")],
            Some(vp),
            Input::default(),
            0.016,
        )
        .unwrap();
    let w1 = ui.rect("readout").unwrap().w;

    let _ = ui
        .frame(
            row![text("-12.4 dB").id("readout").reserve("-00.0 dB")],
            Some(vp),
            Input::default(),
            0.016,
        )
        .unwrap();
    let w2 = ui.rect("readout").unwrap().w;

    assert!(
        (w1 - w2).abs() < 0.01 && w1 > 20.0,
        "reserved width should be locked: w1={w1} w2={w2}"
    );
}

#[test]
fn cq_clamp_grid_track_justify_baseline_and_ux_wiring() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(400.0, 200.0);

    // cq skips Fit parent and resolves against 200px definite grandparent; Clamp clamps pct
    let tree = col![
        row![
            block(cq(50.0), 20.0).id("cq_box"),
            block(clamp_len(30.0, 50.0, 80.0), 20.0).id("clamp_box"),
        ]
        .w(Len::Fit),
        row![
            text("Big").text_size(24.0).id("t_big"),
            text("Sm").text_size(12.0).id("t_sm"),
        ]
        .baseline()
        .w(300.0)
        .justify(Justify::SpaceEvenly),
        grid!(3;
            block(Len::Fill, 20.0).id("g0"),
            block(Len::Fill, 20.0).id("g1"),
            block(Len::Fill, 20.0).id("g2"),
        )
        .grid_tracks([GridTrack::Px(50.0), GridTrack::Fr(1.0), GridTrack::Fr(2.0)])
        .w(200.0)
        .gap(0.0),
    ]
    .w(200.0);

    let _ = ui.frame(tree, Some(vp), Input::default(), 0.016).unwrap();
    assert!((ui.rect("cq_box").unwrap().w - 100.0).abs() < 0.5);
    assert!((ui.rect("clamp_box").unwrap().w - 80.0).abs() < 0.5);
    assert!(
        ui.rect("t_sm").unwrap().y > ui.rect("t_big").unwrap().y,
        "baseline should push small text down"
    );
    assert!((ui.rect("g0").unwrap().w - 50.0).abs() < 0.5);
    assert!((ui.rect("g1").unwrap().w - 50.0).abs() < 0.5);
    assert!((ui.rect("g2").unwrap().w - 100.0).abs() < 0.5);

    // TooltipController delay + dialog dismiss
    let mut dlg_open = true;
    let build = |ui: &mut Ui, open: bool| {
        stack![
            col![
                block(52.0, 60.0)
                    .focusable()
                    .id("freq")
                    .tip("Center Frequency")
            ],
            dialog(ui, "dlg", "Confirm", open, text("Body")),
        ]
    };
    let t = build(&mut ui, false);
    let _ = ui.frame(t, Some(vp), Input::default(), 0.016).unwrap();

    // Hover knob for 200ms -> no tooltip yet; another 250ms -> tooltip quad+text in scene
    let kr = ui.rect("freq").unwrap();
    let kp = Vec2::new(kr.x + 10.0, kr.y + 10.0);
    let t = build(&mut ui, false);
    assert!(
        ui.frame(t, Some(vp), ptr_move(kp), 0.20)
            .unwrap()
            .tip
            .is_none()
    );
    let t = build(&mut ui, false);
    let f2 = ui.frame(t, Some(vp), ptr_move(kp), 0.25).unwrap();
    assert_eq!(
        f2.tip.as_ref().map(|(s, _)| s.as_str()),
        Some("Center Frequency")
    );
    assert!(
        f2.scene
            .commands
            .iter()
            .any(|c| matches!(c, PaintCmd::Text { text, .. } if text == "Center Frequency"))
    );

    // Dialog Escape dismiss
    let t = build(&mut ui, dlg_open);
    let _ = ui.frame(t, Some(vp), Input::default(), 0.016).unwrap();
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
    let _ = build(&mut ui, dlg_open);
    if ui.dialog_dismissed("dlg") {
        dlg_open = false;
    }
    assert!(!dlg_open, "Escape should dismiss open dialog");
}
