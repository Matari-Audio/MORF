//! Hardening integration tests for `morf-kit-entry`:
//! - `param_field` non-text `"slider"` role outside editing, blur on scrub-drag end (DAW shortcuts
//!   unblocked), `Alt`-click reset, overshoot-clamped drag, Tab-focused `Enter`/digit entry, and
//!   click-outside blur commit/revert semantics.
//! - `entry` non-blinking selection highlight, Undo/Redo stack, word delete, word vs line
//!   navigation, punctuation double-click selection, and IME preedit caret placement.

mod common;

use common::{NOTEHEAD, music_face};
use morf::Ui;
use morf::prelude::{
    Align, Button, Buttons, Draw, El, Ime, Input, Key, KeyPress, Len, Mods, Paint, PaintCmd,
    PointerInput, Size, Vec2, col,
};
use morf_kit::testing::{Bench, Call, Recorder, centre};
use morf_kit::{Faces, Tokens, Tone};
use morf_kit_entry::{EntryOpts, entry, param_field};

fn press_key_mods(b: &mut Bench, key: Key, mods: Mods, build: &mut dyn FnMut(&mut Ui) -> El) {
    b.frame(
        Input {
            keys: vec![KeyPress { key, mods }],
            ..Input::default()
        },
        build,
    );
}

fn press_key(b: &mut Bench, key: Key, ctrl: bool, build: &mut dyn FnMut(&mut Ui) -> El) {
    press_key_mods(
        b,
        key,
        Mods {
            ctrl,
            ..Mods::default()
        },
        build,
    );
}

fn tokens_with_font() -> Tokens {
    let mut t = Tokens::default();
    let f = Some(music_face());
    t.fonts = Faces {
        body: f.clone(),
        mono: f.clone(),
        head: f.clone(),
        brand: f.clone(),
        icons: f.clone(),
        music: f,
    };
    t
}

/// Extracts `(x_min, x_max, rgba)` of every filled vector draw in `ui.scene().commands`.
fn fill_draw_x_spans(ui: &Ui) -> Vec<(f32, f32, [f32; 4])> {
    let mut out = Vec::new();
    let mut push_draw = |d: &Draw, ox: f32| {
        if let Draw::Fill { path, paint, .. } = d
            && let Paint::Solid(c) = paint
        {
            let bounds = path.bounds();
            out.push((bounds.x + ox, bounds.x + bounds.w + ox, *c));
        }
    };
    for cmd in &ui.scene().commands {
        match cmd {
            PaintCmd::Draw(d) => push_draw(d, 0.0),
            PaintCmd::Draws { draws, offset } => {
                for d in draws.iter() {
                    push_draw(d, offset[0]);
                }
            }
            _ => {}
        }
    }
    out
}

fn solid_rgba(c: morf::Color) -> [f32; 4] {
    match morf_kit::paint::solid(c) {
        Paint::Solid(rgba) => rgba,
        _ => unreachable!(),
    }
}

