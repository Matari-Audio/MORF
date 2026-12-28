//! The unified control, choices and batches, driven through a real `Ui`.

use morf::prelude::{Button, El, Input, Key, Mods, PointerInput, Ui, Vec2, col, row};
use morf_kit::testing::{Bench, Call, Host, Recorder, centre};
use morf_kit::{ModReach, ModSpan, Ranged, Tokens, Tone, Value};
use morf_kit_controls::{
    ControlFace, ControlSize, EditTrigger, KnobStyle, ReadoutMode, bar_slider, cell, choice,
    choice_value, control_grid, knob_row, option, param_strip, segmented, stepper, value,
    vbar_slider,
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

fn scene_texts(ui: &Ui) -> Vec<String> {
    ui.scene()
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            morf::raw::PaintCmd::Text { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect()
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
    let t = Tokens::studio();
    let mut raw = 0.25_f32;

    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("cutoff", &mut raw, 0.0..=100.0);
        let el = value(&mut v)
            .bar()
            .label("Cutoff")
            .modulated(ModSpan::new(0.2))
            .el(ui, &t);
        page(el)
    };
    let mut h = Host::new(&mut build);
    let p = h.centre("cutoff");
    h.go(Vec2::new(p.x, p.y), &mut build);
    assert_eq!(scene_texts(&h.bench.ui), vec!["Cutoff".to_owned()]);

    h.press(p, &mut build);
    h.go(Vec2::new(p.x + 24.0, p.y), &mut build);
    {
        let drag_texts = scene_texts(&h.bench.ui);
        assert!(
            !drag_texts.is_empty() && drag_texts != vec!["Cutoff".to_owned()],
            "during drag bar_slider must show live value instead of label, got {drag_texts:?}"
        );
    }
    h.release(Vec2::new(p.x + 24.0, p.y), &mut build);

    // Empty label falls back to formatted value.
    let mut empty_raw = 0.5_f32;
    let mut build_empty = |ui: &mut Ui| {
        let mut v = Ranged::new("bare", &mut empty_raw, 0.0..=1.0);
        let el = bar_slider(&mut v).label("").el(ui, &t);
        page(el)
    };
    let h_empty = Host::new(&mut build_empty);
    let seen_empty = scene_texts(&h_empty.bench.ui);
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
    use morf::raw::{Draw, Paint, PaintCmd};

    let mut t = Tokens::studio();
    let accent = Color::oklch(0.68, 0.17, 305.0);
    t.color.accent = accent;
    t.radius.control = 6.0;

    let mut raw = 0.6_f32;
    let mut captured_kind = None;
    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("cutoff", &mut raw, 0.0..=1.0);
        let el = bar_slider(&mut v)
            .label("Cutoff")
            .modulated(ModSpan::new(0.2))
            .el(ui, &t);
        captured_kind = Some(matches!(el.kind, morf::dsl::ElKind::Memo(_, _)));
        page(el)
    };
    let h = Host::new(&mut build);
    assert_eq!(
        captured_kind,
        Some(true),
        "idle bar_slider must memoize via MemoToken"
    );

    // Outer track quad radius stays crisp (<= 2px), never pill-rounded.
    let bar_quad = h
        .bench
        .ui
        .scene()
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCmd::Quad { radius, .. } => Some(*radius),
            _ => None,
        })
        .expect("bar_slider outer quad emitted");
    assert!(
        bar_quad.iter().all(|&r| r <= 2.01),
        "bar_slider outer radius must stay <= 2px, got {bar_quad:?}"
    );

    // Fill + modulation are emitted inside ONE keyed canvas (`PaintCmd::Draws`), using solid
    // full-chroma opaque fill with zero inner corner rounding.
    let draws: Vec<&Draw> = h
        .bench
        .ui
        .scene()
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCmd::Draws { draws, .. } => Some(draws.iter()),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(
        draws.len() >= 2,
        "bar_slider single keyed canvas must emit fill + modulation draws, got {}",
        draws.len()
    );
    match &draws[0] {
        Draw::Fill {
            paint: Paint::Solid(rgba),
            ..
        } => {
            let c = Color::from_linear_rgba(morf::theme::LinearRgba {
                r: rgba[0],
                g: rgba[1],
                b: rgba[2],
                a: rgba[3],
            });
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
        other => panic!("expected solid Draw::Fill on bar canvas, got {other:?}"),
    }
}

#[test]
fn vbar_slider_drags_vertically_fills_bottom_to_top_and_swaps_label_on_drag() {
    use std::cell::RefCell;

    use morf::Color;
    use morf::raw::{Draw, Paint, PaintCmd};

    let mut t = Tokens::studio();
    let accent = Color::oklch(0.68, 0.17, 305.0);
    t.color.accent = accent;
    t.radius.control = 6.0;

    let mut raw = 25.0_f32;
    let last_raw = RefCell::new(raw);

    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("mix", &mut raw, 0.0..=100.0);
        let el = vbar_slider(&mut v)
            .label("Mix")
            .modulated(ModSpan::new(0.2))
            .el(ui, &t)
            .h(120.0);
        drop(v);
        *last_raw.borrow_mut() = raw;
        page(el)
    };
    let mut h = Host::new(&mut build);
    let rect = h.bench.rect("mix");
    assert!(
        (rect.h - 120.0).abs() < 0.51,
        "vbar_slider must honor caller height, got {}",
        rect.h
    );

    // Outer track quad radius stays crisp (<= 2px), never pill-rounded.
    let bar_quad = h
        .bench
        .ui
        .scene()
        .commands
        .iter()
        .find_map(|c| match c {
            PaintCmd::Quad { radius, .. } => Some(*radius),
            _ => None,
        })
        .expect("vbar_slider outer quad emitted");
    assert!(
        bar_quad.iter().all(|&r| r <= 2.01),
        "vbar_slider outer radius must stay <= 2px, got {bar_quad:?}"
    );

    // Single keyed canvas emits vivid full-chroma opaque bottom-to-top fill + modulation draw.
    let draws: Vec<&Draw> = h
        .bench
        .ui
        .scene()
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCmd::Draws { draws, .. } => Some(draws.iter()),
            _ => None,
        })
        .flatten()
        .collect();
    assert!(draws.len() >= 2);
    match &draws[0] {
        Draw::Fill {
            paint: Paint::Solid(rgba),
            ..
        } => {
            let c = Color::from_linear_rgba(morf::theme::LinearRgba {
                r: rgba[0],
                g: rgba[1],
                b: rgba[2],
                a: rgba[3],
            });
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
        other => panic!("expected solid Draw::Fill on vbar canvas, got {other:?}"),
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
    assert_eq!(scene_texts(&h.bench.ui), vec!["Mix".to_owned()]);

    // Default relative drag: pressing at centre does NOT jump value from 25 -> 50.
    h.press(p, &mut build);
    let at_press = *last_raw.borrow();
    assert!(
        (at_press - 25.0).abs() < 1e-3,
        "vbar_slider default relative drag must not jump on press (got {at_press})"
    );
    let up = Vec2::new(p.x, p.y - 30.0);
    h.go(up, &mut build);
    let after_up = *last_raw.borrow();
    {
        let drag_texts = scene_texts(&h.bench.ui);
        assert!(
            !drag_texts.is_empty() && drag_texts != vec!["Mix".to_owned()],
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
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("pan", &mut raw, 0.0..=1.0).bipolar(bipolar);
            let mut c = vbar_slider(&mut v).label("Pan");
            if let Some(m) = modulation {
                c = c.modulated(m);
            }
            let el = c.el(ui, &t).h(120.0);
            page(el)
        };
        let mut h = Host::new(&mut build);
        let r = h.bench.rect("pan");
        (h.bench.render(1.0), r)
    };

    // Bipolar at 0.5 is balanced top/bottom and differs from unipolar at 0.5.
    let (bi_mid, r_mid) = shot(0.5, true, None);
    let (uni_mid, _) = shot(0.5, false, None);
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

    // Bipolar above/below center fills upward and downward respectively.
    let (bi_hi, r_hi) = shot(0.8, true, None);
    let (bi_lo, r_lo) = shot(0.2, true, None);
    assert_ne!(
        bi_hi.pixel(x, (r_hi.y + r_hi.h * 0.35) as u32),
        bi_hi.pixel(x, (r_hi.y + r_hi.h * 0.65) as u32)
    );
    assert_ne!(
        bi_lo.pixel(x, (r_lo.y + r_lo.h * 0.35) as u32),
        bi_lo.pixel(x, (r_lo.y + r_lo.h * 0.65) as u32)
    );

    // ModReach renders cleanly with distinct pixels.
    let (with_mod, _) = shot(0.4, false, Some(ModReach::new(0.2, 0.85)));
    let (no_mod, _) = shot(0.4, false, None);
    assert!(
        with_mod.data() != no_mod.data(),
        "ModReach must change vbar_slider pixels"
    );
}

#[test]
fn idle_value_control_skips_parse_and_double_text_and_idle_bar_skips_text() {
    use std::borrow::Cow;
    use std::cell::Cell;

    struct CountedValue {
        v: Recorder,
        texts: Cell<usize>,
        parses: Cell<usize>,
    }
    impl CountedValue {
        fn new(id: &str) -> Self {
            Self {
                v: Recorder::new(id, 0.4),
                texts: Cell::new(0),
                parses: Cell::new(0),
            }
        }
        fn reset_counts(&self) {
            self.texts.set(0);
            self.parses.set(0);
        }
    }
    impl Value for CountedValue {
        fn id(&self) -> String {
            self.v.id()
        }
        fn name(&self) -> String {
            self.v.name()
        }
        fn hit_id(&self) -> morf::Id {
            self.v.hit_id()
        }
        fn label(&self) -> Cow<'static, str> {
            self.v.label()
        }
        fn norm(&self) -> f64 {
            self.v.norm()
        }
        fn default_norm(&self) -> f64 {
            self.v.default_norm()
        }
        fn steps(&self) -> usize {
            self.v.steps()
        }
        fn text(&self) -> String {
            self.texts.set(self.texts.get() + 1);
            self.v.text()
        }
        fn parse(&self, text: &str) -> Option<f64> {
            self.parses.set(self.parses.get() + 1);
            percent(text)
        }
        fn begin(&mut self) {
            self.v.begin();
        }
        fn set(&mut self, norm: f64) {
            self.v.set(norm);
        }
        fn end(&mut self) {
            self.v.end();
        }
    }

    let t = Tokens::studio();
    let mut ui = Ui::default();
    ui.set_accessibility(false);

    // 1. Idle Knob with inline_edit(): 0 parse() calls and at most 1 text() call.
    let mut k = CountedValue::new("k");
    let _ = value(&mut k).inline_edit().el(&mut ui, &t);
    assert_eq!(k.parses.get(), 0, "idle knob must never call v.parse()");
    assert_eq!(
        k.texts.get(),
        1,
        "idle knob must call v.text() at most once"
    );

    // 2. Idle Bar / VBar with label and a11y off: 0 parse() calls AND 0 text() calls.
    let mut b = CountedValue::new("b");
    let _ = bar_slider(&mut b).label("Cutoff").el(&mut ui, &t);
    assert_eq!(
        b.parses.get(),
        0,
        "idle bar_slider must never call v.parse()"
    );
    assert_eq!(
        b.texts.get(),
        0,
        "idle bar_slider showing label with a11y off must skip v.text()"
    );

    let mut vb = CountedValue::new("vb");
    let _ = vbar_slider(&mut vb).label("Mix").el(&mut ui, &t);
    assert_eq!(vb.parses.get(), 0);
    assert_eq!(
        vb.texts.get(),
        0,
        "idle vbar_slider showing label with a11y off must skip v.text()"
    );

    // 3. Idle spread Bar: 0 parse() calls and exactly 1 text() call.
    b.reset_counts();
    let _ = bar_slider(&mut b).label("Cutoff").spread().el(&mut ui, &t);
    assert_eq!(b.parses.get(), 0);
    assert_eq!(b.texts.get(), 1);

    // 4. With a11y on, Bar reads text once for assistive tech, still 0 parse() calls.
    ui.set_accessibility(true);
    b.reset_counts();
    let _ = bar_slider(&mut b).label("Cutoff").el(&mut ui, &t);
    assert_eq!(b.parses.get(), 0);
    assert_eq!(b.texts.get(), 1);
}

