use morf::host::{Driver, View};
use morf::prelude::*;
use morf::raw::*;
use morf::{PaintCmd, Pixmap, ResolvedScene, SoftwareRenderer};

struct MinView;
impl View for MinView {
    fn min_size(&self) -> Size {
        Size::new(400.0, 200.0)
    }
    fn build(&mut self, _ui: &mut Ui) -> El {
        row([block(100.0, 50.0).grow(1.0).id("box")]).full()
    }
}

#[test]
fn driver_lays_out_at_min_size_and_clips_when_viewport_smaller() {
    let mut drv = Driver::new(
        MinView,
        Ui::new(Look::StudioDark),
        Size::new(150.0, 80.0),
        1.0,
    );
    let frame = drv.advance(0.016).expect("initial frame");
    assert!(
        matches!(frame.scene.commands.first(), Some(PaintCmd::PushClip(r)) if (r.w - 150.0).abs() < 0.01 && (r.h - 80.0).abs() < 0.01)
    );
    assert!(matches!(
        frame.scene.commands.last(),
        Some(PaintCmd::PopClip)
    ));
    assert!((drv.ui().rect("box").unwrap().w - 400.0).abs() < 0.01);
    assert!(drv.advance(0.016).is_none());
}

struct AuditView;
impl View for AuditView {
    fn build(&mut self, _ui: &mut Ui) -> El {
        // A focused textbox (by role) claims typing keys from the host.
        col([
            block(200.0, 40.0).id("drag"),
            block(200.0, 28.0)
                .a11y(A11y::new("Name", "textbox"))
                .focusable()
                .id("ti"),
        ])
        .full()
    }
}

#[test]
fn driver_resize_rescales_pointer_and_textbox_focus_claims_keys() {
    let mut drv = Driver::new(
        AuditView,
        Ui::new(Look::StudioDark),
        Size::new(400.0, 200.0),
        1.0,
    );
    let _ = drv.advance(0.016);
    drv.push_input(Input::from(PointerInput {
        pos: Some(Vec2::new(100.0, 20.0)),
        down: Buttons::PRIMARY,
        pressed: Some(Button::Primary),
        ..PointerInput::default()
    }));
    let _ = drv.advance(0.016);
    drv.resize(200.0, 100.0, 2.0);
    assert_eq!(drv.ui().last_pointer(), Some(Vec2::new(50.0, 10.0)));
    drv.push_input(Input::from(PointerInput {
        pos: Some(Vec2::new(52.0, 10.0)),
        down: Buttons::PRIMARY,
        ..PointerInput::default()
    }));
    let _ = drv.advance(0.016);
    assert_eq!(drv.ui().drag_delta_px("drag"), Vec2::new(2.0, 0.0));
    let tr = drv.ui().rect("ti").unwrap();
    drv.push_input(Input::from(PointerInput {
        pos: Some(Vec2::new(tr.x + 10.0, tr.y + 10.0)),
        down: Buttons::PRIMARY,
        pressed: Some(Button::Primary),
        ..PointerInput::default()
    }));
    let _ = drv.advance(0.016);
    assert!(drv.claims_key(&Key::Space, Mods::default()));
    drv.push_input(Input {
        keys: vec![KeyPress {
            key: Key::Escape,
            mods: Mods::default(),
        }],
        ..Input::default()
    });
    let _ = drv.advance(0.016);
    assert!(
        !drv.claims_key(&Key::Space, Mods::default()),
        "Escape blurs the textbox and releases the keys"
    );
}

#[test]
fn rc7_pass_through_and_decorative_child_do_not_steal_press() {
    let (mut ui, vp) = (Ui::new(Look::StudioDark), Size::new(200.0, 80.0));
    let sl = stack([block(20.0, 20.0).id("fader_handle").pass_through()])
        .size(160.0, 24.0)
        .focusable()
        .id("sl");
    let _ = ui
        .frame(
            row([sl, block(160.0, 24.0).id("pt").pass_through()]),
            Some(vp),
            Input::default(),
            0.016,
        )
        .unwrap();
    let hr = ui.rect("fader_handle").unwrap();
    ui.begin_frame(
        Input::from(PointerInput {
            pos: Some(Vec2::new(hr.x + 5.0, hr.y + 5.0)),
            down: Buttons::PRIMARY,
            pressed: Some(Button::Primary),
            ..PointerInput::default()
        }),
        vp,
        0.016,
    );
    assert!(ui.active("sl") && !ui.active("fader_handle"));
}

#[test]
fn vertical_dirty_span_merges_tall_meter_into_single_damage_rect() {
    let (mut r, mut pix) = (SoftwareRenderer::new(400, 400), Pixmap::new(400, 400));
    let bg = PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 400.0,
            h: 400.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.1, 0.1, 0.1, 1.0])),
        stroke: None,
    };
    let meter = |h: f32| PaintCmd::Quad {
        rect: Rect {
            x: 40.0,
            y: 20.0,
            w: 24.0,
            h,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.0, 0.9, 0.3, 1.0])),
        stroke: None,
    };
    r.render_scene(
        &ResolvedScene {
            commands: vec![bg.clone(), meter(100.0)],
            node_count: 2,
            keyed: Vec::new(),
            groups: Vec::new(),
        },
        &mut pix,
    );
    r.render_scene(
        &ResolvedScene {
            commands: vec![bg, meter(340.0)],
            node_count: 2,
            keyed: Vec::new(),
            groups: Vec::new(),
        },
        &mut pix,
    );
    assert_eq!(
        r.last_damage_rects().len(),
        1,
        "tall vertical meter should merge into 1 damage rect, got {:?}",
        r.last_damage_rects()
    );
}

#[test]
fn caret_blinks_only_while_a_textbox_has_focus() {
    let (mut ui, vp) = (Ui::new(Look::StudioDark), Size::new(240.0, 60.0));
    let tree = || {
        col![
            block(200.0, 28.0)
                .a11y(A11y::new("Name", "textbox"))
                .focusable()
                .id("ti"),
            block(40.0, 28.0).focusable().id("b")
        ]
    };
    let _ = ui.frame(tree(), Some(vp), Input::default(), 0.016).unwrap();
    ui.focus("b");
    let _ = ui.frame(tree(), Some(vp), Input::default(), 0.016).unwrap();
    assert!(
        ui.next_blink_deadline().is_none() && !ui.focus_is_text(),
        "a plain focusable has no caret"
    );
    ui.focus("ti");
    let _ = ui.frame(tree(), Some(vp), Input::default(), 0.016).unwrap();
    assert!(
        ui.focus_is_text() && ui.next_blink_deadline().is_some(),
        "a textbox blinks a caret"
    );
    assert!(
        ui.caret_visible(),
        "the caret shows at the start of a blink period"
    );
}
