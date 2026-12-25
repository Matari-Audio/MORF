//! Tests for `info_strip`: zero-alloc / zero-closure-call fast path when unhovered, live updates
//! on hover and drag, active-drag pinning over siblings, `hover_tip_line`, and idle fallback.

use std::cell::{Cell, RefCell};
use std::fmt::Write as _;

use morf::prelude::{El, ElKind, Ui, Vec2, block, col, row};
use morf_kit::Tokens;
use morf_kit::testing::Host;
use morf_kit_controls::{ParamHintFlags, ParamMeta, hover_tip_line, info_strip, report_hover};

fn collect_texts(el: &El, out: &mut Vec<String>) {
    if let ElKind::Text(ref s) = el.kind {
        out.push(s.to_string());
    }
    for c in &el.children {
        collect_texts(c, out);
    }
}

const CUTOFF_META: ParamMeta = ParamMeta::new(
    "Cutoff",
    "Low-pass filter corner frequency",
    ParamHintFlags::STANDARD,
);

const RES_META: ParamMeta = ParamMeta::new(
    "Resonance",
    "Peak feedback near cutoff",
    ParamHintFlags::FINE.union(ParamHintFlags::RESET),
);

#[test]
fn unhovered_controls_invoke_zero_closures_and_info_strip_shows_idle_text() {
    let t = Tokens::studio();
    let calls = Cell::new(0usize);
    let tip_calls = Cell::new(0usize);
    let mut strip_texts = Vec::new();
    let mut tip_out: Option<String> = None;

    let mut build = |ui: &mut Ui| {
        report_hover(
            ui,
            "cutoff",
            CUTOFF_META,
            |buf| {
                calls.set(calls.get() + 1);
                let _ = write!(buf, "1200 Hz");
            },
            None,
        );
        tip_out = hover_tip_line(
            ui,
            "cutoff",
            "Cutoff",
            |buf| {
                tip_calls.set(tip_calls.get() + 1);
                buf.push_str("1200 Hz");
            },
            ParamHintFlags::FINE,
        );
        let strip = info_strip(ui, &t, "Ready — hover any control for details");
        strip_texts.clear();
        collect_texts(&strip, &mut strip_texts);
        col([block(100.0, 24.0).id("cutoff"), strip])
            .w(480.0)
            .h(120.0)
    };

    let mut h = Host::new(&mut build);
    // Several idle frames away from the control.
    for _ in 0..5 {
        h.go(Vec2::new(400.0, 100.0), &mut build);
    }
    drop(build);

    assert_eq!(
        calls.get(),
        0,
        "unhovered report_hover must never call write_value"
    );
    assert_eq!(
        tip_calls.get(),
        0,
        "unhovered hover_tip_line must never call write_value"
    );
    assert_eq!(tip_out, None);
    assert_eq!(
        strip_texts,
        vec!["Ready — hover any control for details".to_owned()]
    );
}

#[test]
fn hovered_and_active_controls_populate_info_strip_and_revert_when_leaving() {
    let t = Tokens::studio();
    let mut hz = 440.0_f32;
    let mut strip_texts = Vec::new();
    let mut tip_out: Option<String> = None;

    let mut build = |ui: &mut Ui| {
        report_hover(
            ui,
            "cutoff",
            CUTOFF_META,
            |buf| {
                let _ = write!(buf, "{hz:.0} Hz");
            },
            Some("880 Hz"),
        );
        report_hover(
            ui,
            "res",
            RES_META,
            |buf| {
                buf.push_str("42%");
            },
            None,
        );
        tip_out = hover_tip_line(
            ui,
            "cutoff",
            "Cutoff",
            |buf| {
                let _ = write!(buf, "{hz:.0} Hz");
            },
            ParamHintFlags::FINE | ParamHintFlags::RESET,
        );
        let strip = info_strip(ui, &t, "Idle");
        strip_texts.clear();
        collect_texts(&strip, &mut strip_texts);
        col([
            row([
                block(100.0, 24.0).id("cutoff"),
                block(100.0, 24.0).id("res"),
            ])
            .gap(12.0),
            strip,
        ])
        .pad(8.0)
        .w(520.0)
        .h(120.0)
    };

    let mut h = Host::new(&mut build);
    let p_cut = h.centre("cutoff");
    let p_res = h.centre("res");

    // 1. Hover cutoff: name, value, mod arrow, description, hints all appear.
    h.go(p_cut, &mut build);
    {
        drop(build);
        assert!(strip_texts.iter().any(|s| s == "Cutoff"), "{strip_texts:?}");
        assert!(strip_texts.iter().any(|s| s == "440 Hz"), "{strip_texts:?}");
        assert!(
            strip_texts.iter().any(|s| s == "→ 880 Hz"),
            "{strip_texts:?}"
        );
        assert!(
            strip_texts
                .iter()
                .any(|s| s == "Low-pass filter corner frequency"),
            "{strip_texts:?}"
        );
        assert!(
            strip_texts
                .iter()
                .any(|s| s == "Shift Fine · Ctrl Snap · Dbl Reset · R-Click Menu"),
            "{strip_texts:?}"
        );
        assert_eq!(
            tip_out.as_deref(),
            Some("Cutoff: 440 Hz  ·  Shift Fine · Dbl Reset")
        );
    }

    // 2. While dragging cutoff over sibling res, cutoff stays pinned and updates live.
    hz = 1250.0;
    let strip_texts2: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let mut build2 = |ui: &mut Ui| {
        report_hover(
            ui,
            "cutoff",
            CUTOFF_META,
            |buf| {
                let _ = write!(buf, "{hz:.0} Hz");
            },
            None,
        );
        report_hover(
            ui,
            "res",
            RES_META,
            |buf| {
                buf.push_str("42%");
            },
            None,
        );
        let strip = info_strip(ui, &t, "Idle");
        let mut texts = Vec::new();
        collect_texts(&strip, &mut texts);
        *strip_texts2.borrow_mut() = texts;
        col([
            row([
                block(100.0, 24.0).id("cutoff"),
                block(100.0, 24.0).id("res"),
            ])
            .gap(12.0),
            strip,
        ])
        .pad(8.0)
        .w(520.0)
        .h(120.0)
    };
    h.press(p_cut, &mut build2);
    h.go(p_res, &mut build2);
    {
        let texts = strip_texts2.borrow();
        assert!(
            texts.iter().any(|s| s == "Cutoff") && texts.iter().any(|s| s == "1250 Hz"),
            "active drag must stay pinned in info_strip: {texts:?}"
        );
    }
    h.release(p_res, &mut build2);

    // 3. Move pointer away from all controls -> reverts to idle text immediately.
    h.go(Vec2::new(480.0, 100.0), &mut build2);
    assert_eq!(*strip_texts2.borrow(), vec!["Idle".to_owned()]);
}