#[test]
fn bar_and_vbar_memo_and_canvas_keyed_match_unmemoized_oracle() {
    let dark = Tokens::studio();
    let light = Tokens::from_look(morf::theme::Look::PaperLight);
    let palettes = [&dark, &light];

    let size = (420.0, 260.0);
    let mut memo = Bench::new(size);
    let mut oracle = Bench::new(size);
    oracle.ui.set_accessibility(true);

    let (mut mh, mut mv) = (Recorder::new("bh", 0.35), Recorder::new("bv", 0.6));
    let (mut oh, mut ov) = (Recorder::new("bh", 0.35), Recorder::new("bv", 0.6));
    let detents = [0.25_f32, 0.5, 0.75];

    #[derive(Clone, Copy)]
    struct Step {
        pal: usize,
        h: f64,
        v: f64,
        origin: Option<f32>,
        spread: bool,
        snap_active: bool,
        mod_delta: Option<f32>,
        hover_h: bool,
    }
    let s0 = Step {
        pal: 0,
        h: 0.35,
        v: 0.60,
        origin: None,
        spread: false,
        snap_active: false,
        mod_delta: None,
        hover_h: false,
    };
    let steps = [
        s0,
        s0,
        Step { h: 0.80, ..s0 },
        Step {
            origin: Some(0.3),
            ..s0
        },
        Step { spread: true, ..s0 },
        Step {
            snap_active: true,
            ..s0
        },
        Step {
            mod_delta: Some(0.25),
            ..s0
        },
        Step { pal: 1, ..s0 },
        Step {
            hover_h: true,
            ..s0
        },
        s0,
    ];

    let mut h_pos = None;
    for (f, &st) in steps.iter().enumerate() {
        let t = palettes[st.pal];
        (mh.norm, mv.norm, oh.norm, ov.norm) = (st.h, st.v, st.h, st.v);
        let build = |ui: &mut Ui, bh: &mut Recorder, bv: &mut Recorder| {
            let mut h_ctrl = bar_slider(bh)
                .label("Cutoff")
                .reserve("-88.8 dB")
                .snap_ticks(&detents, st.snap_active);
            let mut v_ctrl = vbar_slider(bv)
                .label("Mix")
                .snap_ticks(&detents, st.snap_active);
            if st.spread {
                h_ctrl = h_ctrl.spread();
            }
            if let Some(o) = st.origin {
                h_ctrl = h_ctrl.origin(o);
                v_ctrl = v_ctrl.origin(o);
            }
            if let Some(d) = st.mod_delta {
                h_ctrl = h_ctrl.modulated(ModSpan::new(d));
                v_ctrl = v_ctrl.modulated(ModReach::new(0.2, 0.85).with_live(Some(0.7)));
            }
            let h_el = h_ctrl.el(ui, t).w(180.0);
            let v_el = v_ctrl.el(ui, t).h(120.0);
            if !ui.accessibility() {
                assert!(matches!(h_el.kind, morf::dsl::ElKind::Memo(_, _)));
                assert!(matches!(v_el.kind, morf::dsl::ElKind::Memo(_, _)));
            }
            row([h_el, v_el]).gap(12.0).pad(12.0)
        };
        let input: Input = if st.hover_h
            && let Some(p) = h_pos
        {
            PointerInput {
                pos: Some(p),
                ..PointerInput::default()
            }
            .into()
        } else {
            Input::default()
        };
        memo.frame(input.clone(), &mut |ui| build(ui, &mut mh, &mut mv));
        oracle.frame(input, &mut |ui| build(ui, &mut oh, &mut ov));
        h_pos = Some(centre(memo.rect("bh")));
        assert_eq!(
            format!("{:?}", memo.ui.scene().commands),
            format!("{:?}", oracle.ui.scene().commands),
            "frame {f}: memoized bar/vbar diverged from unmemoized oracle"
        );
    }
}

#[test]
fn bar_defaults_to_relative_drag_and_jump_override_works() {
    let t = Tokens::studio();
    // 1. Default Bar is relative: clicking at 80% of bar width does NOT teleport value from 0.2.
    let mut raw = 0.2_f32;
    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("rel", &mut raw, 0.0..=1.0);
        page(bar_slider(&mut v).label("Rel").el(ui, &t))
    };
    let mut h = Host::new(&mut build);
    let r = h.bench.rect("rel");
    let right_click = Vec2::new(r.x + r.w * 0.8, r.y + r.h * 0.5);
    h.press(right_click, &mut build);
    h.release(right_click, &mut build);
    drop(build);
    assert!(
        (raw - 0.2).abs() < 1e-3,
        "default bar_slider must stay at 0.2 on stationary click, got {raw}"
    );

    // 2. `.jump(true)` opts into click-to-jump.
    let mut raw_j = 0.2_f32;
    let mut build_j = |ui: &mut Ui| {
        let mut v = Ranged::new("jmp", &mut raw_j, 0.0..=1.0);
        page(bar_slider(&mut v).label("Jmp").jump(true).el(ui, &t))
    };
    let mut h = Host::new(&mut build_j);
    let r = h.bench.rect("jmp");
    let right_click = Vec2::new(r.x + r.w * 0.8, r.y + r.h * 0.5);
    h.press(right_click, &mut build_j);
    h.release(right_click, &mut build_j);
    drop(build_j);
    assert!(
        (raw_j - 0.8).abs() < 0.05,
        "bar_slider.jump(true) must jump to ~0.8, got {raw_j}"
    );

    // 3. `.relative()` disables click-to-jump on ControlFace::Slider.
    let mut raw_s = 0.2_f32;
    let mut build_s = |ui: &mut Ui| {
        let mut v = Ranged::new("srel", &mut raw_s, 0.0..=1.0);
        page(
            value(&mut v)
                .face(ControlFace::Slider)
                .relative()
                .el(ui, &t),
        )
    };
    let mut h = Host::new(&mut build_s);
    let r = h.bench.rect("srel");
    let right_click = Vec2::new(r.x + r.w * 0.8, r.y + r.h * 0.5);
    h.press(right_click, &mut build_s);
    h.release(right_click, &mut build_s);
    drop(build_s);
    assert!(
        (raw_s - 0.2).abs() < 1e-3,
        "slider.relative() must not jump on click, got {raw_s}"
    );
}

#[test]
fn reserve_locks_readout_width_without_layout_jitter() {
    let t = Tokens::studio();
    for face in [
        ControlFace::Knob,
        ControlFace::Slider,
        ControlFace::Pill,
        ControlFace::Bar,
    ] {
        let measure = |val: f32| {
            let mut raw = val;
            let mut build = |ui: &mut Ui| {
                let mut v = Ranged::new("gain", &mut raw, -96.0..=12.0).unit(" dB");
                let mut c = value(&mut v).face(face).label("Gain").reserve("-96.0 dB");
                if face == ControlFace::Bar {
                    c = c.spread();
                }
                col([c.el(ui, &t).id("wrap")])
                    .pad(12.0)
                    .align(morf::prelude::Align::Start)
            };
            Host::new(&mut build).bench.rect("wrap").w
        };
        let w_short = measure(0.0);
        let w_long = measure(-96.0);
        assert!(
            (w_short - w_long).abs() < 0.5,
            "{face:?}: .reserve() must lock width ({w_short} vs {w_long})"
        );
    }
}

