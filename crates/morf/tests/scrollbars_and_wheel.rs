use morf::raw::Focus as _;
use std::cell::Cell;
use std::rc::Rc;

use morf::InputState;
use morf::prelude::*;
use morf::raw::*;

fn ptr_move(x: f32, y: f32) -> Input {
    Input::from(PointerInput {
        pos: Some(Vec2::new(x, y)),
        ..PointerInput::default()
    })
}

fn ptr_press(x: f32, y: f32) -> Input {
    Input::from(PointerInput {
        pos: Some(Vec2::new(x, y)),
        down: Buttons::PRIMARY,
        pressed: Some(Button::Primary),
        ..PointerInput::default()
    })
}

fn ptr_drag(x: f32, y: f32) -> Input {
    Input::from(PointerInput {
        pos: Some(Vec2::new(x, y)),
        down: Buttons::PRIMARY,
        ..PointerInput::default()
    })
}

fn ptr_release(x: f32, y: f32) -> Input {
    Input::from(PointerInput {
        pos: Some(Vec2::new(x, y)),
        released: Some(Button::Primary),
        ..PointerInput::default()
    })
}

fn wheel_at(x: f32, y: f32, dx: f32, dy: f32, mods: Mods) -> Input {
    Input {
        pointer: PointerInput {
            pos: Some(Vec2::new(x, y)),
            mods,
            ..PointerInput::default()
        },
        wheel: Vec2::new(dx, dy),
        ..Input::default()
    }
}

#[test]
fn vertical_scrollbar_drag_track_click_and_blocks_underlying_items() {
    let mut ui = Ui::default();
    let vp = Size::new(200.0, 100.0);
    let build = || {
        let items: Vec<El> = (0..10)
            .map(|i| block(200.0, 40.0).id(format!("item-{i}")).focusable())
            .collect();
        col(items).w(200.0).h(100.0).scroll().id("vlist")
    };

    // Frame 0: initial layout (content_h = 400, inner_h = 100, max_y = 300, thumb_h = 25, travel = 75).
    ui.begin_frame(Input::default(), vp, 0.016);
    let frame = ui.end_frame(build());
    let idle_thumb = frame
        .scene
        .commands
        .iter()
        .rev()
        .find_map(|c| match c {
            PaintCmd::Quad { rect, .. } if (rect.w - 4.0).abs() < 0.01 => Some(*rect),
            _ => None,
        })
        .expect("idle vertical scrollbar thumb should paint at 4px width");
    assert!(
        (idle_thumb.h - 25.0).abs() < 0.1,
        "thumb_h = 100 * (100/400) = 25, got {}",
        idle_thumb.h
    );

    // Hover over scrollbar gutter (x = 195 inside 10px gutter): widens to 6px and suppresses item hover.
    let gen_before_hover = ui.scroll_gen();
    ui.begin_frame(ptr_move(195.0, 10.0), vp, 0.016);
    assert!(
        !ui.hovered("item-0") && !ui.hovered("vlist"),
        "hovering scrollbar gutter must not hover underlying item"
    );
    assert!(
        ui.scroll_gen() > gen_before_hover,
        "hovering scrollbar should bump scroll_gen for visual feedback"
    );
    let frame = ui.end_frame(build());
    assert_eq!(frame.cursor, Cursor::Pointer);
    let hover_thumb = frame
        .scene
        .commands
        .iter()
        .rev()
        .find_map(|c| match c {
            PaintCmd::Quad { rect, .. }
                if (rect.w - 6.0).abs() < 0.01 && (rect.h - 25.0).abs() < 0.1 =>
            {
                Some(*rect)
            }
            _ => None,
        })
        .expect("hovered scrollbar thumb should widen to 6px");
    assert!((hover_thumb.y - 0.0).abs() < 0.1);

    // Press on thumb at (195, 10) and drag down by 37.5px while moving pointer FAR outside gutter (x = 12).
    // travel = 75, max_scroll = 300 => +37.5px drag = +150px scroll (exact 1:1 mapping).
    ui.begin_frame(ptr_press(195.0, 10.0), vp, 0.016);
    assert!(
        !ui.active("item-0") && !ui.active("vlist"),
        "pressing scrollbar must not activate underlying item"
    );
    let _ = ui.end_frame(build());

    ui.begin_frame(ptr_drag(12.0, 47.5), vp, 0.016);
    for i in 0..10 {
        assert!(
            !ui.hovered(format!("item-{i}")),
            "dragging scrollbar outside gutter must not hover item-{i}"
        );
    }
    let _ = ui.end_frame(build());
    assert!(
        (ui.scroll_y("vlist") - 150.0).abs() < 0.25,
        "expected 150.0, got {}",
        ui.scroll_y("vlist")
    );
    assert!((ui.rect("item-0").unwrap().y - (-150.0)).abs() < 0.25);

    // Drag past bottom clamps cleanly to max_y = 300.0.
    ui.begin_frame(ptr_drag(12.0, 500.0), vp, 0.016);
    let _ = ui.end_frame(build());
    assert!((ui.scroll_y("vlist") - 300.0).abs() < 0.25);

    // Release ends drag and does not click any underlying item.
    ui.begin_frame(ptr_release(12.0, 500.0), vp, 0.016);
    for i in 0..10 {
        assert!(
            !ui.clicked(format!("item-{i}")),
            "item-{i} must not be clicked on scrollbar release"
        );
    }
    let _ = ui.end_frame(build());

    // Further pointer motion without button down does not move scroll offset.
    ui.begin_frame(ptr_move(12.0, 20.0), vp, 0.016);
    let _ = ui.end_frame(build());
    assert!((ui.scroll_y("vlist") - 300.0).abs() < 0.25);

    // Track click ABOVE thumb (thumb is at y = 75..100; click at y = 20 inside gutter): jumps upward cleanly.
    let gen_before_track = ui.scroll_gen();
    ui.begin_frame(ptr_press(195.0, 20.0), vp, 0.016);
    assert!(ui.scroll_gen() > gen_before_track);
    let _ = ui.end_frame(build());
    let after_up_jump = ui.scroll_y("vlist");
    assert!(
        after_up_jump < 100.0,
        "track click above thumb should jump upward, got {after_up_jump}"
    );

    ui.begin_frame(ptr_release(195.0, 20.0), vp, 0.016);
    for i in 0..10 {
        assert!(
            !ui.clicked(format!("item-{i}")),
            "track click must never fall through to item-{i}"
        );
    }
    let _ = ui.end_frame(build());

    // Track click BELOW thumb (click at y = 85 inside gutter): jumps downward cleanly.
    ui.begin_frame(ptr_press(195.0, 85.0), vp, 0.016);
    let _ = ui.end_frame(build());
    assert!(
        ui.scroll_y("vlist") > after_up_jump + 100.0,
        "track click below thumb should jump downward"
    );
}