#[test]
fn param_field_scrub_never_steals_text_focus_and_unblocks_daw_shortcuts() {
    let t = Tokens::obsidian();
    let mut v = Recorder::new("pf", 0.40);
    v.default = 0.5;
    let parse = |s: &str| {
        s.trim_end_matches('%')
            .trim()
            .parse::<f64>()
            .ok()
            .map(|x| x / 100.0)
    };
    let last_role = std::cell::RefCell::new(String::new());
    let mut b = Bench::new((240.0, 80.0));
    let mut build = |ui: &mut Ui| {
        let r = param_field(ui, &t, &mut v, parse);
        *last_role.borrow_mut() = r.el.a11y.as_ref().map_or(String::new(), |a| a.role.clone());
        col([r.el.w(120.0)]).pad(t.space.m)
    };

    b.frame(Default::default(), &mut build);
    let p = centre(b.rect("pf"));
    assert_eq!(
        last_role.borrow().as_str(),
        "slider",
        "non-editing param_field uses slider role"
    );
    assert!(!b.ui.focus_is_text());
    assert!(!b.ui.focus_is_numeric());

    // Scrub-drag up 24px (+0.20 -> 0.60)
    b.hover(p, &mut build);
    b.press(p, &mut build);
    assert!(
        !b.ui.focus_is_text(),
        "pressing to scrub must not steal text focus"
    );
    b.move_held(Vec2::new(p.x, p.y - 24.0), false, &mut build);
    assert!(!b.ui.focus_is_text(), "dragging must not steal text focus");
    b.release(Vec2::new(p.x, p.y - 24.0), &mut build);

    // After drag end: blurred, non-text role, DAW Ctrl+Z / Space shortcuts flow through unblocked!
    assert!(!b.ui.focused("pf"), "drag end must blur param_field");
    assert!(
        !b.ui.focus_is_text(),
        "focus_is_text must be false after scrub drag"
    );
    assert!(
        !b.ui.focus_is_numeric(),
        "focus_is_numeric must be false after scrub drag"
    );
    assert!(!b.ui.has_visible_focus());

    // Verify DAW Ctrl+Z and Space arrive in `ui.shortcuts()` unblocked on the next frame.
    let mut shortcut_keys = Vec::new();
    drop(build);
    let mut build_shortcuts = |ui: &mut Ui| {
        shortcut_keys.extend(ui.shortcuts().iter().map(|k| k.key));
        col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m)
    };
    press_key(&mut b, Key::Char('z'), true, &mut build_shortcuts);
    press_key(&mut b, Key::Space, false, &mut build_shortcuts);
    drop(build_shortcuts);

    assert_eq!(shortcut_keys, vec![Key::Char('z'), Key::Space]);
    assert!((v.norm - 0.60).abs() < 1e-4, "scrubbed to {}", v.norm);
    assert!(v.bracketed());
}

#[test]
fn param_field_alt_click_reset_and_zero_overshoot_dead_zone() {
    let t = Tokens::obsidian();
    let parse = |s: &str| {
        s.trim_end_matches('%')
            .trim()
            .parse::<f64>()
            .ok()
            .map(|x| x / 100.0)
    };

    // 1) Alt-click resets to default in one bracketed gesture without entering edit mode.
    {
        let mut v = Recorder::new("pf", 0.85);
        v.default = 0.50;
        let mut b = Bench::new((240.0, 80.0));
        let mut build =
            |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("pf"));
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };
        b.frame(
            PointerInput {
                pos: Some(p),
                down: Buttons {
                    primary: true,
                    ..Buttons::default()
                },
                pressed: Some(Button::Primary),
                mods: alt,
                ..PointerInput::default()
            }
            .into(),
            &mut build,
        );
        b.frame(
            PointerInput {
                pos: Some(p),
                released: Some(Button::Primary),
                mods: alt,
                ..PointerInput::default()
            }
            .into(),
            &mut build,
        );
        assert!(!b.ui.focused("pf"));
        assert!(!b.ui.focus_is_text());
        drop(build);
        assert!((v.norm - 0.50).abs() < 1e-6);
        assert_eq!(v.calls, vec![Call::Begin, Call::Set(0.50), Call::End]);
    }

    // 2) Overshoot dead-zone clamp: drag way past 1.0 then immediately reverse 12px (-0.10 -> 0.90).
    {
        let mut v = Recorder::new("pf", 0.80);
        let mut b = Bench::new((240.0, 400.0));
        let mut build =
            |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("pf"));
        b.hover(p, &mut build);
        b.press(p, &mut build);
        b.move_held(Vec2::new(p.x, p.y - 180.0), false, &mut build);
        b.move_held(Vec2::new(p.x, p.y - 168.0), false, &mut build);
        b.release(Vec2::new(p.x, p.y - 168.0), &mut build);
        drop(build);
        assert!(
            (v.norm - 0.90).abs() < 1e-5,
            "expected immediate 0.90 reversal with zero dead-zone, got {}",
            v.norm
        );
        assert!(v.bracketed());
    }

    // 3) Starting AT 1.0, dragging further up still enters drag mode (not edit mode on release)
    // and reverses immediately down.
    {
        let mut v = Recorder::new("pf", 1.0);
        let mut b = Bench::new((240.0, 400.0));
        let mut build =
            |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("pf"));
        b.hover(p, &mut build);
        b.press(p, &mut build);
        b.move_held(Vec2::new(p.x, p.y - 20.0), false, &mut build);
        b.move_held(Vec2::new(p.x, p.y - 8.0), false, &mut build);
        b.release(Vec2::new(p.x, p.y - 8.0), &mut build);
        assert!(
            !b.ui.focus_is_text(),
            "dragging at ceiling must not open text edit on release"
        );
        drop(build);
        assert!((v.norm - 0.90).abs() < 1e-5, "got {}", v.norm);
    }

    // 4) Shift + 10px fine-scrub exceeds raw DRAG_THRESHOLD_PX (2.5px) cleanly, scrubs smoothly,
    // and does NOT open inline text editing on release!
    {
        let mut v = Recorder::new("pf", 0.50);
        let mut b = Bench::new((240.0, 400.0));
        let mut build =
            |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
        b.frame(Default::default(), &mut build);
        let p = centre(b.rect("pf"));
        b.hover(p, &mut build);
        b.press(p, &mut build);
        b.move_held(Vec2::new(p.x, p.y - 10.0), true, &mut build);
        b.release(Vec2::new(p.x, p.y - 10.0), &mut build);
        assert!(
            !b.ui.focus_is_text(),
            "Shift+10px fine-scrub must not open inline text edit on release"
        );
        assert!(!b.ui.focused("pf"), "fine-scrub end must blur param_field");
        drop(build);
        let expected = 0.50 + f64::from(10.0 * morf::prelude::FINE_DRAG / 120.0);
        assert!(
            (v.norm - expected).abs() < 1e-5,
            "expected fine-scrub value {expected}, got {}",
            v.norm
        );
        assert!(v.bracketed());
        assert_eq!(v.count(|c| matches!(c, Call::Begin)), 1);
    }
}

