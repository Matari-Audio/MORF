//! Integration tests for `morf_kit_controls::XyPad`: geometry, simultaneous X+Y gesture
//! bracketing, clamping, fine drag, double-click & Alt-click reset, Escape cancel, orphan cleanup,
//! keyboard nudges, disabled/degenerate bounds, and headless pixel rendering.

use morf::prelude::{
    Button, Buttons, FINE_DRAG, Input, Key, KeyPress, Mods, PointerInput, Rect, Vec2, col,
};
use morf::theme::Look;
use morf_kit::testing::{Bench, Call, Recorder, centre, pixel};
use morf_kit::{Tokens, Tone, Value};
use morf_kit_controls::{CrosshairStyle, XyPadMetrics, xy_pad};

fn near(a: [u8; 4], b: [u8; 4], tol: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tol)
}

#[test]
fn xy_pad_metrics_round_trip_clamping_and_degenerate_bounds() {
    assert!(XyPadMetrics::from_rect(Rect::new(0.0, 0.0, 0.0, 100.0), 6.0).is_none());
    assert!(XyPadMetrics::from_rect(Rect::new(0.0, 0.0, 100.0, 0.0), 6.0).is_none());
    assert!(XyPadMetrics::from_rect(Rect::new(0.0, 0.0, -20.0, 100.0), 6.0).is_none());
    assert!(XyPadMetrics::from_rect(Rect::new(f32::NAN, 0.0, 100.0, 100.0), 6.0).is_none());
    assert!(XyPadMetrics::from_rect(Rect::new(0.0, 0.0, f32::INFINITY, 100.0), 6.0).is_none());

    let m = XyPadMetrics::from_rect(Rect::new(10.0, 20.0, 120.0, 80.0), 6.0).expect("valid");
    assert!(m.inner.w > 0.0 && m.inner.h > 0.0);
    for (nx, ny) in [
        (0.0, 0.0),
        (1.0, 0.0),
        (0.0, 1.0),
        (1.0, 1.0),
        (0.25, 0.75),
        (0.5, 0.5),
    ] {
        let pt = m.norm_to_px(nx, ny);
        let (bx, by) = m.px_to_norm(Vec2::new(pt.x, pt.y));
        assert!(
            (bx - nx).abs() < 1e-5 && (by - ny).abs() < 1e-5,
            "round-trip ({nx}, {ny}) -> {pt:?} -> ({bx}, {by})"
        );
    }

    // Y-up orientation: y = 1 sits at top (inner.y), y = 0 sits at bottom (inner.y + inner.h).
    let top = m.norm_to_px(0.5, 1.0);
    let bot = m.norm_to_px(0.5, 0.0);
    assert!((top.y - m.inner.y).abs() < 1e-5);
    assert!((bot.y - (m.inner.y + m.inner.h)).abs() < 1e-5);

    // Out-of-bounds pixels clamp cleanly to [0, 1].
    assert_eq!(m.px_to_norm(Vec2::new(-500.0, 9999.0)), (0.0, 0.0));
    assert_eq!(m.px_to_norm(Vec2::new(9999.0, -500.0)), (1.0, 1.0));

    // Tiny positive rect clamps inset without producing negative inner dimensions or NaN.
    let tiny = XyPadMetrics::from_rect(Rect::new(0.0, 0.0, 4.0, 4.0), 6.0).expect("tiny valid");
    assert!(tiny.inner.w >= 0.0 && tiny.inner.h >= 0.0);
    let p = tiny.norm_to_px(0.5, 0.5);
    assert!(p.x.is_finite() && p.y.is_finite());
}