#[test]
fn tiny_scroll_container_clamps_thumb_without_inverting_travel() {
    let mut ui = Ui::default();
    let vp = Size::new(100.0, 12.0); // inner_h = 12 < 16 (min thumb)
    let build = || {
        col([block(100.0, 40.0), block(100.0, 40.0)])
            .w(100.0)
            .h(12.0)
            .scroll()
            .id("tiny")
    };

    ui.begin_frame(Input::default(), vp, 0.016);
    let frame = ui.end_frame(build());
    let thumb = frame
        .scene
        .commands
        .iter()
        .rev()
        .find_map(|c| match c {
            PaintCmd::Quad { rect, .. } if (rect.w - 4.0).abs() < 0.01 => Some(*rect),
            _ => None,
        })
        .expect("tiny container should still render a clamped scrollbar thumb");
    assert!(
        thumb.h <= 12.0 + 0.01,
        "thumb_h must be clamped <= inner_h, got {}",
        thumb.h
    );
    assert!(
        thumb.y >= 0.0 && thumb.y + thumb.h <= 12.01,
        "thumb must stay inside track: {thumb:?}"
    );
}

#[test]
fn horizontal_row_scroll_wheel_x_shift_wheel_and_horizontal_scrollbar() {
    let mut ui = Ui::default();
    let vp = Size::new(200.0, 80.0);
    let build = || {
        let strips: Vec<El> = (0..10)
            .map(|i| block(60.0, 80.0).id(format!("strip-{i}")).focusable())
            .collect();
        row(strips).w(200.0).h(80.0).scroll().id("hrow")
    };

    // Frame 0: content_w = 600, inner_w = 200, max_x = 400.
    // Also verify scrollable Row has 0 horizontal min_size floor (does not force window wider than viewport).
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build());
    assert!(
        ui.min_size().w <= 0.1,
        "scrollable Row min_size.w must not force content width, got {}",
        ui.min_size().w
    );
    assert!((ui.rect("strip-0").unwrap().x - 0.0).abs() < 0.01);

    // Horizontal wheel (wheel.x = +80) scrolls right.
    ui.begin_frame(wheel_at(100.0, 40.0, 80.0, 0.0, Mods::default()), vp, 0.016);
    let _ = ui.end_frame(build());
    assert!((ui.scroll_x("hrow") - 80.0).abs() < 0.01);
    assert!((ui.rect("strip-0").unwrap().x - (-80.0)).abs() < 0.01);

    // Shift + wheel.y (+60) also scrolls horizontal container right.
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    ui.begin_frame(wheel_at(100.0, 40.0, 0.0, 60.0, shift), vp, 0.016);
    let _ = ui.end_frame(build());
    assert!((ui.scroll_x("hrow") - 140.0).abs() < 0.01);

    // Horizontal scrollbar is along bottom edge (y = 70..80 gutter).
    // thumb_w = 200 * (200/600) = 66.6667, travel = 133.3333, thumb_x = (140/400) * 133.3333 = 46.6667..113.3333.
    // Press on horizontal thumb at (70, 76), drag right by +50px even while leaving bottom gutter (y = 5).
    ui.begin_frame(ptr_press(70.0, 76.0), vp, 0.016);
    for i in 0..10 {
        assert!(
            !ui.active(format!("strip-{i}")),
            "pressing horizontal scrollbar must not activate strip-{i}"
        );
    }
    let _ = ui.end_frame(build());

    ui.begin_frame(ptr_drag(120.0, 5.0), vp, 0.016);
    let _ = ui.end_frame(build());
    // delta_x = +50, max_scroll/travel = 400 / 133.3333 = 3.0 => +150 => 140 + 150 = 290.
    assert!(
        (ui.scroll_x("hrow") - 290.0).abs() < 0.5,
        "expected ~290, got {}",
        ui.scroll_x("hrow")
    );

    ui.begin_frame(ptr_release(120.0, 5.0), vp, 0.016);
    for i in 0..10 {
        assert!(
            !ui.clicked(format!("strip-{i}")),
            "horizontal scrollbar interaction must not click strip-{i}"
        );
    }
    let _ = ui.end_frame(build());

    // Track click left of thumb jumps left.
    ui.begin_frame(ptr_press(10.0, 76.0), vp, 0.016);
    let _ = ui.end_frame(build());
    assert!(
        ui.scroll_x("hrow") < 50.0,
        "track click left of thumb should jump left, got {}",
        ui.scroll_x("hrow")
    );
}

#[test]
fn stack_and_block_2d_scroll_with_corner_clearance_and_grid_scroll() {
    let mut ui = Ui::default();
    let vp = Size::new(200.0, 100.0);
    let build_stack = || {
        stack([block(500.0, 400.0).id("canvas-child")])
            .w(200.0)
            .h(100.0)
            .scroll()
            .id("pan2d")
    };

    ui.begin_frame(Input::default(), vp, 0.016);
    let frame = ui.end_frame(build_stack());
    // Both vertical and horizontal thumbs should paint with corner clearance (no overlap).
    let thumbs: Vec<Rect> = frame
        .scene
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCmd::Quad { rect, .. }
                if (rect.w - 4.0).abs() < 0.01 || (rect.h - 4.0).abs() < 0.01 =>
            {
                Some(*rect)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        thumbs.len(),
        2,
        "expected both vertical and horizontal thumbs, got {thumbs:?}"
    );
    let v_thumb = thumbs
        .iter()
        .find(|r| (r.w - 4.0).abs() < 0.01)
        .expect("vertical thumb");
    let h_thumb = thumbs
        .iter()
        .find(|r| (r.h - 4.0).abs() < 0.01)
        .expect("horizontal thumb");
    // Corner clearance ensures vertical track ends by y <= 90 and horizontal track ends by x <= 190.
    assert!(v_thumb.y + v_thumb.h <= 90.1);
    assert!(h_thumb.x + h_thumb.w <= 190.1);

    // 2D wheel scrolls both axes simultaneously.
    ui.begin_frame(
        wheel_at(100.0, 50.0, 75.0, 90.0, Mods::default()),
        vp,
        0.016,
    );
    let _ = ui.end_frame(build_stack());
    assert_eq!(ui.scroll_offset("pan2d"), Vec2::new(75.0, 90.0));
    let child = ui.rect("canvas-child").unwrap();
    assert!((child.x - (-75.0)).abs() < 0.01 && (child.y - (-90.0)).abs() < 0.01);

    // Block with explicit .scroll_both() also scrolls in 2D.
    let mut ui_blk = Ui::default();
    let build_block = || {
        let mut b = block(200.0, 100.0).scroll_both().id("blk2d");
        b.children.push(block(400.0, 300.0).id("blk-child"));
        b
    };
    ui_blk.begin_frame(Input::default(), vp, 0.016);
    let _ = ui_blk.end_frame(build_block());
    ui_blk.begin_frame(wheel_at(50.0, 50.0, 40.0, 60.0, Mods::default()), vp, 0.016);
    let _ = ui_blk.end_frame(build_block());
    assert_eq!(ui_blk.scroll_offset("blk2d"), Vec2::new(40.0, 60.0));

    // Grid with .scroll() scrolls vertically.
    let mut ui_grid = Ui::default();
    let build_grid = || {
        let cells: Vec<El> = (0..12)
            .map(|i| block(80.0, 40.0).id(format!("cell-{i}")))
            .collect();
        grid(2, cells).w(200.0).h(100.0).scroll().id("gscroll")
    };
    ui_grid.begin_frame(Input::default(), vp, 0.016);
    let _ = ui_grid.end_frame(build_grid());
    ui_grid.begin_frame(wheel_at(50.0, 50.0, 0.0, 50.0, Mods::default()), vp, 0.016);
    let _ = ui_grid.end_frame(build_grid());
    assert!((ui_grid.scroll_y("gscroll") - 50.0).abs() < 0.01);
    assert!((ui_grid.rect("cell-0").unwrap().y - (-50.0)).abs() < 0.01);
}

