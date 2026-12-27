//! Hardening integration tests for `morf-kit-entry`:
//! - `entry` non-blinking selection highlight, Undo/Redo stack, word delete, word vs line
//!   navigation, punctuation double-click selection, and IME preedit caret placement.

mod common;

use common::{NOTEHEAD, music_face};
use morf::Ui;
use morf::prelude::{
    Align, Button, Buttons, El, Ime, Input, Key, KeyPress, Len, Mods, PointerInput, Size, Vec2, col,
};
use morf::raw::{Draw, Paint, PaintCmd};
use morf_kit::testing::{Bench, centre};
use morf_kit::{Faces, Tokens, Tone};
use morf_kit_entry::{EntryOpts, entry};

fn press_key_mods(b: &mut Bench, key: Key, mods: Mods, build: &mut dyn FnMut(&mut Ui) -> El) {
    b.frame(
        Input {
            keys: vec![KeyPress { key, mods }],
            ..Input::default()
        },
        build,
    );
}

fn press_key(b: &mut Bench, key: Key, cmd: bool, build: &mut dyn FnMut(&mut Ui) -> El) {
    press_key_mods(
        b,
        key,
        Mods {
            ctrl: !cfg!(target_os = "macos") && cmd,
            meta: cfg!(target_os = "macos") && cmd,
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
                    ctrl: !cfg!(target_os = "macos"),
                    meta: cfg!(target_os = "macos"),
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

    let cmd = Mods {
        ctrl: !cfg!(target_os = "macos"),
        meta: cfg!(target_os = "macos"),
        ..Mods::default()
    };
    let cmd_shift = Mods {
        ctrl: !cfg!(target_os = "macos"),
        meta: cfg!(target_os = "macos"),
        shift: true,
        ..Mods::default()
    };
    let ctrl = Mods {
        ctrl: true,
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

    // Undo / Redo: Cmd/Ctrl+Z, Cmd/Ctrl+Shift+Z, Ctrl+Y, and redo invalidation on fresh edit.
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
    // Cmd/Ctrl+Shift+Z on empty redo must NOT trigger undo!
    press_key_mods(&mut b, Key::Char('z'), cmd_shift, &mut build);
    drop(build);
    assert_eq!(value, "alpha beta", "Cmd/Ctrl+Shift+Z must not undo");

    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Char('z'), cmd, &mut build);
    drop(build);
    assert_eq!(value, "alpha");

    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Char('z'), cmd_shift, &mut build);
    drop(build);
    assert_eq!(value, "alpha beta", "Cmd/Ctrl+Shift+Z redoes");

    #[cfg(not(target_os = "macos"))]
    {
        let mut build = |ui: &mut Ui| {
            col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
                .align(Align::Stretch)
                .pad(t.space.m)
        };
        press_key_mods(&mut b, Key::Char('z'), cmd, &mut build);
        press_key_mods(&mut b, Key::Char('y'), cmd, &mut build);
        drop(build);
        assert_eq!(value, "alpha beta", "Ctrl+Y redoes on non-macOS");
    }

    // Undo then make a new edit: redo stack must be cleared.
    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "e", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    press_key_mods(&mut b, Key::Char('z'), cmd, &mut build);
    b.frame(
        Input {
            text: " two three".into(),
            ..Input::default()
        },
        &mut build,
    );
    press_key_mods(&mut b, Key::Char('z'), cmd_shift, &mut build);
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
    press_key_mods(&mut b, Key::Char('c'), cmd, &mut build);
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
    press_key_mods(&mut b, Key::Char('c'), cmd, &mut build);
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