#[test]
fn xy_pad_simultaneous_drag_brackets_and_clamps_both_axes() {
    let t = Tokens::studio();
    let mut x = Recorder::new("x", 0.25);
    let mut y = Recorder::new("y", 0.25);
    let mut b = Bench::new((220.0, 220.0));
    let mut build = |ui: &mut morf::Ui| {
        let xd: &mut dyn Value = &mut x;
        let yd: &mut dyn Value = &mut y;
        col([xy_pad("pad", xd, yd).size(160.0, 160.0).el(ui, &t)]).pad(12.0)
    };
    b.frame(Input::default(), &mut build);
    let r = b.rect("pad");
    let c = centre(r);

    // Jump-press at centre (0.5, 0.5), drag diagonally up-right past edge, then release.
    b.hover(c, &mut build);
    b.press(c, &mut build);
    b.move_held(Vec2::new(c.x + 30.0, c.y - 30.0), false, &mut build);
    b.move_held(Vec2::new(r.x + r.w + 200.0, r.y - 200.0), false, &mut build);
    b.release(Vec2::new(r.x + r.w + 200.0, r.y - 200.0), &mut build);
    drop(build);

    assert!((x.norm - 1.0).abs() < 1e-6, "x clamped to 1.0: {}", x.norm);
    assert!((y.norm - 1.0).abs() < 1e-6, "y clamped to 1.0: {}", y.norm);
    assert!(x.bracketed(), "x calls must be bracketed: {:?}", x.calls);
    assert!(y.bracketed(), "y calls must be bracketed: {:?}", y.calls);
    assert_eq!(x.count(|c| matches!(c, Call::Begin)), 1);
    assert_eq!(y.count(|c| matches!(c, Call::Begin)), 1);
    assert_eq!(x.count(|c| matches!(c, Call::End)), 1);
    assert_eq!(y.count(|c| matches!(c, Call::End)), 1);
    assert!(x.count(|c| matches!(c, Call::Set(_))) >= 2);
    assert!(y.count(|c| matches!(c, Call::Set(_))) >= 2);
}

#[test]
fn xy_pad_fine_drag_shift_scales_smoothly_without_jump() {
    let t = Tokens::studio();
    let mut x = Recorder::new("x", 0.5);
    let mut y = Recorder::new("y", 0.5);
    let mut b = Bench::new((220.0, 220.0));
    let mut build = |ui: &mut morf::Ui| {
        col([xy_pad("pad", &mut x, &mut y)
            .relative()
            .size(160.0, 160.0)
            .el(ui, &t)])
        .pad(12.0)
    };
    b.frame(Input::default(), &mut build);
    let r = b.rect("pad");
    let puck_r = t.space.s.clamp(4.5, 7.0);
    let m = XyPadMetrics::from_rect(r, puck_r).expect("valid");
    let start = centre(r);

    b.hover(start, &mut build);
    b.press(start, &mut build);
    // Fine-drag 40 px right and 40 px up with Shift held.
    let fine_pos = Vec2::new(start.x + 40.0, start.y - 40.0);
    b.move_held(fine_pos, true, &mut build);
    // Release Shift without moving: must not jump!
    b.move_held(fine_pos, false, &mut build);
    b.release(fine_pos, &mut build);
    drop(build);

    let want_x = 0.5 + f64::from((40.0 * FINE_DRAG) / m.inner.w);
    let want_y = 0.5 + f64::from((40.0 * FINE_DRAG) / m.inner.h);
    assert!((x.norm - want_x).abs() < 1e-4, "{} vs {want_x}", x.norm);
    assert!((y.norm - want_y).abs() < 1e-4, "{} vs {want_y}", y.norm);
    assert!(x.bracketed() && y.bracketed());
}

#[test]
fn xy_pad_double_click_and_alt_click_reset_both_axes() {
    let t = Tokens::studio();
    let mut x = Recorder::new("x", 0.85);
    let mut y = Recorder::new("y", 0.15);
    x.default = 0.5;
    y.default = 0.25;
    let mut b = Bench::new((220.0, 220.0));
    let mut build = |ui: &mut morf::Ui| {
        col([xy_pad("pad", &mut x, &mut y)
            .relative()
            .size(160.0, 160.0)
            .el(ui, &t)])
        .pad(12.0)
    };
    b.frame(Input::default(), &mut build);
    let p = centre(b.rect("pad"));

    // Double-click resets both X and Y to their defaults.
    b.click(p, &mut build);
    b.press(p, &mut build);
    b.release(p, &mut build);
    drop(build);
    assert!((x.norm - 0.5).abs() < 1e-6, "x={}", x.norm);
    assert!((y.norm - 0.25).abs() < 1e-6, "y={}", y.norm);
    assert!(x.bracketed() && y.bracketed());

    // Move away, then Alt-click resets both axes again.
    x.norm = 0.9;
    y.norm = 0.9;
    let mut build2 = |ui: &mut morf::Ui| {
        col([xy_pad("pad", &mut x, &mut y)
            .relative()
            .size(160.0, 160.0)
            .el(ui, &t)])
        .pad(12.0)
    };
    b.hover(p, &mut build2);
    b.frame(
        PointerInput {
            pos: Some(p),
            down: Buttons {
                primary: true,
                ..Buttons::default()
            },
            pressed: Some(Button::Primary),
            released: None,
            mods: Mods {
                alt: true,
                ..Mods::default()
            },
        }
        .into(),
        &mut build2,
    );
    b.release(p, &mut build2);
    drop(build2);
    assert!((x.norm - 0.5).abs() < 1e-6, "alt-click x={}", x.norm);
    assert!((y.norm - 0.25).abs() < 1e-6, "alt-click y={}", y.norm);
    assert!(x.bracketed() && y.bracketed());
}