#[test]
fn nested_scroll_wheel_chaining_and_conditional_scroll_gen() {
    let mut ui = Ui::default();
    let vp = Size::new(220.0, 200.0);
    let build = |ui: &mut Ui| {
        // Inner scrollable list: viewport 80px, content 160px => max_y = 80.
        let inner = ui.memo(1, 1u64, |_| {
            col((0..4).map(|_| block(180.0, 40.0)))
                .w(180.0)
                .h(80.0)
                .scroll()
                .id("inner")
        });
        // Inner unscrollable list: viewport 60px, content 40px => max_y = 0.
        let inner_fit = col([block(180.0, 40.0)])
            .w(180.0)
            .h(60.0)
            .scroll()
            .id("inner-fit");
        // Inner horizontal row: viewport 180px, content 360px => max_x = 180, scroll_y = false.
        let inner_h = row((0..6).map(|_| block(60.0, 40.0)))
            .w(180.0)
            .h(40.0)
            .scroll()
            .id("inner-h");
        // Outer vertical scroll: viewport 200px, total content = 80 + 60 + 40 + 300 = 480 => max_y = 280.
        col([inner, inner_fit, inner_h, block(180.0, 300.0)])
            .w(220.0)
            .h(200.0)
            .scroll()
            .id("outer")
    };

    ui.begin_frame(Input::default(), vp, 0.016);
    let tree = build(&mut ui);
    let _ = ui.end_frame(tree);

    // 1. No-op wheel UP at offset 0.0 must NOT bump scroll_gen.
    let gen0 = ui.scroll_gen();
    ui.begin_frame(wheel_at(50.0, 40.0, 0.0, -40.0, Mods::default()), vp, 0.016);
    assert_eq!(
        ui.scroll_gen(),
        gen0,
        "no-op wheel at top boundary must not bump scroll_gen"
    );
    let tree = build(&mut ui);
    let _ = ui.end_frame(tree);

    // 2. Wheel DOWN over unscrollable inner-fit (y = 80..140) chains directly to outer.
    ui.begin_frame(wheel_at(50.0, 100.0, 0.0, 20.0, Mods::default()), vp, 0.016);
    let tree = build(&mut ui);
    let _ = ui.end_frame(tree);
    assert_eq!(ui.scroll_y("inner-fit"), 0.0);
    assert!((ui.scroll_y("outer") - 20.0).abs() < 0.01);

    // Reset outer to 0 for clean chaining math.
    ui.reset_scroll("outer");
    ui.begin_frame(Input::default(), vp, 0.016);
    let tree = build(&mut ui);
    let _ = ui.end_frame(tree);

    // 3. Wheel DOWN +50 over inner (y = 0..80): inner consumes all 50, outer stays 0.
    ui.begin_frame(wheel_at(50.0, 40.0, 0.0, 50.0, Mods::default()), vp, 0.016);
    let tree = build(&mut ui);
    let _ = ui.end_frame(tree);
    assert!((ui.scroll_y("inner") - 50.0).abs() < 0.01);
    assert_eq!(ui.scroll_y("outer"), 0.0);

    // 4. Wheel DOWN +60 over inner (only 30 remaining before inner max_y = 80):
    //    inner consumes 30 (50 -> 80) and chains remaining 30 to outer (0 -> 30)!
    ui.begin_frame(wheel_at(50.0, 40.0, 0.0, 60.0, Mods::default()), vp, 0.016);
    let tree = build(&mut ui);
    let _ = ui.end_frame(tree);
    assert!((ui.scroll_y("inner") - 80.0).abs() < 0.01);
    assert!((ui.scroll_y("outer") - 30.0).abs() < 0.01);

    // 5. Vertical wheel over inner horizontal Row (y = 140..180 shifted by -30 -> 110..150) chains to outer!
    ui.begin_frame(wheel_at(50.0, 125.0, 0.0, 25.0, Mods::default()), vp, 0.016);
    let tree = build(&mut ui);
    let _ = ui.end_frame(tree);
    assert_eq!(ui.scroll_x("inner-h"), 0.0);
    assert!((ui.scroll_y("outer") - 55.0).abs() < 0.01);

    // 6. Horizontal wheel over inner horizontal Row scrolls inner-h without moving outer.
    ui.begin_frame(wheel_at(50.0, 100.0, 45.0, 0.0, Mods::default()), vp, 0.016);
    let tree = build(&mut ui);
    let _ = ui.end_frame(tree);
    assert!((ui.scroll_x("inner-h") - 45.0).abs() < 0.01);
    assert!((ui.scroll_y("outer") - 55.0).abs() < 0.01);

    // 7. Wheel DOWN when both inner and outer are maxed must NOT bump scroll_gen.
    ui.set_scroll_y("outer", 280.0);
    ui.begin_frame(Input::default(), vp, 0.016);
    let tree = build(&mut ui);
    let _ = ui.end_frame(tree);
    let gen_at_bottom = ui.scroll_gen();
    ui.begin_frame(wheel_at(50.0, 10.0, 0.0, 100.0, Mods::default()), vp, 0.016);
    assert_eq!(
        ui.scroll_gen(),
        gen_at_bottom,
        "no-op wheel at bottom boundary must not bump scroll_gen"
    );
}

