//! The unified control, choices and batches, driven through a real `Ui`.

use morf::prelude::{El, Key, Ui, Vec2, col};
use morf_kit::testing::{Call, Host, Recorder};
use morf_kit::{ModReach, ModSpan, Ranged, Tokens, Tone};
use morf_kit_controls::{
    ControlFace, ControlSize, bar_slider, cell, choice, choice_value, control_grid, knob_row,
    option, param_strip, segmented, stepper, value, vbar_slider,
};

const FACES: [ControlFace; 6] = [
    ControlFace::Knob,
    ControlFace::Slider,
    ControlFace::Fader,
    ControlFace::Pill,
    ControlFace::Bar,
    ControlFace::Stepper,
];

fn page(el: El) -> El {
    col([el]).pad(20.0).w(300.0).h(260.0)
}

fn percent(s: &str) -> Option<f64> {
    s.trim_end_matches('%')
        .trim()
        .parse::<f64>()
        .ok()
        .map(|n| n / 100.0)
}

#[test]
fn every_face_drags_steps_and_resets_in_whole_gestures() {
    let t = Tokens::studio();
    for face in FACES {
        let mut v = Recorder::new("v", 0.3);
        let mut reports = 0;
        let mut build = |ui: &mut Ui| {
            let r = value(&mut v).face(face).accent(Tone::Warning).show(ui, &t);
            reports += usize::from(r.changed);
            page(r.el)
        };
        let mut h = Host::new(&mut build);
        let p = h.centre("v");
        // Every face rises up and to the right.
        h.press(p, &mut build);
        h.go(Vec2::new(p.x + 12.0, p.y - 12.0), &mut build);
        h.release(Vec2::new(p.x + 12.0, p.y - 12.0), &mut build);
        h.go(p, &mut build);
        h.key(Key::Home, "", &mut build);
        h.key(Key::Up, "", &mut build);
        h.wait(1.0, &mut build);
        h.double_click("v", &mut build);
        drop(build);
        assert!(v.bracketed(), "{face:?} {:?}", v.calls);
        assert_eq!(v.norm, v.default, "{face:?} resets");
        let sets: Vec<f64> = v
            .calls
            .iter()
            .filter_map(|c| match c {
                Call::Set(n) => Some(*n),
                _ => None,
            })
            .collect();
        let home = sets.iter().position(|n| *n == 0.0).expect("Home reaches 0");
        assert!(sets[home - 1] > 0.3, "{face:?} rose: {sets:?}");
        assert!(sets[home + 1] > 0.0, "{face:?} stepped");
        assert!(reports > 0);
    }
}

#[test]
fn sizes_grow_every_face() {
    let t = Tokens::studio();
    for face in FACES {
        let mut heights = Vec::new();
        for size in [
            ControlSize::Compact,
            ControlSize::Regular,
            ControlSize::Hero,
        ] {
            let mut v = Recorder::new("v", 0.3);
            let mut build = |ui: &mut Ui| {
                col([value(&mut v).face(face).size(size).el(ui, &t).id("all")])
                    .pad(20.0)
                    .align(morf::prelude::Align::Start)
            };
            // A fader takes the height it is given, so its width tells its size.
            let r = Host::new(&mut build).bench.rect("all");
            heights.push(if face == ControlFace::Fader { r.w } else { r.h });
        }
        assert!(heights.is_sorted(), "{face:?} {heights:?}");
        assert!(heights[0] < heights[2], "{face:?} {heights:?}");
    }
}

#[test]
fn an_exact_value_is_typed_from_any_face() {
    let t = Tokens::studio();
    for face in FACES {
        let mut v = Recorder::new("v", 0.3);
        let mut taken = 0;
        let mut build = |ui: &mut Ui| {
            let r = value(&mut v).face(face).parse_with(percent).show(ui, &t);
            taken += usize::from(r.submitted);
            page(r.el)
        };
        let mut h = Host::new(&mut build);
        h.double_click("v", &mut build);
        assert_eq!(h.bench.ui.focus_key(), Some("v::value"), "{face:?}");
        assert!(h.bench.ui.focus_is_text(), "{face:?} hears typed text");
        h.type_text("62", &mut build);
        h.key(Key::Enter, "", &mut build);
        assert_eq!(h.bench.ui.focus_key(), None, "{face:?} gives the keys back");
        // Escape and nonsense both leave it alone.
        for (typed, end) in [("7", Key::Escape), ("x", Key::Enter)] {
            h.wait(1.0, &mut build);
            h.double_click("v", &mut build);
            h.type_text(typed, &mut build);
            h.key(end, "", &mut build);
        }
        drop(build);
        assert!(v.bracketed(), "{face:?} {:?}", v.calls);
        assert_eq!(taken, 1, "{face:?}");
        // A slider's first press jumps to the pointer, which is what a slider is for.
        if !matches!(face, ControlFace::Slider | ControlFace::Bar) {
            assert_eq!(v.norm, 0.62, "{face:?}");
        }
        assert_eq!(v.count(|c| *c == Call::Set(0.62)), 1, "{face:?}");
        assert!(!v.calls.contains(&Call::Set(0.07)), "{face:?}");
    }
}

