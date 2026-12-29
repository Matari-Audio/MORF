//! Integration tests for unified gesture driver (`drive`, `DragValue`, `activated`):
//! `Alt`-click reset with paired automation brackets, zero overshoot dead-zone, 160px knob throw,
//! and `focus_visible`-gated keyboard activation.

use morf::prelude::{
    Button, Buttons, El, Input, Key, KeyPress, Mods, PointerInput, Ui, Vec2, block, col,
};
use morf::raw::Focus as _;
use morf_kit::behavior::{Cx, DragValue};
use morf_kit::testing::{Bench, Call, Recorder, centre};
use morf_kit::{Axis, activated, drive};

fn pointer_with_mods(
    b: &mut Bench,
    at: Vec2,
    down: bool,
    pressed: Option<Button>,
    released: Option<Button>,
    mods: Mods,
    build: &mut dyn FnMut(&mut Ui) -> El,
) {
    b.frame(
        PointerInput {
            pos: Some(at),
            down: Buttons {
                primary: down,
                ..Buttons::default()
            },
            pressed,
            released,
            mods,
        }
        .into(),
        build,
    );
}

fn alt_click(b: &mut Bench, at: Vec2, build: &mut dyn FnMut(&mut Ui) -> El) {
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    pointer_with_mods(b, at, false, None, None, alt, build);
    pointer_with_mods(b, at, true, Some(Button::Primary), None, alt, build);
    pointer_with_mods(b, at, false, None, Some(Button::Primary), alt, build);
}

#[test]
fn alt_click_resets_drive_and_knob_drag_with_paired_brackets() {
    // 1) Relative vertical `drive(..., jump = false)`
    {
        let mut v = Recorder::new("rel", 0.85);
        v.default = 0.25;
        let mut b = Bench::new((200.0, 200.0));
        let mut build = |ui: &mut Ui| {
            let _ = drive(ui, &mut v, Axis::Y, false);
            col([block(40.0, 100.0).id("rel").focusable()]).pad(20.0)
        };
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("rel"));
        alt_click(&mut b, p, &mut build);
        drop(build);
        assert!((v.norm - 0.25).abs() < 1e-9, "got {}", v.norm);
        assert_eq!(v.calls, vec![Call::Begin, Call::Set(0.25), Call::End]);
        assert!(v.bracketed());
    }

    // 2) Absolute jump horizontal `drive(..., jump = true)` resets instead of jumping to click x
    {
        let mut v = Recorder::new("abs", 0.90);
        v.default = 0.50;
        let mut b = Bench::new((240.0, 100.0));
        let mut build = |ui: &mut Ui| {
            let _ = drive(ui, &mut v, Axis::X, true);
            col([block(160.0, 24.0).id("abs").focusable()]).pad(20.0)
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("abs");
        // Click near the right edge (x = 90%) with Alt held: must reset to 0.50, not jump to 0.90.
        let near_right = Vec2::new(r.x + r.w * 0.9, r.y + r.h * 0.5);
        alt_click(&mut b, near_right, &mut build);
        drop(build);
        assert!((v.norm - 0.50).abs() < 1e-9, "got {}", v.norm);
        assert_eq!(v.calls, vec![Call::Begin, Call::Set(0.50), Call::End]);
    }

    // 3) `DragValue::knob` (also when already at default: still emits Begin/Set/End)
    {
        let mut v = Recorder::new("rot", 0.50);
        v.default = 0.50;
        let mut b = Bench::new((200.0, 200.0));
        let mut build = |ui: &mut Ui| {
            let _ = Cx::new(ui).drag(&mut v, &DragValue::knob());
            col([block(40.0, 40.0).id("rot").focusable()]).pad(20.0)
        };
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("rot"));
        alt_click(&mut b, p, &mut build);
        drop(build);
        assert_eq!(v.calls, vec![Call::Begin, Call::Set(0.50), Call::End]);
    }
}