#[test]
fn driver_coalesces_wheel_events_and_preserves_refresh_rate_pacing() {
    struct WheelView {
        builds: Rc<Cell<u32>>,
    }
    impl View for WheelView {
        fn build(&mut self, _ui: &mut Ui) -> El {
            self.builds.set(self.builds.get() + 1);
            col((0..20).map(|_| block(180.0, 30.0)))
                .w(200.0)
                .h(100.0)
                .scroll()
                .id("list")
        }
    }

    let builds = Rc::new(Cell::new(0));
    let mut driver = Driver::new(
        WheelView {
            builds: Rc::clone(&builds),
        },
        Ui::default(),
        Size::new(200.0, 100.0),
        1.0,
    );
    // Initial frame.
    assert!(driver.advance(0.016).is_some());
    assert_eq!(builds.get(), 1);

    // Push 6 pure wheel events (plus an intervening same-position hover) before advancing.
    let mut st = InputState {
        pos: Some(Vec2::new(50.0, 50.0)),
        ..InputState::default()
    };
    for i in 0..6 {
        driver.push_input(st.wheel(Vec2::new(0.0, 10.0), Mods::default()));
        if i == 2 {
            driver.push_input(st.moved(Vec2::new(50.0, 50.0), Mods::default()));
        }
        assert!(
            !driver.has_discrete_input(),
            "pure wheel stream must not be treated as discrete input (preserves refresh-rate pacing)"
        );
    }

    assert!(driver.advance(0.016).is_some());
    assert_eq!(
        builds.get(),
        2,
        "6 coalesced wheel events must run exactly ONE build+layout+emit pass"
    );
    assert!(
        (driver.ui().scroll_y("list") - 60.0).abs() < 0.01,
        "coalesced wheel delta must equal sum (60.0)"
    );

    // Different modifiers (plain wheel then Shift+wheel) must NOT be merged into one event.
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    driver.push_input(st.wheel(Vec2::new(0.0, 15.0), Mods::default()));
    driver.push_input(st.wheel(Vec2::new(0.0, 20.0), shift));
    assert!(!driver.has_discrete_input());
    assert!(driver.advance(0.016).is_some());
    assert_eq!(
        builds.get(),
        4,
        "wheel events with distinct modifiers must stay separate"
    );
    assert!(
        (driver.ui().scroll_y("list") - 75.0).abs() < 0.01,
        "only non-shifted +15 scrolled vertical list"
    );

    // Discrete click still triggers has_discrete_input() == true.
    driver.push_input(st.button(
        Button::Primary,
        true,
        Vec2::new(50.0, 50.0),
        Mods::default(),
    ));
    assert!(
        driver.has_discrete_input(),
        "primary click must still be discrete"
    );
}

#[test]
fn deferred_reveal_on_grow_and_post_layout_clamp_writeback_on_shrink() {
    let mut ui = Ui::default();
    let vp = Size::new(200.0, 100.0);
    let build = |count: usize, key: &str| {
        let items: Vec<El> = (0..count)
            .map(|i| block(180.0, 30.0).id(format!("row-{i}")))
            .collect();
        col(items)
            .w(200.0)
            .h(100.0)
            .scroll()
            .scroll_key(key)
            .id("vlist")
    };

    // Start with small list (2 items = 60px <= 100px viewport => previous max_y = 0).
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build(2, "lib-small"));
    assert_eq!(ui.scroll_y("vlist"), 0.0);

    // Switch to large list (20 items = 600px => max_y = 500) AND programmatically reveal offset 320
    // BEFORE layout runs (simulating virtualized list reveal on library switch).
    ui.begin_frame(Input::default(), vp, 0.016);
    ui.set_scroll_y("vlist", 320.0);
    let _ = ui.end_frame(build(20, "lib-large"));
    assert!(
        (ui.scroll_y("vlist") - 320.0).abs() < 0.01,
        "set_scroll_y before content grows must not be clamped to stale previous-frame max_y (0.0), got {}",
        ui.scroll_y("vlist")
    );
    assert!((ui.rect("row-0").unwrap().y - (-320.0)).abs() < 0.01);

    // Now shrink list (e.g. search/filter reduces 20 items to 5 items = 150px => max_y = 50).
    // Layout must write back the clamped offset (50.0) into scroll_offsets and bump scroll_gen.
    let gen_before_shrink = ui.scroll_gen();
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build(5, "lib-large"));
    assert!(
        (ui.scroll_y("vlist") - 50.0).abs() < 0.01,
        "shrinking content must write back clamped scroll_y (50.0), got {}",
        ui.scroll_y("vlist")
    );
    assert!(
        ui.scroll_gen() > gen_before_shrink,
        "clamping write-back must bump scroll_gen"
    );

    // Shrink further to 2 items (60px <= 100px => max_y = 0): scroll_y must clamp back to 0.0.
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build(2, "lib-large"));
    assert_eq!(
        ui.scroll_y("vlist"),
        0.0,
        "shrinking below viewport must write back scroll_y = 0.0"
    );

    // Verify Driver schedules exactly one follow-up frame when a virtualized list's scroll offset is clamped on shrink.
    struct ShrinkView {
        count: usize,
        last_seen_scroll_y: f32,
    }
    impl View for ShrinkView {
        fn build(&mut self, ui: &mut Ui) -> El {
            self.last_seen_scroll_y = ui.scroll_y("list");
            col((0..self.count).map(|_| block(180.0, 30.0)))
                .w(200.0)
                .h(100.0)
                .scroll()
                .id("list")
        }
    }
    let mut driver = Driver::new(
        ShrinkView {
            count: 20,
            last_seen_scroll_y: 0.0,
        },
        Ui::default(),
        vp,
        1.0,
    );
    assert!(driver.advance(0.016).is_some());
    driver.ui_mut().set_scroll_y("list", 400.0);
    driver.mark_dirty();
    assert!(driver.advance(0.016).is_some());
    assert!((driver.view().last_seen_scroll_y - 400.0).abs() < 0.01);

    // Filter shrinks list to 2 items.
    driver.view_mut().count = 2;
    driver.mark_dirty();
    assert!(driver.advance(0.016).is_some());
    assert_eq!(driver.ui().scroll_y("list"), 0.0);
    assert!(
        driver.wants_frame(),
        "Driver must schedule a rebuild frame after clamping write-back"
    );
    assert!(driver.advance(0.016).is_some());
    assert_eq!(
        driver.view().last_seen_scroll_y,
        0.0,
        "follow-up build observes clamped scroll_y = 0.0"
    );
    assert!(
        !driver.wants_frame(),
        "Driver settles to idle after one clamped rebuild"
    );
}

#[test]
fn overlay_blocks_base_layer_scrollbar_hover_cursor_and_clicks() {
    let vp = Size::new(240.0, 140.0);
    let mut ui = Ui::default();
    let build = || {
        stack([
            col((0..16).map(|_| block(180.0, 24.0)))
                .w(200.0)
                .h(120.0)
                .scroll()
                .id("base-list"),
            // Unnamed overlay covering the scrollbar gutter on the right edge of base-list.
            block(80.0, 100.0).overlay_at(150.0, 10.0),
        ])
    };

    // Frame 1: establish layout & overlay rect.
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build());
    assert_eq!(ui.scroll_y("base-list"), 0.0);

    // Move over the scrollbar gutter where it is covered by the unnamed overlay (x=196, y=60).
    ui.begin_frame(ptr_move(196.0, 60.0), vp, 0.016);
    let frame = ui.end_frame(build());
    assert_eq!(
        frame.cursor,
        Cursor::Default,
        "overlay must prevent base-layer scrollbar from setting Pointer cursor"
    );

    // Click inside the overlay right above the base-layer scrollbar track — must NOT scroll.
    ui.begin_frame(ptr_press(196.0, 90.0), vp, 0.016);
    let _ = ui.end_frame(build());
    ui.begin_frame(ptr_release(196.0, 90.0), vp, 0.016);
    let _ = ui.end_frame(build());
    assert_eq!(
        ui.scroll_y("base-list"),
        0.0,
        "click on overlay must not steal into underlying base-layer scrollbar"
    );
}