#[test]
fn a_click_on_the_readout_or_enter_opens_it_and_leaving_commits() {
    let t = Tokens::studio();
    for by_key in [false, true] {
        let mut gain = 0.0_f32;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("gain", &mut gain, -24.0..=24.0).unit(" dB");
            page(value(&mut v).inline_edit().el(ui, &t))
        };
        let mut h = Host::new(&mut build);
        if by_key {
            h.key(Key::Tab, "", &mut build);
            assert_eq!(h.bench.ui.focus_key(), Some("gain"));
            h.key(Key::Enter, "", &mut build);
        } else {
            let p = h.centre("gain::value");
            h.click(p, &mut build);
        }
        h.type_text("-6.5", &mut build);
        h.click(Vec2::new(390.0, 290.0), &mut build);
        h.go(Vec2::new(390.0, 290.0), &mut build);
        drop(build);
        assert!((gain + 6.5).abs() < 1e-3, "by_key {by_key}: {gain}");
    }
}

#[test]
fn a_value_that_cannot_be_read_still_resets_on_a_double_click() {
    let t = Tokens::studio();
    let mut v = Recorder::new("v", 0.3);
    let mut build = |ui: &mut Ui| page(value(&mut v).inline_edit().el(ui, &t));
    let mut h = Host::new(&mut build);
    h.double_click("v", &mut build);
    assert_ne!(h.bench.ui.focus_key(), Some("v::value"));
    drop(build);
    assert_eq!(v.norm, v.default);
}

#[test]
fn modulation_and_accent_change_the_pixels_not_the_layout() {
    let t = Tokens::studio();
    let shot = |dress: u8, face| {
        let mut v = Recorder::new("v", 0.4);
        let mut build = |ui: &mut Ui| {
            let c = value(&mut v).face(face);
            let c = match dress {
                0 => c,
                1 => c.modulated(ModSpan::new(0.3)),
                2 => c.modulated(ModReach::new(0.1, 0.9)),
                _ => c.accent(Tone::Danger),
            };
            page(c.el(ui, &t))
        };
        let mut h = Host::new(&mut build);
        let px = h.bench.render(1.0);
        (h.bench.rect("v"), px.data().to_vec())
    };
    for face in [ControlFace::Knob, ControlFace::Slider] {
        let plain = shot(0, face);
        for dress in 1..=3 {
            let dressed = shot(dress, face);
            assert_eq!(plain.0, dressed.0);
            assert!(plain.1 != dressed.1, "{face:?} {dress}");
        }
    }
}

