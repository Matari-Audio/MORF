//! The titled card, its header switches, keyed values and the vector symbols, on a real `Ui`.

use morf::prelude::{El, Key, Ui, block, col, row};
use morf_kit::testing::{Bench, Call, Host, Recorder};
use morf_kit::{Mark, Ranged, Symbol, Tokens, Tone, Value, Values, card, symbol};

const SYMBOLS: [Symbol; 11] = [
    Symbol::Power,
    Symbol::Minus,
    Symbol::Plus,
    Symbol::Check,
    Symbol::Left,
    Symbol::Right,
    Symbol::Down,
    Symbol::Undo,
    Symbol::Redo,
    Symbol::Sliders,
    Symbol::Cross,
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Part {
    Tone,
    Noise,
}

/// A bright body, so dimming it shows in the pixels.
fn body(t: &Tokens, id: &str) -> El {
    block(80.0, 30.0).fill(t.tone(Tone::Ink)).id(id)
}

fn luma(bench: &mut Bench, id: &str) -> u32 {
    let r = bench.rect(id);
    let px = bench.render(1.0);
    let [r, g, b, _] = morf_kit::testing::pixel(&px, r.x + r.w / 2.0, r.y + r.h / 2.0);
    u32::from(r) + u32::from(g) + u32::from(b)
}

#[test]
fn the_power_button_flips_a_param_in_one_gesture_and_dims_the_body() {
    let t = Tokens::studio();
    let mut on = Recorder::new("noise_on", 1.0);
    let mut flips = 0;
    let mut build = |ui: &mut Ui| {
        let shown = card("Noise")
            .power(&mut on)
            .body(body(&t, "body"))
            .show(ui, &t);
        flips += u32::from(shown.power_changed);
        col([shown.el]).pad(20.0)
    };
    let mut h = Host::new(&mut build);
    let lit = luma(&mut h.bench, "body");
    let p = h.centre("Noise::power");
    h.click(p, &mut build);
    let off = luma(&mut h.bench, "body");
    h.key(Key::Tab, "", &mut build);
    h.click(p, &mut build);
    let again = luma(&mut h.bench, "body");
    drop(build);
    assert!(off < lit, "off {off} is dimmer than on {lit}");
    assert_eq!(lit, again);
    assert_eq!((flips, on.norm), (2, 1.0));
    assert!(on.bracketed());
    assert_eq!(on.count(|c| *c == Call::Begin), 2);
}

#[test]
fn a_bypass_is_a_power_switch_the_other_way_round() {
    let t = Tokens::studio();
    let mut bypassed = false;
    let mut build = |ui: &mut Ui| {
        let el = card("Fx")
            .bypass(&mut bypassed)
            .body(body(&t, "body"))
            .el(ui, &t);
        col([el]).pad(20.0)
    };
    let mut h = Host::new(&mut build);
    let live = luma(&mut h.bench, "body");
    let p = h.centre("Fx::power");
    h.click(p, &mut build);
    let dimmed = luma(&mut h.bench, "body");
    drop(build);
    assert!(bypassed);
    assert!(dimmed < live);
}

#[test]
fn solo_moves_between_cards_and_dims_the_others() {
    let t = Tokens::studio();
    let mut solo = None;
    let mut seen = Vec::new();
    let mut build = |ui: &mut Ui| {
        let cards = [("A", Part::Tone, "a"), ("B", Part::Noise, "b")].map(|(name, part, id)| {
            card(name)
                .solo(&mut solo, part)
                .body(body(&t, id))
                .el(ui, &t)
        });
        seen.push(solo);
        row(cards).gap(10.0).pad(20.0)
    };
    let mut h = Host::new(&mut build);
    let full = luma(&mut h.bench, "a");
    let (a, b) = (h.centre("A::solo"), h.centre("B::solo"));
    h.click(b, &mut build);
    h.click(a, &mut build);
    // The other card is built after the click it lost to, so one more frame shows it dimmed.
    h.go(a, &mut build);
    // One level per channel: the solo dot shifts the pixels under the probe.
    assert!(luma(&mut h.bench, "a").abs_diff(full) <= 3);
    assert!(luma(&mut h.bench, "b") < full * 3 / 4);
    h.click(a, &mut build);
    h.go(a, &mut build);
    assert!(luma(&mut h.bench, "b").abs_diff(full) <= 3);
    drop(build);
    seen.dedup();
    assert_eq!(seen, [None, Some(Part::Noise), Some(Part::Tone), None]);
}

#[test]
fn a_card_puts_extras_after_the_title_and_trailing_at_the_end() {
    let t = Tokens::studio();
    let mut on = true;
    let mark = |id: &str| block(10.0, 10.0).id(id);
    let mut build = |ui: &mut Ui| {
        card("Osc")
            .accent(Tone::Success)
            .power(&mut on)
            .trailing(mark("end"))
            .header_extra(mark("extra"))
            .rows([mark("one"), mark("two")])
            .el(ui, &t)
            .w(300.0)
    };
    let h = Host::new(&mut build);
    let at = |id| h.bench.rect(id);
    let (card, power, extra, end) = (at("Osc"), at("Osc::power"), at("extra"), at("end"));
    assert!(card.x < power.x && power.x + power.w <= extra.x && extra.x + extra.w < end.x);
    assert!(end.x + end.w <= card.x + card.w);
    assert!((card.x + card.w - (end.x + end.w) - (power.x - card.x)).abs() < 1.0);
    assert!(at("one").y >= extra.y + extra.h && at("two").y > at("one").y);
}

#[test]
fn a_narrow_card_wraps_its_header_instead_of_squeezing_it() {
    let t = Tokens::studio();
    let mut on = true;
    let mut show = |width: f32| {
        let mut build = |ui: &mut Ui| {
            let wide = |id: &str| block(90.0, 20.0).fixed().id(id);
            let el = card("Osc")
                .power(&mut on)
                .header_extra(wide("extra"))
                .trailing(wide("end"));
            col([el.el(ui, &t).w(width)])
        };
        let h = Host::new(&mut build);
        ["Osc", "Osc::power", "extra", "end"].map(|id| h.bench.rect(id))
    };
    let [_, power, _, end] = show(380.0);
    assert!((end.y + end.h / 2.0 - power.y - power.h / 2.0).abs() < 1.0);
    let [all, narrow_power, extra, end] = show(230.0);
    assert_eq!(narrow_power.w, power.w);
    assert!(end.y >= extra.y + extra.h, "{end:?} is under {extra:?}");
    assert!(all.y + all.h >= end.y + end.h);
}

#[test]
fn a_ranged_value_reads_back_its_own_text() {
    for (range, unit) in [
        (-60.0..=12.0, " dB"),
        (20.0..=20_000.0, "Hz"),
        (0.0..=1.0, ""),
    ] {
        let (lo, hi) = (*range.start(), *range.end());
        for share in [0.0, 0.25, 0.8, 1.0] {
            let mut plain = lo + (hi - lo) * share;
            let v = Ranged::new("v", &mut plain, range.clone()).unit(unit);
            let back = v.parse(&v.text()).expect("its own text parses");
            // The text keeps one decimal.
            let slack = 0.051 / f64::from(hi - lo);
            assert!((back - v.norm()).abs() <= slack, "{} -> {back}", v.text());
        }
        let mut plain = lo;
        let v = Ranged::new("v", &mut plain, range).unit(unit);
        for bad in ["", "loud", "nan", "inf", "1 2"] {
            assert_eq!(v.parse(bad), None, "{bad:?}");
        }
    }
}

#[test]
fn a_slice_of_values_is_addressed_by_index() {
    let mut all = [Recorder::new("a", 0.1), Recorder::new("b", 0.2)];
    for (i, want) in [0.1, 0.2].into_iter().enumerate() {
        assert_eq!(all.value(i).norm(), want);
    }
    morf_kit::commit(&mut all.value(1), 0.9);
    assert_eq!((all[0].norm, all[1].norm), (0.1, 0.9));
    assert!(all[1].bracketed());
}

#[test]
fn every_symbol_draws_its_own_picture_inside_its_box() {
    let t = Tokens::studio();
    let mut pictures = Vec::new();
    for s in SYMBOLS {
        let mut bench = Bench::new((60.0, 60.0));
        bench.frame(morf::prelude::Input::default(), &mut |_| {
            col([symbol(&t, s, t.tone(Tone::Ink)).id("s")]).pad(20.0)
        });
        let (r, px) = (bench.rect("s"), bench.render(4.0));
        let mut inside = Vec::new();
        for y in 0..px.height() {
            for x in 0..px.width() {
                if px.pixel(x, y)[0] < 128 {
                    continue;
                }
                let (lx, ly) = (x as f32 / 4.0, y as f32 / 4.0);
                assert!(
                    lx >= r.x - 0.5 && lx <= r.x + r.w && ly >= r.y - 0.5 && ly <= r.y + r.h,
                    "{s:?} spills at {lx},{ly}"
                );
                inside.push((x, y));
            }
        }
        assert!(!inside.is_empty(), "{s:?} is blank");
        assert!(!pictures.contains(&inside), "{s:?} looks like another");
        pictures.push(inside);
        assert_eq!(Mark::from(s), Mark::Symbol(s));
    }
}