#[test]
fn zoomed_driver_wakes_on_scrollbar_hover_when_still() {
    struct StillScrollView;
    impl View for StillScrollView {
        fn build(&mut self, _ui: &mut Ui) -> El {
            col((0..20).map(|_| block(180.0, 24.0)))
                .w(200.0)
                .h(120.0)
                .scroll()
                .id("zoomed-list")
        }
        fn still(&self, _ui: &Ui) -> bool {
            true
        }
        fn user_scale_override(&self) -> Option<f32> {
            Some(2.0)
        }
    }

    // Physical viewport 400x240 at zoom=2.0 -> logical 200x120; scrollbar gutter is at logical x in [190, 200],
    // which is physical x in [380, 400].
    let mut driver = Driver::new(StillScrollView, Ui::default(), Size::new(400.0, 240.0), 2.0);
    assert!(driver.advance(0.016).is_some());
    assert!(driver.advance(0.016).is_none(), "idle view must skip frame");

    // Hover at physical (392, 60) -> logical (196, 30), directly on the zoomed scrollbar gutter.
    let mut hover = Input::default();
    hover.pointer.pos = Some(Vec2::new(392.0, 60.0));
    driver.push_input(hover);
    let frame = driver.advance(0.016);
    assert!(
        frame.is_some(),
        "zoomed pure-hover fast-path must wake when entering scrollbar gutter"
    );
    assert_eq!(frame.unwrap().cursor, Cursor::Pointer);
}

#[test]
fn hover_only_on_target_change_skips_intra_widget_moves_but_wakes_on_enter_leave_cursor_and_tip() {
    struct TargetHoverView {
        builds: usize,
    }
    impl View for TargetHoverView {
        fn build(&mut self, _ui: &mut Ui) -> El {
            self.builds += 1;
            col![
                block(100.0, 40.0)
                    .fixed()
                    .cursor(Cursor::Pointer)
                    .tip("Save")
                    .id("btn"),
                block(100.0, 40.0).fixed().id("plain"),
            ]
        }
        fn hover_only_on_target_change(&self, _ui: &Ui) -> bool {
            true
        }
    }

    let mut driver = Driver::new(
        TargetHoverView { builds: 0 },
        Ui::default(),
        Size::new(240.0, 160.0),
        1.0,
    );
    assert!(driver.advance(0.016).is_some());
    let builds_0 = driver.view().builds;

    // Move inside empty background twice -> must skip both frames.
    for x in [200.0, 210.0] {
        let mut mv = Input::default();
        mv.pointer.pos = Some(Vec2::new(x, 120.0));
        driver.push_input(mv);
        assert!(
            driver.advance(0.016).is_none(),
            "intra-background move must skip rebuild"
        );
    }
    assert_eq!(driver.view().builds, builds_0);

    // Enter `"plain"` (no tip, default cursor, named id) -> must wake once to update hover highlight.
    let mut enter_plain = Input::default();
    enter_plain.pointer.pos = Some(Vec2::new(20.0, 60.0));
    driver.push_input(enter_plain);
    assert!(
        driver.advance(0.016).is_some(),
        "entering named widget must wake"
    );
    let builds_1 = driver.view().builds;

    // Move within `"plain"` -> same hovered id, same cursor, no tip -> must skip rebuild.
    let mut inside_plain = Input::default();
    inside_plain.pointer.pos = Some(Vec2::new(40.0, 65.0));
    driver.push_input(inside_plain);
    assert!(
        driver.advance(0.016).is_none(),
        "intra-widget move must skip rebuild"
    );
    assert_eq!(driver.view().builds, builds_1);

    // Enter `"btn"` (pointer cursor + tooltip) -> must wake and set Cursor::Pointer.
    let mut enter_btn = Input::default();
    enter_btn.pointer.pos = Some(Vec2::new(20.0, 20.0));
    driver.push_input(enter_btn);
    let f = driver
        .advance(0.016)
        .expect("entering button with cursor+tip must wake");
    assert_eq!(f.cursor, Cursor::Pointer);

    // Leave `"btn"` to empty background -> must wake and restore Cursor::Default.
    let mut leave = Input::default();
    leave.pointer.pos = Some(Vec2::new(220.0, 140.0));
    driver.push_input(leave);
    let f = driver.advance(0.016).expect("leaving button must wake");
    assert_eq!(f.cursor, Cursor::Default);
}

