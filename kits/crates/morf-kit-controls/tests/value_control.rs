//! The unified control, choices and batches, driven through a real `Ui`.

use morf::prelude::{El, Key, Ui, Vec2, col};
use morf_kit::testing::{Call, Host, Recorder};
use morf_kit::{ModReach, ModSpan, Ranged, Tokens, Tone};
use morf_kit_controls::{
    ControlFace, ControlSize, cell, choice, choice_value, control_grid, knob_row, option,
    param_strip, segmented, stepper, value,
};

const FACES: [ControlFace; 5] = [
    ControlFace::Knob,
    ControlFace::Slider,
    ControlFace::Fader,
    ControlFace::Pill,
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
        if face != ControlFace::Slider {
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

    for face in [ControlFace::Knob, ControlFace::Slider, ControlFace::Pill] {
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
