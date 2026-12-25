//! Interaction features driven by real input sequences through `Ui::frame`:
//! click variants, focus keys, focus-visible and shortcuts.
//! Every expected value comes from the input sequence or the laid-out rects.

use morf::host::{Driver, View};
use morf::prelude::*;
use morf::raw::Focus as _;

const VP: Size = Size { w: 320.0, h: 200.0 };

fn center(ui: &Ui, id: &str) -> Vec2 {
    let r = ui.rect(id).unwrap_or_else(|| panic!("{id} was laid out"));
    Vec2::new(r.x + r.w * 0.5, r.y + r.h * 0.5)
}
fn press(at: Vec2, b: Button) -> Input {
    PointerInput {
        pos: Some(at),
        down: Buttons::default().set(b, true),
        pressed: Some(b),
        ..PointerInput::default()
    }
    .into()
}
fn release(at: Vec2, b: Button) -> Input {
    PointerInput {
        pos: Some(at),
        released: Some(b),
        ..PointerInput::default()
    }
    .into()
}
fn keys(k: &[Key]) -> Input {
    Input {
        keys: k
            .iter()
            .map(|&key| KeyPress {
                key,
                mods: Mods::default(),
            })
            .collect(),
        ..Input::default()
    }
}

/// Two pads and a third with a menu pinned below it, outside its own rect.
fn tree() -> El {
    col![
        row![block(60.0, 30.0).id("a"), block(60.0, 30.0).id("b")].gap(10.0),
        stack![block(40.0, 20.0).id("menu").pin("anchor")]
            .id("anchor")
            .size(60.0, 30.0),
        block(60.0, 30.0).id("far"),
    ]
    .gap(40.0)
}
fn step(ui: &mut Ui, input: Input, dt: f32) {
    ui.frame(tree(), Some(VP), input, dt).expect("frame");
}
/// Two idle frames: a pinned overlay is placed from its anchor's rect in the previous paint.
fn settle(ui: &mut Ui) {
    for _ in 0..2 {
        step(ui, Input::default(), 0.016);
    }
}

#[test]
fn clicked_with_reports_exactly_the_button_pressed_and_released_over_the_target() {
    let buttons = [Button::Primary, Button::Secondary, Button::Middle];
    let mut ui = Ui::default();
    settle(&mut ui);
    let (a, b) = (center(&ui, "a"), center(&ui, "b"));
    for pressed in buttons {
        step(&mut ui, press(a, pressed), 1.0);
        step(&mut ui, release(a, pressed), 1.0);
        for asked in buttons {
            assert_eq!(
                ui.clicked_with("a", asked),
                asked == pressed,
                "{pressed:?} click read as {asked:?}"
            );
        }
        assert_eq!(
            ui.clicked("a"),
            pressed == Button::Primary,
            "clicked() is the primary click"
        );
        assert!(
            !buttons.iter().any(|&x| ui.clicked_with("b", x)),
            "the other pad saw no click"
        );
        // Released over a different element: not a click for either.
        step(&mut ui, press(a, pressed), 1.0);
        step(&mut ui, release(b, pressed), 1.0);
        assert!(
            !buttons
                .iter()
                .any(|&x| ui.clicked_with("a", x) || ui.clicked_with("b", x)),
            "{pressed:?} press-a release-b"
        );
    }
}

#[test]
fn double_click_fires_on_the_second_quick_press_only() {
    let mut ui = Ui::default();
    settle(&mut ui);
    let a = center(&ui, "a");
    step(&mut ui, press(a, Button::Primary), 10.0);
    assert!(!ui.double_click("a"), "first press");
    step(&mut ui, release(a, Button::Primary), 0.0);
    step(&mut ui, press(a, Button::Primary), 0.0);
    assert!(
        ui.double_click("a") && !ui.double_click("b"),
        "second press, no time between"
    );
    step(&mut ui, release(a, Button::Primary), 10.0);
    step(&mut ui, press(a, Button::Primary), 10.0);
    assert!(!ui.double_click("a"), "a slow second press starts over");
}

#[test]
fn clicked_outside_skips_nested_targets_even_beyond_the_parent_rect() {
    let mut ui = Ui::default();
    settle(&mut ui);
    let (anchor, menu) = (ui.rect("anchor").expect("anchor"), center(&ui, "menu"));
    let inside =
        |r: Rect, p: Vec2| p.x >= r.x && p.x <= r.x + r.w && p.y >= r.y && p.y <= r.y + r.h;
    assert!(
        !inside(anchor, menu),
        "precondition: the pinned menu lies outside its parent's rect"
    );
    let cases = [
        ("far", true),
        ("menu", false),
        ("anchor", false),
        ("a", true),
    ];
    for (target, outside) in cases {
        for b in [Button::Primary, Button::Secondary] {
            let at = center(&ui, target);
            step(&mut ui, press(at, b), 1.0);
            assert_eq!(
                ui.clicked_outside(&["anchor"]),
                outside,
                "{b:?} press on {target}"
            );
            assert!(
                !ui.clicked_outside(&["missing"]),
                "absent ids never report outside"
            );
            assert_eq!(
                ui.dismissed(&["anchor"]),
                outside,
                "dismissed is the outside press here"
            );
            step(&mut ui, release(at, b), 1.0);
            assert!(
                !ui.clicked_outside(&["anchor"]) && !ui.dismissed(&["anchor"]),
                "a release is not a press"
            );
        }
    }
    step(&mut ui, keys(&[Key::Escape]), 1.0);
    assert!(
        ui.dismissed(&["anchor"]) && ui.dismissed(&["missing"]) && !ui.clicked_outside(&["anchor"]),
        "Escape dismisses without a press"
    );
}

#[test]
fn mods_report_the_modifiers_of_this_frames_pointer_input() {
    let mut ui = Ui::default();
    settle(&mut ui);
    let a = center(&ui, "a");
    for bits in 0..16_u8 {
        let mods = Mods {
            shift: bits & 1 != 0,
            ctrl: bits & 2 != 0,
            alt: bits & 4 != 0,
            meta: bits & 8 != 0,
        };
        step(
            &mut ui,
            PointerInput {
                pos: Some(a),
                mods,
                ..PointerInput::default()
            }
            .into(),
            0.016,
        );
        assert_eq!(ui.mods(), mods);
    }
}

struct Pads;
impl View for Pads {
    fn build(&mut self, _ui: &mut Ui) -> El {
        let pad = |id: &str, role: &str| block(64.0, 28.0).control(A11y::new(id, role)).id(id);
        col![pad("x", "button"), pad("y", "button"), pad("t", "textbox")].gap(8.0)
    }
}

#[test]
fn focus_visible_follows_modality_and_drives_key_claims() {
    let all = [
        Key::Tab,
        Key::Enter,
        Key::Space,
        Key::Escape,
        Key::Left,
        Key::Home,
        Key::Char('z'),
        Key::Backspace,
    ];
    let mut d = Driver::new(Pads, Ui::default(), VP, 1.0);
    let run = |d: &mut Driver<Pads>, i: Input| {
        d.push_input(i);
        d.advance(0.016);
    };
    run(&mut d, Input::default());
    assert!(
        d.ui().focus_key().is_none() && all.iter().all(|k| !d.claims_key(k, Mods::default())),
        "nothing focused claims nothing"
    );

    run(&mut d, keys(&[Key::Tab]));
    let first = d.ui().focus_key().expect("Tab focuses").to_owned();
    assert!(d.ui().focus_visible(first.as_str()) && d.ui().has_visible_focus());
    for k in all {
        assert_eq!(
            d.claims_key(&k, Mods::default()),
            k.is_focus_key(),
            "{k:?} with keyboard focus"
        );
    }
    assert_eq!(
        d.ui().shortcuts(),
        keys(&[Key::Tab]).keys.as_slice(),
        "a button's focus leaves shortcuts alone"
    );

    let y = center(d.ui(), "y");
    run(&mut d, press(y, Button::Primary));
    assert!(
        d.ui().focused("y") && !d.ui().focus_visible("y"),
        "pointer focus hides the ring"
    );
    run(&mut d, release(y, Button::Primary));
    assert!(
        all.iter().all(|k| !d.claims_key(k, Mods::default())),
        "pointer focus claims nothing"
    );

    d.ui_mut().focus("x");
    assert!(
        d.ui().focus_visible("x") && !d.ui().focus_visible("y"),
        "programmatic focus is visible"
    );
    d.ui_mut().blur();
    assert!(d.ui().focus_key().is_none() && !d.ui().has_visible_focus());

    let t = center(d.ui(), "t");
    run(&mut d, press(t, Button::Primary));
    run(&mut d, release(t, Button::Primary));
    let typed = keys(&[Key::Char('z')]);
    run(&mut d, typed.clone());
    assert!(
        d.ui().focus_is_text() && d.ui().shortcuts().is_empty(),
        "text focus owns the keys"
    );
    assert!(
        all.iter().all(|k| d.claims_key(k, Mods::default())),
        "text focus claims every key"
    );
}

#[derive(Debug, PartialEq)]
struct Carried(u32);