#[test]
fn origin_anchors_fill_at_arbitrary_point() {
    let t = Tokens::studio();
    let shot = |origin: f32| {
        let mut raw = 0.7_f32;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("o", &mut raw, 0.0..=1.0);
            page(bar_slider(&mut v).label("Asym").origin(origin).el(ui, &t))
        };
        let mut h = Host::new(&mut build);
        let r = h.bench.rect("o");
        (h.bench.render(1.0), r)
    };
    let (img_0, _) = shot(0.0);
    let (img_3, r) = shot(0.3);
    assert_ne!(
        img_0.data(),
        img_3.data(),
        "origin(0.3) must differ from unipolar origin(0.0)"
    );
    // At norm=0.7 with origin=0.3: x=0.15 is unfilled well, x=0.50 is filled bar.
    let y = (r.y + r.h * 0.5) as u32;
    let left_well = img_3.pixel((r.x + r.w * 0.12) as u32, y);
    let mid_fill = img_3.pixel((r.x + r.w * 0.50) as u32, y);
    let right_well = img_3.pixel((r.x + r.w * 0.88) as u32, y);
    assert_eq!(
        left_well, right_well,
        "both sides outside 0.3..0.7 must stay well"
    );
    assert_ne!(left_well, mid_fill, "0.3..0.7 span must carry bar fill");
}

#[test]
fn edit_triggers_and_edit_seed_stay_bracketed() {
    let t = Tokens::studio();

    // 1. SecondaryClick + edit_seed("42") opens inline edit seeded with "42".
    let mut v = Recorder::new("v", 0.3);
    let mut submitted = 0usize;
    let mut build = |ui: &mut Ui| {
        let r = value(&mut v)
            .face(ControlFace::Bar)
            .parse_with(percent)
            .edit_trigger(EditTrigger::SecondaryClick)
            .edit_seed("42")
            .show(ui, &t);
        submitted += usize::from(r.submitted);
        page(r.el)
    };
    let mut h = Host::new(&mut build);
    let c = h.centre("v");
    h.button(Button::Secondary, true, c, &mut build);
    h.button(Button::Secondary, false, c, &mut build);
    assert_eq!(h.bench.ui.focus_key(), Some("v::value"));
    assert!(
        scene_texts(&h.bench.ui).iter().any(|s| s == "42"),
        "edit_seed must seed initial draft: {:?}",
        scene_texts(&h.bench.ui)
    );
    h.type_text("75", &mut build);
    h.key(Key::Enter, "", &mut build);
    drop(build);
    assert!(v.bracketed());
    assert_eq!(submitted, 1);
    assert_eq!(v.norm, 0.75);

    // 2. SingleClick opens inline edit on stationary click without leaking DragValue Begin/End.
    let mut v2 = Recorder::new("v2", 0.3);
    let mut build2 = |ui: &mut Ui| {
        page(
            value(&mut v2)
                .face(ControlFace::Knob)
                .parse_with(percent)
                .edit_trigger(EditTrigger::SingleClick)
                .el(ui, &t),
        )
    };
    let mut h = Host::new(&mut build2);
    let c2 = h.centre("v2");
    h.click(c2, &mut build2);
    assert_eq!(h.bench.ui.focus_key(), Some("v2::value"));
    h.type_text("55", &mut build2);
    h.key(Key::Enter, "", &mut build2);
    drop(build2);
    assert!(
        v2.bracketed(),
        "SingleClick must preserve gesture brackets: {:?}",
        v2.calls
    );
    assert_eq!(v2.norm, 0.55);

    // 3. AltClick opens inline edit on Alt+Primary press, while DoubleClick still resets.
    let mut v3 = Recorder::new("v3", 0.3);
    let mut build3 = |ui: &mut Ui| {
        page(
            value(&mut v3)
                .face(ControlFace::Knob)
                .parse_with(percent)
                .edit_trigger(EditTrigger::AltClick)
                .el(ui, &t),
        )
    };
    let mut h = Host::new(&mut build3);
    let c3 = h.centre("v3");
    h.bench.frame(
        Input {
            pointer: PointerInput {
                pos: Some(c3),
                down: Button::Primary.into(),
                pressed: Some(Button::Primary),
                mods: Mods {
                    alt: true,
                    ..Mods::default()
                },
                ..PointerInput::default()
            },
            ..Input::default()
        },
        &mut build3,
    );
    assert_eq!(h.bench.ui.focus_key(), Some("v3::value"));
    h.key(Key::Escape, "", &mut build3);
    h.wait(1.0, &mut build3);
    h.double_click("v3", &mut build3);
    drop(build3);
    assert!(v3.bracketed());
    assert_eq!(
        v3.norm, v3.default,
        "double-click must still reset under AltClick edit trigger"
    );
}

#[test]
fn detents_snap_ticks_and_knob_style_change_pixels() {
    let t = Tokens::obsidian();
    let landmarks = [0.25_f32, 0.75];
    let many_ticks = [0.25_f32, 0.5, 0.75];

    // 1. Knob with 1-2 resting landmarks vs >2 resting detents (suppressed at rest) vs active.
    let shot_knob = |style: Option<KnobStyle>, ticks: Option<(&[f32], bool)>| {
        let mut raw = 0.4_f32;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("k", &mut raw, 0.0..=1.0);
            let mut c = value(&mut v).face(ControlFace::Knob);
            if let Some(st) = style {
                c = c.knob_style(st);
            }
            if let Some((at, active)) = ticks {
                c = c.snap_ticks(at, active);
            }
            page(c.el(ui, &t))
        };
        Host::new(&mut build).bench.render(1.0).data().to_vec()
    };
    let plain = shot_knob(None, None);
    let with_detents = shot_knob(None, Some((&landmarks, false)));
    let with_many_rest = shot_knob(None, Some((&many_ticks, false)));
    let with_active = shot_knob(None, Some((&many_ticks, true)));
    let studio_override = shot_knob(Some(KnobStyle::studio()), None);
    assert_ne!(
        plain, with_detents,
        "1-2 resting knob detents must render visibly on donut ring"
    );
    assert_eq!(
        plain, with_many_rest,
        ">2 resting knob detents must stay hidden at rest"
    );
    assert_ne!(
        with_detents, with_active,
        "active snap_ticks must brighten ticks"
    );
    assert_ne!(
        plain, studio_override,
        "knob_style(Studio) must override Obsidian token default"
    );

    // 2. Bar with 1-2 resting landmarks vs >2 resting detents (suppressed) vs active snap_ticks.
    let shot_bar = |ticks: Option<(&[f32], bool)>| {
        let mut raw = 0.4_f32;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("b", &mut raw, 0.0..=1.0);
            let mut c = bar_slider(&mut v).label("Freq");
            if let Some((at, active)) = ticks {
                c = if active {
                    c.snap_ticks(at, true)
                } else {
                    c.detents(at)
                };
            }
            page(c.el(ui, &t))
        };
        Host::new(&mut build).bench.render(1.0).data().to_vec()
    };
    let b_plain = shot_bar(None);
    let b_det = shot_bar(Some((&landmarks, false)));
    let b_many_rest = shot_bar(Some((&many_ticks, false)));
    let b_act = shot_bar(Some((&many_ticks, true)));
    assert_ne!(
        b_plain, b_det,
        "1-2 resting bar landmarks must render ticks"
    );
    assert_eq!(
        b_plain, b_many_rest,
        ">2 resting bar detents must stay hidden at rest"
    );
    assert_ne!(b_det, b_act, "bar active snap_ticks must highlight ticks");
}

