//! Integration tests for `morf-kit-entry`: `entry` text editing & `param_field` unified scrub,
//! click-to-type, and double-click-to-reset state oracle.

use morf::Ui;
use morf::prelude::{Align, El, Input, Key, KeyPress, Len, Mods, Vec2, col};
use morf_kit::Tokens;
use morf_kit::testing::{Bench, Call, Recorder, centre};
use morf_kit_entry::{EntryOpts, entry, param_field};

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