/// A source pad, a drop zone holding a slot, and an unrelated pad.
fn dnd_tree() -> El {
    col![
        block(60.0, 30.0).id("src"),
        stack![block(40.0, 20.0).id("slot")]
            .id("zone")
            .size(120.0, 60.0)
            .pad(10.0),
        block(60.0, 30.0).id("other"),
    ]
    .gap(20.0)
}
fn dnd(ui: &mut Ui, input: Input) {
    ui.frame(dnd_tree(), Some(VP), input, 0.016).expect("frame");
}
fn held(at: Vec2, shift: bool) -> Input {
    PointerInput {
        pos: Some(at),
        down: Buttons::PRIMARY,
        mods: Mods {
            shift,
            ..Mods::default()
        },
        ..PointerInput::default()
    }
    .into()
}

/// Press `src`, travel to `to` in `n` steps (every other one under Shift), attach a payload once dragging, release.
/// Returns the expected unshifted and shifted travel.
fn drag_to(ui: &mut Ui, to: Vec2, n: u32, payload: u32) -> (Vec2, Vec2) {
    let from = center(ui, "src");
    dnd(ui, press(from, Button::Primary));
    let (mut plain, mut shifted, mut prev) = (Vec2::ZERO, Vec2::ZERO, from);
    for i in 1..=n {
        let t = i as f32 / n as f32;
        let at = Vec2::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
        let shift = i % 2 == 0;
        dnd(ui, held(at, shift));
        let d = Vec2::new(at.x - prev.x, at.y - prev.y);
        if shift {
            (shifted.x, shifted.y) = (shifted.x + d.x, shifted.y + d.y);
        } else {
            (plain.x, plain.y) = (plain.x + d.x, plain.y + d.y);
        }
        prev = at;
        let tot = Vec2::new(plain.x + shifted.x, plain.y + shifted.y);
        assert_eq!(
            ui.dragged("src"),
            tot.len() > DRAG_THRESHOLD,
            "threshold at step {i}"
        );
        if ui.dragged("src") {
            ui.start_drag("src", Carried(payload));
        }
        assert_eq!(
            ui.dragging::<Carried>(),
            ui.dragged("src").then_some(&Carried(payload))
        );
        for fine in [0.0, FINE_DRAG, 1.0] {
            let tr = ui.drag_travel("src", fine);
            assert!(
                (tr.x - (plain.x + shifted.x * fine)).abs() < 1e-3
                    && (tr.y - (plain.y + shifted.y * fine)).abs() < 1e-3,
                "travel at step {i}"
            );
        }
        let axis = (tot.len() > DRAG_THRESHOLD).then(|| {
            if tot.x.abs() >= tot.y.abs() {
                Axis::X
            } else {
                Axis::Y
            }
        });
        assert_eq!(ui.drag_axis("src"), axis);
    }
    dnd(ui, release(to, Button::Primary));
    assert!(
        ui.dragging::<Carried>().is_none(),
        "released: nothing in flight"
    );
    (plain, shifted)
}

#[test]
fn drag_and_drop_delivers_once_to_the_innermost_asker_and_keeps_edit_brackets() {
    let mut ui = Ui::default();
    for _ in 0..2 {
        dnd(&mut ui, Input::default());
    }
    // Released on the slot: the slot asks first and takes it; the zone (its parent) then gets nothing.
    let slot = center(&ui, "slot");
    drag_to(&mut ui, slot, 6, 1);
    assert_eq!(
        ui.edits()
            .iter()
            .filter(|(k, e)| k == "src" && *e == Edit::End)
            .count(),
        1,
        "one End on release"
    );
    assert_eq!(ui.dropped_on::<u8>("slot"), None, "another type stays");
    assert_eq!(
        ui.dropped_on::<Carried>("other"),
        None,
        "not released there"
    );
    assert_eq!(ui.dropped_on::<Carried>("slot"), Some(Carried(1)));
    assert_eq!(ui.dropped_on::<Carried>("zone"), None, "exactly once");
    // Released on the slot again, but only the zone asks: nesting delivers it to the ancestor.
    drag_to(&mut ui, slot, 5, 2);
    assert_eq!(ui.dropped_on::<Carried>("zone"), Some(Carried(2)));
    // A drop not taken on its frame is gone next frame.
    let other = center(&ui, "other");
    drag_to(&mut ui, other, 4, 3);
    dnd(&mut ui, Input::default());
    assert_eq!(
        ui.dropped_on::<Carried>("other"),
        None,
        "drops expire after their frame"
    );
    // Escape mid-drag cancels: the release lands nothing.
    let (from, to) = (center(&ui, "src"), center(&ui, "other"));
    dnd(&mut ui, press(from, Button::Primary));
    dnd(&mut ui, held(to, false));
    ui.start_drag("src", Carried(4));
    dnd(
        &mut ui,
        Input {
            keys: vec![KeyPress {
                key: Key::Escape,
                mods: Mods::default(),
            }],
            ..held(to, false)
        },
    );
    dnd(&mut ui, release(to, Button::Primary));
    assert_eq!(ui.dropped_on::<Carried>("other"), None, "cancelled");
}

#[test]
fn group_states_follow_ancestry_and_focus_modality() {
    let mut ui = Ui::default();
    for _ in 0..2 {
        dnd(&mut ui, Input::default());
    }
    let (slot, other) = (center(&ui, "slot"), center(&ui, "other"));
    let groups = ["zone", "slot", "other", "zon"];
    let state = |ui: &Ui| {
        groups.map(|g| {
            [
                ui.group_hovered(g),
                ui.group_held(g),
                ui.group_focused(g),
                ui.group_focus_visible(g),
            ]
        })
    };
    dnd(
        &mut ui,
        PointerInput {
            pos: Some(slot),
            ..PointerInput::default()
        }
        .into(),
    );
    assert_eq!(
        state(&ui),
        [
            [true, false, false, false],
            [true, false, false, false],
            [false; 4],
            [false; 4]
        ],
        "hover in slot"
    );
    dnd(&mut ui, press(slot, Button::Primary));
    assert_eq!(
        state(&ui),
        [
            [true, true, true, false],
            [true, true, true, false],
            [false; 4],
            [false; 4]
        ],
        "pointer press: held and focused, no ring"
    );
    dnd(&mut ui, release(other, Button::Primary));
    ui.focus("slot");
    assert_eq!(
        state(&ui),
        [
            [false, false, true, true],
            [false, false, true, true],
            [true, false, false, false],
            [false; 4]
        ],
        "programmatic focus lights the group ring"
    );
}

#[test]
fn tween_and_morph_ease_monotonically_settle_to_0hz_and_honor_reduced_motion() {
    // Independent analytical oracle for easing curves
    for ease in [
        Ease::Linear,
        Ease::InQuad,
        Ease::OutQuad,
        Ease::InOutQuad,
        Ease::InCubic,
        Ease::OutCubic,
        Ease::InOutCubic,
        Ease::OutExpo,
        Ease::CubicBezier(0.25, 0.25, 0.75, 0.75),
    ] {
        assert_eq!(ease.eval(0.0), 0.0);
        assert_eq!(ease.eval(1.0), 1.0);
        let mut prev = 0.0;
        for step in 1..=20 {
            let y = ease.eval(step as f32 / 20.0);
            assert!(
                y >= prev - 1e-5 && y <= 1.0 + 1e-5,
                "{ease:?} non-monotonic at step {step}: {prev} -> {y}"
            );
            prev = y;
        }
    }
    assert!(
        (Ease::OutCubic.eval(0.5) - 0.875).abs() < 1e-5,
        "1 - (1 - 0.5)^3 = 0.875"
    );
    assert!(
        (Ease::InOutCubic.eval(0.5) - 0.5).abs() < 1e-5,
        "symmetric midpoint"
    );
    assert!(
        (Ease::CubicBezier(0.25, 0.25, 0.75, 0.75).eval(0.37) - 0.37).abs() < 1e-4,
        "diagonal bezier is identity"
    );

    let mut ui = Ui::default();
    let vp = Size::new(200.0, 100.0);
    // First call seeds at target and does NOT animate.
    ui.begin_frame(Input::default(), vp, 0.0);
    assert_eq!(ui.tween("hov", 0.0), 0.0);
    assert_eq!(ui.tween_ease("caret", 0.0, 0.2, Ease::OutCubic), 0.0);
    assert!(!ui.is_animating(), "seeded values start at rest");
    let _ = ui.end_frame(block(10.0, 10.0));

    // Retarget on a dt = 0 frame must still request animation.
    ui.begin_frame(Input::default(), vp, 0.0);
    let _ = ui.tween("hov", 1.0);
    let _ = ui.tween_ease("caret", 1.0, 0.2, Ease::OutCubic);
    assert!(
        ui.is_animating(),
        "retarget at dt=0 must schedule next frame"
    );
    let _ = ui.end_frame(block(10.0, 10.0));

    // Halfway through 0.2s OutCubic tween: 0.1s -> t = 0.5 -> value = 0.875.
    ui.begin_frame(Input::default(), vp, 0.1);
    let mid_spring = ui.tween("hov", 1.0);
    let mid_ease = ui.tween_ease("caret", 1.0, 0.2, Ease::OutCubic);
    let mid_col = ui.morph(
        "bg",
        Color::from_rgba8(0, 0, 0, 255),
        Color::from_rgba8(255, 255, 255, 255),
        true,
    );
    assert!(
        mid_spring > 0.1 && mid_spring < 1.0,
        "spring mid-flight: {mid_spring}"
    );
    assert!(
        (mid_ease - 0.875).abs() < 1e-4,
        "OutCubic at 0.1/0.2s: {mid_ease}"
    );
    assert!(
        mid_col.to_linear_rgba().r > 0.5,
        "seeded morph at target=1 lands on white"
    );
    let _ = ui.end_frame(block(10.0, 10.0));

    // Step until settled -> returns to 0 Hz idle.
    for _ in 0..60 {
        ui.begin_frame(Input::default(), vp, 1.0 / 60.0);
        let _ = ui.tween("hov", 1.0);
        let _ = ui.tween_ease("caret", 1.0, 0.2, Ease::OutCubic);
        let _ = ui.end_frame(block(10.0, 10.0));
    }
    assert!(
        !ui.is_animating(),
        "settled tweens must return to 0 Hz idle"
    );
    assert_eq!(ui.tween("hov", 1.0), 1.0);
    assert_eq!(ui.tween_ease("caret", 1.0, 0.2, Ease::OutCubic), 1.0);

    // Reduced motion snaps immediately without requesting a frame.
    ui.set_motion_policy(MotionPolicy::Reduced);
    ui.begin_frame(Input::default(), vp, 0.016);
    assert_eq!(ui.tween("hov", 0.0), 0.0);
    assert_eq!(ui.tween_ease("caret", 0.0, 0.2, Ease::OutCubic), 0.0);
    assert!(!ui.is_animating());
}