#[test]
fn floating_readout_pins_drag_pill_with_fine_and_snap_badges() {
    let t = Tokens::studio();
    let detents = [0.25_f32, 0.5, 0.75];

    // 1. Plain unsnapped bar: Shift shows FINE, Ctrl alone does NOT falsely show SNAP.
    let mut raw_plain = 0.5_f32;
    let mut build_plain = |ui: &mut Ui| {
        let mut v = Ranged::new("plain", &mut raw_plain, 0.0..=100.0);
        col([bar_slider(&mut v)
            .label("Plain")
            .readout_mode(ReadoutMode::FloatingOnDrag)
            .spread()
            .el(ui, &t)])
        .pad(60.0)
        .w(320.0)
        .h(260.0)
    };
    let mut hp = Host::new(&mut build_plain);
    assert!(hp.bench.ui.rect("plain::drag_readout").is_none());
    let pp = hp.centre("plain");
    hp.press(pp, &mut build_plain);
    hp.bench.frame(
        Input {
            pointer: PointerInput {
                pos: Some(Vec2::new(pp.x + 12.0, pp.y)),
                down: Button::Primary.into(),
                mods: Mods {
                    shift: true,
                    ctrl: !cfg!(target_os = "macos"),
                    meta: cfg!(target_os = "macos"),
                    ..Mods::default()
                },
                ..PointerInput::default()
            },
            ..Input::default()
        },
        &mut build_plain,
    );
    // `.spread()` after `.readout_mode(FloatingOnDrag)` must NOT clobber the floating pill.
    assert!(hp.bench.ui.rect("plain::drag_readout").is_some());
    let plain_texts = scene_texts(&hp.bench.ui);
    assert!(plain_texts.iter().any(|s| s == "FINE"), "{plain_texts:?}");
    assert!(
        !plain_texts.iter().any(|s| s == "SNAP"),
        "Ctrl without detents/snap must not falsely show SNAP badge: {plain_texts:?}"
    );
    hp.release(Vec2::new(pp.x + 12.0, pp.y), &mut build_plain);

    // 2. Bar with detents: Shift+Ctrl shows both FINE and SNAP badges above the bar.
    let mut raw = 0.5_f32;
    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("cutoff", &mut raw, 0.0..=100.0);
        col([bar_slider(&mut v)
            .label("Cutoff")
            .detents(&detents)
            .readout_mode(ReadoutMode::FloatingOnDrag)
            .el(ui, &t)])
        .pad(60.0)
        .w(320.0)
        .h(260.0)
    };
    let mut h = Host::new(&mut build);
    assert!(h.bench.ui.rect("cutoff::drag_readout").is_none());

    let p = h.centre("cutoff");
    h.press(p, &mut build);
    h.bench.frame(
        Input {
            pointer: PointerInput {
                pos: Some(Vec2::new(p.x + 16.0, p.y)),
                down: Button::Primary.into(),
                mods: Mods {
                    shift: true,
                    ctrl: !cfg!(target_os = "macos"),
                    meta: cfg!(target_os = "macos"),
                    ..Mods::default()
                },
                ..PointerInput::default()
            },
            ..Input::default()
        },
        &mut build,
    );
    let bar_rect = h.bench.rect("cutoff");
    let pill_rect = h.bench.rect("cutoff::drag_readout");
    assert!(
        pill_rect.y + pill_rect.h <= bar_rect.y + 1.0,
        "floating drag_readout must pin above control ({pill_rect:?} vs {bar_rect:?})"
    );
    let texts = scene_texts(&h.bench.ui);
    assert!(texts.iter().any(|s| s == "Cutoff"), "{texts:?}");
    assert!(texts.iter().any(|s| s == "FINE"), "{texts:?}");
    assert!(texts.iter().any(|s| s == "SNAP"), "{texts:?}");

    h.release(Vec2::new(p.x + 16.0, p.y), &mut build);
    assert!(h.bench.ui.rect("cutoff::drag_readout").is_none());

    // 3. On ControlFace::Slider with header, drag_readout pins above the outer wrapper (not over
    //    the slider header row).
    let mut raw_s = 0.4_f32;
    let mut build_s = |ui: &mut Ui| {
        let mut v = Ranged::new("sl", &mut raw_s, 0.0..=100.0);
        col([value(&mut v)
            .face(ControlFace::Slider)
            .label("Gain")
            .floating_readout(true)
            .el(ui, &t)])
        .pad(60.0)
        .w(320.0)
        .h(260.0)
    };
    let mut hs = Host::new(&mut build_s);
    let ps = hs.centre("sl");
    hs.press(ps, &mut build_s);
    hs.go(Vec2::new(ps.x + 12.0, ps.y), &mut build_s);
    let outer_rect = hs.bench.rect("sl::outer");
    let sl_pill = hs.bench.rect("sl::outer::drag_readout");
    assert!(
        sl_pill.y + sl_pill.h <= outer_rect.y + 1.0,
        "slider drag_readout must pin above outer header ({sl_pill:?} vs {outer_rect:?})"
    );
    hs.release(Vec2::new(ps.x + 12.0, ps.y), &mut build_s);
}

#[test]
fn alt_click_and_single_click_edge_gestures_preserve_brackets() {
    let t = Tokens::studio();

    // (a) Press without Alt -> hold Alt -> release under AltClick: must close DragValue bracket
    //     cleanly, must NOT open inline edit, and must preserve dragged value.
    let mut v1 = Recorder::new("a1", 0.3);
    let mut build1 = |ui: &mut Ui| {
        page(
            value(&mut v1)
                .face(ControlFace::Knob)
                .parse_with(percent)
                .edit_trigger(EditTrigger::AltClick)
                .el(ui, &t),
        )
    };
    let mut h = Host::new(&mut build1);
    let c1 = h.centre("a1");
    h.press(c1, &mut build1);
    let moved = Vec2::new(c1.x, c1.y - 20.0);
    h.go(moved, &mut build1);
    // Release while holding Alt.
    h.bench.frame(
        Input {
            pointer: PointerInput {
                pos: Some(moved),
                released: Some(Button::Primary),
                mods: Mods {
                    alt: true,
                    ..Mods::default()
                },
                ..PointerInput::default()
            },
            ..Input::default()
        },
        &mut build1,
    );
    assert_ne!(
        h.bench.ui.focus_key(),
        Some("a1::value"),
        "holding Alt on release of a normal drag must not open inline edit"
    );
    drop(build1);
    assert!(
        v1.bracketed(),
        "Alt held on release must still close DragValue bracket: {:?}",
        v1.calls
    );
    assert!(
        v1.norm > 0.3,
        "dragged value must be preserved after releasing with Alt held (got {})",
        v1.norm
    );

    // (b) Full Alt+Primary press + release under AltClick: opens inline edit, types value, commits.
    let mut v2 = Recorder::new("a2", 0.3);
    let mut build2 = |ui: &mut Ui| {
        page(
            value(&mut v2)
                .face(ControlFace::Knob)
                .parse_with(percent)
                .edit_trigger(EditTrigger::AltClick)
                .el(ui, &t),
        )
    };
    let mut h = Host::new(&mut build2);
    let c2 = h.centre("a2");
    h.bench.frame(
        Input {
            pointer: PointerInput {
                pos: Some(c2),
                down: Button::Primary.into(),
                pressed: Some(Button::Primary),
                mods: Mods {
                    alt: true,
                    ..Mods::default()
                },
                ..PointerInput::default()
            },
            ..Input::default()
        },
        &mut build2,
    );
    h.bench.frame(
        Input {
            pointer: PointerInput {
                pos: Some(c2),
                released: Some(Button::Primary),
                mods: Mods {
                    alt: true,
                    ..Mods::default()
                },
                ..PointerInput::default()
            },
            ..Input::default()
        },
        &mut build2,
    );
    assert_eq!(h.bench.ui.focus_key(), Some("a2::value"));
    h.type_text("80", &mut build2);
    h.key(Key::Enter, "", &mut build2);
    drop(build2);
    assert!(v2.bracketed(), "{:?}", v2.calls);
    assert_eq!(v2.norm, 0.8);

    // (c) Real drag (> DRAG_THRESHOLD) under SingleClick: moves value and does NOT open edit.
    let mut v3 = Recorder::new("a3", 0.3);
    let mut build3 = |ui: &mut Ui| {
        page(
            value(&mut v3)
                .face(ControlFace::Knob)
                .parse_with(percent)
                .edit_trigger(EditTrigger::SingleClick)
                .el(ui, &t),
        )
    };
    let mut h = Host::new(&mut build3);
    let c3 = h.centre("a3");
    h.press(c3, &mut build3);
    let dragged = Vec2::new(c3.x, c3.y - 24.0);
    h.go(dragged, &mut build3);
    h.release(dragged, &mut build3);
    assert_ne!(
        h.bench.ui.focus_key(),
        Some("a3::value"),
        "real drag under SingleClick must not open inline edit"
    );
    drop(build3);
    assert!(v3.bracketed(), "{:?}", v3.calls);
    assert!(v3.norm > 0.3, "drag under SingleClick must move value");
}

#[test]
fn nan_norm_does_not_report_spurious_changed_on_idle() {
    struct NanVal;
    impl Value for NanVal {
        fn id(&self) -> String {
            "nan".to_owned()
        }
        fn name(&self) -> String {
            "NaN".to_owned()
        }
        fn norm(&self) -> f64 {
            f64::NAN
        }
        fn text(&self) -> String {
            "0%".to_owned()
        }
        fn begin(&mut self) {}
        fn set(&mut self, _: f64) {}
        fn end(&mut self) {}
    }

    let t = Tokens::studio();
    let mut ui = Ui::default();
    let r = bar_slider(NanVal).label("NaN").show(&mut ui, &t);
    assert!(
        !r.changed,
        "NaN Value::norm() must sanitize to 0.0 and not report changed == true on idle"
    );
}

