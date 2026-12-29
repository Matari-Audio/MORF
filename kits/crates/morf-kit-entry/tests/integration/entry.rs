//! Integration tests for `morf-kit-entry`: `entry` text editing and studio color pickers.

use morf::Ui;
use morf::prelude::{Align, Color, Cursor, El, Ime, Input, Key, KeyPress, Len, Mods, Vec2, col};
use morf_kit::testing::{Bench, centre, pixel};
use morf_kit::{Tokens, Tone};
use morf_kit_entry::{
    ColorPickerMode, EntryOpts, color_picker, color_picker_oklch, color_picker_with_mode, entry,
};

fn press_key(b: &mut Bench, key: Key, cmd: bool, build: &mut dyn FnMut(&mut Ui) -> El) {
    b.frame(
        Input {
            keys: vec![KeyPress {
                key,
                mods: Mods {
                    ctrl: !cfg!(target_os = "macos") && cmd,
                    meta: cfg!(target_os = "macos") && cmd,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        },
        build,
    );
}

#[test]
fn typing_editing_cap_undo_and_submit() {
    let t = Tokens::default();
    let mut value = String::new();
    let (mut changed, mut submitted) = (false, false);
    let opts = EntryOpts {
        max_len: Some(8),
        ..EntryOpts::default()
    };
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 2.0));
    let mut build = |ui: &mut Ui| {
        let r = entry(ui, &t, "e", &mut value, &opts);
        changed |= r.changed;
        submitted |= r.submitted;
        col([r.el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.click(centre(b.rect("e")), &mut build);
    b.frame(
        Input {
            text: "jam".into(),
            ..Input::default()
        },
        &mut build,
    );
    press_key(&mut b, Key::Backspace, false, &mut build);
    b.frame(
        Input {
            paste: Some("x".repeat(40)),
            ..Input::default()
        },
        &mut build,
    );
    press_key(&mut b, Key::Char('z'), true, &mut build);
    press_key(&mut b, Key::Enter, false, &mut build);
    let focused = b.ui.focused("e");
    drop(build);
    assert_eq!(value, "ja");
    assert!(changed && submitted && !focused);
}

#[test]
fn secret_never_copies_and_escape_restores() {
    let t = Tokens::default();
    let mut value = String::from("hunter2");
    let opts = EntryOpts {
        secret: true,
        ..EntryOpts::default()
    };
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 2.0));
    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "p", &mut value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.click(centre(b.rect("p")), &mut build);
    press_key(&mut b, Key::Char('a'), true, &mut build);
    press_key(&mut b, Key::Char('c'), true, &mut build);
    let secret_copy = b.clipboard.take();
    b.frame(
        Input {
            text: "x".into(),
            ..Input::default()
        },
        &mut build,
    );
    press_key(&mut b, Key::Escape, false, &mut build);
    drop(build);
    assert_eq!(secret_copy, None, "a secret value is never copied");
    assert_eq!(value, "hunter2");
    let mut plain = String::from("jam");
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 2.0));
    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "q", &mut plain, &EntryOpts::default())
            .el
            .w(Len::Fill)])
        .align(Align::Stretch)
        .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    b.click(centre(b.rect("q")), &mut build);
    press_key(&mut b, Key::Char('c'), true, &mut build);
    assert_eq!(
        b.clipboard.as_deref(),
        Some("jam"),
        "the same keys copy a plain value"
    );
}

