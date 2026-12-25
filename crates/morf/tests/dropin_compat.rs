//! Core MORF / `mui` facade integration tests.

use morf::prelude::*;
use morf::raw::Focus as _;

#[test]
fn morf_dsl_frame_works() {
    let mut ui = Ui::default();
    let root = col![
        body("Filter"),
        block(Len::Fill, 24.0)
            .fill(Role::Field)
            .focusable()
            .id("cutoff"),
    ]
    .gap(S)
    .pad(M)
    .fill(Role::Surface);
    let frame = ui
        .frame(
            root,
            Some(Size::new(240.0, 96.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("frame succeeds");
    assert!(frame.scene.commands.len() >= 3);
    assert!(frame.edits.is_empty());
    assert_eq!(frame.repaint_after, None);
}

#[test]
fn dsl_builders_and_mui_prelude_work() {
    mod legacy_plugin {
        use morf::prelude::*;
        use morf::raw::Focus as _;

        pub(super) fn filter_strip(_ui: &mut Ui, _cutoff: &mut f32) -> El {
            col![
                body("Filter"),
                block(52.0, 60.0).fill(Role::Field).focusable().id("cutoff"),
            ]
            .gap(S)
            .pad(M)
            .fill(Role::Surface)
        }
    }

    let mut ui = Ui::default();
    let mut cutoff: f32 = 0.4;
    let strip = legacy_plugin::filter_strip(&mut ui, &mut cutoff);
    let editor = col![
        "STUDIO",
        strip,
        divider_hairline(),
        row!["LPF 24"].pill().fill(Role::Field),
    ]
    .pad(M)
    .full()
    .fill(Role::Surface)
    .radius(16.0)
    .clip()
    .id("editor");

    assert_eq!(editor.children().len(), 4);
    let frame = ui
        .frame(
            editor,
            Some(Size::new(960.0, 600.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("mui frame");
    assert!(frame.scene.commands.len() >= 5);
    assert!(frame.scene.node_count >= 6);

    let mut dlg = col!["Save?"].pad(M).fill(Role::Raised).radius(12.0);
    assert_eq!(dlg.style_mut().radius, Some(Radius::Px(12.0)));
}

#[test]
fn interactive_drag_emits_daw_edit_brackets_and_close_cancels_cleanly() {
    let mut ui = Ui::default();
    let vp = Size::new(200.0, 120.0);
    let knob = || col![block(52.0, 60.0).focusable().id("cutoff")];

    // Frame 1: initial layout establishes the target rect
    ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
    let tree = knob();
    let _ = ui.end_frame(tree);

    // Frame 2: pointer down on knob emits Edit::Begin
    let press = Input::from(PointerInput {
        pos: Some(Vec2::new(20.0, 20.0)),
        down: Buttons::PRIMARY,
        pressed: Some(Button::Primary),
        ..PointerInput::default()
    });
    ui.begin_frame(press, vp, 1.0 / 60.0);
    let tree = knob();
    let f2 = ui.end_frame(tree);
    assert_eq!(f2.edits, &[("cutoff".into(), Edit::Begin)]);

    // Frame 3: the drag reaches the target in the same frame (zero 1-frame lag)
    let drag = Input::from(PointerInput {
        pos: Some(Vec2::new(20.0, 4.0)),
        down: Buttons::PRIMARY,
        ..PointerInput::default()
    });
    ui.begin_frame(drag, vp, 1.0 / 60.0);
    assert_eq!(ui.drag_delta_px("cutoff"), Vec2::new(0.0, -16.0));
    let _ = ui.end_frame(knob());

    // Host closes plugin mid-drag -> Edit::End emitted cleanly
    let closing_edits = ui.close();
    assert!(closing_edits.contains(&("cutoff".into(), Edit::End)));
}