#[test]
fn auto_ticks_and_hover_info_do_zero_idle_work_and_wire_mod_live_to_info_strip_and_drag_readout() {
    use std::borrow::Cow;
    use std::cell::Cell;

    use morf_kit::ScalarValue;
    use morf_kit::snap::{SnapMode, SnapSpec};
    use morf_kit_controls::{ParamHintFlags, info_strip};

    struct Instrumented<'a> {
        inner: ScalarValue<'a>,
        snap_ticks_calls: &'a Cell<usize>,
        desc_calls: &'a Cell<usize>,
        format_at_calls: &'a Cell<usize>,
    }

    impl Value for Instrumented<'_> {
        fn id(&self) -> String {
            Value::id(&self.inner)
        }
        fn name(&self) -> String {
            Value::name(&self.inner)
        }
        fn hit_id(&self) -> morf::Id {
            Value::hit_id(&self.inner)
        }
        fn label(&self) -> Cow<'static, str> {
            Value::label(&self.inner)
        }
        fn description(&self) -> Cow<'static, str> {
            self.desc_calls.set(self.desc_calls.get() + 1);
            Value::description(&self.inner)
        }
        fn norm(&self) -> f64 {
            Value::norm(&self.inner)
        }
        fn default_norm(&self) -> f64 {
            Value::default_norm(&self.inner)
        }
        fn bipolar(&self) -> bool {
            Value::bipolar(&self.inner)
        }
        fn steps(&self) -> usize {
            Value::steps(&self.inner)
        }
        fn text(&self) -> String {
            Value::text(&self.inner)
        }
        fn format_at(&self, norm: f64) -> Option<String> {
            self.format_at_calls.set(self.format_at_calls.get() + 1);
            Value::format_at(&self.inner, norm)
        }
        fn widest_text(&self) -> Option<Cow<'static, str>> {
            Value::widest_text(&self.inner)
        }
        fn snap_ticks(&self) -> Option<Cow<'_, [f32]>> {
            self.snap_ticks_calls.set(self.snap_ticks_calls.get() + 1);
            Value::snap_ticks(&self.inner)
        }
        fn detents(&self) -> Option<Cow<'_, [f32]>> {
            Value::detents(&self.inner)
        }
        fn parse(&self, text: &str) -> Option<f64> {
            Value::parse(&self.inner, text)
        }
        fn snapped(&self, norm: f64, mods: Mods) -> Option<f64> {
            Value::snapped(&self.inner, norm, mods)
        }
        fn snapped_detail(&self, norm: f64, mods: Mods) -> Option<(f64, SnapMode)> {
            Value::snapped_detail(&self.inner, norm, mods)
        }
        fn begin(&mut self) {
            Value::begin(&mut self.inner);
        }
        fn set(&mut self, norm: f64) {
            Value::set(&mut self.inner, norm);
        }
        fn end(&mut self) {
            Value::end(&mut self.inner);
        }
    }

    let t = Tokens::studio();
    let mut gain = 0.0_f64;
    let snap_ticks_calls = Cell::new(0usize);
    let desc_calls = Cell::new(0usize);
    let format_at_calls = Cell::new(0usize);

    let mut build = |ui: &mut Ui| {
        let v = Instrumented {
            inner: ScalarValue::new("gain", &mut gain, -24.0..=24.0)
                .label("Gain")
                .description("Master trim")
                .default(0.0)
                .unit(" dB")
                .widest_text("-24.00 dB")
                .snap(SnapSpec::db(-24.0, 24.0)),
            snap_ticks_calls: &snap_ticks_calls,
            desc_calls: &desc_calls,
            format_at_calls: &format_at_calls,
        };
        let ctl = bar_slider(v)
            .modulated(ModReach::new(0.25, 0.75).with_live(Some(0.75)))
            .floating_readout(true)
            .hover_hints(ParamHintFlags::FINE | ParamHintFlags::SNAP)
            .el(ui, &t);
        let strip = info_strip(ui, &t, "Idle");
        col([ctl, strip]).gap(12.0).pad(48.0).w(480.0).h(200.0)
    };

    let mut h = Host::new(&mut build);
    // Idle frames far from the control: ZERO snap_ticks, ZERO description, ZERO format_at.
    for _ in 0..3 {
        h.go(Vec2::new(4.0, 4.0), &mut build);
    }
    assert_eq!(
        snap_ticks_calls.get(),
        0,
        "idle frames must never call snap_ticks"
    );
    assert_eq!(
        desc_calls.get(),
        0,
        "unhovered frames must never call description"
    );
    assert_eq!(
        format_at_calls.get(),
        0,
        "unhovered frames must never call format_at"
    );
    assert!(scene_texts(&h.bench.ui).iter().any(|s| s == "Idle"));

    // Hovering without Ctrl: populates info_strip (name, value, -> mod live, description, custom hints),
    // still ZERO snap_ticks calls.
    let c = h.centre("gain");
    h.go(c, &mut build);
    assert_eq!(
        snap_ticks_calls.get(),
        0,
        "hover without Ctrl must not call snap_ticks"
    );
    assert!(desc_calls.get() >= 1);
    assert!(format_at_calls.get() >= 1);
    let hover_texts = scene_texts(&h.bench.ui);
    assert!(
        hover_texts.iter().any(|s| s == "Master trim"),
        "{hover_texts:?}"
    );
    assert!(
        hover_texts.iter().any(|s| s == "→ 12.00 dB"),
        "{hover_texts:?}"
    );
    assert!(
        hover_texts.iter().any(|s| s == "Shift Fine · Ctrl Snap"),
        "{hover_texts:?}"
    );

    // Holding Ctrl while hovering invokes snap_ticks for coarse tick painting.
    h.bench.frame(
        Input {
            pointer: PointerInput {
                pos: Some(c),
                mods: Mods {
                    ctrl: !cfg!(target_os = "macos"),
                    meta: cfg!(target_os = "macos"),
                    ..Mods::default()
                },
                ..PointerInput::default()
            },
            ..Input::default()
        },
        &mut build,
    );
    assert!(
        snap_ticks_calls.get() >= 1,
        "hover + Ctrl must request snap_ticks"
    );

    // Dragging with modulation displays compact `base → live` inside drag_readout pill!
    h.press(c, &mut build);
    h.go(Vec2::new(c.x + 12.0, c.y), &mut build);
    let drag_texts = scene_texts(&h.bench.ui);
    assert!(
        drag_texts.iter().any(|s| s.contains(" → 12.00 dB")),
        "drag_readout must show `base → live` for modulated control: {drag_texts:?}"
    );
    h.release(Vec2::new(c.x + 12.0, c.y), &mut build);

    // `.no_hover_info()` suppresses automatic info_strip reporting, and `.description(...)` overrides it.
    let mut gain2 = 0.0_f64;
    let mut build_no_info = |ui: &mut Ui| {
        let v = ScalarValue::new("quiet", &mut gain2, -12.0..=12.0)
            .label("Quiet")
            .description("Hidden");
        let ctl = bar_slider(v).no_hover_info().el(ui, &t);
        let strip = info_strip(ui, &t, "Idle");
        col([ctl, strip]).gap(12.0).pad(20.0).w(400.0).h(140.0)
    };
    let mut hq = Host::new(&mut build_no_info);
    let cq = hq.centre("quiet");
    hq.go(cq, &mut build_no_info);
    assert!(
        scene_texts(&hq.bench.ui).iter().any(|s| s == "Idle"),
        "no_hover_info must keep info_strip idle: {:?}",
        scene_texts(&hq.bench.ui)
    );

    let mut gain3 = 0.0_f64;
    let mut build_override = |ui: &mut Ui| {
        let v = ScalarValue::new("ov", &mut gain3, -12.0..=12.0)
            .label("Base")
            .description("Original");
        let ctl = bar_slider(v)
            .label("CustomName")
            .description("Overridden description")
            .el(ui, &t);
        let strip = info_strip(ui, &t, "Idle");
        col([ctl, strip]).gap(12.0).pad(20.0).w(400.0).h(140.0)
    };
    let mut ho = Host::new(&mut build_override);
    let co = ho.centre("ov");
    ho.go(co, &mut build_override);
    let ov_texts = scene_texts(&ho.bench.ui);
    assert!(ov_texts.iter().any(|s| s == "CustomName"), "{ov_texts:?}");
    assert!(
        ov_texts.iter().any(|s| s == "Overridden description"),
        "{ov_texts:?}"
    );
}

#[test]
fn auto_reserve_locks_width_from_value_widest_text() {
    use morf_kit::ScalarValue;

    let t = Tokens::studio();
    let measure = |val: f64| {
        let mut raw = val;
        let mut build = |ui: &mut Ui| {
            let v = ScalarValue::new("gain", &mut raw, -96.0..=12.0)
                .label("Gain")
                .unit(" dB")
                .widest_text("-96.00 dB");
            col([bar_slider(v).spread().auto_reserve().el(ui, &t).id("wrap")])
                .pad(12.0)
                .align(morf::prelude::Align::Start)
        };
        Host::new(&mut build).bench.rect("wrap").w
    };
    let w_short = measure(0.0);
    let w_long = measure(-96.0);
    assert!(
        (w_short - w_long).abs() < 0.5,
        ".auto_reserve() must lock width from widest_text ({w_short} vs {w_long})"
    );
}

#[test]
fn value_control_disabled_cancels_mid_drag_and_blocks_transition_frame_edits() {
    let t = Tokens::studio();
    let mut v = Recorder::new("vc_dis", 0.35);
    let disabled = std::cell::Cell::new(false);

    let mut build = |ui: &mut Ui| {
        page(
            value(&mut v)
                .face(ControlFace::Knob)
                .disabled(disabled.get())
                .el(ui, &t),
        )
    };
    let mut h = Host::new(&mut build);
    let c = h.centre("vc_dis");

    // 1. Begin dragging while enabled.
    h.press(c, &mut build);
    let moved = Vec2::new(c.x, c.y - 28.0);
    h.go(moved, &mut build);
    assert!(h.bench.ui.active("vc_dis"));

    // 2. Flip `.disabled(true)` mid-drag -> cancels and restores anchor 0.35 on the transition frame!
    disabled.set(true);
    h.go(Vec2::new(c.x, c.y - 56.0), &mut build);
    h.release(Vec2::new(c.x, c.y - 56.0), &mut build);

    // 3. Subsequent press/drag while disabled does nothing.
    h.press(c, &mut build);
    h.go(Vec2::new(c.x, c.y - 40.0), &mut build);
    h.release(Vec2::new(c.x, c.y - 40.0), &mut build);
    drop(build);

    assert!(
        v.bracketed(),
        "mid-drag disable must keep brackets balanced: {:?}",
        v.calls
    );
    assert!(
        (v.norm - 0.35).abs() < 1e-9,
        "mid-drag disable must restore 0.35, got {}",
        v.norm
    );
}