#[test]
fn hint_flags_bitwise_ops_and_formatting() {
    let flags = ParamHintFlags::FINE
        | ParamHintFlags::FREE
        | ParamHintFlags::MOD_DROP
        | ParamHintFlags::WHEEL;
    assert!(flags.contains(ParamHintFlags::FINE));
    assert!(flags.contains(ParamHintFlags::FREE));
    assert!(flags.contains(ParamHintFlags::MOD_DROP));
    assert!(flags.contains(ParamHintFlags::WHEEL));
    assert!(!flags.contains(ParamHintFlags::SNAP));
    assert_eq!(ParamHintFlags::from_bits(flags.bits()), flags);

    let mut out = String::new();
    flags.write_into(&mut out);
    assert_eq!(out, "Shift Fine · Alt Free · Drop Mod · Scroll Step");
}

#[test]
fn top_bar_order_requests_frame_on_change_and_stays_idle_when_steady() {
    let t = Tokens::studio();
    let hz = Cell::new(440.0_f32);
    let strip_texts: RefCell<Vec<String>> = RefCell::new(Vec::new());

    // Top-bar order: `info_strip` renders BEFORE controls call `report_hover`.
    let mut build = |ui: &mut Ui| {
        let strip = info_strip(ui, &t, "Idle");
        let mut texts = Vec::new();
        collect_texts(&strip, &mut texts);
        *strip_texts.borrow_mut() = texts;

        report_hover(
            ui,
            "cutoff",
            CUTOFF_META,
            |buf| {
                let _ = write!(buf, "{:.0} Hz", hz.get());
            },
            None,
        );
        col([strip, block(100.0, 24.0).id("cutoff")])
            .pad(8.0)
            .w(520.0)
            .h(120.0)
    };

    let mut h = Host::new(&mut build);
    let p_cut = h.centre("cutoff");

    // 1. Entering hover on cutoff after top info_strip already rendered must request a wakeup
    //    frame so 0-Hz hosts never stall showing "Idle".
    h.go(p_cut, &mut build);
    assert!(
        h.bench.ui.is_animating(),
        "top-bar order must call ui.request_frame() when hover changes after info_strip rendered"
    );

    // 2. The woken frame renders the live hover info and settles to 0-Hz idle (no extra frame).
    h.go(p_cut, &mut build);
    assert!(
        strip_texts.borrow().iter().any(|s| s == "440 Hz"),
        "woken top-bar frame must show live hover value: {:?}",
        strip_texts.borrow()
    );
    assert!(
        !h.bench.ui.is_animating(),
        "steady hover with unchanged value must not request extra frames"
    );

    // 3. When the formatted value changes while hovered, top-bar order requests another wakeup.
    hz.set(880.0);
    h.go(p_cut, &mut build);
    assert!(
        h.bench.ui.is_animating(),
        "value change after top info_strip rendered must call ui.request_frame()"
    );
    h.go(p_cut, &mut build);
    assert!(
        strip_texts.borrow().iter().any(|s| s == "880 Hz"),
        "woken top-bar frame must display updated value: {:?}",
        strip_texts.borrow()
    );
    assert!(!h.bench.ui.is_animating());
}