#[test]
fn color_picker_sliders_render_focus_ring_and_step_with_arrows() {
    let mut t = Tokens::graphite();
    t.chrome.focus_ring = Tone::Danger;
    let want = t.tone(Tone::Danger).to_srgb_rgba8();
    let near = |a: [u8; 4], b: [u8; 4], tol: u8| a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tol);

    let mut color = Color::from_rgba8(64, 128, 192, 255);
    let mut b = Bench::new((220.0, 180.0));
    let step = |b: &mut Bench, input: Input, color: &mut Color| -> bool {
        let mut ch = false;
        let mut build = |ui: &mut Ui| {
            let (el, c) = color_picker(ui, &t, "cp", color);
            ch = c;
            col([el]).pad(16.0).fill(t.tone(Tone::Canvas))
        };
        b.frame(input, &mut build);
        ch
    };
    let arrow = |key: Key, shift: bool| Input {
        keys: vec![KeyPress {
            key,
            mods: Mods {
                shift,
                ..Mods::default()
            },
        }],
        ..Input::default()
    };

    // 1. Focus rings appear on both cp::sv and cp::hue on a warm Ui.
    step(&mut b, Input::default(), &mut color);
    let idle_px = b.render(2.0);
    for id in ["cp::sv", "cp::hue"] {
        let r = b.rect(id);
        let (sx, sy) = ((r.x + r.w * 0.5) * 2.0, (r.y + 0.75) * 2.0);
        let before = pixel(&idle_px, sx, sy);
        b.ui.focus(id);
        step(&mut b, Input::default(), &mut color);
        let focused_px = b.render(2.0);
        let after = pixel(&focused_px, sx, sy);
        assert!(
            !near(before, after, 12) && near(after, want, 24),
            "{id}: focus ring must render {want:?}, before={before:?}, after={after:?}"
        );
    }

    // 2. Cursor hints match slider interactions.
    let mut build_hover = |ui: &mut Ui| {
        let (el, _) = color_picker(ui, &t, "cp", &mut color);
        col([el]).pad(16.0).fill(t.tone(Tone::Canvas))
    };
    b.hover(centre(b.rect("cp::sv")), &mut build_hover);
    assert_eq!(b.ui.cursor(), Cursor::Crosshair);
    b.hover(centre(b.rect("cp::hue")), &mut build_hover);
    assert_eq!(b.ui.cursor(), Cursor::EwResize);
    drop(build_hover);

    // 3. Keyboard arrow stepping on SV field (Left/Right = sat, Shift = fine step).
    b.ui.focus("cp::sv");
    let before_sv = color.to_srgb_rgba8();
    assert!(
        step(&mut b, arrow(Key::Right, false), &mut color),
        "Right on cp::sv must change color"
    );
    let after_right = color.to_srgb_rgba8();
    assert_ne!(after_right, before_sv);
    assert!(
        step(&mut b, arrow(Key::Right, true), &mut color),
        "Shift+Right on cp::sv must change color finely"
    );
    let after_fine = color.to_srgb_rgba8();
    let coarse_diff: i32 = after_right
        .iter()
        .zip(before_sv)
        .map(|(&a, b)| (i32::from(a) - i32::from(b)).abs())
        .sum();
    let fine_diff: i32 = after_fine
        .iter()
        .zip(after_right)
        .map(|(&a, b)| (i32::from(a) - i32::from(b)).abs())
        .sum();
    assert!(
        fine_diff > 0 && fine_diff < coarse_diff,
        "Shift+Right diff ({fine_diff}) must be smaller than Right diff ({coarse_diff})"
    );
    assert!(
        step(&mut b, arrow(Key::Left, false), &mut color),
        "Left on cp::sv must step saturation back"
    );
    assert_ne!(color.to_srgb_rgba8(), after_fine);

    // 3b. Up/Down step brightness on cp::sv, and clamping at 0.0/1.0 returns changed == false.
    let before_val = color.to_srgb_rgba8();
    assert!(
        step(&mut b, arrow(Key::Up, false), &mut color),
        "Up on cp::sv must step brightness up"
    );
    let after_up = color.to_srgb_rgba8();
    assert_ne!(after_up, before_val);
    assert!(
        step(&mut b, arrow(Key::Down, false), &mut color),
        "Down on cp::sv must step brightness down"
    );
    assert_ne!(color.to_srgb_rgba8(), after_up);
    for _ in 0..25 {
        step(&mut b, arrow(Key::Up, false), &mut color);
    }
    assert!(
        !step(&mut b, arrow(Key::Up, false), &mut color),
        "Up on cp::sv at val=1.0 must report changed == false"
    );
    for _ in 0..25 {
        step(&mut b, arrow(Key::Right, false), &mut color);
    }
    assert!(
        !step(&mut b, arrow(Key::Right, false), &mut color),
        "Right on cp::sv at sat=1.0 must report changed == false"
    );
    for _ in 0..25 {
        step(&mut b, arrow(Key::Left, false), &mut color);
    }
    assert!(
        !step(&mut b, arrow(Key::Left, false), &mut color),
        "Left on cp::sv at sat=0.0 must report changed == false"
    );
    for _ in 0..25 {
        step(&mut b, arrow(Key::Down, false), &mut color);
    }
    assert!(
        !step(&mut b, arrow(Key::Down, false), &mut color),
        "Down on cp::sv at val=0.0 must report changed == false"
    );

    // Restore non-black color so hue arrow diffs are visible in RGB.
    color = Color::from_rgba8(64, 128, 192, 255);
    step(&mut b, Input::default(), &mut color);

    // 4. Keyboard arrow stepping on Hue slider (Right/Left, Shift = fine step, bounds clamp).
    b.ui.focus("cp::hue");
    let before_hue = color.to_srgb_rgba8();
    assert!(
        step(&mut b, arrow(Key::Right, false), &mut color),
        "Right on cp::hue must change color"
    );
    let after_hue_right = color.to_srgb_rgba8();
    assert_ne!(after_hue_right, before_hue);
    assert!(
        step(&mut b, arrow(Key::Right, true), &mut color),
        "Shift+Right on cp::hue must change color finely"
    );
    let after_hue_fine = color.to_srgb_rgba8();
    let hue_coarse: i32 = after_hue_right
        .iter()
        .zip(before_hue)
        .map(|(&a, b)| (i32::from(a) - i32::from(b)).abs())
        .sum();
    let hue_fine: i32 = after_hue_fine
        .iter()
        .zip(after_hue_right)
        .map(|(&a, b)| (i32::from(a) - i32::from(b)).abs())
        .sum();
    assert!(
        hue_fine > 0 && hue_fine < hue_coarse,
        "Shift+Right hue diff ({hue_fine}) must be smaller than Right hue diff ({hue_coarse})"
    );
    assert!(
        step(&mut b, arrow(Key::Left, false), &mut color),
        "Left on cp::hue must step hue back"
    );
    assert_ne!(color.to_srgb_rgba8(), after_hue_fine);
    for _ in 0..25 {
        step(&mut b, arrow(Key::Left, false), &mut color);
    }
    assert!(
        !step(&mut b, arrow(Key::Left, false), &mut color),
        "Left on cp::hue at 0.0 must report changed == false"
    );
    for _ in 0..25 {
        step(&mut b, arrow(Key::Right, false), &mut color);
    }
    assert!(
        !step(&mut b, arrow(Key::Right, false), &mut color),
        "Right on cp::hue at 359.95 must report changed == false"
    );
}