#[test]
fn drag_readout_with_empty_base_text_and_mod_live_omits_leading_arrow() {
    struct EmptyTextModVal(f64);
    impl Value for EmptyTextModVal {
        fn id(&self) -> String {
            "empty_mod".to_owned()
        }
        fn name(&self) -> String {
            "EmptyMod".to_owned()
        }
        fn norm(&self) -> f64 {
            self.0
        }
        fn text(&self) -> String {
            String::new()
        }
        fn format_at(&self, _norm: f64) -> Option<String> {
            Some("440 Hz".to_owned())
        }
        fn begin(&mut self) {}
        fn set(&mut self, n: f64) {
            self.0 = n;
        }
        fn end(&mut self) {}
    }

    let t = Tokens::studio();
    let mut v = EmptyTextModVal(0.25);
    let mut build = |ui: &mut Ui| {
        col([bar_slider(&mut v)
            .modulated(ModReach::new(0.2, 0.8).with_live(Some(0.75)))
            .floating_readout(true)
            .el(ui, &t)])
        .pad(48.0)
        .w(320.0)
        .h(200.0)
    };
    let mut h = Host::new(&mut build);
    let c = h.centre("empty_mod");
    h.press(c, &mut build);
    h.go(Vec2::new(c.x + 12.0, c.y), &mut build);
    let texts = scene_texts(&h.bench.ui);
    assert!(
        texts.iter().any(|s| s == "440 Hz"),
        "expected bare live value without leading arrow: {texts:?}"
    );
    assert!(
        !texts.iter().any(|s| s.starts_with(" → ")),
        "must not emit leading arrow when base text is empty: {texts:?}"
    );
    h.release(Vec2::new(c.x + 12.0, c.y), &mut build);
}

#[test]
fn blank_label_preserves_value_label_in_a11y_with_zero_idle_overhead() {
    use std::borrow::Cow;
    use std::cell::Cell;

    struct CountedLabelVal<'a> {
        id: &'static str,
        label: &'static str,
        norm: f64,
        label_calls: &'a Cell<usize>,
    }

    impl Value for CountedLabelVal<'_> {
        fn id(&self) -> String {
            self.id.to_owned()
        }
        fn name(&self) -> String {
            self.label.to_owned()
        }
        fn label(&self) -> Cow<'static, str> {
            self.label_calls.set(self.label_calls.get() + 1);
            Cow::Borrowed(self.label)
        }
        fn norm(&self) -> f64 {
            self.norm
        }
        fn text(&self) -> String {
            format!("{:.0}%", self.norm * 100.0)
        }
        fn parse(&self, s: &str) -> Option<f64> {
            percent(s)
        }
        fn begin(&mut self) {}
        fn set(&mut self, norm: f64) {
            self.norm = norm;
        }
        fn end(&mut self) {}
    }

    let t = Tokens::studio();
    let label_calls = Cell::new(0usize);

    // 1. With accessibility OFF and idle `.label("")`, `v.label()` must NEVER be called.
    {
        let mut v = CountedLabelVal {
            id: "idle_bar",
            label: "Master Gain",
            norm: 0.5,
            label_calls: &label_calls,
        };
        let mut build = |ui: &mut Ui| {
            ui.set_accessibility(false);
            page(bar_slider(&mut v).label("").inline_edit().el(ui, &t))
        };
        let mut h = Host::new(&mut build);
        h.go(Vec2::new(4.0, 4.0), &mut build);
        drop(build);
        assert_eq!(
            label_calls.get(),
            0,
            "a11y=false idle bar_slider with .label(\"\") must not call v.label()"
        );
    }

    // 2. With accessibility ON, `.label("")` exposes `v.label()` in both the slider grip
    //    and the inline-edit textbox, while visually remaining value-only.
    {
        let mut v = CountedLabelVal {
            id: "gain_bar",
            label: "Master Gain",
            norm: 0.5,
            label_calls: &label_calls,
        };
        let mut build = |ui: &mut Ui| {
            ui.set_accessibility(true);
            page(bar_slider(&mut v).label("").inline_edit().el(ui, &t))
        };
        let mut h = Host::new(&mut build);
        let texts = scene_texts(&h.bench.ui);
        assert_eq!(
            texts,
            vec!["50%".to_owned()],
            "visual bar_slider with .label(\"\") must remain value-only"
        );
        let slider_node = h
            .bench
            .ui
            .access_nodes()
            .into_iter()
            .find(|n| n.id == morf::Id::of("gain_bar"))
            .expect("slider a11y node");
        assert_eq!(slider_node.a11y.role.as_str(), "slider");
        assert_eq!(slider_node.a11y.name.as_str(), "Master Gain");
        assert_eq!(slider_node.a11y.value.as_deref(), Some("50%"));

        // Open inline edit via double click and verify the textbox A11y name falls back too.
        h.double_click("gain_bar", &mut build);
        let textbox_node = h
            .bench
            .ui
            .access_nodes()
            .into_iter()
            .find(|n| n.id == morf::Id::of("gain_bar::value"))
            .expect("inline-edit textbox a11y node");
        assert_eq!(textbox_node.a11y.role.as_str(), "textbox");
        assert_eq!(textbox_node.a11y.name.as_str(), "Master Gain");
    }

    // 3. Stepper +/- buttons with `.label("")` and a11y=true also preserve `v.label()`.
    {
        let mut v = CountedLabelVal {
            id: "mode_step",
            label: "Filter Mode",
            norm: 0.5,
            label_calls: &label_calls,
        };
        let mut build = |ui: &mut Ui| {
            ui.set_accessibility(true);
            page(stepper(&mut v).label("").el(ui, &t))
        };
        let h = Host::new(&mut build);
        let nodes = h.bench.ui.access_nodes();
        let dec = nodes
            .iter()
            .find(|n| n.id == morf::Id::of("mode_step::dec"))
            .expect("dec button a11y node");
        let inc = nodes
            .iter()
            .find(|n| n.id == morf::Id::of("mode_step::inc"))
            .expect("inc button a11y node");
        assert_eq!(dec.a11y.name.as_str(), "Decrease Filter Mode");
        assert_eq!(inc.a11y.name.as_str(), "Increase Filter Mode");
    }
}

#[test]
fn reserved_readout_aligns_end_on_spread_bar_and_center_on_knob_with_override() {
    use morf::prelude::TextAlign;

    struct ShortTextVal {
        id: &'static str,
        norm: f64,
    }
    impl Value for ShortTextVal {
        fn id(&self) -> String {
            self.id.to_owned()
        }
        fn name(&self) -> String {
            "Mix".to_owned()
        }
        fn norm(&self) -> f64 {
            self.norm
        }
        fn text(&self) -> String {
            "0".to_owned()
        }
        fn set(&mut self, n: f64) {
            self.norm = n;
        }
        fn begin(&mut self) {}
        fn end(&mut self) {}
    }

    let t = Tokens::studio();
    let sample = "-100.0 dB";

    // Helper: inspect both the PaintCmd::Text alignment and the rasterized ink centroid inside rect.
    let readout_ink_cx =
        |build: &mut dyn FnMut(&mut Ui) -> El, target_text: &str| -> (TextAlign, f32, f32) {
            let mut h = Host::new(build);
            let (rect, align) = h
                .bench
                .ui
                .scene()
                .commands
                .iter()
                .find_map(|cmd| match cmd {
                    morf::raw::PaintCmd::Text {
                        rect, text, align, ..
                    } if text.as_str() == target_text => Some((*rect, *align)),
                    _ => None,
                })
                .expect("readout PaintCmd::Text");
            let img = h.bench.render(1.0);
            let (x0, y0) = (
                rect.x.floor().max(0.0) as u32,
                rect.y.floor().max(0.0) as u32,
            );
            let x1 = (rect.x + rect.w).ceil().min(img.width() as f32) as u32;
            let y1 = (rect.y + rect.h).ceil().min(img.height() as f32) as u32;
            // Sample background at the top-left corner of the text box and weight pixels that differ.
            let bg = img.pixel(x0, y0);
            let mut sum_x = 0.0_f64;
            let mut sum_w = 0.0_f64;
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = img.pixel(x, y);
                    let diff = (i32::from(p[0]) - i32::from(bg[0])).abs()
                        + (i32::from(p[1]) - i32::from(bg[1])).abs()
                        + (i32::from(p[2]) - i32::from(bg[2])).abs();
                    if diff > 40 {
                        sum_x += f64::from(x) * f64::from(diff);
                        sum_w += f64::from(diff);
                    }
                }
            }
            assert!(
                sum_w > 0.0,
                "expected visible ink pixels for '{target_text}' inside {rect:?}"
            );
            let rel = ((sum_x / sum_w) as f32 - rect.x) / rect.w;
            (align, rel, rect.w)
        };

    // 1. Default spread bar right-aligns "0" inside reserved "-100.0 dB" width (rel > 0.7).
    let mut v1 = ShortTextVal {
        id: "bar_end",
        norm: 0.0,
    };
    let (end_align, end_rel, end_w) = readout_ink_cx(
        &mut |ui| {
            page(
                bar_slider(&mut v1)
                    .spread()
                    .reserve(sample)
                    .el(ui, &t)
                    .w(220.0),
            )
        },
        "0",
    );
    assert_eq!(end_align, TextAlign::End);
    assert!(
        end_w > 30.0,
        "reserved width should exceed '0' width: {end_w}"
    );
    assert!(
        end_rel > 0.70,
        "spread bar readout should right-align inside reserved box, got rel={end_rel:.3}"
    );

    // 2. Explicit `.readout_align(TextAlign::Start)` moves the same "0" to the left edge (rel < 0.3).
    let mut v2 = ShortTextVal {
        id: "bar_start",
        norm: 0.0,
    };
    let (start_align, start_rel, _) = readout_ink_cx(
        &mut |ui| {
            page(
                bar_slider(&mut v2)
                    .spread()
                    .reserve(sample)
                    .readout_align(TextAlign::Start)
                    .el(ui, &t)
                    .w(220.0),
            )
        },
        "0",
    );
    assert_eq!(start_align, TextAlign::Start);
    assert!(
        start_rel < 0.30,
        "explicit TextAlign::Start should left-align inside reserved box, got rel={start_rel:.3}"
    );

    // 3. Centered bar (`.label("")`) centers "0" inside reserved box (0.35..0.65).
    let mut v3 = ShortTextVal {
        id: "bar_center",
        norm: 0.0,
    };
    let (center_align, center_rel, _) = readout_ink_cx(
        &mut |ui| {
            page(
                bar_slider(&mut v3)
                    .label("")
                    .reserve(sample)
                    .el(ui, &t)
                    .w(220.0),
            )
        },
        "0",
    );
    assert_eq!(center_align, TextAlign::Center);
    assert!(
        (0.35..=0.65).contains(&center_rel),
        "centered bar readout should center inside reserved box, got rel={center_rel:.3}"
    );
}

