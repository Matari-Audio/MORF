//! Integration tests for `morf-kit-entry`: `entry` text editing & `param_field` unified scrub,
//! click-to-type, and double-click-to-reset state oracle.

use morf::Ui;
use morf::prelude::{Align, Color, Cursor, El, Ime, Input, Key, KeyPress, Len, Mods, Vec2, col};
use morf_kit::testing::{Bench, Call, Recorder, centre, pixel};
use morf_kit::{Ranged, Tokens, Tone};
use morf_kit_entry::{
    ColorPickerMode, EntryOpts, color_picker, color_picker_oklch, color_picker_with_mode, entry,
    param_field,
};

fn press_key(b: &mut Bench, key: Key, ctrl: bool, build: &mut dyn FnMut(&mut Ui) -> El) {
    b.frame(
        Input {
            keys: vec![KeyPress {
                key,
                mods: Mods {
                    ctrl,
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

/// Independent state oracle for `param_field`:
/// 1) Vertical drag scrubs the value in one bracketed host gesture (no text entry opened).
/// 2) Single click opens inline text edit; typing + Enter parses and commits in one bracketed gesture.
/// 3) Single click + typing + Escape cancels without altering the value or emitting host gestures.
/// 4) Double click resets to `default_norm()` in one bracketed gesture.
#[test]
fn param_field_drag_type_escape_and_double_click_reset() {
    let t = Tokens::obsidian();
    let mut v = Recorder::new("pf", 0.25);
    v.default = 0.5;
    let parse = |s: &str| {
        s.trim_end_matches('%')
            .trim()
            .parse::<f64>()
            .ok()
            .map(|x| x / 100.0)
    };
    let mut b = Bench::new((240.0, 80.0));
    let mut build =
        |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
    b.frame(Default::default(), &mut build);
    let p = centre(b.rect("pf"));

    // Advance past DOUBLE_CLICK_MAX_SECS (0.35s) between separate gestures.
    let wait_idle = |b: &mut Bench, build: &mut dyn FnMut(&mut Ui) -> El| {
        for _ in 0..25 {
            b.frame(Default::default(), build);
        }
    };

    // 1) Drag vertically up by 30px (30 / 120 = +0.25 -> 0.50).
    b.hover(p, &mut build);
    b.press(p, &mut build);
    b.move_held(Vec2::new(p.x, p.y - 30.0), false, &mut build);
    b.release(Vec2::new(p.x, p.y - 30.0), &mut build);
    wait_idle(&mut b, &mut build);
    drop(build);
    assert!((v.norm - 0.50).abs() < 1e-4, "dragged to {}", v.norm);
    assert!(v.bracketed(), "drag bracketed: {:?}", v.calls);
    assert_eq!(v.count(|c| matches!(c, Call::Begin)), 1);

    // 2) Single click -> type "75" -> Enter commits 0.75 in one bracket.
    v.calls.clear();
    let mut build =
        |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
    b.click(p, &mut build);
    b.frame(Default::default(), &mut build);
    b.frame(
        Input {
            text: "75".into(),
            ..Input::default()
        },
        &mut build,
    );
    press_key(&mut b, Key::Enter, false, &mut build);
    wait_idle(&mut b, &mut build);
    drop(build);
    assert!((v.norm - 0.75).abs() < 1e-6, "typed 75 -> {}", v.norm);
    assert!(v.bracketed());
    assert_eq!(v.count(|c| matches!(c, Call::Begin)), 1);

    // 3) Single click -> type "10" -> Escape cancels with zero gesture calls.
    v.calls.clear();
    let mut build =
        |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
    b.click(p, &mut build);
    b.frame(Default::default(), &mut build);
    b.frame(
        Input {
            text: "10".into(),
            ..Input::default()
        },
        &mut build,
    );
    press_key(&mut b, Key::Escape, false, &mut build);
    wait_idle(&mut b, &mut build);
    drop(build);
    assert!((v.norm - 0.75).abs() < 1e-6, "escape kept {}", v.norm);
    assert!(
        v.calls.is_empty(),
        "escape emits no host gesture: {:?}",
        v.calls
    );

    // 4) Double-click resets to default (0.5) in one bracket and does not reopen text edit.
    let mut build =
        |ui: &mut Ui| col([param_field(ui, &t, &mut v, parse).el.w(120.0)]).pad(t.space.m);
    b.click(p, &mut build);
    b.press(p, &mut build);
    b.release(p, &mut build);
    let focused_after = b.ui.focused("pf");
    drop(build);
    assert!(
        (v.norm - 0.5).abs() < 1e-6,
        "double-click reset -> {}",
        v.norm
    );
    assert!(
        !focused_after,
        "double-click reset must not stay in edit mode"
    );
    assert!(v.bracketed());
    assert_eq!(v.count(|c| matches!(c, Call::Begin)), 1);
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
fn param_field_wheel_steps_ranged_value_and_fine_shift() {
    let t = Tokens::studio();
    let mut val = 50.0_f32;
    let mut b = Bench::new((240.0, 80.0));
    let mut build = |ui: &mut Ui| {
        let mut r = Ranged::new("pfw", &mut val, 0.0..=100.0);
        col([param_field(ui, &t, &mut r, |_| None).el.w(120.0)]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let p = centre(b.rect("pfw"));

    // Scroll up (-y) increases by +5.0 (+0.05 normalized).
    let mut up_inp = Input::default();
    up_inp.pointer.pos = Some(p);
    up_inp.wheel = Vec2::new(0.0, -1.0);
    b.frame(up_inp, &mut build);
    // Scroll down (+y) with Shift decreases finely by -0.5 (-0.005 normalized).
    let mut down_inp = Input::default();
    down_inp.pointer.pos = Some(p);
    down_inp.pointer.mods.shift = true;
    down_inp.wheel = Vec2::new(0.0, 1.0);
    b.frame(down_inp, &mut build);
    drop(build);
    assert!(
        (val - 54.5).abs() < 1e-3,
        "expected 50.0 + 5.0 - 0.5 = 54.5, got {val}"
    );
}

#[test]
fn secret_entry_masks_ime_preedit_and_never_leaks_on_cut() {
    let mut t = Tokens::studio();
    let font_bytes = include_bytes!("../../morf-kit-data/assets/Barlow-Regular-latin.ttf");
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

    // Ctrl+X cut on a secret entry deletes selected text without leaking to clipboard.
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
    assert_eq!(secret_val, "");
    assert_eq!(
        cut_clip, None,
        "secret Ctrl+X must emit zero clipboard payload"
    );
}