#[test]
fn a_stepper_steps_once_per_press_and_stops_or_wraps_at_the_ends() {
    let t = Tokens::studio();
    let names = ["Off", "Low", "High"];
    for wrap in [false, true] {
        let mut v = Recorder::new("v", 0.0);
        v.steps = names.len() - 1;
        let mut build = |ui: &mut Ui| {
            let s = stepper(&mut v).choices(&names);
            page(if wrap { s.wrap() } else { s }.el(ui, &t))
        };
        let mut h = Host::new(&mut build);
        let (dec, mid, inc) = (
            h.bench.rect("v::dec"),
            h.bench.rect("v"),
            h.bench.rect("v::inc"),
        );
        assert!(dec.x + dec.w <= mid.x && mid.x + mid.w <= inc.x);
        let p = h.centre("v::inc");
        for _ in names {
            h.click(p, &mut build);
            assert_eq!(h.bench.rect("v"), mid, "a longer name moves nothing");
        }
        drop(build);
        assert!(v.bracketed());
        assert_eq!(v.norm, if wrap { 0.0 } else { 1.0 });
        let moves = if wrap { names.len() } else { names.len() - 1 };
        assert_eq!(v.count(|c| *c == Call::Begin), moves);
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Page {
    Osc,
    Filter,
    Fx,
}

#[test]
fn a_choice_writes_the_models_own_type_once_per_pick() {
    let t = Tokens::studio();
    let mut now = Page::Osc;
    let mut picks = Vec::new();
    let mut build = |ui: &mut Ui| {
        let el = choice("page", &mut now)
            .each(
                [
                    (Page::Osc, "Osc"),
                    (Page::Filter, "Filter"),
                    (Page::Fx, "FX"),
                ],
                |page, name| option(name).marked(*page == Page::Fx),
            )
            .on_commit(|p| picks.push(*p))
            .el(ui, &t);
        page(el)
    };
    let mut h = Host::new(&mut build);
    let marked = h.bench.rect("page:2");
    let p = h.centre("page:2");
    h.click(p, &mut build);
    h.click(p, &mut build);
    h.key(Key::Left, "", &mut build);
    drop(build);
    assert_eq!((now, picks), (Page::Filter, vec![Page::Fx, Page::Filter]));

    let mut other = Page::Osc;
    let plain = Host::new(&mut |ui: &mut Ui| {
        page(
            choice("page", &mut other)
                .options([
                    (Page::Osc, "Osc"),
                    (Page::Filter, "Filter"),
                    (Page::Fx, "FX"),
                ])
                .el(ui, &t),
        )
    });
    assert!(marked.w > plain.bench.rect("page:2").w, "a mark takes room");
}

#[test]
fn a_choice_over_a_param_is_one_gesture_and_an_odd_model_lights_nothing() {
    let t = Tokens::studio();
    let mut v = Recorder::new("mode", 0.0);
    v.steps = 2;
    let mut build = |ui: &mut Ui| {
        page(
            choice_value(&mut v)
                .labels(["A", "B", "C"])
                .tabs()
                .fill()
                .el(ui, &t),
        )
    };
    let mut h = Host::new(&mut build);
    let p = h.centre("mode:1");
    h.click(p, &mut build);
    drop(build);
    assert_eq!(v.calls, [Call::Begin, Call::Set(0.5), Call::End]);

    // Nothing matches 9, and the arrow keys on it still land on a real option.
    let mut odd = 9;
    let mut build = |ui: &mut Ui| {
        page(
            choice("odd", &mut odd)
                .options([(1, "1"), (2, "2")])
                .el(ui, &t),
        )
    };
    let mut h = Host::new(&mut build);
    h.key(Key::Tab, "", &mut build);
    h.key(Key::Left, "", &mut build);
    drop(build);
    assert_eq!(odd, 2);

    let mut none = 0;
    Host::new(&mut |ui: &mut Ui| page(segmented(ui, &t, "none", &mut none, &[]).el()));
}

#[test]
fn batches_lay_out_every_named_param() {
    let t = Tokens::studio();
    let ids = ["a", "b", "c", "d", "e", "f"];
    let mut bank = ids.map(|id| Recorder::new(id, 0.5));
    let items: Vec<(&str, usize)> = ids.into_iter().zip(0..).collect();

    let mut build = |ui: &mut Ui| page(control_grid(ui, &t, &mut bank, 3, items.clone()));
    let h = Host::new(&mut build);
    let at: Vec<_> = ids.iter().map(|id| h.bench.rect(id)).collect();
    assert!(at[..3].iter().all(|r| r.y == at[0].y) && at[3].y > at[0].y);
    assert!(at.iter().zip(&at[3..]).all(|(a, b)| a.x == b.x));
    assert!(at.iter().all(|r| (r.w - at[0].w).abs() < 0.51));

    let mut build = |ui: &mut Ui| page(param_strip(ui, &t, &mut bank, items.clone()));
    let h = Host::new(&mut build);
    let at: Vec<_> = ids.iter().map(|id| h.bench.rect(id)).collect();
    assert!(
        at.windows(2)
            .all(|w| w[0].x + w[0].w <= w[1].x && w[0].y == w[1].y)
    );
    assert!(at.iter().all(|r| (r.w - at[0].w).abs() < 0.51), "{at:?}");

    let mut build = |ui: &mut Ui| {
        let cells = [
            cell("Big", 0).size(ControlSize::Hero),
            cell("Line", 1)
                .face(ControlFace::Pill)
                .accent(Tone::Warning),
            cell("Mod", 2).modulated(ModSpan::new(0.2)),
        ];
        page(knob_row(ui, &t, &mut bank, cells))
    };
    let mut h = Host::new(&mut build);
    let (big, line, dial) = (h.bench.rect("a"), h.bench.rect("b"), h.bench.rect("c"));
    assert!(big.h > dial.h && dial.h > line.h);
    let p = h.centre("c");
    h.press(p, &mut build);
    h.go(Vec2::new(p.x, p.y - 10.0), &mut build);
    h.release(p, &mut build);
    drop(build);
    assert!(bank[2].bracketed() && !bank[2].calls.is_empty());
    assert!(bank[..2].iter().all(|v| v.calls.is_empty()));
}

#[test]
fn bipolar_override_changes_pixels_and_beats_value_default() {
    let t = Tokens::studio();
    let shot = |face: ControlFace, override_bipolar: Option<bool>, value_bipolar: bool| {
        let mut raw = 0.2_f32;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("pan", &mut raw, 0.0..=1.0).bipolar(value_bipolar);
            let mut c = value(&mut v).face(face);
            if let Some(on) = override_bipolar {
                c = c.bipolar(on);
            }
            page(c.el(ui, &t))
        };
        let mut h = Host::new(&mut build);
        h.bench.render(1.0).data().to_vec()
    };

    for face in [
        ControlFace::Knob,
        ControlFace::Slider,
        ControlFace::Pill,
        ControlFace::Bar,
    ] {
        let uni = shot(face, None, false);
        let bi_override = shot(face, Some(true), false);
        let bi_value = shot(face, None, true);
        let uni_override = shot(face, Some(false), true);
        assert!(
            uni != bi_override,
            "{face:?}: .bipolar(true) must change pixels"
        );
        assert_eq!(
            bi_override, bi_value,
            "{face:?}: .bipolar(true) matches Value::bipolar()"
        );
        assert_eq!(
            uni_override, uni,
            "{face:?}: .bipolar(false) overrides bipolar Value"
        );
    }
}

fn collect_texts(el: &El, out: &mut Vec<String>) {
    if let morf::prelude::ElKind::Text(ref s) = el.kind {
        out.push(s.to_string());
    }
    for c in &el.children {
        collect_texts(c, out);
    }
}

#[test]
fn bar_slider_heights_match_tokens() {
    let t = Tokens::studio();
    assert!(
        (t.size.control - 24.0).abs() < 1e-3,
        "studio control height snaps to 24px"
    );
    for (size, expected) in [
        (ControlSize::Compact, 20.0),
        (ControlSize::Regular, t.size.control),
        (ControlSize::Hero, 28.0),
    ] {
        let mut raw = 0.5_f32;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("gain", &mut raw, 0.0..=1.0);
            page(bar_slider(&mut v).label("Gain").size(size).el(ui, &t))
        };
        let h = Host::new(&mut build);
        let r = h.bench.rect("gain");
        assert!(
            (r.h - expected).abs() < 0.51,
            "{size:?}: expected height {expected}, got {}",
            r.h
        );
    }
}