#[test]
fn queue_edit_opens_next_frame_and_expires_when_unmounted() {
    use morf::prelude::spacer;
    use morf_kit::behavior::Cx;

    let t = Tokens::studio();
    let field = morf::Id::of("gain").join("value");

    // (a) Calling `Cx::new(ui).queue_edit(field, seed)` AFTER `bar_slider(...).inline_edit().el(ui, &t)`
    // opens and focuses the inline-edit textbox on the very next frame, seeds it, and accepts typed
    // input + Enter commit.
    let mut gain = 25.0_f32;
    let mut trigger_after = false;
    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("gain", &mut gain, 0.0..=100.0).unit("%");
        let el = bar_slider(&mut v).label("Gain").inline_edit().el(ui, &t);
        if std::mem::take(&mut trigger_after) {
            Cx::new(ui).queue_edit(field, "42");
        }
        page(el)
    };
    let mut h = Host::new(&mut build);
    assert_eq!(h.bench.ui.focus_key(), None);
    assert!(!h.bench.ui.focus_is_text());

    // Frame N: queue edit AFTER the bar_slider has already been built.
    drop(build);
    trigger_after = true;
    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("gain", &mut gain, 0.0..=100.0).unit("%");
        let el = bar_slider(&mut v).label("Gain").inline_edit().el(ui, &t);
        if std::mem::take(&mut trigger_after) {
            Cx::new(ui).queue_edit(field, "42");
        }
        page(el)
    };
    h.bench.frame(Input::default(), &mut build);
    // Not focused yet on Frame N (field surface wasn't built yet), and `request_frame()` woke UI.
    assert_eq!(h.bench.ui.focus_key(), None);
    assert!(h.bench.ui.is_animating(), "queue_edit must request a frame");

    // Frame N+1: bar_slider consumes the queued edit, mounts the textbox, and focuses it.
    h.bench.frame(Input::default(), &mut build);
    assert_eq!(h.bench.ui.focus_key(), Some("gain::value"));
    assert!(h.bench.ui.focus_is_text());
    assert!(
        scene_texts(&h.bench.ui).iter().any(|s| s == "42"),
        "queued seed must populate initial draft: {:?}",
        scene_texts(&h.bench.ui)
    );

    // Typing replaces the selected seed and Enter commits cleanly, returning focus to host.
    h.type_text("78.5", &mut build);
    h.key(Key::Enter, "", &mut build);
    assert_eq!(h.bench.ui.focus_key(), None);
    assert!(!h.bench.ui.focus_is_text());
    drop(build);
    assert!(
        (gain - 78.5).abs() < 1e-3,
        "queued inline edit must commit typed value, got {gain}"
    );

    // (b) If the slider is unmounted on Frame N+1 and remounted 2 frames later (both when the
    // intervening frames are completely empty and when another `Cx` widget is mounted), the queued
    // edit expires cleanly and does NOT unexpectedly open.
    for with_sibling_cx in [false, true] {
        let mut raw = 30.0_f32;
        let mut other = 50.0_f32;
        let mounted = std::cell::Cell::new(true);
        let queue_now = std::cell::Cell::new(false);
        let mut build_exp = |ui: &mut Ui| {
            let body = if mounted.get() {
                let mut v = Ranged::new("gain", &mut raw, 0.0..=100.0).unit("%");
                let el = bar_slider(&mut v).label("Gain").inline_edit().el(ui, &t);
                if queue_now.replace(false) {
                    Cx::new(ui).queue_edit(field, "99");
                }
                el
            } else if with_sibling_cx {
                let mut ov = Ranged::new("other", &mut other, 0.0..=100.0).unit("%");
                bar_slider(&mut ov).label("Other").el(ui, &t)
            } else {
                spacer()
            };
            page(body)
        };

        let mut h = Host::new(&mut build_exp);
        // Frame N: slider mounted, queue edit after it.
        queue_now.set(true);
        h.bench.frame(Input::default(), &mut build_exp);
        assert_eq!(h.bench.ui.focus_key(), None);

        // Frames N+1 & N+2: slider is unmounted (simulating a tab/mode switch).
        mounted.set(false);
        h.bench.frame(Input::default(), &mut build_exp);
        h.bench.frame(Input::default(), &mut build_exp);

        // Frame N+3 (2 frames later): remount slider; stale queued edit must NOT open!
        mounted.set(true);
        h.bench.frame(Input::default(), &mut build_exp);
        assert_eq!(
            h.bench.ui.focus_key(),
            None,
            "stale queued edit must expire after unmount (with_sibling_cx={with_sibling_cx})"
        );
        assert!(
            !h.bench.ui.focus_is_text(),
            "stale queued edit must not steal text focus on remount (with_sibling_cx={with_sibling_cx})"
        );
        drop(build_exp);
        assert!((raw - 30.0).abs() < 1e-3);
    }

    // (c) Control painted on Frame N-1, hidden on Frame N while `queue_edit` fires, and remounted
    // on Frame N+1 MUST succeed (does NOT falsely expire).
    {
        let mut raw = 20.0_f32;
        let mounted = std::cell::Cell::new(true);
        let queue_now = std::cell::Cell::new(false);
        let mut build_reappear = |ui: &mut Ui| {
            let body = if mounted.get() {
                let mut v = Ranged::new("gain", &mut raw, 0.0..=100.0).unit("%");
                bar_slider(&mut v).label("Gain").inline_edit().el(ui, &t)
            } else {
                spacer()
            };
            if queue_now.replace(false) {
                Cx::new(ui).queue_edit(field, "64");
            }
            page(body)
        };
        // Frame N-1: slider painted.
        let mut h = Host::new(&mut build_reappear);
        // Frame N: slider hidden while `queue_edit` fires.
        mounted.set(false);
        queue_now.set(true);
        h.bench.frame(Input::default(), &mut build_reappear);
        assert_eq!(h.bench.ui.focus_key(), None);
        // Frame N+1: slider remounts on the immediate next frame -> MUST open inline edit.
        mounted.set(true);
        h.bench.frame(Input::default(), &mut build_reappear);
        assert_eq!(
            h.bench.ui.focus_key(),
            Some("gain::value"),
            "hidden on Frame N then remounted on Frame N+1 must open queued edit"
        );
        assert!(h.bench.ui.focus_is_text());
        h.type_text("81", &mut build_reappear);
        h.key(Key::Enter, "", &mut build_reappear);
        drop(build_reappear);
        assert!((raw - 81.0).abs() < 1e-3, "got {raw}");
    }

    // (d) Control NOT mounted on Frame N when `queue_edit` fires, skipped on Frame N+1 with a
    // zero-`Cx` frame (`spacer()`), and mounted on Frame N+2 MUST expire cleanly (no focus steal).
    {
        let mut raw = 40.0_f32;
        let mounted = std::cell::Cell::new(false);
        let queue_now = std::cell::Cell::new(false);
        let mut build_unseen = |ui: &mut Ui| {
            let body = if mounted.get() {
                let mut v = Ranged::new("gain", &mut raw, 0.0..=100.0).unit("%");
                bar_slider(&mut v).label("Gain").inline_edit().el(ui, &t)
            } else {
                spacer()
            };
            if queue_now.replace(false) {
                Cx::new(ui).queue_edit(field, "90");
            }
            page(body)
        };
        // Frame N-1: control never mounted yet.
        let mut h = Host::new(&mut build_unseen);
        // Frame N: control still unmounted, `queue_edit` fires.
        queue_now.set(true);
        h.bench.frame(Input::default(), &mut build_unseen);
        // Frame N+1: zero-`Cx` empty frame (`spacer()`).
        h.bench.frame(Input::default(), &mut build_unseen);
        // Frame N+2: control mounts 2 frames later -> queued edit MUST have expired.
        mounted.set(true);
        h.bench.frame(Input::default(), &mut build_unseen);
        assert_eq!(
            h.bench.ui.focus_key(),
            None,
            "unmounted target skipped across zero-Cx frame must expire on Frame N+2"
        );
        assert!(!h.bench.ui.focus_is_text());
        drop(build_unseen);
        assert!((raw - 40.0).abs() < 1e-3);
    }
}