#[test]
fn popover_pin_aligns_to_trigger_left_or_right_edge_and_stays_on_screen() {
    let mut ui = Ui::default();
    let vp = Size::new(400.0, 300.0);
    let build = || {
        let header = row([
            block(40.0, 24.0).id("left-btn"),
            spacer(),
            block(40.0, 24.0).id("right-btn"),
        ])
        .w(400.0)
        .h(24.0);
        let footer = row([spacer(), block(40.0, 24.0).id("bottom-btn")])
            .w(400.0)
            .h(24.0);
        stack([
            col([header, spacer(), footer]).w(400.0).h(300.0),
            // Aligned to right edge of right-btn (anchor x=360..400 -> menu x=240..400)
            block(160.0, 80.0)
                .pin(Pin::to("right-btn").below().align_end().gap(4.0))
                .id("menu-end"),
            // Aligned to left edge of left-btn (anchor x=0..40 -> menu x=0..160)
            block(160.0, 80.0)
                .pin(Pin::to("left-btn").below().align_start().gap(4.0))
                .id("menu-start"),
            // Match-width dropdown under left-btn (width=40)
            block(10.0, 60.0)
                .pin(Pin::to("left-btn").below().match_width())
                .id("menu-match"),
            // Trigger at bottom-right (y=276..300): below overflows 300, must flip above & stay inside [0..400, 0..300]
            block(160.0, 80.0)
                .pin(Pin::to("bottom-btn").below().align_end().gap(4.0))
                .id("menu-flip"),
            // Legacy string pin still aligns start and stays on screen even near right edge
            block(120.0, 50.0).pin("right-btn").id("menu-legacy"),
        ])
        .w(400.0)
        .h(300.0)
    };
    // Two frames: first establishes trigger rects, second lays out pinned overlays against them.
    for _ in 0..2 {
        ui.begin_frame(Input::default(), vp, 0.016);
        let _ = ui.end_frame(build());
    }
    let (lb, rb, bb) = (
        ui.rect("left-btn").unwrap(),
        ui.rect("right-btn").unwrap(),
        ui.rect("bottom-btn").unwrap(),
    );
    let (me, ms, mm, mf, ml) = (
        ui.rect("menu-end").unwrap(),
        ui.rect("menu-start").unwrap(),
        ui.rect("menu-match").unwrap(),
        ui.rect("menu-flip").unwrap(),
        ui.rect("menu-legacy").unwrap(),
    );
    // Independent geometric invariants:
    assert!(
        (me.x + me.w - (rb.x + rb.w)).abs() < 0.01 && (me.y - (rb.y + rb.h + 4.0)).abs() < 0.01,
        "right-edge aligned: {me:?} vs {rb:?}"
    );
    assert!(
        (ms.x - lb.x).abs() < 0.01 && (ms.y - (lb.y + lb.h + 4.0)).abs() < 0.01,
        "left-edge aligned: {ms:?} vs {lb:?}"
    );
    assert!(
        (mm.w - lb.w).abs() < 0.01,
        "match_width matches trigger: {mm:?} vs {lb:?}"
    );
    assert!(
        (mf.y + mf.h + 4.0 - bb.y).abs() < 0.01 && (mf.x + mf.w - (bb.x + bb.w)).abs() < 0.01,
        "flips above bottom trigger: {mf:?} vs {bb:?}"
    );
    for r in [me, ms, mm, mf, ml] {
        assert!(
            r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= vp.w + 0.01 && r.y + r.h <= vp.h + 0.01,
            "must stay on screen: {r:?}"
        );
    }
}

#[test]
fn scroll_resets_immediately_when_content_key_changes_and_honors_set_scroll_y() {
    let mut ui = Ui::default();
    let vp = Size::new(200.0, 100.0);
    let build = |tab: &str| {
        let items: Vec<El> = (0..10)
            .map(|i| block(180.0, 30.0).id(format!("row-{i}")))
            .collect();
        col(items)
            .w(200.0)
            .h(100.0)
            .scroll()
            .scroll_key(tab)
            .id("list")
    };
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build("files"));
    let top_y = ui.rect("row-0").unwrap().y;

    // Scroll down via wheel + verify programmatic set_scroll_y
    ui.begin_frame(
        Input {
            pointer: PointerInput {
                pos: Some(Vec2::new(50.0, 50.0)),
                ..PointerInput::default()
            },
            wheel: Vec2::new(0.0, 80.0),
            ..Input::default()
        },
        vp,
        0.016,
    );
    let _ = ui.end_frame(build("files"));
    assert!((ui.scroll_y("list") - 80.0).abs() < 0.01);
    assert!((ui.rect("row-0").unwrap().y - (top_y - 80.0)).abs() < 0.01);

    // Same key keeps scroll offset
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build("files"));
    assert!((ui.scroll_y("list") - 80.0).abs() < 0.01);

    // Switching content key resets scroll BEFORE layout (zero 1-frame flash)
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build("colours"));
    assert_eq!(ui.scroll_y("list"), 0.0);
    assert!(
        (ui.rect("row-0").unwrap().y - top_y).abs() < 0.01,
        "first row returns to top on key change frame"
    );

    // Programmatic set_scroll_y defers clamping to layout (so growing content isn't clamped to stale bounds),
    // then layout writes back the clamped offset; reset_scroll returns to 0.
    ui.set_scroll_y("list", 9999.0);
    ui.begin_frame(Input::default(), vp, 0.016);
    let _ = ui.end_frame(build("colours"));
    assert!(
        (ui.scroll_y("list") - 200.0).abs() < 0.01,
        "10*30 - 100 = 200 max scroll"
    );
    ui.reset_scroll("list");
    assert_eq!(ui.scroll_y("list"), 0.0);
}

#[test]
fn image_element_decodes_png_and_lays_out_intrinsic_and_explicit_sizes() {
    use morf::prelude::{Image, image, row};

    fn encode_rgba_png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        fn crc32(data: &[u8]) -> u32 {
            let mut c = 0xFFFF_FFFFu32;
            for &b in data {
                c ^= u32::from(b);
                for _ in 0..8 {
                    c = if c & 1 != 0 {
                        0xEDB8_8320 ^ (c >> 1)
                    } else {
                        c >> 1
                    };
                }
            }
            !c
        }
        fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
            out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            let start = out.len();
            out.extend_from_slice(tag);
            out.extend_from_slice(payload);
            out.extend_from_slice(&crc32(&out[start..]).to_be_bytes());
        }
        let mut raw = Vec::new();
        for y in 0..h as usize {
            raw.push(0);
            raw.extend_from_slice(&rgba[y * w as usize * 4..(y + 1) * w as usize * 4]);
        }
        let (mut s1, mut s2) = (1u32, 0u32);
        for &b in &raw {
            s1 = (s1 + u32::from(b)) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        let len = raw.len() as u16;
        let mut zlib = vec![0x78, 0x01, 0x01];
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw);
        zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &zlib);
        chunk(&mut png, b"IEND", &[]);
        png
    }

    let pixels = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    assert!(Image::from_rgba(0, 2, vec![]).is_err());
    assert!(Image::from_rgba(2, 2, vec![0; 4]).is_err());
    let img = Image::from_png(&encode_rgba_png(2, 2, &pixels)).expect("decode valid PNG");
    assert_eq!(
        (img.width(), img.height(), img.texels().data()),
        (2, 2, pixels.as_slice())
    );
    let same = Image::from_rgba(2, 2, pixels.clone()).expect("same rgba");
    assert_eq!(img.content_hash(), same.content_hash());

    let mut ui = Ui::default();
    let root = row([
        image(img.clone()).id("intrinsic"),
        image(img).size(48.0, 24.0).radius(6.0).id("sized"),
    ])
    .w(100.0)
    .h(40.0);
    let _ = ui
        .frame(root, Some(Size::new(100.0, 40.0)), Input::default(), 0.016)
        .expect("frame");
    let intr = ui.rect("intrinsic").expect("intrinsic rect");
    let sized = ui.rect("sized").expect("sized rect");
    assert!((intr.w - 2.0).abs() < 0.01 && (intr.h - 2.0).abs() < 0.01);
    assert!((sized.w - 48.0).abs() < 0.01 && (sized.h - 24.0).abs() < 0.01);
}