#[test]
fn bar_slider_swaps_label_and_value_on_drag_and_falls_back_when_empty() {
    use std::cell::RefCell;

    let t = Tokens::studio();
    let mut raw = 0.25_f32;
    let last_texts: RefCell<Vec<String>> = RefCell::new(Vec::new());

    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("cutoff", &mut raw, 0.0..=100.0);
        let el = value(&mut v)
            .bar()
            .label("Cutoff")
            .modulated(ModSpan::new(0.2))
            .el(ui, &t);
        let mut texts = Vec::new();
        collect_texts(&el, &mut texts);
        *last_texts.borrow_mut() = texts;
        page(el)
    };
    let mut h = Host::new(&mut build);
    let p = h.centre("cutoff");
    h.go(Vec2::new(p.x, p.y), &mut build);
    assert_eq!(*last_texts.borrow(), vec!["Cutoff".to_owned()]);

    h.press(p, &mut build);
    h.go(Vec2::new(p.x + 24.0, p.y), &mut build);
    {
        let drag_texts = last_texts.borrow();
        assert!(
            !drag_texts.is_empty() && *drag_texts != vec!["Cutoff".to_owned()],
            "during drag bar_slider must show live value instead of label, got {drag_texts:?}"
        );
    }
    h.release(Vec2::new(p.x + 24.0, p.y), &mut build);

    // Empty label falls back to formatted value.
    let mut empty_raw = 0.5_f32;
    let mut seen_empty = Vec::new();
    let mut build_empty = |ui: &mut Ui| {
        let mut v = Ranged::new("bare", &mut empty_raw, 0.0..=1.0);
        let el = bar_slider(&mut v).label("").el(ui, &t);
        seen_empty.clear();
        collect_texts(&el, &mut seen_empty);
        page(el)
    };
    let _ = Host::new(&mut build_empty);
    assert!(
        !seen_empty.is_empty() && !seen_empty[0].is_empty(),
        "empty label must fall back to formatted value, got {seen_empty:?}"
    );
}