#[test]
fn xy_pad_escape_cancels_both_axes_and_unmount_closes_orphans() {
    let t = Tokens::studio();
    let mut x = Recorder::new("x", 0.3);
    let mut y = Recorder::new("y", 0.7);
    let mut mounted = true;
    let mut b = Bench::new((220.0, 220.0));

    let mut build = |ui: &mut morf::Ui| {
        if mounted {
            col([xy_pad("pad", &mut x, &mut y).size(160.0, 160.0).el(ui, &t)]).pad(12.0)
        } else {
            col([])
        }
    };
    b.frame(Input::default(), &mut build);
    let r = b.rect("pad");
    let c = centre(r);

    // Drag away, then press Escape mid-drag: both axes restore exact pre-drag values.
    b.hover(c, &mut build);
    b.press(c, &mut build);
    b.move_held(Vec2::new(c.x + 50.0, c.y + 40.0), false, &mut build);
    b.key(Key::Escape, &mut build);
    b.release(Vec2::new(c.x + 50.0, c.y + 40.0), &mut build);
    drop(build);
    assert!((x.norm - 0.3).abs() < 1e-6, "restored x={}", x.norm);
    assert!((y.norm - 0.7).abs() < 1e-6, "restored y={}", y.norm);
    assert!(x.bracketed() && y.bracketed());

    // Begin a second drag and unmount mid-drag: orphan closer must close both axes.
    let mut build_open = |ui: &mut morf::Ui| {
        col([xy_pad("pad", &mut x, &mut y).size(160.0, 160.0).el(ui, &t)]).pad(12.0)
    };
    b.hover(c, &mut build_open);
    b.press(c, &mut build_open);
    drop(build_open);
    mounted = false;
    let mut build_gone = |_: &mut morf::Ui| {
        let _ = mounted;
        col([])
    };
    b.frame(Input::default(), &mut build_gone);
    assert!(
        x.bracketed() && y.bracketed(),
        "unmount must close orphaned gestures: x={:?}, y={:?}",
        x.all_calls(),
        y.all_calls()
    );
}

#[test]
fn xy_pad_keyboard_nudges_move_single_axis_and_support_shift_fine() {
    let t = Tokens::studio();
    let mut x = Recorder::new("x", 0.5);
    let mut y = Recorder::new("y", 0.5);
    let mut b = Bench::new((220.0, 220.0));
    let mut build = |ui: &mut morf::Ui| {
        col([xy_pad("pad", &mut x, &mut y)
            .relative()
            .size(160.0, 160.0)
            .el(ui, &t)])
        .pad(12.0)
    };
    b.frame(Input::default(), &mut build);
    let p = centre(b.rect("pad"));
    // Click to focus in relative mode (no value change).
    b.click(p, &mut build);
    drop(build);
    x.calls.clear();
    y.calls.clear();

    let send_key = |b: &mut Bench, key: Key, shift: bool, x: &mut Recorder, y: &mut Recorder| {
        let mut build = |ui: &mut morf::Ui| {
            col([xy_pad("pad", x, y).relative().size(160.0, 160.0).el(ui, &t)]).pad(12.0)
        };
        b.frame(
            Input {
                keys: vec![KeyPress {
                    key,
                    mods: Mods {
                        shift,
                        ..Mods::default()
                    },
                }],
                ..Input::default()
            },
            &mut build,
        );
    };

    // Right nudges only X by +0.05.
    send_key(&mut b, Key::Right, false, &mut x, &mut y);
    assert!((x.norm - 0.55).abs() < 1e-6);
    assert!((y.norm - 0.50).abs() < 1e-6);
    assert!(
        y.calls.is_empty(),
        "Key::Right must not touch Y: {:?}",
        y.calls
    );

    // Up nudges only Y by +0.05.
    let x_calls_before = x.calls.len();
    send_key(&mut b, Key::Up, false, &mut x, &mut y);
    assert!((y.norm - 0.55).abs() < 1e-6);
    assert_eq!(x.calls.len(), x_calls_before, "Key::Up must not touch X");

    // Shift + Left nudges X by -0.005; Shift + Down nudges Y by -0.005.
    send_key(&mut b, Key::Left, true, &mut x, &mut y);
    send_key(&mut b, Key::Down, true, &mut x, &mut y);
    assert!((x.norm - 0.545).abs() < 1e-6, "fine x={}", x.norm);
    assert!((y.norm - 0.545).abs() < 1e-6, "fine y={}", y.norm);
    assert!(x.bracketed() && y.bracketed());
}