#[test]
fn knob_drag_and_relative_drive_have_zero_overshoot_dead_zone() {
    // 1) `DragValue::knob` overshoot above 1.0 then immediate reversal
    {
        let mut v = Recorder::new("k", 0.8);
        let mut b = Bench::new((200.0, 400.0));
        let mut build = |ui: &mut Ui| {
            let _ = Cx::new(ui).drag(&mut v, &DragValue::knob());
            col([block(40.0, 40.0).id("k").focusable()]).pad(20.0)
        };
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("k"));
        b.hover(p, &mut build);
        b.press(p, &mut build);
        // Overshoot way past 1.0 (+200px up on a 160px throw, only 32px was needed to hit 1.0).
        b.move_held(Vec2::new(p.x, p.y - 200.0), false, &mut build);
        // Immediately reverse down by 16px (= -0.10): must drop straight to 0.90!
        b.move_held(Vec2::new(p.x, p.y - 184.0), false, &mut build);
        b.release(Vec2::new(p.x, p.y - 184.0), &mut build);
        drop(build);
        assert!(
            (v.norm - 0.90).abs() < 1e-6,
            "expected immediate 0.90 after reversal, got {}",
            v.norm
        );
        assert!(v.bracketed());
    }

    // 2) `DragValue::knob` undershoot below 0.0 then immediate reversal
    {
        let mut v = Recorder::new("k2", 0.2);
        let mut b = Bench::new((200.0, 400.0));
        let mut build = |ui: &mut Ui| {
            let _ = Cx::new(ui).drag(&mut v, &DragValue::knob());
            col([block(40.0, 40.0).id("k2").focusable()]).pad(20.0)
        };
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("k2"));
        b.hover(p, &mut build);
        b.press(p, &mut build);
        // Overshoot way past 0.0 (+200px down).
        b.move_held(Vec2::new(p.x, p.y + 200.0), false, &mut build);
        // Immediately reverse up by 16px (= +0.10): must rise straight to 0.10!
        b.move_held(Vec2::new(p.x, p.y + 184.0), false, &mut build);
        b.release(Vec2::new(p.x, p.y + 184.0), &mut build);
        drop(build);
        assert!(
            (v.norm - 0.10).abs() < 1e-6,
            "expected immediate 0.10 after reversal, got {}",
            v.norm
        );
        assert!(v.bracketed());
    }

    // 3) Relative `drive(..., Axis::Y, false)` zero overshoot dead-zone
    {
        let mut v = Recorder::new("r", 0.8);
        let mut b = Bench::new((200.0, 400.0));
        let mut build = |ui: &mut Ui| {
            let _ = drive(ui, &mut v, Axis::Y, false);
            col([block(40.0, 100.0).id("r").focusable()]).pad(20.0)
        };
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("r"));
        b.hover(p, &mut build);
        b.press(p, &mut build);
        b.move_held(Vec2::new(p.x, p.y - 150.0), false, &mut build);
        b.move_held(Vec2::new(p.x, p.y - 140.0), false, &mut build);
        b.release(Vec2::new(p.x, p.y - 140.0), &mut build);
        drop(build);
        assert!(
            (v.norm - 0.90).abs() < 1e-6,
            "expected immediate 0.90 on relative drive, got {}",
            v.norm
        );
        assert!(v.bracketed());
    }
}

#[test]
fn knob_drag_is_pure_vertical_with_160px_throw() {
    let mut v = Recorder::new("k", 0.5);
    let mut b = Bench::new((200.0, 200.0));
    let mut build = |ui: &mut Ui| {
        let _ = Cx::new(ui).drag(&mut v, &DragValue::knob());
        col([block(36.0, 36.0).id("k").focusable()]).pad(40.0)
    };
    b.frame(Default::default(), &mut build);
    let p = centre(b.rect("k"));
    b.hover(p, &mut build);
    b.press(p, &mut build);
    // 40px upward on a 160px throw = +0.25 (independent of the 36px control rect).
    b.move_held(Vec2::new(p.x, p.y - 40.0), false, &mut build);
    b.release(Vec2::new(p.x, p.y - 40.0), &mut build);
    drop(build);
    assert!(
        (v.norm - 0.75).abs() < 1e-6,
        "expected 0.75 on 40px vertical drag (160px throw), got {}",
        v.norm
    );
    assert!(v.bracketed());

    // Pure horizontal drag (dx != 0, dy == 0) has zero effect on `DragValue::knob`.
    let mut v = Recorder::new("k2", 0.25);
    let mut b = Bench::new((200.0, 200.0));
    let mut build = |ui: &mut Ui| {
        let _ = Cx::new(ui).drag(&mut v, &DragValue::knob());
        col([block(36.0, 36.0).id("k2").focusable()]).pad(40.0)
    };
    b.frame(Default::default(), &mut build);
    let p = centre(b.rect("k2"));
    b.hover(p, &mut build);
    b.press(p, &mut build);
    b.move_held(Vec2::new(p.x + 40.0, p.y), false, &mut build);
    b.move_held(Vec2::new(p.x - 60.0, p.y), false, &mut build);
    b.release(Vec2::new(p.x - 60.0, p.y), &mut build);
    drop(build);
    assert!(
        (v.norm - 0.25).abs() < 1e-6,
        "expected pure horizontal drag to leave knob unchanged at 0.25, got {}",
        v.norm
    );

    // Diagonal drag (+40px right, -40px up) responds only to vertical dy (+0.25, not +0.50).
    let mut v = Recorder::new("k3", 0.25);
    let mut b = Bench::new((200.0, 200.0));
    let mut build = |ui: &mut Ui| {
        let _ = Cx::new(ui).drag(&mut v, &DragValue::knob());
        col([block(36.0, 36.0).id("k3").focusable()]).pad(40.0)
    };
    b.frame(Default::default(), &mut build);
    let p = centre(b.rect("k3"));
    b.hover(p, &mut build);
    b.press(p, &mut build);
    b.move_held(Vec2::new(p.x + 40.0, p.y - 40.0), false, &mut build);
    b.release(Vec2::new(p.x + 40.0, p.y - 40.0), &mut build);
    drop(build);
    assert!(
        (v.norm - 0.50).abs() < 1e-6,
        "expected diagonal drag (+40px x, -40px y) to apply only dy (+0.25 -> 0.50), got {}",
        v.norm
    );
}