#[test]
fn bar_slider_bipolar_centers_at_half() {
    let t = Tokens::studio();
    let shot = |norm: f32, bipolar: bool| {
        let mut raw = norm;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("pan", &mut raw, 0.0..=1.0).bipolar(bipolar);
            page(bar_slider(&mut v).label("Pan").el(ui, &t))
        };
        let mut h = Host::new(&mut build);
        let r = h.bench.rect("pan");
        (h.bench.render(1.0), r)
    };
    let (bi_mid, r_mid) = shot(0.5, true);
    let (uni_mid, _) = shot(0.5, false);
    assert!(
        bi_mid.data() != uni_mid.data(),
        "bipolar bar at 0.5 must differ from unipolar half-filled bar"
    );
    // Right half pixel just past center vs left half pixel before center should match background
    // on bipolar at 0.5 (no accent wash on either side of center tick).
    let y = (r_mid.y + r_mid.h * 0.5) as u32;
    let left_x = (r_mid.x + r_mid.w * 0.25) as u32;
    let right_x = (r_mid.x + r_mid.w * 0.75) as u32;
    assert_eq!(
        bi_mid.pixel(left_x, y),
        bi_mid.pixel(right_x, y),
        "bipolar bar at 0.5 must be balanced left/right of center"
    );
}

#[test]
fn bar_slider_uses_vivid_opaque_flat_fill_and_crisp_corners() {
    use morf::Color;
    use morf::dsl::Radius;
    use morf::prelude::Fill;

    let mut t = Tokens::studio();
    let accent = Color::oklch(0.68, 0.17, 305.0);
    t.color.accent = accent;
    t.radius.control = 6.0;

    let mut raw = 0.6_f32;
    let mut captured: Option<El> = None;
    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("cutoff", &mut raw, 0.0..=1.0);
        let el = bar_slider(&mut v)
            .label("Cutoff")
            .modulated(ModSpan::new(0.2))
            .el(ui, &t);
        captured = Some(el.clone());
        page(el)
    };
    let _ = Host::new(&mut build);
    let root = captured.expect("bar_slider element captured");

    // Outer track radius stays crisp (<= 2px), never pill-rounded.
    match root.style.radius {
        Some(Radius::Px(r)) => assert!(
            r <= 2.01,
            "bar_slider outer radius must stay <= 2px, got {r}"
        ),
        other => panic!("expected crisp Radius::Px(<=2.0) on bar_slider, got {other:?}"),
    }

    // Inner fill blocks must be explicitly square (Radius::Px(0.0)) and full-chroma opaque.
    let fill_row = &root.children[0];
    let fill_block = &fill_row.children[0];
    assert_eq!(
        fill_block.style.radius,
        Some(Radius::Px(0.0)),
        "inner bar fill must have explicit square radius(0.0)"
    );
    match &fill_block.style.fill {
        Some(Fill::Color(c)) => {
            assert!(
                c.0.a >= 0.99,
                "bar fill must be opaque vivid color, not dim alpha wash (got alpha {})",
                c.0.a
            );
            assert!(
                (c.0.c - accent.0.c).abs() < 0.01,
                "bar fill must preserve full accent chroma (expected {}, got {})",
                accent.0.c,
                c.0.c
            );
        }
        other => panic!("expected solid Fill::Color on bar fill, got {other:?}"),
    }
}