#[test]
fn xy_pad_disabled_and_degenerate_bounds_are_safe() {
    let t = Tokens::studio();
    let mut x = Recorder::new("x", 0.4);
    let mut y = Recorder::new("y", 0.6);
    let mut b = Bench::new((200.0, 200.0));
    let mut build = |ui: &mut morf::Ui| {
        col([xy_pad("pad", &mut x, &mut y)
            .disabled()
            .size(140.0, 140.0)
            .el(ui, &t)])
        .pad(8.0)
    };
    b.frame(Input::default(), &mut build);
    let c = centre(b.rect("pad"));
    b.press(c, &mut build);
    b.move_held(Vec2::new(c.x + 40.0, c.y - 40.0), false, &mut build);
    b.release(Vec2::new(c.x + 40.0, c.y - 40.0), &mut build);
    b.key(Key::Right, &mut build);
    drop(build);
    assert_eq!((x.norm, y.norm), (0.4, 0.6));
    assert!(x.calls.is_empty() && y.calls.is_empty());

    // Degenerate zero and NaN sizes render without panicking.
    for (w, h) in [(0.0, 0.0), (0.0, 50.0), (f32::NAN, -10.0)] {
        let mut bd = Bench::new((100.0, 100.0));
        let mut build_d =
            |ui: &mut morf::Ui| col([xy_pad("deg", &mut x, &mut y).size(w, h).el(ui, &t)]);
        bd.frame(Input::default(), &mut build_d);
        let _ = bd.render(1.0);
    }
}

#[test]
fn xy_pad_headless_render_moves_puck_across_themes_and_draws_focus_ring() {
    for (name, mut t, crosshair) in [
        ("studio", Tokens::studio(), CrosshairStyle::Solid),
        ("graphite", Tokens::graphite(), CrosshairStyle::Dashed),
        (
            "light",
            Tokens::from_look(Look::PaperLight),
            CrosshairStyle::Solid,
        ),
    ] {
        t.chrome.focus_ring = Tone::Danger;
        let puck_r = t.space.s.clamp(4.5, 7.0);
        let well = t.tone(Tone::Well).to_srgb_rgba8();
        let accent = t.tone(Tone::Accent).to_srgb_rgba8();
        let ink = t.tone(Tone::Ink).to_srgb_rgba8();

        let mut x = Recorder::new("x", 0.2);
        let mut y = Recorder::new("y", 0.2);
        let mut b = Bench::new((200.0, 200.0));
        let mut build = |ui: &mut morf::Ui| {
            col([xy_pad("pad", &mut x, &mut y)
                .crosshair(crosshair)
                .size(160.0, 160.0)
                .el(ui, &t)])
            .pad(12.0)
        };
        b.frame(Input::default(), &mut build);
        let r = b.rect("pad");
        let m = XyPadMetrics::from_rect(r, puck_r).expect("valid");

        for scale in [1.0, 2.0] {
            let px = b.render(scale);
            let puck_pt = m.norm_to_px(0.2, 0.2);
            let center_px = pixel(&px, puck_pt.x * scale, puck_pt.y * scale);
            let ring_px = pixel(&px, (puck_pt.x + puck_r) * scale, puck_pt.y * scale);
            assert!(
                near(center_px, ink, 36),
                "{name} {scale}x puck core {center_px:?} vs ink {ink:?}"
            );
            assert!(
                !near(ring_px, well, 20),
                "{name} {scale}x puck ring should contrast with well: {ring_px:?} vs {well:?}, accent {accent:?}"
            );
        }

        // Keyboard focus draws focus ring on perimeter.
        b.key(Key::Tab, &mut build);
        let px_focus = b.render(2.0);
        let border_px = pixel(&px_focus, (r.x + r.w * 0.5) * 2.0, (r.y + 0.75) * 2.0);
        let focus_c = t.tone(Tone::Danger).to_srgb_rgba8();
        assert!(
            near(border_px, focus_c, 36),
            "{name}: focus ring must render on border: got {border_px:?}, want {focus_c:?}"
        );
    }
}