#[test]
fn default_view_skips_50_intra_target_pointer_moves_and_wakes_on_cross_or_drag() {
    struct StaticView {
        builds: usize,
    }
    impl View for StaticView {
        fn build(&mut self, _ui: &mut Ui) -> El {
            self.builds += 1;
            col![
                block(100.0, 40.0).fixed().id("btn"),
                block(100.0, 40.0).fixed().id("other"),
            ]
        }
    }

    let mut driver = Driver::new(
        StaticView { builds: 0 },
        Ui::default(),
        Size::new(240.0, 160.0),
        1.0,
    );
    assert!(driver.advance(0.016).is_some());

    // Enter `"btn"` -> must rebuild once.
    let mut enter = Input::default();
    enter.pointer.pos = Some(Vec2::new(20.0, 20.0));
    driver.push_input(enter);
    assert!(driver.advance(0.016).is_some());
    let builds_entered = driver.view().builds;

    // 50 intra-target pointer moves inside `"btn"` -> 0 rebuilds.
    for i in 0..50 {
        let mut mv = Input::default();
        mv.pointer.pos = Some(Vec2::new(20.0 + (i % 50) as f32, 10.0 + (i % 20) as f32));
        driver.push_input(mv);
        assert!(
            driver.advance(0.016).is_none(),
            "move {i} inside same hovered button must skip rebuild"
        );
    }
    assert_eq!(driver.view().builds, builds_entered);

    // Crossing into `"other"` -> immediate rebuild.
    let mut cross = Input::default();
    cross.pointer.pos = Some(Vec2::new(20.0, 60.0));
    driver.push_input(cross);
    assert!(
        driver.advance(0.016).is_some(),
        "crossing into another target must rebuild"
    );
    let builds_crossed = driver.view().builds;

    // Press and drag inside `"other"` -> immediate rebuild.
    let mut press = Input::default();
    press.pointer.pos = Some(Vec2::new(20.0, 60.0));
    press.pointer.down = Buttons {
        primary: true,
        ..Buttons::default()
    };
    press.pointer.pressed = Some(morf::Button::Primary);
    driver.push_input(press);
    assert!(driver.advance(0.016).is_some());
    let builds_pressed = driver.view().builds;

    let mut drag = Input::default();
    drag.pointer.pos = Some(Vec2::new(35.0, 65.0));
    drag.pointer.down = Buttons {
        primary: true,
        ..Buttons::default()
    };
    driver.push_input(drag);
    assert!(
        driver.advance(0.016).is_some(),
        "active drag must rebuild immediately"
    );
    assert!(driver.view().builds > builds_crossed && driver.view().builds > builds_pressed);

    // A view that reads `local_pos` opts into coordinate tracking and still rebuilds on intra-target moves.
    struct CoordReaderView {
        builds: usize,
    }
    impl View for CoordReaderView {
        fn build(&mut self, ui: &mut Ui) -> El {
            self.builds += 1;
            let _ = ui.local_pos("canvas");
            block(100.0, 40.0).fixed().id("canvas")
        }
    }
    let mut coord_driver = Driver::new(
        CoordReaderView { builds: 0 },
        Ui::default(),
        Size::new(200.0, 100.0),
        1.0,
    );
    assert!(coord_driver.advance(0.016).is_some());
    let mut mv1 = Input::default();
    mv1.pointer.pos = Some(Vec2::new(10.0, 10.0));
    coord_driver.push_input(mv1);
    assert!(coord_driver.advance(0.016).is_some());
    let b1 = coord_driver.view().builds;
    let mut mv2 = Input::default();
    mv2.pointer.pos = Some(Vec2::new(25.0, 15.0));
    coord_driver.push_input(mv2);
    assert!(
        coord_driver.advance(0.016).is_some(),
        "coordinate consumer must still rebuild on intra-target move"
    );
    assert_eq!(coord_driver.view().builds, b1 + 1);

    // Regression: after skipped intra-target moves, last_pointer holds the latest coordinate.
    let mut skipped_end = Input::default();
    skipped_end.pointer.pos = Some(Vec2::new(73.0, 29.0));
    driver.push_input(skipped_end);
    // Lift button first so this is a pure hover move over `"other"`.
    let mut release = Input::default();
    release.pointer.pos = Some(Vec2::new(35.0, 65.0));
    release.pointer.released = Some(morf::Button::Primary);
    driver.push_input(release);
    assert!(driver.advance(0.016).is_some());
    let mut mv_a = Input::default();
    mv_a.pointer.pos = Some(Vec2::new(62.0, 68.0));
    driver.push_input(mv_a);
    assert!(driver.advance(0.016).is_none());
    let mut mv_b = Input::default();
    mv_b.pointer.pos = Some(Vec2::new(81.0, 72.0));
    driver.push_input(mv_b);
    assert!(driver.advance(0.016).is_none());
    assert_eq!(
        driver.ui().last_pointer(),
        Some(Vec2::new(81.0, 72.0)),
        "skip_hover must still keep last_pointer updated to latest coordinate"
    );

    // Regression: reuse_root (e.g. from resize/layout check without View::build) must preserve pointer_pos_read.
    let mut coord_drv2 = Driver::new(
        CoordReaderView { builds: 0 },
        Ui::default(),
        Size::new(200.0, 100.0),
        1.0,
    );
    assert!(coord_drv2.advance(0.016).is_some());
    // Trigger a layout-only resize (`dirty_layout = true`, `dirty_build = false`) to exercise
    // `reuse_root` directly, then verify an intra-target move still wakes the coordinate consumer.
    coord_drv2.resize(220.0, 100.0, 1.0);
    assert!(coord_drv2.advance(0.016).is_some());
    let mut enter_c = Input::default();
    enter_c.pointer.pos = Some(Vec2::new(12.0, 12.0));
    coord_drv2.push_input(enter_c);
    assert!(coord_drv2.advance(0.016).is_some());
    let b_before = coord_drv2.view().builds;
    let mut inside_c = Input::default();
    inside_c.pointer.pos = Some(Vec2::new(40.0, 20.0));
    coord_drv2.push_input(inside_c);
    assert!(
        coord_drv2.advance(0.016).is_some(),
        "coord consumer must keep receiving intra-target moves after resize/reuse_root"
    );
    assert_eq!(coord_drv2.view().builds, b_before + 1);
}

#[test]
fn plain_vertical_wheel_scrolls_horizontal_only_strip_even_over_child_controls() {
    let mut ui = Ui::default();
    let vp = Size::new(200.0, 80.0);
    let build = || {
        let cards: Vec<El> = (0..10)
            .map(|i| {
                col([block(40.0, 30.0).id(format!("knob-{i}")).focusable()])
                    .w(60.0)
                    .h(80.0)
                    .id(format!("card-{i}"))
            })
            .collect();
        row(cards).w(200.0).h(80.0).scroll().id("hstrip")
    };

    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build());

    // Hovering a child knob inside the horizontal strip: exact `hovered("hstrip")` is false,
    // while `hovered_within("hstrip")` and `wheel_in("hstrip")` match, and plain vertical wheel
    // (no Shift) automatically scrolls the horizontal-only strip.
    let gen0 = ui.scroll_gen();
    ui.begin_frame(wheel_at(20.0, 15.0, 0.0, -40.0, Mods::default()), vp, 0.016);
    assert!(ui.hovered("knob-0"));
    assert!(!ui.hovered("hstrip"));
    assert!(ui.hovered_within("hstrip"));
    assert_eq!(ui.wheel_in("hstrip"), Vec2::new(0.0, -40.0));
    assert_eq!(ui.scroll_x("hstrip"), 0.0);
    assert_eq!(
        ui.scroll_gen(),
        gen0,
        "no-op vertical wheel at left boundary must not bump scroll_gen"
    );
    let _ = ui.end_frame(build());

    // Plain vertical wheel DOWN (+60) over child knob scrolls horizontally to +60; because the
    // scroll container consumed this frame's wheel, `wheel_over`/`wheel_in` return ZERO so the
    // hovered knob and scroll strip never double-mutate on the same wheel event.
    ui.begin_frame(wheel_at(20.0, 15.0, 0.0, 60.0, Mods::default()), vp, 0.016);
    assert!(ui.hovered("knob-0"));
    assert!(ui.hovered_within("hstrip"));
    assert_eq!(ui.wheel_over("knob-0"), Vec2::ZERO);
    assert_eq!(ui.wheel_in("knob-0"), Vec2::ZERO);
    assert_eq!(ui.wheel_in("hstrip"), Vec2::ZERO);
    assert_eq!(ui.wheel(), Vec2::new(0.0, 60.0));
    assert!((ui.scroll_x("hstrip") - 60.0).abs() < 0.01);
    let _ = ui.end_frame(build());

    // Plain vertical wheel UP (-20) scrolls back to 40.
    ui.begin_frame(wheel_at(80.0, 15.0, 0.0, -20.0, Mods::default()), vp, 0.016);
    assert!((ui.scroll_x("hstrip") - 40.0).abs() < 0.01);
    let _ = ui.end_frame(build());

    // Explicit Shift+wheel (+30) still scrolls horizontally cleanly (40 -> 70).
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };
    ui.begin_frame(wheel_at(80.0, 15.0, 0.0, 30.0, shift), vp, 0.016);
    assert!((ui.scroll_x("hstrip") - 70.0).abs() < 0.01);
    let _ = ui.end_frame(build());

    // Native trackpad 2D diagonal wheel (dx = +25, dy = +50) must apply ONLY dx (+25),
    // never adding dy onto dx (70 -> 95).
    ui.begin_frame(wheel_at(80.0, 15.0, 25.0, 50.0, Mods::default()), vp, 0.016);
    assert!((ui.scroll_x("hstrip") - 95.0).abs() < 0.01);
    let _ = ui.end_frame(build());
}

