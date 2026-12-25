//! Wave-7 regression tests for `crates/morf`.

use morf::prelude::*;
use morf::raw::Focus as _;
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
fn idle_animation_tick_preserves_hovered_and_last_pointer() {
    struct AnimView {
        hovered_on_tick: bool,
    }
    impl View for AnimView {
        fn build(&mut self, ui: &mut Ui) -> El {
            self.hovered_on_tick = ui.hovered("btn");
            ui.request_frame();
            col![block(80.0, 30.0).focusable().id("btn")].pad(10.0)
        }
        fn wants_frame(&self) -> bool {
            true
        }
    }

    let mut drv = Driver::new(
        AnimView {
            hovered_on_tick: false,
        },
        Ui::new(Look::StudioDark),
        Size::new(200.0, 100.0),
        1.0,
    );
    assert!(drv.advance(0.016).is_some());

    drv.push_input(Input::from(PointerInput {
        pos: Some(Vec2::new(30.0, 25.0)),
        ..PointerInput::default()
    }));
    assert!(drv.advance(0.016).is_some());
    assert!(drv.view().hovered_on_tick);
    assert_eq!(drv.ui().last_pointer(), Some(Vec2::new(30.0, 25.0)));

    // Idle animation tick (no pending input pushed) must preserve hovered & last_pointer
    assert!(drv.advance(0.016).is_some());
    assert!(
        drv.view().hovered_on_tick,
        "idle animation tick wiped hovered state"
    );
    assert_eq!(drv.ui().last_pointer(), Some(Vec2::new(30.0, 25.0)));
}

#[test]
fn initial_click_after_pointer_move_has_zero_drag_delta() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(200.0, 100.0);

    let target = || col![block(52.0, 60.0).focusable().id("k")].pad(10.0);
    ui.begin_frame(Input::default(), vp, 0.016);
    let r = target();
    let _ = ui.end_frame(r);

    ui.begin_frame(
        Input::from(PointerInput {
            pos: Some(Vec2::new(0.0, 0.0)),
            ..PointerInput::default()
        }),
        vp,
        0.016,
    );
    let _ = ui.end_frame(target());

    let kr = ui.rect("k").unwrap();
    let press_pos = Vec2::new(kr.x + kr.w * 0.5, kr.y + kr.h * 0.5);
    let (down, _) = click_at(press_pos);
    ui.begin_frame(down, vp, 0.016);
    assert!(ui.active("k"));
    assert_eq!(
        ui.drag_delta_px("k"),
        Vec2::ZERO,
        "initial press frame produced phantom drag jump"
    );
    let _ = ui.end_frame(target());

    ui.begin_frame(
        Input::from(PointerInput {
            pos: Some(Vec2::new(press_pos.x, press_pos.y - 16.0)),
            down: Buttons::PRIMARY,
            ..PointerInput::default()
        }),
        vp,
        0.016,
    );
    assert_eq!(ui.drag_delta_px("k"), Vec2::new(0.0, -16.0));
    let _ = ui.end_frame(target());
}

#[test]
fn software_renderer_draws_fallback_bitmap_text_when_font_is_none() {
    let mut ui = Ui::new(Look::StudioDark);
    let root = col![
        text("OK")
            .text_size(16.0)
            .fill(Color::from_rgb8(255, 255, 255))
    ]
    .pad(8.0);
    let frame = ui
        .frame(root, Some(Size::new(80.0, 40.0)), Input::default(), 0.016)
        .unwrap();

    let mut pm = Pixmap::new(80, 40);
    let mut r = SoftwareRenderer::new(80, 40);
    r.set_clear_color(Color::from_rgb8(0, 0, 0));
    r.render_scene(frame.scene, &mut pm);

    let lit = (0..40)
        .flat_map(|y| (0..80).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let p = pm.pixel(x, y);
            p[0] > 100 && p[1] > 100 && p[2] > 100
        })
        .count();
    assert!(
        lit >= 20,
        "expected visible fallback bitmap glyphs for 'OK', got only {lit} lit pixels"
    );
}