#[test]
fn xy_pad_simultaneous_moose_param_bindings() {
    use moose::prelude::*;
    use moose_core::local_params::LocalParams;
    use moose_morf::Params as BoundParams;
    use morf_kit::Bind;

    #[derive(Params)]
    struct PadParams {
        #[param(name = "Cutoff", range = "linear(0, 1)", default = 0.5)]
        cutoff: FloatParam,
        #[param(name = "Resonance", range = "linear(0, 1)", default = 0.5)]
        resonance: FloatParam,
    }

    type P = PadParamsParamId;

    let local = LocalParams::new(PadParams::new_arc());
    let params = BoundParams::<P>::local(&local, || {});
    let t = Tokens::studio();
    let mut b = Bench::new((200.0, 200.0));
    let mut build = |ui: &mut morf::Ui| {
        col([xy_pad(
            "filter_xy",
            &mut params.bind(P::Cutoff),
            &mut params.bind(P::Resonance),
        )
        .size(160.0, 160.0)
        .el(ui, &t)])
        .pad(12.0)
    };
    b.frame(Input::default(), &mut build);
    let r = b.rect("filter_xy");
    let puck_r = t.space.s.clamp(4.5, 7.0);
    let m = XyPadMetrics::from_rect(r, puck_r).expect("valid");
    let target = m.norm_to_px(0.75, 0.25);
    let pos = Vec2::new(target.x, target.y);

    b.hover(pos, &mut build);
    b.press(pos, &mut build);
    assert!(
        params.has_active_edits(),
        "press must open host edit gestures on both bound parameters"
    );
    b.release(pos, &mut build);
    assert!(
        !params.has_active_edits(),
        "release must close host edit gestures on both bound parameters"
    );

    assert!(
        (params.norm(P::Cutoff) - 0.75).abs() < 1e-3,
        "cutoff={}",
        params.norm(P::Cutoff)
    );
    assert!(
        (params.norm(P::Resonance) - 0.25).abs() < 1e-3,
        "resonance={}",
        params.norm(P::Resonance)
    );
}

#[test]
fn xy_pad_drag_back_to_stale_host_value_still_emits_set() {
    struct LaggedValue {
        id: &'static str,
        host_norm: f64,
        sent: Vec<f64>,
    }

    impl Value for LaggedValue {
        fn id(&self) -> String {
            self.id.to_owned()
        }
        fn name(&self) -> String {
            self.id.to_owned()
        }
        fn text(&self) -> String {
            format!("{:.2}", self.host_norm)
        }
        fn norm(&self) -> f64 {
            self.host_norm
        }
        fn begin(&mut self) {}
        fn set(&mut self, norm: f64) {
            self.sent.push(norm);
        }
        fn end(&mut self) {}
    }

    let t = Tokens::studio();
    let mut x = LaggedValue {
        id: "lag_x",
        host_norm: 0.5,
        sent: Vec::new(),
    };
    let mut y = LaggedValue {
        id: "lag_y",
        host_norm: 0.5,
        sent: Vec::new(),
    };
    let mut b = Bench::new((200.0, 200.0));
    let mut build = |ui: &mut morf::Ui| {
        col([xy_pad("lag_pad", &mut x, &mut y)
            .relative()
            .size(160.0, 160.0)
            .el(ui, &t)])
        .pad(12.0)
    };
    b.frame(Input::default(), &mut build);
    let c = centre(b.rect("lag_pad"));

    b.hover(c, &mut build);
    b.press(c, &mut build);
    b.move_held(Vec2::new(c.x + 40.0, c.y - 40.0), false, &mut build);
    // Return to exact starting coordinates before the host echoes back: both axes must still send 0.5.
    b.move_held(c, false, &mut build);
    b.release(c, &mut build);
    drop(build);

    assert!(x.sent.len() >= 2 && y.sent.len() >= 2);
    assert!(
        (*x.sent.last().expect("x sent") - 0.5).abs() < 1e-6,
        "x sent={:?}",
        x.sent
    );
    assert!(
        (*y.sent.last().expect("y sent") - 0.5).abs() < 1e-6,
        "y sent={:?}",
        y.sent
    );
}