#[test]
fn param_field_tab_focus_enter_and_digit_typing_and_click_outside_blur() {
    let t = Tokens::obsidian();
    let mut v = Recorder::new("pf", 0.25);
    v.default = 0.50;
    let parse = |s: &str| {
        s.trim_end_matches('%')
            .trim()
            .parse::<f64>()
            .ok()
            .map(|x| x / 100.0)
    };
    let mut b = Bench::new((240.0, 120.0));
    let mut build =
        |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
    b.frame(Default::default(), &mut build);
    let p = centre(b.rect("pf"));
    let outside = Vec2::new(220.0, 100.0);

    // 1) Tab-focus -> Enter enters editing (`focus_is_text() == true`), type "60", Enter commits.
    b.key(Key::Tab, &mut build);
    assert!(b.ui.focus_visible("pf"));
    assert!(
        !b.ui.focus_is_text(),
        "Tab-focused slider is not a text input yet"
    );
    b.key(Key::Enter, &mut build);
    assert!(
        b.ui.focus_is_text(),
        "Enter while Tab-focused enters textbox edit mode"
    );
    b.frame(
        Input {
            text: "60".into(),
            ..Input::default()
        },
        &mut build,
    );
    b.key(Key::Enter, &mut build);
    assert!(!b.ui.focus_is_text());
    drop(build);
    assert!((v.norm - 0.60).abs() < 1e-6, "got {}", v.norm);
    assert_eq!(v.calls, vec![Call::Begin, Call::Set(0.60), Call::End]);

    // 2) Tab-focus -> typing a digit ('4') enters editing seeded with "4", then '2' -> "42", Enter commits.
    v.calls.clear();
    let mut build =
        |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
    b.key(Key::Tab, &mut build);
    assert!(b.ui.focus_visible("pf"));
    // Non-numeric letter does NOT enter editing.
    b.frame(
        Input {
            text: "x".into(),
            ..Input::default()
        },
        &mut build,
    );
    assert!(!b.ui.focus_is_text());
    // Digit enters editing immediately.
    b.frame(
        Input {
            text: "4".into(),
            ..Input::default()
        },
        &mut build,
    );
    assert!(b.ui.focus_is_text());
    b.frame(
        Input {
            text: "2".into(),
            ..Input::default()
        },
        &mut build,
    );
    b.key(Key::Enter, &mut build);
    drop(build);
    assert!((v.norm - 0.42).abs() < 1e-6, "got {}", v.norm);
    assert_eq!(v.calls, vec![Call::Begin, Call::Set(0.42), Call::End]);

    let wait_idle = |b: &mut Bench, build: &mut dyn FnMut(&mut Ui) -> El| {
        for _ in 0..25 {
            b.frame(Default::default(), build);
        }
    };

    // 3) Click-outside blur commits valid edits.
    v.calls.clear();
    let mut build =
        |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
    wait_idle(&mut b, &mut build);
    b.click(p, &mut build);
    assert!(b.ui.focus_is_text());
    b.frame(
        Input {
            text: "80".into(),
            ..Input::default()
        },
        &mut build,
    );
    b.click(outside, &mut build);
    assert!(!b.ui.focused("pf"));
    assert!(!b.ui.focus_is_text());
    drop(build);
    assert!(
        (v.norm - 0.80).abs() < 1e-6,
        "blur should commit valid 80 -> {}",
        v.norm
    );
    assert_eq!(v.calls, vec![Call::Begin, Call::Set(0.80), Call::End]);

    // 4) Click-outside blur reverts unparseable input without emitting any host gesture.
    v.calls.clear();
    let mut build =
        |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
    wait_idle(&mut b, &mut build);
    b.click(p, &mut build);
    b.frame(
        Input {
            text: "invalid".into(),
            ..Input::default()
        },
        &mut build,
    );
    b.click(outside, &mut build);
    assert!(!b.ui.focus_is_text());
    drop(build);
    assert!(
        (v.norm - 0.80).abs() < 1e-6,
        "invalid blur must keep 0.80, got {}",
        v.norm
    );
    assert!(
        v.calls.is_empty(),
        "invalid blur emits no gesture: {:?}",
        v.calls
    );

    // 5) Click-outside blur without any edit emits zero host gestures.
    let mut build =
        |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
    wait_idle(&mut b, &mut build);
    b.click(p, &mut build);
    b.click(outside, &mut build);
    drop(build);
    assert!(
        v.calls.is_empty(),
        "unmodified blur emits no gesture: {:?}",
        v.calls
    );

    // 6) Tab-focus -> Key::Char('-'), '+', and ',' all enter edit mode cleanly.
    for trigger in ['-', '+', ','] {
        let mut build =
            |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
        b.key(Key::Tab, &mut build);
        assert!(b.ui.focus_visible("pf"));
        press_key(&mut b, Key::Char(trigger), false, &mut build);
        assert!(
            b.ui.focus_is_text(),
            "{trigger:?} while Tab-focused enters edit mode"
        );
        b.key(Key::Escape, &mut build);
        assert!(!b.ui.focus_is_text());
        drop(build);
        assert!(v.calls.is_empty());
    }
}