#[test]
fn open_popover_does_not_shift_siblings() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(300.0, 200.0);

    let closed_root = row![
        block(40.0, 20.0).id("a"),
        popover(&mut ui, "pop", false, block(120.0, 80.0)),
        block(40.0, 20.0).id("b"),
    ]
    .gap(8.0);
    let _ = ui
        .frame(closed_root, Some(vp), Input::default(), 0.016)
        .unwrap();
    let b_closed = ui.rect("b").unwrap();

    let open_root = row![
        block(40.0, 20.0).id("a"),
        popover(&mut ui, "pop", true, block(120.0, 80.0)),
        block(40.0, 20.0).id("b"),
    ]
    .gap(8.0);
    let _ = ui
        .frame(open_root, Some(vp), Input::default(), 0.016)
        .unwrap();
    let b_open = ui.rect("b").unwrap();

    assert!(
        (b_closed.x - 48.0).abs() < 1e-3,
        "closed popover shifted sibling 'b' to x={}",
        b_closed.x
    );
    assert!(
        (b_open.x - b_closed.x).abs() < 1e-3,
        "toggling popover shifted sibling 'b': closed={} open={}",
        b_closed.x,
        b_open.x
    );
    assert!((b_open.y - b_closed.y).abs() < 1e-3);
}

#[test]
fn layout_precision_frozen_flex_nan_guard_clip_and_overlay_wheel() {
    let mut ui = Ui::new(Look::StudioDark);
    let vp = Size::new(200.0, 200.0);

    // 1. Iterative frozen-item redistribution: A hits max_w(30), remaining 70 goes to B
    let flex_root = row![
        block(0.0, 20.0).basis(0.0).grow(1.0).max_w(30.0).id("fa"),
        block(0.0, 20.0).basis(0.0).grow(1.0).id("fb"),
    ]
    .w(100.0);
    let _ = ui
        .frame(flex_root, Some(vp), Input::default(), 0.016)
        .unwrap();
    assert!((ui.rect("fa").unwrap().w - 30.0).abs() < 1e-3);
    assert!((ui.rect("fb").unwrap().w - 70.0).abs() < 1e-3);

    // 2. NaN & negative sanitization never panics or yields negative dims
    let nan_root = row![block(f32::NAN, -10.0).min_w(-5.0).max_w(f32::NAN).id("nan")]
        .gap(-4.0)
        .pad(-3.0);
    let _ = ui
        .frame(nan_root, Some(vp), Input::default(), 0.016)
        .unwrap();
    let nr = ui.rect("nan").unwrap();
    assert!(nr.w.is_finite() && nr.w >= 0.0 && nr.h.is_finite() && nr.h >= 0.0);

    // 3. Clipped hit-test & wheel_over blocked by overlay
    let clip_and_ov = stack![
        row![block(100.0, 40.0).id("clipped_btn")]
            .size(40.0, 40.0)
            .clip(),
        popover(&mut ui, "ov", true, block(30.0, 30.0)),
    ];
    let _ = ui
        .frame(clip_and_ov, Some(vp), Input::default(), 0.016)
        .unwrap();
    // Point (60, 20) is outside clip (40x40) so clipped_btn must NOT be hovered
    let mut clipped_wheel = Input::from(PointerInput {
        pos: Some(Vec2::new(60.0, 20.0)),
        ..PointerInput::default()
    });
    clipped_wheel.wheel = Vec2::new(0.0, -2.0);
    ui.begin_frame(clipped_wheel, vp, 0.016);
    assert!(!ui.hovered("clipped_btn"));
    assert_eq!(
        ui.wheel_over("clipped_btn"),
        Vec2::ZERO,
        "wheel_over must respect ancestor clip"
    );
    // Point (15, 15) is covered by overlay "ov" so wheel_over("clipped_btn") must be ZERO
    let mut winp = Input::from(PointerInput {
        pos: Some(Vec2::new(15.0, 15.0)),
        ..PointerInput::default()
    });
    winp.wheel = Vec2::new(0.0, -3.0);
    ui.begin_frame(winp, vp, 0.016);
    assert_eq!(ui.wheel_over("clipped_btn"), Vec2::ZERO);
}