#[test]
fn oklch_color_picker_round_trips_drags_and_handles_wheel() {
    let t = Tokens::studio();
    let initial = Color::oklch(0.62, 0.15, 210.0);
    let mut color = initial;
    let mut b = Bench::new((260.0, 200.0));
    let mut build = |ui: &mut Ui| {
        let (el, _) = color_picker_oklch(ui, &t, "ok", &mut color);
        col([el]).pad(16.0).fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let lc_rect = b.rect("ok::lc");
    let hue_rect = b.rect("ok::hue");
    drop(build);
    // Idle frame preserves incoming OKLCH color untouched.
    assert!((color.0.l - initial.0.l).abs() < 1e-4);
    assert!((color.0.c - initial.0.c).abs() < 1e-4);
    assert!((color.0.h - initial.0.h).abs() < 1e-3);

    // Drag inside the 2D L-C plane to (x=0.5 -> c≈0.17, y=0.25 -> l≈0.75).
    let target_lc = Vec2::new(lc_rect.x + lc_rect.w * 0.5, lc_rect.y + lc_rect.h * 0.25);
    let mut changed = false;
    let mut build = |ui: &mut Ui| {
        let (el, ch) = color_picker_with_mode(ui, &t, "ok", &mut color, ColorPickerMode::Oklch);
        changed |= ch;
        col([el]).pad(16.0).fill(t.tone(Tone::Canvas))
    };
    b.hover(target_lc, &mut build);
    b.press(target_lc, &mut build);
    b.move_held(target_lc, false, &mut build);
    b.release(target_lc, &mut build);
    drop(build);
    assert!(changed, "dragging ok::lc must mutate color");
    assert!(
        (color.0.l - 0.75).abs() < 0.03,
        "expected L≈0.75, got {}",
        color.0.l
    );
    assert!(
        (color.0.c - 0.17).abs() < 0.02,
        "expected C≈0.17, got {}",
        color.0.c
    );

    // Drag hue strip to midpoint (h≈180°).
    let target_h = Vec2::new(hue_rect.x + hue_rect.w * 0.5, hue_rect.y + hue_rect.h * 0.5);
    let mut changed = false;
    let mut build = |ui: &mut Ui| {
        let (el, ch) = color_picker_oklch(ui, &t, "ok", &mut color);
        changed |= ch;
        col([el]).pad(16.0).fill(t.tone(Tone::Canvas))
    };
    b.hover(target_h, &mut build);
    b.press(target_h, &mut build);
    b.move_held(target_h, false, &mut build);
    b.release(target_h, &mut build);
    drop(build);
    assert!(changed, "dragging ok::hue must mutate hue");
    assert!(
        (color.0.h - 180.0).abs() < 5.0,
        "expected H≈180°, got {}",
        color.0.h
    );

    // Round-trip through sRGB and back into OKLCH picker preserves perceptual coordinates closely.
    let srgb_rt = Color::from_linear_rgba(color.to_linear_rgba());
    let mut rt_color = srgb_rt;
    let mut build = |ui: &mut Ui| {
        let (el, _) = color_picker_oklch(ui, &t, "ok_rt", &mut rt_color);
        col([el]).pad(16.0).fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    drop(build);
    assert!((rt_color.0.l - color.0.l).abs() < 0.02);
    assert!((rt_color.0.h - color.0.h).abs() < 3.0);

    // Wheel over ok::lc adjusts lightness; wheel over ok::hue adjusts hue.
    let l_before = color.0.l;
    let mut wheel_ch = false;
    let mut build = |ui: &mut Ui| {
        let (el, ch) = color_picker_oklch(ui, &t, "ok", &mut color);
        wheel_ch |= ch;
        col([el]).pad(16.0).fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let mut inp = Input::default();
    inp.pointer.pos = Some(centre(lc_rect));
    inp.wheel = Vec2::new(0.0, -1.0);
    b.frame(inp, &mut build);
    drop(build);
    assert!(
        wheel_ch && color.0.l > l_before,
        "wheel up increases OKLCH L"
    );

    let h_before = color.0.h;
    let mut wheel_h_ch = false;
    let mut build = |ui: &mut Ui| {
        let (el, ch) = color_picker_oklch(ui, &t, "ok", &mut color);
        wheel_h_ch |= ch;
        col([el]).pad(16.0).fill(t.tone(Tone::Canvas))
    };
    let mut inp = Input::default();
    inp.pointer.pos = Some(centre(hue_rect));
    inp.wheel = Vec2::new(0.0, -1.0);
    b.frame(inp, &mut build);
    drop(build);
    assert!(
        wheel_h_ch && color.0.h > h_before,
        "wheel up increases OKLCH hue"
    );
}

#[test]
fn secret_entry_masks_ime_preedit_and_never_leaks_on_cut() {
    let mut t = Tokens::studio();
    let font_bytes = include_bytes!("../../../morf-kit-data/assets/Barlow-Regular-latin.ttf");
    let font = morf::Font::from_bytes("Barlow", font_bytes).expect("font");
    t.fonts.body = Some(font);

    let render_entry = |value: &str, preedit: Option<&str>, secret: bool| -> Vec<u8> {
        let mut s = value.to_owned();
        let opts = EntryOpts {
            secret,
            ..EntryOpts::default()
        };
        let mut b = Bench::new((180.0, 56.0));
        let mut build = |ui: &mut Ui| {
            col([entry(ui, &t, "sec", &mut s, &opts).el.w(Len::Fill)])
                .align(Align::Stretch)
                .pad(8.0)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        b.click(centre(b.rect("sec")), &mut build);
        if let Some(pe) = preedit {
            b.frame(
                Input {
                    ime: vec![Ime::Preedit(pe.into())],
                    ..Input::default()
                },
                &mut build,
            );
        }
        b.render(2.0).data().to_vec()
    };

    // Secret entry with IME preedit "ABC" must render identical pixels to secret entry with "ABC"
    // committed (masked dots), and strictly different from a plain entry with IME preedit "ABC".
    let secret_preedit_px = render_entry("", Some("ABC"), true);
    let secret_plain_val_px = render_entry("ABC", None, true);
    let visible_preedit_px = render_entry("", Some("ABC"), false);
    assert_eq!(
        secret_preedit_px, secret_plain_val_px,
        "secret IME preedit must be masked identically to secret value dots"
    );
    assert_ne!(
        secret_preedit_px, visible_preedit_px,
        "secret IME preedit must NOT render raw unmasked characters"
    );

    // Ctrl+X cut on a secret entry is disabled (matching the context menu): it emits zero
    // clipboard payload and preserves the secret text rather than silently deleting it.
    let mut secret_val = String::from("topsecret");
    let opts = EntryOpts {
        secret: true,
        ..EntryOpts::default()
    };
    let mut b = Bench::new((200.0, 56.0));
    let mut build = |ui: &mut Ui| {
        col([entry(ui, &t, "cut", &mut secret_val, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(8.0)
    };
    b.frame(Default::default(), &mut build);
    b.click(centre(b.rect("cut")), &mut build);
    press_key(&mut b, Key::Char('a'), true, &mut build);
    press_key(&mut b, Key::Char('x'), true, &mut build);
    let cut_clip = b.clipboard.take();
    drop(build);
    assert_eq!(
        secret_val, "topsecret",
        "secret Ctrl+X must not silently delete text without copying"
    );
    assert_eq!(
        cut_clip, None,
        "secret Ctrl+X must emit zero clipboard payload"
    );
}

#[test]
fn entry_supports_cua_clipboard_chords_and_secret_guard() {
    let t = Tokens::studio();
    let mut value = String::from("alpha beta");
    let opts = EntryOpts {
        max_len: Some(12),
        ..EntryOpts::default()
    };
    let mut b = Bench::new((260.0, 64.0));
    let build = |ui: &mut Ui, value: &mut String| {
        col([entry(ui, &t, "cua", value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    b.frame(Input::default(), &mut |ui| build(ui, &mut value));
    let pos = centre(b.rect("cua"));
    b.click(pos, &mut |ui| build(ui, &mut value));

    // Select all, then Ctrl+Insert copies full value.
    press_key(&mut b, Key::Char('a'), true, &mut |ui| {
        build(ui, &mut value)
    });
    b.frame(
        Input {
            keys: vec![KeyPress {
                key: Key::Insert,
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        },
        &mut |ui| build(ui, &mut value),
    );
    assert_eq!(b.clipboard.as_deref(), Some("alpha beta"));

    // Shift+Delete cuts selection to clipboard once write succeeds, and supports Undo.
    b.frame(
        Input {
            keys: vec![KeyPress {
                key: Key::Delete,
                mods: Mods {
                    shift: true,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        },
        &mut |ui| build(ui, &mut value),
    );
    assert_eq!(b.clipboard.as_deref(), Some("alpha beta"));
    assert_eq!(value, "alpha beta");
    b.ui.acknowledge_clipboard_write(true);
    b.frame(Input::default(), &mut |ui| build(ui, &mut value));
    assert_eq!(value, "");

    // Shift+Insert without immediate clipboard requests clipboard from host, then pastes on response
    // while enforcing max_len and filtering control characters.
    b.frame(
        Input {
            keys: vec![KeyPress {
                key: Key::Insert,
                mods: Mods {
                    shift: true,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        },
        &mut |ui| build(ui, &mut value),
    );
    assert!(b.clipboard_requested);
    b.frame(
        Input {
            clipboard: Some("12345\r\n67890ABCDEF".into()),
            clipboard_ready: true,
            ..Input::default()
        },
        &mut |ui| build(ui, &mut value),
    );
    assert!(!b.clipboard_requested);
    assert_eq!(value, "1234567890AB");

    // Undo restores empty pre-paste state; second Undo restores "alpha beta".
    press_key(&mut b, Key::Char('z'), true, &mut |ui| {
        build(ui, &mut value)
    });
    assert_eq!(value, "");
    press_key(&mut b, Key::Char('z'), true, &mut |ui| {
        build(ui, &mut value)
    });
    assert_eq!(value, "alpha beta");

    // Shift+Insert with immediate clipboard_in pastes synchronously without requesting again.
    press_key(&mut b, Key::Char('a'), true, &mut |ui| {
        build(ui, &mut value)
    });
    b.frame(
        Input {
            keys: vec![KeyPress {
                key: Key::Insert,
                mods: Mods {
                    shift: true,
                    ..Mods::default()
                },
            }],
            clipboard: Some("synced".into()),
            ..Input::default()
        },
        &mut |ui| build(ui, &mut value),
    );
    assert!(!b.clipboard_requested);
    assert_eq!(value, "synced");

    // Secret entries never leak via Ctrl+Insert or Shift+Delete.
    let mut secret_val = String::from("s3cr3t");
    let secret_opts = EntryOpts {
        secret: true,
        ..EntryOpts::default()
    };
    let mut bs = Bench::new((260.0, 64.0));
    let build_s = |ui: &mut Ui, val: &mut String| {
        col([entry(ui, &t, "sec_cua", val, &secret_opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    bs.frame(Input::default(), &mut |ui| build_s(ui, &mut secret_val));
    let sp = centre(bs.rect("sec_cua"));
    bs.click(sp, &mut |ui| build_s(ui, &mut secret_val));
    press_key(&mut bs, Key::Char('a'), true, &mut |ui| {
        build_s(ui, &mut secret_val)
    });
    bs.frame(
        Input {
            keys: vec![KeyPress {
                key: Key::Insert,
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        },
        &mut |ui| build_s(ui, &mut secret_val),
    );
    assert_eq!(bs.clipboard, None);
    bs.frame(
        Input {
            keys: vec![KeyPress {
                key: Key::Delete,
                mods: Mods {
                    shift: true,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        },
        &mut |ui| build_s(ui, &mut secret_val),
    );
    assert_eq!(bs.clipboard, None);
    assert_eq!(
        secret_val, "s3cr3t",
        "secret Shift+Delete must not silently delete text without copying"
    );
}

#[test]
fn entry_right_click_context_menu_supports_cut_copy_paste_select_all_and_secret_guard() {
    use morf::prelude::{Button, Buttons, PointerInput};
    use morf_kit_entry::EntryState;

    let t = Tokens::studio();
    let mut value = String::from("hello world");
    let opts = EntryOpts {
        max_len: Some(16),
        ..EntryOpts::default()
    };
    let mut b = Bench::new((320.0, 220.0));
    let build = |ui: &mut Ui, value: &mut String| {
        col([entry(ui, &t, "ctx", value, &opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    let right_click = |b: &mut Bench, pos: Vec2, build: &mut dyn FnMut(&mut Ui) -> El| {
        b.frame(
            PointerInput {
                pos: Some(pos),
                down: Buttons::SECONDARY,
                pressed: Some(Button::Secondary),
                ..PointerInput::default()
            }
            .into(),
            build,
        );
        b.frame(
            PointerInput {
                pos: Some(pos),
                down: Buttons::NONE,
                released: Some(Button::Secondary),
                ..PointerInput::default()
            }
            .into(),
            build,
        );
    };

    b.frame(Input::default(), &mut |ui| build(ui, &mut value));
    let entry_center = centre(b.rect("ctx"));

    // 1. Right-click opens context menu; clicking "Select All" (row 4) selects all and refocuses.
    right_click(&mut b, entry_center, &mut |ui| build(ui, &mut value));
    assert!(b.ui.rect("ctx:menu").is_some(), "context menu must open");
    let select_all_pt = centre(b.rect("ctx:4"));
    b.click(select_all_pt, &mut |ui| build(ui, &mut value));
    assert!(b.ui.rect("ctx:menu").is_none(), "menu closes after pick");
    {
        let st = b.ui.local::<EntryState>("ctx");
        assert_eq!((st.anchor, st.caret), (0, value.len()));
    }
    assert!(b.ui.focused("ctx"));

    // 2. Shift+F10 opens context menu; clicking "Copy" (row 1) copies text to OS clipboard.
    b.frame(
        Input {
            keys: vec![KeyPress {
                key: Key::F(10),
                mods: Mods {
                    shift: true,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        },
        &mut |ui| build(ui, &mut value),
    );
    assert!(b.ui.rect("ctx:menu").is_some());
    let copy_pt = centre(b.rect("ctx:1"));
    b.click(copy_pt, &mut |ui| build(ui, &mut value));
    assert_eq!(b.clipboard.as_deref(), Some("hello world"));

    // 3. Right-click -> "Cut" (row 0) preserves selection when clipboard write fails and deletes
    // selected text (with undo) once clipboard write succeeds.
    right_click(&mut b, entry_center, &mut |ui| build(ui, &mut value));
    let cut_pt = centre(b.rect("ctx:0"));
    b.click(cut_pt, &mut |ui| build(ui, &mut value));
    assert_eq!(b.clipboard.as_deref(), Some("hello world"));
    assert_eq!(value, "hello world");
    b.ui.acknowledge_clipboard_write(false);
    b.frame(Input::default(), &mut |ui| build(ui, &mut value));
    assert_eq!(value, "hello world");

    right_click(&mut b, entry_center, &mut |ui| build(ui, &mut value));
    let cut_pt = centre(b.rect("ctx:0"));
    b.click(cut_pt, &mut |ui| build(ui, &mut value));
    assert_eq!(b.clipboard.as_deref(), Some("hello world"));
    b.ui.acknowledge_clipboard_write(true);
    b.frame(Input::default(), &mut |ui| build(ui, &mut value));
    assert_eq!(value, "");

    // 4. Right-click -> "Paste" (row 2) requests clipboard, then pastes cleanly on next frame.
    right_click(&mut b, entry_center, &mut |ui| build(ui, &mut value));
    let paste_pt = centre(b.rect("ctx:2"));
    b.click(paste_pt, &mut |ui| build(ui, &mut value));
    assert!(b.clipboard_requested);
    b.frame(
        Input {
            clipboard: Some("KEY-1234\n5678-EXTRA".into()),
            clipboard_ready: true,
            ..Input::default()
        },
        &mut |ui| build(ui, &mut value),
    );
    assert!(!b.clipboard_requested);
    assert_eq!(value, "KEY-12345678-EXT"); // control char stripped, max_len=16 enforced

    // Undo reverts menu Paste back to empty string.
    press_key(&mut b, Key::Char('z'), true, &mut |ui| {
        build(ui, &mut value)
    });
    assert_eq!(value, "");

    // 5. Escape while context menu is open closes menu WITHOUT reverting typed edits, and a
    // second Escape after the menu blurred the entry must also leave the typed edits intact.
    b.frame(
        Input {
            text: "keep".into(),
            ..Input::default()
        },
        &mut |ui| build(ui, &mut value),
    );
    assert_eq!(value, "keep");
    right_click(&mut b, entry_center, &mut |ui| build(ui, &mut value));
    assert!(b.ui.rect("ctx:menu").is_some());
    press_key(&mut b, Key::Escape, false, &mut |ui| build(ui, &mut value));
    assert!(b.ui.rect("ctx:menu").is_none());
    assert_eq!(
        value, "keep",
        "Escape on context menu must not revert entry"
    );
    press_key(&mut b, Key::Escape, false, &mut |ui| build(ui, &mut value));
    assert_eq!(
        value, "keep",
        "subsequent Escape after menu close must not revert unfocused entry"
    );

    // 6. Secret entry disables Cut (row 0) and Copy (row 1) in context menu.
    let mut secret_val = String::from("password");
    let secret_opts = EntryOpts {
        secret: true,
        ..EntryOpts::default()
    };
    let mut bs = Bench::new((320.0, 220.0));
    let build_s = |ui: &mut Ui, val: &mut String| {
        col([entry(ui, &t, "sec_ctx", val, &secret_opts).el.w(Len::Fill)])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    bs.frame(Input::default(), &mut |ui| build_s(ui, &mut secret_val));
    let sec_center = centre(bs.rect("sec_ctx"));
    bs.click(sec_center, &mut |ui| build_s(ui, &mut secret_val));
    press_key(&mut bs, Key::Char('a'), true, &mut |ui| {
        build_s(ui, &mut secret_val)
    });
    right_click(&mut bs, sec_center, &mut |ui| build_s(ui, &mut secret_val));
    assert!(bs.ui.rect("sec_ctx:menu").is_some());
    // Clicking disabled Copy and Cut rows must not copy or cut.
    let sec_copy = centre(bs.rect("sec_ctx:1"));
    bs.click(sec_copy, &mut |ui| build_s(ui, &mut secret_val));
    assert_eq!(bs.clipboard, None);
    assert!(bs.ui.rect("sec_ctx:menu").is_some());
    let sec_cut = centre(bs.rect("sec_ctx:0"));
    bs.click(sec_cut, &mut |ui| build_s(ui, &mut secret_val));
    assert_eq!(bs.clipboard, None);
    assert_eq!(secret_val, "password");
}

#[test]
fn entry_context_menu_suppressed_during_active_primary_drag_or_capture() {
    use morf::prelude::{A11y, Button, Buttons, PointerInput, block};

    let t = Tokens::studio();
    let mut value = String::from("drag me");
    let opts = EntryOpts::default();
    let mut b = Bench::new((320.0, 180.0));
    let build = |ui: &mut Ui, value: &mut String| {
        let _ = ui.active("other_knob");
        col([
            block(60.0, 28.0)
                .control(A11y::new("Other Knob", "slider"))
                .id("other_knob"),
            entry(ui, &t, "guarded", value, &opts).el.w(Len::Fill),
        ])
        .gap(t.space.s)
        .align(Align::Stretch)
        .pad(t.space.m)
    };
    b.frame(Input::default(), &mut |ui| build(ui, &mut value));
    let knob_pt = centre(b.rect("other_knob"));
    let entry_pt = centre(b.rect("guarded"));

    // 1. Right-click over entry while dragging another captured control must NOT open menu.
    b.frame(
        PointerInput {
            pos: Some(knob_pt),
            down: Buttons::PRIMARY,
            pressed: Some(Button::Primary),
            ..PointerInput::default()
        }
        .into(),
        &mut |ui| build(ui, &mut value),
    );
    b.frame(
        PointerInput {
            pos: Some(entry_pt),
            down: Buttons::PRIMARY | Buttons::SECONDARY,
            pressed: Some(Button::Secondary),
            ..PointerInput::default()
        }
        .into(),
        &mut |ui| build(ui, &mut value),
    );
    assert!(
        b.ui.rect("guarded:menu").is_none(),
        "right-click while another control holds primary capture must not open entry menu"
    );
    // Release both buttons cleanly.
    b.frame(
        PointerInput {
            pos: Some(entry_pt),
            down: Buttons::NONE,
            released: Some(Button::Primary),
            ..PointerInput::default()
        }
        .into(),
        &mut |ui| build(ui, &mut value),
    );

    // 2. Right-click mid-selection-drag inside the entry itself must NOT open menu.
    b.frame(
        PointerInput {
            pos: Some(entry_pt),
            down: Buttons::PRIMARY,
            pressed: Some(Button::Primary),
            ..PointerInput::default()
        }
        .into(),
        &mut |ui| build(ui, &mut value),
    );
    b.frame(
        PointerInput {
            pos: Some(Vec2::new(entry_pt.x + 12.0, entry_pt.y)),
            down: Buttons::PRIMARY | Buttons::SECONDARY,
            pressed: Some(Button::Secondary),
            ..PointerInput::default()
        }
        .into(),
        &mut |ui| build(ui, &mut value),
    );
    assert!(
        b.ui.rect("guarded:menu").is_none(),
        "right-click during entry selection drag must not open context menu"
    );
}

#[test]
fn entry_unfocused_before_async_clipboard_response_does_not_steal_clipboard() {
    use morf::prelude::{Button, Buttons, PointerInput};

    let t = Tokens::studio();
    let mut value = String::from("orig");
    let opts = EntryOpts::default();
    let mut other_received: Option<String> = None;
    let mut b = Bench::new((320.0, 220.0));
    let build = |ui: &mut Ui, value: &mut String, other_received: &mut Option<String>| {
        let el = entry(ui, &t, "unfoc_paste", value, &opts).el.w(Len::Fill);
        if let Some(Some(clip)) = ui.take_clipboard_response() {
            *other_received = Some(clip);
        }
        col([el]).align(Align::Stretch).pad(t.space.m)
    };
    b.frame(Input::default(), &mut |ui| {
        build(ui, &mut value, &mut other_received)
    });
    let entry_pt = centre(b.rect("unfoc_paste"));
    assert!(!b.ui.focused("unfoc_paste"));

    // Right-click unfocused entry and pick Paste (row 2), requesting async clipboard.
    b.frame(
        PointerInput {
            pos: Some(entry_pt),
            down: Buttons::SECONDARY,
            pressed: Some(Button::Secondary),
            ..PointerInput::default()
        }
        .into(),
        &mut |ui| build(ui, &mut value, &mut other_received),
    );
    b.frame(
        PointerInput {
            pos: Some(entry_pt),
            down: Buttons::NONE,
            released: Some(Button::Secondary),
            ..PointerInput::default()
        }
        .into(),
        &mut |ui| build(ui, &mut value, &mut other_received),
    );
    let paste_pt = centre(b.rect("unfoc_paste:2"));
    b.click(paste_pt, &mut |ui| {
        build(ui, &mut value, &mut other_received)
    });
    assert!(b.clipboard_requested);

    // Focus leaves the entry before the clipboard response arrives.
    b.ui.blur();
    b.frame(
        Input {
            clipboard: Some("FOR-OTHER-WIDGET".into()),
            clipboard_ready: true,
            ..Input::default()
        },
        &mut |ui| build(ui, &mut value, &mut other_received),
    );
    assert_eq!(
        value, "orig",
        "unfocused entry must not consume async clipboard response"
    );
    assert_eq!(
        other_received.as_deref(),
        Some("FOR-OTHER-WIDGET"),
        "later widget must still receive the clipboard response intact"
    );

    // Refocusing later must NOT consume a subsequent unrelated clipboard response either.
    other_received = None;
    b.ui.focus("unfoc_paste");
    b.frame(
        Input {
            clipboard: Some("STALE-CHECK".into()),
            clipboard_ready: true,
            ..Input::default()
        },
        &mut |ui| build(ui, &mut value, &mut other_received),
    );
    assert_eq!(value, "orig");
    assert_eq!(other_received.as_deref(), Some("STALE-CHECK"));
}