#[test]
fn nested_vertical_inside_horizontal_keeps_vertical_wheel_before_horizontal_fallback() {
    let mut ui = Ui::default();
    let vp = Size::new(200.0, 100.0);
    let build = || {
        // Inner vertical scroll: viewport 100, content 180 -> max_y = 80.
        let inner_v = col((0..6).map(|i| block(100.0, 30.0).id(format!("vitem-{i}"))))
            .w(100.0)
            .h(100.0)
            .scroll()
            .id("inner-v");
        // Outer horizontal-only strip: viewport 200, content 460 -> max_x = 260, max_y = 0.
        row([
            inner_v,
            block(120.0, 100.0).id("slot-1"),
            block(120.0, 100.0).id("slot-2"),
            block(120.0, 100.0).id("slot-3"),
        ])
        .w(200.0)
        .h(100.0)
        .scroll()
        .id("outer-h")
    };

    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build());

    // 0. Overscrolling UP at top boundary (scroll_y == 0) of inner-v must NOT yank outer-h.
    let gen_before = ui.scroll_gen();
    ui.begin_frame(wheel_at(50.0, 50.0, 0.0, -40.0, Mods::default()), vp, 0.016);
    assert_eq!(ui.scroll_y("inner-v"), 0.0);
    assert_eq!(ui.scroll_x("outer-h"), 0.0);
    assert_eq!(ui.scroll_gen(), gen_before);
    let _ = ui.end_frame(build());

    // 1. Over inner vertical list, plain vertical wheel (+50) scrolls inner-v ONLY.
    ui.begin_frame(wheel_at(50.0, 50.0, 0.0, 50.0, Mods::default()), vp, 0.016);
    assert!((ui.scroll_y("inner-v") - 50.0).abs() < 0.01);
    assert_eq!(ui.scroll_x("outer-h"), 0.0);
    let _ = ui.end_frame(build());

    // 2. Partial consumption (+60 when only 30 remains in inner-v): inner-v clamps at 80 and
    //    outer-h must NOT snap sideways on the same tick that hit vertical bottom.
    ui.begin_frame(wheel_at(50.0, 50.0, 0.0, 60.0, Mods::default()), vp, 0.016);
    assert!((ui.scroll_y("inner-v") - 80.0).abs() < 0.01);
    assert_eq!(ui.scroll_x("outer-h"), 0.0);
    let _ = ui.end_frame(build());

    // 3. Subsequent vertical overscroll (+40) at bottom of inner-v must STILL keep outer-h at 0.0
    //    (overscrolling an inner vertical list never hijacks an outer horizontal strip sideways).
    let gen_at_bottom = ui.scroll_gen();
    ui.begin_frame(wheel_at(50.0, 50.0, 0.0, 40.0, Mods::default()), vp, 0.016);
    assert!((ui.scroll_y("inner-v") - 80.0).abs() < 0.01);
    assert_eq!(ui.scroll_x("outer-h"), 0.0);
    assert_eq!(ui.scroll_gen(), gen_at_bottom);
    let _ = ui.end_frame(build());

    // 4. Over a non-vertically-scrollable sibling slot inside outer-h (outside inner-v),
    //    plain vertical wheel directly scrolls outer-h horizontally.
    ui.begin_frame(wheel_at(150.0, 50.0, 0.0, 35.0, Mods::default()), vp, 0.016);
    assert!((ui.scroll_x("outer-h") - 35.0).abs() < 0.01);
    let _ = ui.end_frame(build());
}

#[test]
fn subtree_hovered_within_and_wheel_in_handle_children_scrollbars_siblings_and_overlays() {
    let mut ui = Ui::default();
    let vp = Size::new(240.0, 120.0);
    let build = |show_overlay: bool| {
        let dock = row((0..6).map(|i| block(80.0, 80.0).id(format!("dock-card-{i}")).focusable()))
            .w(200.0)
            .h(80.0)
            .scroll()
            .id("dock");
        // Sibling badge painted on top of right edge of dock (x = 160..220, y = 0..40).
        let sibling = row([
            block(160.0, 1.0).pass_through(),
            block(60.0, 40.0).id("sibling-top"),
        ])
        .pass_through();
        let mut layers = vec![dock, sibling];
        if show_overlay {
            layers.push(block(100.0, 100.0).id("popup-ov").overlay_at(0.0, 0.0));
        }
        stack(layers).w(240.0).h(120.0)
    };

    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build(false));

    // Over child card inside dock at left boundary (no scroll consumed): hovered_within("dock")
    // and wheel_in("dock") both observe the unconsumed wheel delta.
    ui.begin_frame(wheel_at(40.0, 30.0, 0.0, -20.0, Mods::default()), vp, 0.016);
    assert!(ui.hovered("dock-card-0"));
    assert!(!ui.hovered("dock"));
    assert!(ui.hovered_within("dock"));
    assert_eq!(ui.wheel_in("dock"), Vec2::new(0.0, -20.0));
    let _ = ui.end_frame(build(false));

    // Over dock's horizontal scrollbar gutter (y = 76 inside 0..80) at left boundary: still within dock.
    ui.begin_frame(wheel_at(40.0, 76.0, 0.0, -15.0, Mods::default()), vp, 0.016);
    assert!(!ui.hovered("dock"));
    assert!(ui.hovered_within("dock"));
    assert_eq!(ui.wheel_in("dock"), Vec2::new(0.0, -15.0));
    let _ = ui.end_frame(build(false));

    // When wheel actually scrolls dock (+20), wheel_in("dock") and wheel_over("dock-card-0") are
    // suppressed so dock and its child controls never double-mutate on the same wheel event.
    ui.begin_frame(wheel_at(40.0, 30.0, 0.0, 20.0, Mods::default()), vp, 0.016);
    assert!(ui.hovered("dock-card-0"));
    assert!(ui.hovered_within("dock"));
    assert!((ui.scroll_x("dock") - 20.0).abs() < 0.01);
    assert_eq!(ui.wheel_in("dock"), Vec2::ZERO);
    assert_eq!(ui.wheel_over("dock-card-0"), Vec2::ZERO);
    let _ = ui.end_frame(build(false));

    // Over foreground sibling occluding dock: NOT within dock.
    ui.begin_frame(wheel_at(180.0, 20.0, 0.0, 12.0, Mods::default()), vp, 0.016);
    assert!(ui.hovered("sibling-top"));
    assert!(!ui.hovered_within("dock"));
    assert_eq!(ui.wheel_in("dock"), Vec2::ZERO);
    let _ = ui.end_frame(build(false));

    // With overlay covering dock: NOT within dock, and plain vertical wheel does not scroll dock.
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build(true));
    let x_before = ui.scroll_x("dock");
    ui.begin_frame(wheel_at(40.0, 30.0, 0.0, 30.0, Mods::default()), vp, 0.016);
    assert!(ui.hovered("popup-ov"));
    assert!(!ui.hovered_within("dock"));
    assert_eq!(ui.wheel_in("dock"), Vec2::ZERO);
    assert_eq!(ui.scroll_x("dock"), x_before);
    let _ = ui.end_frame(build(true));
}