#[test]
fn activated_requires_focus_visible_for_keyboard_space_and_enter() {
    let mut hits = 0usize;
    let mut b = Bench::new((200.0, 120.0));
    let mut build = |ui: &mut Ui| {
        if activated(ui, "btn") {
            hits += 1;
        }
        col([block(80.0, 32.0).id("btn").focusable()]).pad(20.0)
    };
    b.frame(Default::default(), &mut build);
    let p = centre(b.rect("btn"));

    // 1) Mouse click activates once, leaves `focused == true` but `focus_visible == false`.
    b.click(p, &mut build);
    assert!(b.ui.focused("btn"));
    assert!(!b.ui.focus_visible("btn"));

    // 2) Pressing Space or Enter after a mouse click must NOT falsely re-activate the button!
    b.key(Key::Space, &mut build);
    b.key(Key::Enter, &mut build);

    // 3) Tabbing onto the button sets `focus_visible == true`; unmodified Space and Enter now
    // activate it, while modified Space/Enter (Ctrl/Alt/Meta) do NOT.
    b.frame(
        Input {
            keys: vec![KeyPress {
                key: Key::Tab,
                mods: Mods::default(),
            }],
            ..Input::default()
        },
        &mut build,
    );
    assert!(b.ui.focus_visible("btn"));
    for mods in [
        Mods {
            ctrl: true,
            ..Mods::default()
        },
        Mods {
            alt: true,
            ..Mods::default()
        },
        Mods {
            meta: true,
            ..Mods::default()
        },
    ] {
        b.frame(
            Input {
                keys: vec![
                    KeyPress {
                        key: Key::Space,
                        mods,
                    },
                    KeyPress {
                        key: Key::Enter,
                        mods,
                    },
                ],
                ..Input::default()
            },
            &mut build,
        );
    }
    b.key(Key::Space, &mut build);
    b.key(Key::Enter, &mut build);
    drop(build);

    assert_eq!(
        hits, 3,
        "expected 1 click + 0 post-click/modified keys + 2 unmodified keyboard-focused keys = 3 hits"
    );
}