#[test]
fn vbar_slider_drags_vertically_fills_bottom_to_top_and_swaps_label_on_drag() {
    use std::cell::RefCell;

    use morf::Color;
    use morf::dsl::Radius;
    use morf::prelude::Fill;

    let mut t = Tokens::studio();
    let accent = Color::oklch(0.68, 0.17, 305.0);
    t.color.accent = accent;
    t.radius.control = 6.0;

    let mut raw = 25.0_f32;
    let last_raw = RefCell::new(raw);
    let last_texts: RefCell<Vec<String>> = RefCell::new(Vec::new());
    let captured: RefCell<Option<El>> = RefCell::new(None);

    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("mix", &mut raw, 0.0..=100.0);
        let el = vbar_slider(&mut v)
            .label("Mix")
            .modulated(ModSpan::new(0.2))
            .el(ui, &t)
            .h(120.0);
        drop(v);
        *last_raw.borrow_mut() = raw;
        let mut texts = Vec::new();
        collect_texts(&el, &mut texts);
        *last_texts.borrow_mut() = texts;
        *captured.borrow_mut() = Some(el.clone());
        page(el)
    };
    let mut h = Host::new(&mut build);
    let root = captured.borrow().clone().expect("vbar_slider element");
    let rect = h.bench.rect("mix");
    assert!(
        (rect.h - 120.0).abs() < 0.51,
        "vbar_slider must honor caller height, got {}",
        rect.h
    );

    // Outer track radius stays crisp (<= 2px), never pill-rounded.
    match root.style.radius {
        Some(Radius::Px(r)) => assert!(
            r <= 2.01,
            "vbar_slider outer radius must stay <= 2px, got {r}"
        ),
        other => panic!("expected crisp Radius::Px(<=2.0) on vbar_slider, got {other:?}"),
    }

    // Bottom-to-top fill: child 0 is empty top share, child 1 is vivid full-chroma opaque fill.
    let fill_col = &root.children[0];
    assert_eq!(fill_col.children.len(), 2);
    let top_empty = &fill_col.children[0];
    let bottom_fill = &fill_col.children[1];
    assert_eq!(top_empty.style.radius, Some(Radius::Px(0.0)));
    assert_eq!(bottom_fill.style.radius, Some(Radius::Px(0.0)));
    assert!(
        top_empty.style.fill.is_none(),
        "top share of unipolar vbar_slider must be empty well"
    );
    match &bottom_fill.style.fill {
        Some(Fill::Color(c)) => {
            assert!(
                c.0.a >= 0.99,
                "vbar fill must be opaque vivid color (got alpha {})",
                c.0.a
            );
            assert!(
                (c.0.c - accent.0.c).abs() < 0.01,
                "vbar fill must preserve full accent chroma (expected {}, got {})",
                accent.0.c,
                c.0.c
            );
        }
        other => panic!("expected solid Fill::Color on vbar fill, got {other:?}"),
    }

    // Modulation strip along the right edge must also have zero inner rounding.
    let mod_layer = &root.children[1];
    let mod_col = &mod_layer.children[1];
    for child in &mod_col.children {
        assert_eq!(
            child.style.radius,
            Some(Radius::Px(0.0)),
            "vbar modulation strip segments must have square radius(0.0)"
        );
    }

    // At rest, rendered bottom strip carries accent fill while top strip stays well color.
    let shot = h.bench.render(1.0);
    let x = (rect.x + rect.w * 0.25) as u32;
    let top_px = shot.pixel(x, (rect.y + 8.0) as u32);
    let bottom_px = shot.pixel(x, (rect.y + rect.h - 8.0) as u32);
    assert_ne!(
        top_px, bottom_px,
        "vbar_slider at 0.25 must fill bottom-to-top, leaving top empty"
    );

    // Idle text is the label.
    let p = h.centre("mix");
    h.go(p, &mut build);
    assert_eq!(*last_texts.borrow(), vec!["Mix".to_owned()]);

    // Drag up increases value and swaps label -> readout; drag down decreases value.
    h.press(p, &mut build);
    let at_press = *last_raw.borrow();
    let up = Vec2::new(p.x, p.y - 30.0);
    h.go(up, &mut build);
    let after_up = *last_raw.borrow();
    {
        let drag_texts = last_texts.borrow();
        assert!(
            !drag_texts.is_empty() && *drag_texts != vec!["Mix".to_owned()],
            "during drag vbar_slider must show live value instead of label, got {drag_texts:?}"
        );
    }
    let down = Vec2::new(p.x, p.y + 30.0);
    h.go(down, &mut build);
    let after_down = *last_raw.borrow();
    h.release(down, &mut build);

    assert!(
        after_up > at_press,
        "upward drag must increase vbar_slider ({at_press} -> {after_up})"
    );
    assert!(
        after_down < at_press,
        "downward drag must decrease vbar_slider ({at_press} -> {after_down})"
    );
}