#[test]
fn single_click_held_within_threshold_blocks_inline_edit_and_never_orphans_armed() {
    use morf_kit::behavior::Cx;

    let t = Tokens::studio();
    let field = morf::Id::of("v").join("value");
    let mut v = Recorder::new("v", 0.40);
    let queue_next = std::cell::Cell::new(false);
    let mut build = |ui: &mut Ui| {
        if queue_next.replace(false) {
            Cx::new(ui).queue_edit(field, "88");
        }
        page(
            value(&mut v)
                .face(ControlFace::Pill)
                .parse_with(percent)
                .edit_trigger(EditTrigger::SingleClick)
                .el(ui, &t),
        )
    };
    let mut h = Host::new(&mut build);
    let p = h.centre("v");

    // Press and hold within DRAG_THRESHOLD (`armed` state: 0 Begin emitted, drag.open == true).
    h.press(p, &mut build);
    h.go(Vec2::new(p.x, p.y - 2.0), &mut build);
    assert!(!h.bench.ui.focus_is_text());

    // Queue an edit and press Enter while still held within threshold: neither may open InlineEdit
    // or orphan `armed`.
    queue_next.set(true);
    h.key(Key::Enter, "", &mut build);
    assert!(
        !h.bench.ui.focus_is_text(),
        "holding within DRAG_THRESHOLD must block inline edit"
    );
    assert_ne!(h.bench.ui.focus_key(), Some("v::value"));

    // Continuing to drag past DRAG_THRESHOLD opens the real drag cleanly and commits on release.
    let end = Vec2::new(p.x, p.y - 24.0);
    h.go(end, &mut build);
    h.release(end, &mut build);
    assert!(!h.bench.ui.focus_is_text());
    drop(build);
    assert!(
        v.bracketed(),
        "calls must be strictly bracketed: {:?}",
        v.calls
    );
    assert_eq!(v.count(|c| matches!(c, Call::Begin)), 1);
    assert!(
        v.norm > 0.50,
        "drag after hold must move value, got {}",
        v.norm
    );
}

#[test]
fn bar_ticks_stay_below_text_skip_edges_and_bipolar_origin_and_reveal_on_hover() {
    let t = Tokens::studio();
    let ticks_25: Vec<f32> = (0..25).map(|i| i as f32 / 24.0).collect();

    let render_bar = |bipolar: bool, ticks: Option<(&[f32], bool)>, hover_bar: bool| {
        let mut raw = 0.35_f32;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("b", &mut raw, 0.0..=1.0);
            let mut c = bar_slider(&mut v).label("Mix").bipolar(bipolar).spread();
            if let Some((at, active)) = ticks {
                c = c.snap_ticks(at, active);
            }
            col([c.el(ui, &t).w(120.0)]).pad(16.0).w(200.0).h(80.0)
        };
        let mut h = Host::new(&mut build);
        if hover_bar {
            let p = h.centre("b");
            for _ in 0..20 {
                h.go(p, &mut build);
            }
        }
        let r = h.bench.rect("b");
        (r, h.bench.render(1.0))
    };

    let (r, px_plain) = render_bar(true, None, false);
    let (_, px_active) = render_bar(true, Some((&ticks_25, true)), false);

    // 1. Middle vertical band (30%..70% of bar height, where label/value text lives) must be
    //    100% untouched by micro-notches (ticks clamped to bottom <= 22%).
    let y_mid_lo = (r.y + r.h * 0.30).ceil() as u32;
    let y_mid_hi = (r.y + r.h * 0.70).floor() as u32;
    let x_lo = r.x.ceil() as u32;
    let x_hi = (r.x + r.w).floor() as u32;
    for y in y_mid_lo..=y_mid_hi {
        for x in x_lo..x_hi {
            assert_eq!(
                px_active.pixel(x, y),
                px_plain.pixel(x, y),
                "bar micro-notch collided with middle text band at ({x}, {y}) in {r:?}"
            );
        }
    }

    // 2. Edge ticks (0.0 and 1.0) and bipolar origin (0.5) must NOT draw extra marks at bottom.
    let y_bot = (r.y + r.h - 2.0) as u32;
    for at in [0.0_f32, 0.5, 1.0] {
        let x = ((r.x + at * r.w).round() as u32).clamp(x_lo, x_hi - 1);
        assert_eq!(
            px_active.pixel(x, y_bot),
            px_plain.pixel(x, y_bot),
            "edge/origin tick at {at} must be skipped (x={x}, y={y_bot})"
        );
    }

    // 3. Interior decimated ticks (e.g. 0.75) DO render crisply along the bottom edge, and every
    //    notch is pixel-snapped to exact 2 device pixels wide at 2x (zero 3-px subpixel smear!).
    let x_q = (r.x + 0.75 * r.w - 0.5).round() as u32;
    assert_ne!(
        px_active.pixel(x_q, y_bot),
        px_plain.pixel(x_q, y_bot),
        "interior snap tick at 0.75 must render cleanly along bottom edge"
    );

    let (r2, px_plain_2x, px_active_2x) = {
        let render_2x = |ticks: Option<(&[f32], bool)>| {
            let mut raw = 0.35_f32;
            let mut build = |ui: &mut Ui| {
                let mut v = Ranged::new("b2", &mut raw, 0.0..=1.0);
                let mut c = bar_slider(&mut v).label("Mix").spread();
                if let Some((at, active)) = ticks {
                    c = c.snap_ticks(at, active);
                }
                col([c.el(ui, &t).w(116.0)]).pad(16.0).w(200.0).h(80.0)
            };
            let mut h = Host::new(&mut build);
            (h.bench.rect("b2"), h.bench.render(2.0))
        };
        let (r2, p0) = render_2x(None);
        let (_, p1) = render_2x(Some((&ticks_25, true)));
        (r2, p0, p1)
    };
    let y2 = ((r2.y + r2.h) * 2.0 - 2.0) as u32;
    let mut run = 0u32;
    let mut notch_widths = Vec::new();
    for x in (r2.x * 2.0).ceil() as u32..(r2.x * 2.0 + r2.w * 2.0).floor() as u32 {
        if px_active_2x.pixel(x, y2) != px_plain_2x.pixel(x, y2) {
            run += 1;
        } else if run > 0 {
            notch_widths.push(run);
            run = 0;
        }
    }
    if run > 0 {
        notch_widths.push(run);
    }
    assert!(
        !notch_widths.is_empty() && notch_widths.iter().all(|&w| w == 2),
        "every bar notch must be exactly 2 device px wide at 2x (pixel-snapped): {notch_widths:?}"
    );

    // 4. >2 resting detents stay hidden at rest and reveal on hover.
    let detents_5 = [0.15_f32, 0.30, 0.50, 0.70, 0.85];
    let (_, px_uni_plain) = render_bar(false, None, false);
    let (_, px_uni_idle_5) = render_bar(false, Some((&detents_5, false)), false);
    let (_, px_uni_hov_plain) = render_bar(false, None, true);
    let (_, px_uni_hov_5) = render_bar(false, Some((&detents_5, false)), true);
    assert_eq!(
        px_uni_idle_5.data(),
        px_uni_plain.data(),
        ">2 resting detents must be suppressed on idle bar"
    );
    assert_ne!(
        px_uni_hov_5.data(),
        px_uni_hov_plain.data(),
        ">2 detents must reveal cleanly on hovered bar"
    );
}

#[test]
fn readout_mode_default_resets_spread_and_floating_on_drag() {
    let t = Tokens::studio();

    // 1. ReadoutMode::Default after ReadoutMode::Spread (or .spread()) resets spread cleanly
    //    so layout & scene commands match a plain non-spread bar identically.
    let render_scene = |mode_chain: u8| {
        let mut raw = 0.4_f32;
        let mut build = |ui: &mut Ui| {
            let mut v = Ranged::new("mix", &mut raw, 0.0..=100.0);
            let c = bar_slider(&mut v).label("Mix");
            let c = match mode_chain {
                0 => c,
                1 => c.readout_mode(ReadoutMode::Spread),
                2 => c
                    .readout_mode(ReadoutMode::Spread)
                    .readout_mode(ReadoutMode::Default),
                _ => c.spread().readout_mode(ReadoutMode::Default),
            };
            col([c.el(ui, &t)]).pad(20.0).w(240.0).h(120.0)
        };
        let h = Host::sized((240.0, 120.0), &mut build);
        format!("{:?}", h.bench.ui.scene().commands)
    };
    let plain = render_scene(0);
    let spread = render_scene(1);
    let reset_from_mode = render_scene(2);
    let reset_from_builder = render_scene(3);
    assert_ne!(plain, spread, "ReadoutMode::Spread must alter bar layout");
    assert_eq!(
        plain, reset_from_mode,
        "ReadoutMode::Default must reset ReadoutMode::Spread back to default"
    );
    assert_eq!(
        plain, reset_from_builder,
        "ReadoutMode::Default must reset .spread() back to default"
    );

    // 2. ReadoutMode::Default after ReadoutMode::FloatingOnDrag disables floating drag pill.
    let mut raw = 0.5_f32;
    let mut build = |ui: &mut Ui| {
        let mut v = Ranged::new("gain", &mut raw, 0.0..=100.0);
        col([bar_slider(&mut v)
            .label("Gain")
            .readout_mode(ReadoutMode::FloatingOnDrag)
            .readout_mode(ReadoutMode::Default)
            .el(ui, &t)])
        .pad(40.0)
        .w(280.0)
        .h(200.0)
    };
    let mut h = Host::sized((280.0, 200.0), &mut build);
    let p = h.centre("gain");
    h.press(p, &mut build);
    h.go(Vec2::new(p.x + 20.0, p.y), &mut build);
    assert!(
        h.bench.ui.rect("gain::drag_readout").is_none(),
        "ReadoutMode::Default must suppress FloatingOnDrag pill"
    );
    h.release(Vec2::new(p.x + 20.0, p.y), &mut build);
}