#[test]
fn ui_fallback_font_chains_into_default_font_for_shaping_and_measurement() {
    use morf::prelude::Font;
    fn minimal_ttf(ch: char, adv: u16) -> Vec<u8> {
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
        let mut loca = Vec::new();
        for v in [0u32, 0u32, g1.len() as u32] {
            loca.extend_from_slice(&v.to_be_bytes());
        }
        let code = ch as u32;
        let mut cmap = Vec::new();
        for v in [0u16, 1, 3, 10] {
            cmap.extend_from_slice(&v.to_be_bytes());
        }
        cmap.extend_from_slice(&12u32.to_be_bytes());
        for v in [12u16, 0] {
            cmap.extend_from_slice(&v.to_be_bytes());
        }
        for v in [28u32, 0, 1, code, code, 1] {
            cmap.extend_from_slice(&v.to_be_bytes());
        }
        let (mut head, mut hhea, mut maxp, mut hmtx) =
            (vec![0u8; 54], vec![0u8; 36], vec![0u8; 6], Vec::new());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        head[50..52].copy_from_slice(&1i16.to_be_bytes());
        hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
        hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
        hhea[34..36].copy_from_slice(&2u16.to_be_bytes());
        maxp[4..6].copy_from_slice(&2u16.to_be_bytes());
        for (a, l) in [(400u16, 0i16), (adv, 0)] {
            hmtx.extend_from_slice(&a.to_be_bytes());
            hmtx.extend_from_slice(&l.to_be_bytes());
        }
        let tables: Vec<([u8; 4], Vec<u8>)> = vec![
            (*b"cmap", cmap),
            (*b"glyf", g1),
            (*b"head", head),
            (*b"hhea", hhea),
            (*b"hmtx", hmtx),
            (*b"loca", loca),
            (*b"maxp", maxp),
        ];
        let mut out = Vec::new();
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        let mut off = 12 + tables.len() * 16;
        for (tag, d) in &tables {
            out.extend_from_slice(tag);
            out.extend_from_slice(&0u32.to_be_bytes());
            out.extend_from_slice(&(off as u32).to_be_bytes());
            out.extend_from_slice(&(d.len() as u32).to_be_bytes());
            off += (d.len() + 3) & !3;
        }
        for (_, d) in &tables {
            out.extend_from_slice(d);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    let primary = Font::from_bytes("Primary", &minimal_ttf('F', 500)).expect("primary");
    let music = Font::from_bytes("Music", &minimal_ttf('♯', 650)).expect("music");
    let mut ui = Ui::default();
    // Registering fallback before or after default font must chain into the active default face.
    ui.fallback_font(music).font(primary);
    let def = ui.default_font().expect("default font");
    let face = def.face.as_ref().expect("face");
    assert_eq!(face.fallbacks().len(), 1);
    let shaped = face.shape_text_with_fallbacks("F♯", 20.0, &[]);
    assert_eq!(shaped.len(), 2);
    assert_eq!((shaped[0].0, shaped[0].1.glyph_id), (0, 1));
    assert_eq!((shaped[1].0, shaped[1].1.glyph_id), (1, 1));
    assert!((def.measure("F♯", 20.0, &[]).w - 23.0).abs() < 0.1);

    // Idempotent set_default_font & fallback_font (even after fallback hashes are folded into the face).
    let gen_after_first = ui.theme_gen();
    let primary_same = Font::from_bytes("Primary", &minimal_ttf('F', 500)).expect("primary same");
    let music_same = Font::from_bytes("Music", &minimal_ttf('♯', 650)).expect("music same");
    ui.set_default_font(primary_same.clone());
    assert_eq!(
        ui.theme_gen(),
        gen_after_first,
        "identical set_default_font must not bump theme_gen"
    );
    ui.set_default_font(primary_same);
    assert_eq!(
        ui.theme_gen(),
        gen_after_first,
        "repeated set_default_font must remain idempotent"
    );
    ui.fallback_font(music_same);
    assert_eq!(
        ui.theme_gen(),
        gen_after_first,
        "duplicate fallback_font must not bump theme_gen"
    );
    assert_eq!(
        ui.default_font()
            .unwrap()
            .face
            .as_ref()
            .unwrap()
            .fallbacks()
            .len(),
        1
    );

    let mut different = Font::from_bytes("Primary", &minimal_ttf('F', 500)).expect("different");
    different.size_px += 2.0;
    ui.set_default_font(different);
    assert_eq!(
        ui.theme_gen(),
        gen_after_first + 1,
        "changed font must bump theme_gen"
    );
}

/// A row of three pads and a clipped box holding a pad; `d` nudges the middle pad and the boxed one.
fn nudged(d: (f32, f32)) -> El {
    col![
        row![
            block(60.0, 30.0).id("a"),
            block(40.0, 30.0).id("b").nudge(d.0, d.1),
            block(50.0, 30.0).id("c")
        ]
        .id("row"),
        stack![
            block(40.0, 30.0)
                .fill(Color::oklch(0.7, 0.2, 30.0))
                .id("inner")
                .nudge(d.0, d.1)
        ]
        .id("box")
        .size(60.0, 40.0)
        .clip(),
    ]
    .gap(40.0)
    .pad(50.0)
}

/// Axiom (CSS `position: relative`): a nudge moves the element and its hit rect by exactly the nudge, negative
/// included; its parent's size and its siblings stay where the un-nudged layout put them.
#[test]
fn a_nudge_moves_the_element_and_its_hits_but_not_its_neighbours() {
    let rects = |d| {
        let mut ui = Ui::default();
        ui.frame(nudged(d), Some(VP), Input::default(), 0.016)
            .expect("frame");
        let got = ["a", "b", "c", "row", "box", "inner"]
            .map(|id| ui.rect(id).unwrap_or_else(|| panic!("{id} laid out")));
        (ui, got)
    };
    let (_, base) = rects((0.0, 0.0));
    for d in [(-25.0, 17.0), (13.0, -45.0)] {
        let (mut ui, got) = rects(d);
        for (k, id) in ["a", "c", "row", "box"].iter().enumerate() {
            let k = [0, 2, 3, 4][k];
            assert_eq!(got[k], base[k], "{id} stays put under nudge {d:?}");
        }
        for k in [1, 5] {
            let (g, b) = (got[k], base[k]);
            assert_eq!(
                (g.x, g.y, g.w, g.h),
                (b.x + d.0, b.y + d.1, b.w, b.h),
                "nudged by {d:?}"
            );
        }
        // Hit where it is, not where it was (the old centre lies outside the moved rect for both nudges).
        let (now, was) = (
            Vec2::new(got[1].x + got[1].w * 0.5, got[1].y + got[1].h * 0.5),
            Vec2::new(base[1].x + base[1].w * 0.5, base[1].y + base[1].h * 0.5),
        );
        assert!(
            !rect_contains_pt(got[1], was),
            "test premise: the nudge clears the old centre"
        );
        ui.frame(
            nudged(d),
            Some(VP),
            PointerInput {
                pos: Some(now),
                ..PointerInput::default()
            }
            .into(),
            0.016,
        )
        .expect("frame");
        assert!(ui.hovered("b"), "hit at the nudged rect {d:?}");
        ui.frame(
            nudged(d),
            Some(VP),
            PointerInput {
                pos: Some(was),
                ..PointerInput::default()
            }
            .into(),
            0.016,
        )
        .expect("frame");
        assert!(!ui.hovered("b"), "no hit at the old rect {d:?}");
    }
}

fn rect_contains_pt(r: Rect, p: Vec2) -> bool {
    p.x >= r.x && p.x < r.x + r.w && p.y >= r.y && p.y < r.y + r.h
}

/// Content nudged past a clipped parent is cut at the parent's edge, and moving a nudge repaints both the rect it
/// left and the rect it took.
#[test]
fn nudged_content_clips_to_its_parent_and_damages_old_and_new() {
    use morf::{Pixmap, SoftwareRenderer};
    let (w, h) = (VP.w as u32, VP.h as u32);
    let (mut r, mut pix) = (SoftwareRenderer::new(w, h), Pixmap::new(w, h));
    let mut ui = Ui::default();
    let mut frame = |d, r: &mut SoftwareRenderer, pix: &mut Pixmap| {
        ui.frame(nudged(d), Some(VP), Input::default(), 0.016)
            .expect("frame");
        r.render_scene(ui.scene(), pix);
        (
            ui.rect("box").expect("box"),
            ui.rect("inner").expect("inner"),
        )
    };
    let d0 = (-20.0, -10.0);
    let (bx, inner0) = frame(d0, &mut r, &mut pix);
    let px = |pix: &Pixmap, x: f32, y: f32| pix.pixel(x as u32, y as u32);
    let bg = px(&pix, 2.0, 2.0);
    // Inside the box and the nudged pad: painted. Inside the nudged pad but outside the box: clipped away.
    let near = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 2);
    let pad = px(&pix, bx.x + 2.0, bx.y + 2.0);
    assert!(
        !near(pad, bg),
        "the pad shows inside its clipped parent: {pad:?} vs {bg:?}"
    );
    assert!(
        inner0.x < bx.x && inner0.y < bx.y,
        "test premise: the pad pokes out up-left"
    );
    let out = px(&pix, inner0.x + 2.0, inner0.y + 2.0);
    assert!(
        near(out, bg) && !near(out, pad),
        "clipped outside the parent: {out:?}"
    );
    let d1 = (25.0, 15.0);
    let (_, inner1) = frame(d1, &mut r, &mut pix);
    let dmg: Vec<[u32; 4]> = r.damage_px(w, h).collect();
    // Every pixel the pad left or took inside the box lies in some damage rect.
    let covered = |q: Rect| {
        let (x0, y0, x1, y1) = (
            q.x.max(bx.x),
            q.y.max(bx.y),
            (q.x + q.w).min(bx.x + bx.w),
            (q.y + q.h).min(bx.y + bx.h),
        );
        (x0 as u32..x1 as u32).all(|x| {
            (y0 as u32..y1 as u32).all(|y| {
                dmg.iter()
                    .any(|d| x >= d[0] && x < d[0] + d[2] && y >= d[1] && y < d[1] + d[3])
            })
        })
    };
    assert!(
        covered(inner0) && covered(inner1),
        "damage {dmg:?} covers old {inner0:?} and new {inner1:?}"
    );
}

#[test]
fn double_click_uses_ergonomic_default_thresholds_and_supports_configuration() {
    let mut ui = Ui::default();
    assert!(
        (ui.double_click_max_secs() - morf::DEFAULT_DOUBLE_CLICK_MAX_SECS).abs() < 1e-9
            && ui.double_click_max_secs() >= 0.45,
        "default double-click window should match desktop ergonomics (got {}s)",
        ui.double_click_max_secs()
    );
    assert!(
        (ui.double_click_max_px() - morf::DEFAULT_DOUBLE_CLICK_MAX_PX).abs() < 1e-6
            && ui.double_click_max_px() >= 6.0,
        "default double-click spatial tolerance should be >= 6px (got {}px)",
        ui.double_click_max_px()
    );
    settle(&mut ui);
    let a = center(&ui, "a");

    // 450ms apart and 7px travel: must register under the default 500ms / 8px thresholds.
    step(&mut ui, press(a, Button::Primary), 1.0);
    assert!(!ui.double_click("a"));
    step(&mut ui, release(a, Button::Primary), 0.20);
    step(
        &mut ui,
        press(Vec2::new(a.x + 7.0, a.y), Button::Primary),
        0.25,
    );
    assert!(
        ui.double_click("a"),
        "450ms / 7px second press should count as double-click with desktop defaults"
    );

    // Beyond 500ms (550ms) must NOT double-click.
    step(&mut ui, release(a, Button::Primary), 0.10);
    step(&mut ui, press(a, Button::Primary), 1.0);
    step(&mut ui, release(a, Button::Primary), 0.25);
    step(&mut ui, press(a, Button::Primary), 0.30);
    assert!(
        !ui.double_click("a"),
        "550ms second press exceeds default 500ms threshold"
    );

    // Beyond 8px (9.5px) must NOT double-click even when fast.
    step(&mut ui, release(a, Button::Primary), 0.02);
    step(&mut ui, press(a, Button::Primary), 1.0);
    step(&mut ui, release(a, Button::Primary), 0.02);
    step(
        &mut ui,
        press(Vec2::new(a.x + 9.5, a.y), Button::Primary),
        0.02,
    );
    assert!(
        !ui.double_click("a"),
        "9.5px travel exceeds default 8px threshold"
    );

    // Custom thresholds tighten both timing and distance.
    ui.set_double_click_thresholds(0.20, 4.0);
    assert_eq!(ui.double_click_max_secs(), 0.20);
    assert_eq!(ui.double_click_max_px(), 4.0);
    step(&mut ui, release(a, Button::Primary), 0.01);
    step(&mut ui, press(a, Button::Primary), 1.0);
    step(&mut ui, release(a, Button::Primary), 0.12);
    step(&mut ui, press(a, Button::Primary), 0.13);
    assert!(
        !ui.double_click("a"),
        "250ms exceeds custom 200ms threshold"
    );
    step(&mut ui, release(a, Button::Primary), 0.05);
    step(
        &mut ui,
        press(Vec2::new(a.x + 3.0, a.y), Button::Primary),
        0.05,
    );
    assert!(
        ui.double_click("a"),
        "100ms / 3px fits custom 200ms / 4px thresholds"
    );

    // Negative / NaN / ±INFINITY inputs sanitize cleanly.
    ui.set_double_click_thresholds(-1.0, f32::NAN);
    assert_eq!(ui.double_click_max_secs(), 0.0);
    assert_eq!(ui.double_click_max_px(), morf::DEFAULT_DOUBLE_CLICK_MAX_PX);
    ui.set_double_click_thresholds(f64::INFINITY, f32::NEG_INFINITY);
    assert_eq!(
        ui.double_click_max_secs(),
        morf::DEFAULT_DOUBLE_CLICK_MAX_SECS
    );
    assert_eq!(ui.double_click_max_px(), morf::DEFAULT_DOUBLE_CLICK_MAX_PX);
    ui.set_double_click_thresholds(f64::NEG_INFINITY, f32::INFINITY);
    assert_eq!(
        ui.double_click_max_secs(),
        morf::DEFAULT_DOUBLE_CLICK_MAX_SECS
    );
    assert_eq!(ui.double_click_max_px(), morf::DEFAULT_DOUBLE_CLICK_MAX_PX);

    // Dragging beyond threshold breaks the multi-click chain so a follow-up click is NOT a
    // double-click even within 500ms at the original press point.
    step(&mut ui, release(a, Button::Primary), 0.02);
    step(&mut ui, press(a, Button::Primary), 1.0);
    step(
        &mut ui,
        PointerInput {
            pos: Some(Vec2::new(a.x, a.y - 30.0)),
            down: Buttons::default().set(Button::Primary, true),
            ..PointerInput::default()
        }
        .into(),
        0.02,
    );
    step(
        &mut ui,
        release(Vec2::new(a.x, a.y - 30.0), Button::Primary),
        0.02,
    );
    step(&mut ui, press(a, Button::Primary), 0.20);
    assert!(
        !ui.double_click("a"),
        "a 30px drag must break any pending double-click chain"
    );

    // Typing or pressing a key between two clicks breaks the multi-click chain.
    step(&mut ui, release(a, Button::Primary), 0.02);
    step(
        &mut ui,
        Input {
            text: "75".into(),
            ..Input::default()
        },
        0.02,
    );
    step(&mut ui, press(a, Button::Primary), 0.20);
    assert!(
        !ui.double_click("a"),
        "typing between two clicks must break any pending double-click chain"
    );
}

#[test]
fn end_frame_prunes_focus_when_element_vanishes_or_becomes_disabled() {
    let vp = Size::new(240.0, 120.0);
    let mut ui = Ui::new(Look::StudioDark);

    // Frame 1: emit two focusable elements and focus "field" programmatically (focus_visible = true).
    let tree_enabled = || {
        col![
            block(160.0, 28.0)
                .control(A11y::new("Preset", "textbox"))
                .id("field"),
            block(80.0, 28.0).focusable().id("btn"),
        ]
        .gap(8.0)
    };
    let _ = ui
        .frame(tree_enabled(), Some(vp), Input::default(), 0.016)
        .unwrap();
    ui.focus("field");
    let ime_focused = ui
        .frame(tree_enabled(), Some(vp), Input::default(), 0.016)
        .unwrap()
        .ime;
    assert!(ui.focused("field") && ui.focus_visible("field") && ui.has_visible_focus());
    assert!(ime_focused.is_some(), "focused textbox exposes IME rect");

    // Frame 2: "field" vanishes (e.g., modal/panel closed) -> end_frame must prune focus & IME.
    let ime_vanished = ui
        .frame(
            col![block(80.0, 28.0).focusable().id("btn")],
            Some(vp),
            Input::default(),
            0.016,
        )
        .unwrap()
        .ime;
    assert!(
        !ui.focused("field") && !ui.focus_visible("field") && !ui.has_visible_focus(),
        "vanished element must not retain stale focus or focus_visible"
    );
    assert_eq!(ui.focus_key(), None);
    assert_eq!(
        ime_vanished, None,
        "pruned focus must clear frame.ime on the same frame"
    );

    // Frame 3: re-focus "field", then disable it directly -> end_frame must prune focus.
    let _ = ui
        .frame(tree_enabled(), Some(vp), Input::default(), 0.016)
        .unwrap();
    ui.focus("field");
    let _ = ui
        .frame(tree_enabled(), Some(vp), Input::default(), 0.016)
        .unwrap();
    assert!(ui.focused("field") && ui.focus_visible("field"));

    let ime_disabled = ui
        .frame(
            col![
                block(160.0, 28.0)
                    .control(A11y::new("Preset", "textbox"))
                    .disabled()
                    .id("field"),
                block(80.0, 28.0).focusable().id("btn"),
            ]
            .gap(8.0),
            Some(vp),
            Input::default(),
            0.016,
        )
        .unwrap()
        .ime;
    assert!(
        !ui.focused("field") && !ui.focus_visible("field") && !ui.has_visible_focus(),
        "directly disabled element must lose focus on end_frame"
    );
    assert_eq!(ime_disabled, None);

    // Frame 4: re-focus "field", then disable its parent container -> end_frame must prune focus.
    let _ = ui
        .frame(tree_enabled(), Some(vp), Input::default(), 0.016)
        .unwrap();
    ui.focus("field");
    let _ = ui
        .frame(tree_enabled(), Some(vp), Input::default(), 0.016)
        .unwrap();
    assert!(ui.focused("field") && ui.focus_visible("field"));

    let _ = ui
        .frame(
            col![block(160.0, 28.0).focusable().id("field")].disabled(),
            Some(vp),
            Input::default(),
            0.016,
        )
        .unwrap();
    assert!(
        !ui.focused("field") && !ui.focus_visible("field") && !ui.has_visible_focus(),
        "element inside disabled ancestor must lose focus on end_frame"
    );
}

#[test]
fn cancel_clears_focus_focus_visible_active_drag_and_emits_edit_end() {
    let vp = Size::new(240.0, 120.0);
    let mut ui = Ui::new(Look::StudioDark);
    let tree = || col![block(120.0, 40.0).focusable().id("knob")];

    let _ = ui.frame(tree(), Some(vp), Input::default(), 0.016).unwrap();
    ui.focus("knob");
    assert!(ui.focused("knob") && ui.focus_visible("knob"));

    let pos = center(&ui, "knob");
    let _ = ui
        .frame(tree(), Some(vp), press(pos, Button::Primary), 0.016)
        .unwrap();
    assert!(ui.active("knob"), "pointer press activates drag target");

    // Re-enable focus_visible programmatically before cancel to verify both flags clear.
    ui.focus("knob");
    assert!(ui.focused("knob") && ui.focus_visible("knob"));

    ui.cancel();
    assert!(
        !ui.focused("knob") && !ui.focus_visible("knob") && !ui.has_visible_focus(),
        "cancel() must clear focused and focus_visible"
    );
    assert_eq!(ui.focus_key(), None);
    assert!(!ui.active("knob"), "cancel() must clear active capture");
    assert!(
        ui.edits()
            .iter()
            .any(|(id, e)| *id == Id::from("knob") && *e == Edit::End),
        "cancel() must emit Edit::End for the interrupted active drag"
    );
}

#[test]
fn end_frame_preserves_focus_when_scrolled_outside_viewport_clip() {
    let vp = Size::new(200.0, 100.0);
    let mut ui = Ui::new(Look::StudioDark);
    let make_tree = |target_disabled: bool| {
        let mut target = block(160.0, 30.0).focusable().id("top_item");
        if target_disabled {
            target = target.disabled();
        }
        col![
            target,
            block(160.0, 30.0).id("spacer_1"),
            block(160.0, 30.0).id("spacer_2"),
            block(160.0, 30.0).id("spacer_3"),
            block(160.0, 30.0).id("spacer_4"),
            block(160.0, 30.0).focusable().id("bottom_item"),
        ]
        .gap(10.0)
        .h(80.0)
        .scroll()
        .id("scroller")
    };

    // Frame 1: focus "top_item" while visible at scroll y = 0.
    let _ = ui
        .frame(make_tree(false), Some(vp), Input::default(), 0.016)
        .unwrap();
    ui.focus("top_item");
    let _ = ui
        .frame(make_tree(false), Some(vp), Input::default(), 0.016)
        .unwrap();
    assert!(ui.focused("top_item") && ui.focus_visible("top_item"));

    // Frame 2: scroll down past "top_item" so its clipped hit_rect has 0 height (omitted from hit_entries).
    ui.set_scroll_offset("scroller", Vec2::new(0.0, 150.0));
    let _ = ui
        .frame(make_tree(false), Some(vp), Input::default(), 0.016)
        .unwrap();
    let top_rect = ui
        .rect("top_item")
        .expect("scrolled-out item still has laid-out rect");
    let scroller_rect = ui.rect("scroller").expect("scroller rect");
    assert!(
        top_rect.y + top_rect.h <= scroller_rect.y,
        "test precondition: top_item ({top_rect:?}) must be scrolled completely above scroller viewport ({scroller_rect:?})"
    );
    assert!(
        ui.focused("top_item") && ui.focus_visible("top_item"),
        "scrolling a focused element outside its scroll viewport clip rect must preserve keyboard focus"
    );

    // Frame 3: disabling the scrolled-out focused element still prunes focus cleanly.
    let _ = ui
        .frame(make_tree(true), Some(vp), Input::default(), 0.016)
        .unwrap();
    assert!(
        !ui.focused("top_item") && !ui.focus_visible("top_item") && !ui.has_visible_focus(),
        "disabled scrolled-out element must still have focus pruned"
    );
}

#[test]
fn any_button_capture_supports_primary_secondary_middle_drag_release_and_payloads() {
    let vp = Size::new(320.0, 200.0);
    let make_tree = || {
        col![
            row![
                block(80.0, 60.0).id("canvas").capture_buttons(Buttons::ALL),
                block(80.0, 60.0).id("drop_dst"),
            ]
            .gap(20.0)
            .id("group")
        ]
    };

    for button in [Button::Primary, Button::Secondary, Button::Middle] {
        let mut ui = Ui::new(Look::StudioDark);
        let _ = ui
            .frame(make_tree(), Some(vp), Input::default(), 0.016)
            .unwrap();
        let start = center(&ui, "canvas");
        let dst = center(&ui, "drop_dst");
        let start_mods = Mods {
            ctrl: button == Button::Secondary,
            alt: button == Button::Middle,
            shift: false,
            meta: false,
        };

        // 1. Click without dragging past threshold fires clicked_with(button) and Edit Begin/End.
        let _ = ui
            .frame(
                make_tree(),
                Some(vp),
                PointerInput {
                    pos: Some(start),
                    down: Buttons::from(button),
                    pressed: Some(button),
                    mods: start_mods,
                    ..PointerInput::default()
                }
                .into(),
                0.016,
            )
            .unwrap();
        assert!(ui.active("canvas"), "{button:?}: press activates target");
        assert_eq!(ui.active_id(), Some(Id::of("canvas")));
        assert_eq!(ui.active_button(), Some(button));
        assert!(ui.active_with("canvas", button));
        assert!(ui.group_held("group"));
        assert_eq!(ui.drag_button("canvas"), Some(button));
        assert_eq!(ui.press_mods("canvas"), Some(start_mods));
        assert_eq!(ui.edits(), &[(Id::of("canvas"), Edit::Begin)]);
        assert!(!ui.dragged("canvas"));

        let _ = ui
            .frame(
                make_tree(),
                Some(vp),
                PointerInput {
                    pos: Some(Vec2::new(start.x + 1.0, start.y)),
                    released: Some(button),
                    ..PointerInput::default()
                }
                .into(),
                0.016,
            )
            .unwrap();
        assert!(!ui.active("canvas"), "{button:?}: release clears active");
        assert_eq!(ui.active_button(), None);
        assert_eq!(ui.edits(), &[(Id::of("canvas"), Edit::End)]);
        assert!(
            ui.clicked_with("canvas", button),
            "{button:?}: release within threshold registers click"
        );
        assert_eq!(
            ui.clicked("canvas"),
            button == Button::Primary,
            "clicked() stays primary-only"
        );

        // 2. Full drag past threshold: tracks deltas, Shift-scaled travel, axis, payload drop,
        //    release-frame readability, and suppresses click on release.
        let _ = ui
            .frame(
                make_tree(),
                Some(vp),
                PointerInput {
                    pos: Some(start),
                    down: Buttons::from(button),
                    pressed: Some(button),
                    mods: start_mods,
                    ..PointerInput::default()
                }
                .into(),
                0.016,
            )
            .unwrap();
        ui.start_drag("canvas", 42_u32);
        assert_eq!(ui.dragging::<u32>(), Some(&42));

        // Move 10px right without Shift, then 10px right with Shift.
        let mid = Vec2::new(start.x + 10.0, start.y);
        let _ = ui
            .frame(
                make_tree(),
                Some(vp),
                PointerInput {
                    pos: Some(mid),
                    down: Buttons::from(button),
                    ..PointerInput::default()
                }
                .into(),
                0.016,
            )
            .unwrap();
        assert!(ui.dragged("canvas"), "{button:?}: moved past threshold");
        assert!(ui.dragged_with("canvas", button));
        for other in [Button::Primary, Button::Secondary, Button::Middle] {
            if other != button {
                assert!(!ui.dragged_with("canvas", other));
                assert!(!ui.active_with("canvas", other));
            }
        }
        assert_eq!(ui.drag_delta_px("canvas"), Vec2::new(10.0, 0.0));
        assert_eq!(ui.drag_axis("canvas"), Some(Axis::X));

        let shifted_pt = Vec2::new(mid.x + 10.0, mid.y);
        let _ = ui
            .frame(
                make_tree(),
                Some(vp),
                PointerInput {
                    pos: Some(shifted_pt),
                    down: Buttons::from(button),
                    mods: Mods {
                        shift: true,
                        ..Mods::default()
                    },
                    ..PointerInput::default()
                }
                .into(),
                0.016,
            )
            .unwrap();
        assert_eq!(ui.drag_delta_px("canvas"), Vec2::new(10.0, 0.0));
        let travel_fine = ui.drag_travel("canvas", FINE_DRAG);
        assert!(
            (travel_fine.x - (10.0 + 10.0 * FINE_DRAG)).abs() < 1e-4,
            "{button:?}: expected fine travel 11.0, got {travel_fine:?}"
        );
        // press_mods remains the modifiers from press even though Shift changed mid-drag.
        assert_eq!(ui.press_mods("canvas"), Some(start_mods));

        // Release over drop_dst: payload lands once; travel/button/press_mods remain readable on release frame.
        let _ = ui
            .frame(
                make_tree(),
                Some(vp),
                PointerInput {
                    pos: Some(dst),
                    released: Some(button),
                    ..PointerInput::default()
                }
                .into(),
                0.016,
            )
            .unwrap();
        assert!(!ui.active("canvas"));
        assert_eq!(ui.active_button(), None);
        assert!(!ui.dragged("canvas"));
        assert!(!ui.clicked_with("canvas", button));
        assert_eq!(ui.edits(), &[(Id::of("canvas"), Edit::End)]);
        assert_eq!(ui.drag_button("canvas"), Some(button));
        assert_eq!(ui.press_mods("canvas"), Some(start_mods));
        assert_eq!(ui.dropped_on::<u32>("drop_dst"), Some(42));
        assert_eq!(ui.dropped_on::<u32>("drop_dst"), None);
    }
}

#[test]
fn non_captured_buttons_pass_through_without_capturing_or_disrupting_active_drag() {
    let vp = Size::new(320.0, 200.0);
    let make_tree = || {
        row![
            block(70.0, 50.0).id("default_el"),
            block(70.0, 50.0)
                .id("middle_only")
                .capture_buttons(Button::Middle),
            block(70.0, 50.0)
                .id("prim_mid")
                .capture_buttons(Button::Primary | Button::Middle),
            block(70.0, 50.0)
                .id("none_el")
                .capture_buttons(Buttons::NONE),
        ]
        .gap(10.0)
    };

    let mut ui = Ui::new(Look::StudioDark);
    let _ = ui
        .frame(make_tree(), Some(vp), Input::default(), 0.016)
        .unwrap();

    // 1. Default element stays primary-only: Secondary & Middle never capture/drag/emit edits,
    //    yet still deliver clicked_with on press+release over the target.
    let def = center(&ui, "default_el");
    for b in [Button::Secondary, Button::Middle] {
        let _ = ui
            .frame(make_tree(), Some(vp), press(def, b), 0.016)
            .unwrap();
        assert!(!ui.active("default_el"), "default must not capture {b:?}");
        assert_eq!(ui.active_button(), None);
        assert!(ui.edits().is_empty());

        let _ = ui
            .frame(
                make_tree(),
                Some(vp),
                PointerInput {
                    pos: Some(Vec2::new(def.x + 15.0, def.y)),
                    down: Buttons::from(b),
                    ..PointerInput::default()
                }
                .into(),
                0.016,
            )
            .unwrap();
        assert!(!ui.dragged("default_el"));
        assert_eq!(ui.drag_delta_px("default_el"), Vec2::ZERO);

        let _ = ui
            .frame(make_tree(), Some(vp), release(def, b), 0.016)
            .unwrap();
        assert!(ui.edits().is_empty());
        assert!(
            ui.clicked_with("default_el", b),
            "non-captured {b:?} still delivers clicked_with on default element"
        );
    }

    // 2. Middle-only element ignores Primary & Secondary capture (including no focus steal),
    //    while capturing Middle drags.
    ui.focus("default_el");
    let mid_el = center(&ui, "middle_only");
    for non_cap in [Button::Primary, Button::Secondary] {
        let _ = ui
            .frame(make_tree(), Some(vp), press(mid_el, non_cap), 0.016)
            .unwrap();
        assert!(
            !ui.active("middle_only"),
            "middle_only must not capture {non_cap:?}"
        );
        assert_eq!(ui.active_button(), None);
        assert!(ui.edits().is_empty());
        assert!(
            ui.focused("default_el"),
            "non-captured {non_cap:?} must not steal focus"
        );

        let _ = ui
            .frame(
                make_tree(),
                Some(vp),
                PointerInput {
                    pos: Some(Vec2::new(mid_el.x + 12.0, mid_el.y)),
                    down: Buttons::from(non_cap),
                    ..PointerInput::default()
                }
                .into(),
                0.016,
            )
            .unwrap();
        assert!(!ui.dragged("middle_only"));
        assert_eq!(ui.drag_delta_px("middle_only"), Vec2::ZERO);

        let _ = ui
            .frame(make_tree(), Some(vp), release(mid_el, non_cap), 0.016)
            .unwrap();
        assert!(ui.edits().is_empty());
    }

    // 3. Buttons::NONE captures nothing at all.
    let none_c = center(&ui, "none_el");
    for b in [Button::Primary, Button::Secondary, Button::Middle] {
        let _ = ui
            .frame(make_tree(), Some(vp), press(none_c, b), 0.016)
            .unwrap();
        assert!(!ui.active("none_el"));
        assert_eq!(ui.active_button(), None);
        assert!(ui.edits().is_empty());
        let _ = ui
            .frame(make_tree(), Some(vp), release(none_c, b), 0.016)
            .unwrap();
    }

    // 4. Chorded button isolation: while Middle holds capture on "prim_mid", pressing and
    //    releasing Primary or Secondary does not steal, cancel, or release the Middle drag.
    let pm = center(&ui, "prim_mid");
    let _ = ui
        .frame(make_tree(), Some(vp), press(pm, Button::Middle), 0.016)
        .unwrap();
    assert!(ui.active_with("prim_mid", Button::Middle));

    // Press Primary while Middle is held.
    let _ = ui
        .frame(
            make_tree(),
            Some(vp),
            PointerInput {
                pos: Some(pm),
                down: Button::Middle | Button::Primary,
                pressed: Some(Button::Primary),
                ..PointerInput::default()
            }
            .into(),
            0.016,
        )
        .unwrap();
    assert!(ui.active_with("prim_mid", Button::Middle));
    assert!(ui.edits().is_empty());

    // Drag while both held -> delta accrues to the Middle capture.
    let p2 = Vec2::new(pm.x + 14.0, pm.y + 6.0);
    let _ = ui
        .frame(
            make_tree(),
            Some(vp),
            PointerInput {
                pos: Some(p2),
                down: Button::Middle | Button::Primary,
                ..PointerInput::default()
            }
            .into(),
            0.016,
        )
        .unwrap();
    assert!(ui.dragged_with("prim_mid", Button::Middle));
    assert_eq!(ui.drag_delta_px("prim_mid"), Vec2::new(14.0, 6.0));

    // Release Primary while Middle stays down -> Middle capture continues uninterrupted.
    let _ = ui
        .frame(
            make_tree(),
            Some(vp),
            PointerInput {
                pos: Some(p2),
                down: Buttons::MIDDLE,
                released: Some(Button::Primary),
                ..PointerInput::default()
            }
            .into(),
            0.016,
        )
        .unwrap();
    assert!(ui.active_with("prim_mid", Button::Middle));
    assert!(ui.edits().is_empty());

    // Releasing Middle ends the capture cleanly.
    let _ = ui
        .frame(make_tree(), Some(vp), release(p2, Button::Middle), 0.016)
        .unwrap();
    assert!(!ui.active("prim_mid"));
    assert_eq!(ui.active_button(), None);
    assert_eq!(ui.edits(), &[(Id::of("prim_mid"), Edit::End)]);
}

#[test]
fn secondary_and_middle_capture_cancel_via_escape_cancel_and_close() {
    let vp = Size::new(240.0, 120.0);
    let make_tree = || {
        row![
            block(80.0, 50.0).id("pad").capture_buttons(Buttons::ALL),
            block(80.0, 50.0).id("dst"),
        ]
        .gap(10.0)
    };

    for button in [Button::Secondary, Button::Middle] {
        // A. Escape key cancels in-flight capture and blocks payload drop.
        let mut ui = Ui::new(Look::StudioDark);
        let _ = ui
            .frame(make_tree(), Some(vp), Input::default(), 0.016)
            .unwrap();
        let p = center(&ui, "pad");
        let dst = center(&ui, "dst");
        let _ = ui
            .frame(make_tree(), Some(vp), press(p, button), 0.016)
            .unwrap();
        ui.start_drag("pad", 7_u32);
        let _ = ui
            .frame(
                make_tree(),
                Some(vp),
                PointerInput {
                    pos: Some(Vec2::new(p.x + 12.0, p.y)),
                    down: Buttons::from(button),
                    ..PointerInput::default()
                }
                .into(),
                0.016,
            )
            .unwrap();
        assert!(ui.dragged_with("pad", button));

        let _ = ui
            .frame(make_tree(), Some(vp), keys(&[Key::Escape]), 0.016)
            .unwrap();
        assert!(!ui.active("pad"));
        assert_eq!(ui.active_button(), None);
        assert!(!ui.dragged("pad"));
        assert_eq!(ui.drag_button("pad"), None);
        assert_eq!(ui.press_mods("pad"), None);
        assert_eq!(ui.edits(), &[(Id::of("pad"), Edit::End)]);

        // Releasing after Escape must not drop the cancelled payload or emit a second Edit::End.
        let _ = ui
            .frame(make_tree(), Some(vp), release(dst, button), 0.016)
            .unwrap();
        assert_eq!(ui.dropped_on::<u32>("dst"), None);
        assert!(ui.edits().is_empty());

        // B. Programmatic ui.cancel() and ui.close() cleanly end capture.
        let _ = ui
            .frame(make_tree(), Some(vp), press(p, button), 0.016)
            .unwrap();
        assert!(ui.active_with("pad", button));
        ui.cancel();
        assert!(!ui.active("pad"));
        assert_eq!(ui.active_button(), None);
        assert!(
            ui.edits()
                .iter()
                .any(|(id, e)| *id == Id::of("pad") && *e == Edit::End)
        );

        let _ = ui
            .frame(make_tree(), Some(vp), press(p, button), 0.016)
            .unwrap();
        assert!(ui.active_with("pad", button));
        let close_edits = ui.close();
        assert!(!ui.active("pad"));
        assert_eq!(ui.active_button(), None);
        assert!(
            close_edits
                .iter()
                .any(|(id, e)| *id == Id::of("pad") && *e == Edit::End)
        );
    }
}

#[test]
fn default_capture_buttons_and_retained_capture_mask_updates_work() {
    let vp = Size::new(260.0, 120.0);
    let mut ui = Ui::new(Look::StudioDark);
    assert_eq!(ui.default_capture_buttons(), Buttons::PRIMARY);
    ui.set_default_capture_buttons(Buttons::ALL);
    assert_eq!(ui.default_capture_buttons(), Buttons::ALL);

    let make_tree = |restrict_second: bool| {
        let mut second = block(80.0, 50.0).id("second");
        if restrict_second {
            second = second.capture_buttons(Buttons::PRIMARY);
        }
        row![block(80.0, 50.0).id("first"), second].gap(10.0)
    };

    let _ = ui
        .frame(make_tree(true), Some(vp), Input::default(), 0.016)
        .unwrap();

    // "first" inherits Ui::default_capture_buttons (ALL), so Middle captures.
    let first = center(&ui, "first");
    let _ = ui
        .frame(
            make_tree(true),
            Some(vp),
            press(first, Button::Middle),
            0.016,
        )
        .unwrap();
    assert!(ui.active_with("first", Button::Middle));
    let _ = ui
        .frame(
            make_tree(true),
            Some(vp),
            release(first, Button::Middle),
            0.016,
        )
        .unwrap();

    // "second" explicitly overrides with PRIMARY, so Middle does NOT capture.
    let second = center(&ui, "second");
    let _ = ui
        .frame(
            make_tree(true),
            Some(vp),
            press(second, Button::Middle),
            0.016,
        )
        .unwrap();
    assert!(!ui.active("second"));
    let _ = ui
        .frame(
            make_tree(true),
            Some(vp),
            release(second, Button::Middle),
            0.016,
        )
        .unwrap();

    // Removing the restriction on "second" must invalidate the retained hit entry so Middle now captures.
    let _ = ui
        .frame(make_tree(false), Some(vp), Input::default(), 0.016)
        .unwrap();
    let _ = ui
        .frame(
            make_tree(false),
            Some(vp),
            press(second, Button::Middle),
            0.016,
        )
        .unwrap();
    assert!(
        ui.active_with("second", Button::Middle),
        "updating capture_buttons across frames must invalidate cached hit entries"
    );
}

#[test]
fn a_press_on_a_named_child_reaches_the_control_that_asked_for_it() {
    let build = || {
        stack![
            stack![block(30.0, 10.0).id("caption")]
                .id("button")
                .size(100.0, 40.0)
        ]
    };
    let mut ui = Ui::default();
    let mut clicked = false;
    let mut frame = |ui: &mut Ui, input: Input| {
        clicked |= ui.clicked("button");
        ui.frame(build(), Some(VP), input, 0.016).expect("frame");
    };
    frame(&mut ui, Input::default());
    frame(&mut ui, Input::default());
    let at = center(&ui, "caption");
    frame(&mut ui, press(at, Button::Primary));
    assert_eq!(ui.active_id(), Some(Id::from("button")));
    frame(&mut ui, release(at, Button::Primary));
    frame(&mut ui, Input::default());
    assert!(clicked);
}

#[test]
fn a_named_surface_that_nobody_asked_about_still_blocks_what_is_behind_it() {
    let build = || {
        stack![
            block(100.0, 100.0).id("behind"),
            block(100.0, 100.0).id("cover")
        ]
    };
    let mut ui = Ui::default();
    for _ in 0..2 {
        let _ = ui.hovered("behind");
        ui.frame(build(), Some(VP), Input::default(), 0.016)
            .expect("frame");
    }
    let at = center(&ui, "cover");
    ui.frame(build(), Some(VP), press(at, Button::Primary), 0.016)
        .expect("frame");
    assert!(!ui.active("behind"));
}

#[test]
fn updating_pass_through_buttons_invalidates_cached_hit_entries() {
    let build = |pass_secondary: bool| {
        let mut cover = block(100.0, 100.0)
            .capture_buttons(Buttons::PRIMARY)
            .id("cover");
        if pass_secondary {
            cover = cover.pass_through_buttons(Buttons::SECONDARY);
        }
        let mut overlay = stack![cover].full().overlay();
        if pass_secondary {
            overlay = overlay.pass_through_buttons(Buttons::SECONDARY);
        }
        stack![
            block(100.0, 100.0)
                .capture_buttons(Buttons::ALL)
                .id("behind"),
            overlay
        ]
        .size(100.0, 100.0)
    };
    let mut ui = Ui::default();
    let vp = Size::new(100.0, 100.0);
    // Prime with secondary blocked on the overlay/cover.
    for _ in 0..2 {
        let _ = ui.clicked_with("behind", Button::Secondary);
        ui.frame(build(false), Some(vp), Input::default(), 0.016)
            .unwrap();
    }
    let at = center(&ui, "behind");
    ui.frame(build(false), Some(vp), press(at, Button::Secondary), 0.016)
        .unwrap();
    assert!(
        !ui.active_with("behind", Button::Secondary),
        "secondary press must be blocked while pass_through_buttons is unset"
    );
    ui.frame(
        build(false),
        Some(vp),
        release(at, Button::Secondary),
        0.016,
    )
    .unwrap();

    // Flip ONLY pass_through_buttons on the otherwise identical tree: retained hit cache must update.
    ui.frame(build(true), Some(vp), Input::default(), 0.016)
        .unwrap();
    ui.frame(build(true), Some(vp), press(at, Button::Secondary), 0.016)
        .unwrap();
    assert!(
        ui.active_with("behind", Button::Secondary),
        "enabling pass_through_buttons alone must invalidate cached hit entries"
    );
    ui.frame(build(true), Some(vp), release(at, Button::Secondary), 0.016)
        .unwrap();

    // Flip back to unset: retained hit cache must invalidate again.
    ui.frame(build(false), Some(vp), Input::default(), 0.016)
        .unwrap();
    ui.frame(build(false), Some(vp), press(at, Button::Secondary), 0.016)
        .unwrap();
    assert!(
        !ui.active_with("behind", Button::Secondary),
        "clearing pass_through_buttons alone must invalidate cached hit entries"
    );
}