#[test]
fn vbar_slider_bipolar_and_modulation_smoke_and_layout() {
    use morf::dsl::Radius;

    let t = Tokens::studio();
    let mut widths = Vec::new();
    for size in [
        ControlSize::Compact,
        ControlSize::Regular,
        ControlSize::Hero,
    ] {
        let mut raw = 0.5_f32;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("gain", &mut raw, 0.0..=1.0);
            page(vbar_slider(&mut v).label("Gain").size(size).el(ui, &t))
        };
        let r = Host::new(&mut build).bench.rect("gain");
        widths.push(r.w);
    }
    assert!(widths.is_sorted() && widths[0] < widths[2], "{widths:?}");

    let shot = |norm: f32, bipolar: bool, modulation: Option<ModReach>| {
        let mut raw = norm;
        let mut captured: Option<El> = None;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("pan", &mut raw, 0.0..=1.0).bipolar(bipolar);
            let mut c = vbar_slider(&mut v).label("Pan");
            if let Some(m) = modulation {
                c = c.modulated(m);
            }
            let el = c.el(ui, &t).h(120.0);
            captured = Some(el.clone());
            page(el)
        };
        let mut h = Host::new(&mut build);
        let r = h.bench.rect("pan");
        (h.bench.render(1.0), r, captured.expect("captured"))
    };

    // Bipolar at 0.5 is balanced top/bottom and differs from unipolar at 0.5.
    let (bi_mid, r_mid, el_mid) = shot(0.5, true, None);
    let (uni_mid, _, _) = shot(0.5, false, None);
    assert!(
        bi_mid.data() != uni_mid.data(),
        "bipolar vbar at 0.5 must differ from unipolar half-filled vbar"
    );
    let x = (r_mid.x + r_mid.w * 0.25) as u32;
    let upper = bi_mid.pixel(x, (r_mid.y + r_mid.h * 0.25) as u32);
    let lower = bi_mid.pixel(x, (r_mid.y + r_mid.h * 0.75) as u32);
    assert!(
        upper
            .iter()
            .zip(lower.iter())
            .all(|(a, b)| a.abs_diff(*b) <= 2),
        "bipolar vbar at 0.5 must be balanced (got upper {upper:?}, lower {lower:?})"
    );
    assert_eq!(el_mid.children[0].children.len(), 3);
    assert!(el_mid.children[0].children[0].style.fill.is_none());
    assert!(el_mid.children[0].children[2].style.fill.is_none());
    for child in &el_mid.children[0].children {
        assert_eq!(child.style.radius, Some(Radius::Px(0.0)));
    }

    // Bipolar above/below center fills upward and downward respectively.
    let (bi_hi, r_hi, el_hi) = shot(0.8, true, None);
    let (bi_lo, r_lo, el_lo) = shot(0.2, true, None);
    assert!(el_hi.children[0].children[1].style.fill.is_some());
    assert!(el_hi.children[0].children[3].style.fill.is_none());
    assert!(el_lo.children[0].children[0].style.fill.is_none());
    assert!(el_lo.children[0].children[2].style.fill.is_some());
    assert_ne!(
        bi_hi.pixel(x, (r_hi.y + r_hi.h * 0.35) as u32),
        bi_hi.pixel(x, (r_hi.y + r_hi.h * 0.65) as u32)
    );
    assert_ne!(
        bi_lo.pixel(x, (r_lo.y + r_lo.h * 0.35) as u32),
        bi_lo.pixel(x, (r_lo.y + r_lo.h * 0.65) as u32)
    );
    for child in el_hi.children[0]
        .children
        .iter()
        .chain(&el_lo.children[0].children)
    {
        assert_eq!(child.style.radius, Some(Radius::Px(0.0)));
    }

    // ModReach renders cleanly with distinct pixels and zero inner rounding.
    let (with_mod, _, el_mod) = shot(0.4, false, Some(ModReach::new(0.2, 0.85)));
    let (no_mod, _, _) = shot(0.4, false, None);
    assert!(
        with_mod.data() != no_mod.data(),
        "ModReach must change vbar_slider pixels"
    );
    for child in &el_mod.children[1].children[1].children {
        assert_eq!(child.style.radius, Some(Radius::Px(0.0)));
    }
}