#[test]
fn entry_selection_highlight_stays_visible_when_caret_blinks_off() {
    let t = tokens_with_font();
    let mut value = format!("{NOTEHEAD}{NOTEHEAD}{NOTEHEAD}");
    let opts = EntryOpts::default();
    let size = Size::new(240.0, 80.0);
    let mut ui = Ui::default();
    let mut step = |ui: &mut Ui, input: Input, dt: f64| {
        ui.begin_frame(input, size, dt);
        let root = col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m);
        ui.end_frame(root);
    };
    step(&mut ui, Input::default(), 1.0 / 60.0);
    let p = centre(ui.rect("e").expect("entry laid out"));
    step(
        &mut ui,
        PointerInput {
            pos: Some(p),
            down: Buttons {
                primary: true,
                ..Buttons::default()
            },
            pressed: Some(Button::Primary),
            ..PointerInput::default()
        }
        .into(),
        1.0 / 60.0,
    );
    step(
        &mut ui,
        PointerInput {
            pos: Some(p),
            released: Some(Button::Primary),
            ..PointerInput::default()
        }
        .into(),
        1.0 / 60.0,
    );
    // Select all.
    step(
        &mut ui,
        Input {
            keys: vec![KeyPress {
                key: Key::Char('a'),
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        },
        1.0 / 60.0,
    );
    assert!(ui.focused("e"));
    assert!(ui.caret_visible(), "caret starts visible right after input");
    let sel_color = solid_rgba(t.tone(Tone::Accent).with_alpha(0.35));
    let caret_color = solid_rgba(t.tone(Tone::Accent));
    let spans_on = fill_draw_x_spans(&ui);
    assert!(
        spans_on.iter().any(|&(_, _, c)| c == sel_color),
        "selection rect present while caret visible"
    );
    assert!(
        spans_on.iter().any(|&(_, _, c)| c == caret_color),
        "caret rect present while caret visible"
    );

    // Advance past BLINK_INTERVAL_S (0.53s) so caret blinks OFF while entry remains focused.
    step(&mut ui, Input::default(), 0.60);
    assert!(ui.focused("e"));
    assert!(
        !ui.caret_visible(),
        "caret should now be in blink-off phase"
    );
    let spans_off = fill_draw_x_spans(&ui);
    assert!(
        spans_off.iter().any(|&(_, _, c)| c == sel_color),
        "selection highlight must remain visible when caret blinks off!"
    );
    assert!(
        !spans_off.iter().any(|&(_, _, c)| c == caret_color),
        "caret rect should be hidden during blink-off"
    );

    // Unfocusing hides the selection highlight.
    step(
        &mut ui,
        Input {
            keys: vec![KeyPress {
                key: Key::Escape,
                mods: Mods::default(),
            }],
            ..Input::default()
        },
        1.0 / 60.0,
    );
    assert!(!ui.focused("e"));
    let spans_blurred = fill_draw_x_spans(&ui);
    assert!(
        !spans_blurred.iter().any(|&(_, _, c)| c == sel_color),
        "selection highlight hides when blurred"
    );
}

#[test]
fn entry_undo_redo_word_delete_and_navigation() {
    let t = Tokens::default();
    let mut value = String::new();
    let opts = EntryOpts::default();
    let mut b = Bench::new((300.0, 80.0));
    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.click(centre(b.rect("e")), &mut build);

    let ctrl = Mods {
        ctrl: true,
        ..Mods::default()
    };
    let ctrl_shift = Mods {
        ctrl: true,
        shift: true,
        ..Mods::default()
    };
    let alt = Mods {
        alt: true,
        ..Mods::default()
    };
    let meta = Mods {
        meta: true,
        ..Mods::default()
    };

    // Undo / Redo: Ctrl+Z, Ctrl+Shift+Z, Ctrl+Y, and redo invalidation on fresh edit.
    b.frame(
        Input {
            text: "alpha".into(),
            ..Input::default()
        },
        &mut build,
    );
    b.frame(
        Input {
            text: " beta".into(),
            ..Input::default()
        },
        &mut build,
    );
    // Ctrl+Shift+Z on empty redo must NOT trigger undo!
    press_key_mods(&mut b, Key::Char('z'), ctrl_shift, &mut build);
    drop(build);
    assert_eq!(value, "alpha beta", "Ctrl+Shift+Z must not undo");

    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Char('z'), ctrl, &mut build);
    drop(build);
    assert_eq!(value, "alpha");

    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Char('z'), ctrl_shift, &mut build);
    drop(build);
    assert_eq!(value, "alpha beta", "Ctrl+Shift+Z redoes");

    #[cfg(not(target_os = "macos"))]
    {
        let mut build = |ui: &mut Ui| {
            col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
                .align(Align::Stretch)
                .pad(t.space.m)
        };
        press_key_mods(&mut b, Key::Char('z'), ctrl, &mut build);
        press_key_mods(&mut b, Key::Char('y'), ctrl, &mut build);
        drop(build);
        assert_eq!(value, "alpha beta", "Ctrl+Y redoes on non-macOS");
    }

    // Undo then make a new edit: redo stack must be cleared.
    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Char('z'), ctrl, &mut build);
    b.frame(
        Input {
            text: " two three".into(),
            ..Input::default()
        },
        &mut build,
    );
    press_key_mods(&mut b, Key::Char('z'), ctrl_shift, &mut build);
    drop(build);
    assert_eq!(value, "alpha two three", "new edit clears redo branch");

    // Word delete left: Ctrl+Backspace and Alt+Backspace.
    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Backspace, ctrl, &mut build);
    drop(build);
    assert_eq!(value, "alpha two ");

    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Backspace, alt, &mut build);
    drop(build);
    assert_eq!(value, "alpha ");

    // Word delete right: Meta+Left (line start), then Ctrl+Delete and Alt+Delete.
    value = "one two three".into();
    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Right, meta, &mut build);
    press_key_mods(&mut b, Key::Left, meta, &mut build);
    press_key_mods(&mut b, Key::Delete, ctrl, &mut build);
    drop(build);
    assert_eq!(value, " two three");

    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Delete, alt, &mut build);
    drop(build);
    assert_eq!(value, " three");

    // Line vs word navigation: Meta+Right jumps to end, Option/Ctrl+Left jumps one word, Meta+Left jumps to 0.
    value = "one two three".into();
    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Right, meta, &mut build);
    press_key_mods(
        &mut b,
        Key::Left,
        Mods {
            alt: true,
            shift: true,
            ..Mods::default()
        },
        &mut build,
    );
    press_key_mods(&mut b, Key::Char('c'), ctrl, &mut build);
    assert_eq!(b.clipboard.as_deref(), Some("three"));
    press_key_mods(&mut b, Key::Left, meta, &mut build);
    press_key_mods(
        &mut b,
        Key::Right,
        Mods {
            meta: true,
            shift: true,
            ..Mods::default()
        },
        &mut build,
    );
    press_key_mods(&mut b, Key::Char('c'), ctrl, &mut build);
    drop(build);
    assert_eq!(b.clipboard.as_deref(), Some("one two three"));
}