#[test]
fn alt_press_drag_release_stays_at_default_with_single_atomic_bracket() {
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };

    // 1) `DragValue::knob` Alt+press -> drag -> release stays at default with exact [Begin, Set, End]
    {
        let mut v = Recorder::new("rot", 0.90);
        v.default = 0.25;
        let mut b = Bench::new((200.0, 200.0));
        let mut build = |ui: &mut Ui| {
            let _ = Cx::new(ui).drag(&mut v, &DragValue::knob());
            col([block(40.0, 40.0).id("rot").focusable()]).pad(40.0)
        };
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("rot"));
        pointer_with_mods(&mut b, p, false, None, None, alt, &mut build);
        pointer_with_mods(
            &mut b,
            p,
            true,
            Some(Button::Primary),
            None,
            alt,
            &mut build,
        );
        // Drag 30px away while still holding primary after Alt-click reset: must NOT move off default!
        pointer_with_mods(
            &mut b,
            Vec2::new(p.x, p.y - 30.0),
            true,
            None,
            None,
            alt,
            &mut build,
        );
        pointer_with_mods(
            &mut b,
            Vec2::new(p.x, p.y - 30.0),
            false,
            None,
            Some(Button::Primary),
            alt,
            &mut build,
        );
        drop(build);
        assert!((v.norm - 0.25).abs() < 1e-9, "got {}", v.norm);
        assert_eq!(v.calls, vec![Call::Begin, Call::Set(0.25), Call::End]);
        assert!(v.bracketed());
    }

    // 2) `drive` Alt+press -> drag -> release stays at default with exact [Begin, Set, End]
    {
        let mut v = Recorder::new("rel", 0.85);
        v.default = 0.40;
        let mut b = Bench::new((200.0, 200.0));
        let mut build = |ui: &mut Ui| {
            let _ = drive(ui, &mut v, Axis::Y, false);
            col([block(40.0, 100.0).id("rel").focusable()]).pad(20.0)
        };
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("rel"));
        pointer_with_mods(&mut b, p, false, None, None, alt, &mut build);
        pointer_with_mods(
            &mut b,
            p,
            true,
            Some(Button::Primary),
            None,
            alt,
            &mut build,
        );
        pointer_with_mods(
            &mut b,
            Vec2::new(p.x, p.y - 25.0),
            true,
            None,
            None,
            alt,
            &mut build,
        );
        pointer_with_mods(
            &mut b,
            Vec2::new(p.x, p.y - 25.0),
            false,
            None,
            Some(Button::Primary),
            alt,
            &mut build,
        );
        drop(build);
        assert!((v.norm - 0.40).abs() < 1e-9, "got {}", v.norm);
        assert_eq!(v.calls, vec![Call::Begin, Call::Set(0.40), Call::End]);
        assert!(v.bracketed());
    }
}

#[test]
fn shift_fine_drag_crosses_detent_smoothly_without_stall_or_jump() {
    use morf_kit::ScalarValue;
    use morf_kit::behavior::{Cx, DragValue};
    use morf_kit::snap::SnapSpec;

    let mut plain = -0.02_f64; // norm = 0.49 (just below the 0.50 detent on -1..=1)
    let latest_plain = std::cell::Cell::new(plain);
    let mut b = Bench::new((200.0, 200.0));
    let mut build = |ui: &mut Ui| {
        let mut v = ScalarValue::new("pan", &mut plain, -1.0..=1.0).snap(SnapSpec::bipolar_unit());
        let _ = Cx::new(ui).drag(&mut v, &DragValue::vertical().throw(160.0));
        drop(v);
        latest_plain.set(plain);
        col([block(40.0, 100.0).id("pan").focusable()]).pad(20.0)
    };
    b.frame(Default::default(), &mut build);
    let p = centre(b.rect("pan"));
    let shift = Mods {
        shift: true,
        ..Mods::default()
    };

    // Press and drag upward across 0.50 in 1-pixel increments with Shift held.
    pointer_with_mods(&mut b, p, false, None, None, shift, &mut build);
    pointer_with_mods(
        &mut b,
        p,
        true,
        Some(Button::Primary),
        None,
        shift,
        &mut build,
    );

    let mut prev = 0.49_f64;
    let expected_step = f64::from(morf::prelude::FINE_DRAG) / 160.0;
    for step in 1..=40 {
        let pos = Vec2::new(p.x, p.y - step as f32);
        pointer_with_mods(&mut b, pos, true, None, None, shift, &mut build);
        let cur = (latest_plain.get() + 1.0) * 0.5;
        let delta = cur - prev;
        assert!(
            delta > 0.0,
            "step {step}: Shift fine-drag stalled at detent (prev={prev}, cur={cur})"
        );
        assert!(
            (delta - expected_step).abs() < 1e-4,
            "step {step}: Shift fine-drag jumped instead of moving smoothly (delta={delta}, expected={expected_step})"
        );
        prev = cur;
    }
    assert!(
        prev > 0.51,
        "Shift fine-drag must have crossed cleanly past 0.50 detent, ended at {prev}"
    );
    pointer_with_mods(
        &mut b,
        Vec2::new(p.x, p.y - 40.0),
        false,
        None,
        Some(Button::Primary),
        shift,
        &mut build,
    );
}