#[test]
fn scroll_container_and_inner_wheel_control_never_double_mutate_on_same_wheel() {
    let mut ui = Ui::default();
    let vp = Size::new(220.0, 120.0);
    // Vertical scroll pane (height 120, content 240 -> max_y = 120) containing an inner knob,
    // alongside an outer non-scrolling sibling knob.
    let build = || {
        let pane = col([
            block(80.0, 80.0).id("inner_knob").focusable(),
            block(80.0, 160.0).id("spacer"),
        ])
        .w(100.0)
        .h(120.0)
        .scroll()
        .id("pane");
        let outer = block(80.0, 80.0).id("outer_knob").focusable();
        row([pane, outer]).w(220.0).h(120.0)
    };

    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build());

    let mut inner_knob_val = 0.5_f32;
    let mut outer_knob_val = 0.5_f32;

    // 1. Wheel down over `inner_knob` inside scrollable `pane`: `pane` scrolls, `inner_knob` stays untouched.
    ui.begin_frame(wheel_at(40.0, 40.0, 0.0, 80.0, Mods::default()), vp, 0.016);
    inner_knob_val += ui.wheel_over("inner_knob").y * 0.01;
    assert_eq!(ui.wheel_over("inner_knob"), Vec2::ZERO);
    assert_eq!(ui.wheel_in("inner_knob"), Vec2::ZERO);
    assert!((ui.scroll_y("pane") - 80.0).abs() < 0.01);
    assert!((inner_knob_val - 0.5).abs() < 1e-6);
    let _ = ui.end_frame(build());

    // 2. Partial consumption at bottom boundary (40px remaining, +60px wheel): `pane` clamps to 120
    //    and `inner_knob` STILL does not jump on the boundary tick.
    ui.begin_frame(wheel_at(40.0, 20.0, 0.0, 60.0, Mods::default()), vp, 0.016);
    inner_knob_val += ui.wheel_over("inner_knob").y * 0.01;
    assert_eq!(ui.wheel_over("inner_knob"), Vec2::ZERO);
    assert!((ui.scroll_y("pane") - 120.0).abs() < 0.01);
    assert!((inner_knob_val - 0.5).abs() < 1e-6);
    let _ = ui.end_frame(build());

    // 3. Wheel over `outer_knob` (NOT inside any scroll container): `outer_knob` adjusts normally.
    ui.begin_frame(
        wheel_at(140.0, 40.0, 0.0, -40.0, Mods::default()),
        vp,
        0.016,
    );
    let delta = ui.wheel_over("outer_knob");
    assert_eq!(delta, Vec2::new(0.0, -40.0));
    assert_eq!(ui.wheel_in("outer_knob"), Vec2::new(0.0, -40.0));
    outer_knob_val += delta.y * 0.01;
    assert!((outer_knob_val - 0.1).abs() < 1e-6);
    let _ = ui.end_frame(build());
}

#[test]
fn trackpad_momentum_scrolls_containers_without_spinning_knobs() {
    let mut ui = Ui::default();
    let vp = Size::new(220.0, 120.0);
    let build = || {
        let pane = col([block(80.0, 240.0).id("content")])
            .w(100.0)
            .h(120.0)
            .scroll()
            .id("pane");
        let knob = block(80.0, 80.0).id("knob").focusable();
        row([pane, knob]).w(220.0).h(120.0)
    };

    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build());

    // 1. Direct trackpad gesture over `knob`: `ui.wheel()` delivers delta normally.
    let direct_knob = Input {
        pointer: PointerInput {
            pos: Some(Vec2::new(140.0, 40.0)),
            ..PointerInput::default()
        },
        wheel: Vec2::new(0.0, -40.0),
        wheel_momentum: false,
        wheel_inverted: true,
        ..Input::default()
    };
    ui.begin_frame(direct_knob, vp, 0.016);
    assert_eq!(ui.wheel(), Vec2::new(0.0, -40.0));
    assert_eq!(ui.wheel_raw(), Vec2::new(0.0, -40.0));
    assert!(!ui.wheel_momentum());
    assert!(ui.wheel_direction_inverted());
    let _ = ui.end_frame(build());

    // 2. Inertial momentum coasting over `knob`: `ui.wheel()` MUST be zero so knobs do not spin,
    // while `ui.wheel_raw()` preserves the raw delta for custom scrollers.
    let momentum_knob = Input {
        pointer: PointerInput {
            pos: Some(Vec2::new(140.0, 40.0)),
            ..PointerInput::default()
        },
        wheel: Vec2::new(0.0, -40.0),
        wheel_momentum: true,
        wheel_inverted: true,
        ..Input::default()
    };
    ui.begin_frame(momentum_knob, vp, 0.016);
    assert_eq!(ui.wheel(), Vec2::ZERO);
    assert_eq!(ui.wheel_raw(), Vec2::new(0.0, -40.0));
    assert_eq!(ui.wheel_over("knob"), Vec2::ZERO);
    assert!(ui.wheel_momentum());
    assert!(ui.wheel_direction_inverted());
    let _ = ui.end_frame(build());

    // 3. Inertial momentum coasting over scrollable `pane`: container STILL coasts smoothly!
    let momentum_pane = Input {
        pointer: PointerInput {
            pos: Some(Vec2::new(40.0, 40.0)),
            ..PointerInput::default()
        },
        wheel: Vec2::new(0.0, 50.0),
        wheel_momentum: true,
        wheel_inverted: true,
        ..Input::default()
    };
    ui.begin_frame(momentum_pane, vp, 0.016);
    assert!((ui.scroll_y("pane") - 50.0).abs() < 0.01);
    assert_eq!(ui.wheel(), Vec2::ZERO);
    assert_eq!(ui.wheel_raw(), Vec2::new(0.0, 50.0));
    let _ = ui.end_frame(build());
}