#[test]
fn entry_double_click_punctuation_and_ime_caret_after_preedit() {
    // 1) Double-clicking punctuation/whitespace in "-12.5 dB" selects non-word runs instead of 0 chars.
    {
        let t = Tokens::default();
        let mut value = String::from("-12.5 dB");
        let opts = EntryOpts::default();
        let mut b = Bench::new((300.0, 80.0));
        let mut build = |ui: &mut Ui| {
            col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
                .align(Align::Stretch)
                .pad(t.space.m)
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("e");
        // Click at left edge (over '-') twice -> double-click selects "-" (not 0 chars!).
        let on_minus = Vec2::new(r.x + t.space.xs + 1.0, r.y + r.h * 0.5);
        b.click(on_minus, &mut build);
        b.press(on_minus, &mut build);
        b.release(on_minus, &mut build);
        press_key(&mut b, Key::Char('c'), true, &mut build);
        assert_eq!(
            b.clipboard.as_deref(),
            Some("-"),
            "double-clicking '-' must select '-' instead of 0 chars"
        );
        // Advance past DOUBLE_CLICK_MAX_SECS, then double-click over '.' (char index 3).
        for _ in 0..25 {
            b.frame(Default::default(), &mut build);
        }
        let char_w = t.text.label * 0.56;
        let on_dot = Vec2::new(r.x + t.space.xs + char_w * 3.5, r.y + r.h * 0.5);
        b.click(on_dot, &mut build);
        b.press(on_dot, &mut build);
        b.release(on_dot, &mut build);
        press_key(&mut b, Key::Char('c'), true, &mut build);
        drop(build);
        assert_eq!(
            b.clipboard.as_deref(),
            Some("."),
            "double-clicking '.' must select '.' instead of 0 chars"
        );
    }

    // 2) IME preedit caret_x is measured AFTER preedit insertion (caret at end of preedit, not start).
    {
        let t = tokens_with_font();
        let mut value = format!("{NOTEHEAD}");
        let opts = EntryOpts::default();
        let size = Size::new(240.0, 80.0);
        let mut ui = Ui::default();
        let mut step = |ui: &mut Ui, input: Input| {
            ui.begin_frame(input, size, 1.0 / 60.0);
            let root = col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
                .align(Align::Stretch)
                .pad(t.space.m);
            ui.end_frame(root);
        };
        step(&mut ui, Input::default());
        let p = centre(ui.rect("e").expect("entry laid out"));
        step(
            &mut ui,
            PointerInput {
                pos: Some(p),
                down: Buttons {
                    primary: true,
                    ..Buttons::default()
                },
                pressed: Some(Button::Primary),
                ..PointerInput::default()
            }
            .into(),
        );
        step(
            &mut ui,
            PointerInput {
                pos: Some(p),
                released: Some(Button::Primary),
                ..PointerInput::default()
            }
            .into(),
        );
        // Move caret to end of value ("{NOTEHEAD}").
        step(
            &mut ui,
            Input {
                keys: vec![KeyPress {
                    key: Key::End,
                    mods: Mods::default(),
                }],
                ..Input::default()
            },
        );
        let caret_color = solid_rgba(t.tone(Tone::Accent));
        let caret_before = fill_draw_x_spans(&ui)
            .into_iter()
            .find(|&(_, _, c)| c == caret_color)
            .expect("caret drawn before preedit")
            .0;

        // Send a 2-glyph IME preedit; caret must advance strictly right past the preedit.
        step(
            &mut ui,
            Input {
                ime: vec![Ime::Preedit(format!("{NOTEHEAD}{NOTEHEAD}"))],
                ..Input::default()
            },
        );
        let caret_after = fill_draw_x_spans(&ui)
            .into_iter()
            .find(|&(_, _, c)| c == caret_color)
            .expect("caret drawn after preedit")
            .0;
        assert!(
            caret_after > caret_before + 1.0,
            "IME caret must be drawn at end of preedit (before={caret_before}, after={caret_after})"
        );
    }
}

#[test]
fn entry_windows_altgr_ctrl_alt_does_not_trigger_undo_redo_or_clipboard() {
    let t = Tokens::default();
    let mut value = String::from("hello");
    let opts = EntryOpts::default();
    let mut b = Bench::new((300.0, 80.0));
    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.click(centre(b.rect("e")), &mut build);
    b.frame(
        Input {
            text: " world".into(),
            ..Input::default()
        },
        &mut build,
    );

    let altgr = Mods {
        ctrl: true,
        alt: true,
        ..Mods::default()
    };
    let altgr_shift = Mods {
        ctrl: true,
        alt: true,
        shift: true,
        ..Mods::default()
    };

    // Ctrl+Alt (Windows AltGr) must NOT trigger Undo, Redo, Copy, Cut, SelectAll, or Paste.
    b.clipboard = None;
    press_key_mods(&mut b, Key::Char('z'), altgr, &mut build);
    press_key_mods(&mut b, Key::Char('z'), altgr_shift, &mut build);
    press_key_mods(&mut b, Key::Char('y'), altgr, &mut build);
    press_key_mods(&mut b, Key::Char('c'), altgr, &mut build);
    let clip_after_altgr_c = b.clipboard.take();
    press_key_mods(&mut b, Key::Char('a'), altgr, &mut build);
    press_key_mods(&mut b, Key::Char('x'), altgr, &mut build);
    drop(build);

    assert_eq!(value, "hello world", "AltGr must not trigger Undo/Redo/Cut");
    assert_eq!(clip_after_altgr_c, None, "AltGr+C must not copy");
}
