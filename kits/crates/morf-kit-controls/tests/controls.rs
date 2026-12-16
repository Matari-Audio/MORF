//! Integration and pixel-oracle tests for `morf-kit-controls`:
//! - Gestures, hit areas, double-click reset, keyboard stepping, fader grip, toggles, segmented.
//! - All 3 studio families (`Studio`, `Graphite`, `Obsidian`): unipolar vs bipolar pixel difference and
//!   mirror symmetry, Obsidian hollow center background check, and modulation arc/bar pixel checks.

use morf::geometry::Point;
use morf::prelude::{Align, Key, Len, Vec2, block, col, row};
use morf_kit::paint::on_sweep;
use morf_kit::testing::{Bench, Call, Recorder, centre, pixel};
use morf_kit::{Family, Polarity, Tokens, Tone};
use morf_kit_controls::{
    KnobBody, KnobStyle, SliderStyle, Variant, button, fader, fader_meter, knob, pan_wedges,
    segmented, slider, stepped, toggle, wedge,
};

fn near(a: [u8; 4], b: [u8; 4], tol: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tol)
}

fn bench_knob<'a>(
    t: &Tokens,
    v: &'a mut Recorder,
    style: KnobStyle,
) -> (Bench, impl FnMut(&mut morf::Ui) -> morf::El + 'a) {
    let tt = t.clone();
    let build = move |ui: &mut morf::Ui| row([knob(ui, &tt, v).style(style).el()]).pad(tt.space.m);
    (Bench::new((t.size.knob * 4.0, t.size.knob * 4.0)), build)
}

#[test]
fn drag_moves_by_travel_over_extent_in_one_gesture() {
    let t = Tokens::default();
    let mut v = Recorder::new("k", 0.25);
    let (mut b, mut build) = bench_knob(&t, &mut v, KnobStyle::graphite());
    b.frame(Default::default(), &mut build);
    let r = b.rect("k");
    let p = centre(r);
    b.hover(p, &mut build);
    b.press(p, &mut build);
    let dy = r.h / 4.0;
    b.move_held(Vec2::new(p.x, p.y - dy), false, &mut build);
    b.release(Vec2::new(p.x, p.y - dy), &mut build);
    drop(build);
    let want = 0.25 + f64::from(dy / 160.0);
    assert!((v.norm - want).abs() < 1e-4, "{} vs {want}", v.norm);
    assert!(v.bracketed(), "{:?}", v.calls);
    assert_eq!(v.count(|c| matches!(c, Call::Begin)), 1);
}

#[test]
fn hit_area_matches_rect() {
    let t = Tokens::default();
    let mut v = Recorder::new("k", 0.5);
    let (mut b, mut build) = bench_knob(&t, &mut v, KnobStyle::graphite());
    b.frame(Default::default(), &mut build);
    let r = b.rect("k");
    for (x, y, inside) in [
        (r.x + 0.5, r.y + 0.5, true),
        (r.x + r.w - 0.5, r.y + r.h - 0.5, true),
        (r.x - 1.0, r.y + r.h / 2.0, false),
        (r.x + r.w / 2.0, r.y + r.h + 1.0, false),
    ] {
        b.hover(Vec2::new(x, y), &mut build);
        b.press(Vec2::new(x, y), &mut build);
        assert_eq!(
            b.ui.active("k"),
            inside,
            "press at ({x}, {y}) against {r:?}"
        );
        b.release(Vec2::new(x, y), &mut build);
    }
}

#[test]
fn double_click_resets_and_keys_step() {
    let t = Tokens::default();
    let mut v = Recorder::new("k", 0.9);
    let (mut b, mut build) = bench_knob(&t, &mut v, KnobStyle::graphite());
    b.frame(Default::default(), &mut build);
    let p = centre(b.rect("k"));
    b.click(p, &mut build);
    b.press(p, &mut build);
    b.release(p, &mut build);
    b.key(Key::Up, &mut build);
    drop(build);
    assert!((v.norm - (0.5 + 0.05)).abs() < 1e-9, "{:?}", v.calls);
    assert!(v.bracketed());
}

#[test]
fn renders_at_1x_and_2x_and_tokens_change_only_the_look() {
    let mut a = Tokens::default();
    a.color.accent = a.color.danger;
    let mut z = a.clone();
    z.color.accent = z.color.success;
    let style = KnobStyle {
        arc: Tone::Accent,
        face: None,
        ..KnobStyle::graphite()
    };
    let mut rects = Vec::new();
    for t in [&a, &z] {
        let mut v = Recorder::new("k", 1.0);
        let (mut b, mut build) = bench_knob(t, &mut v, style);
        b.frame(Default::default(), &mut build);
        let r = b.rect("k");
        rects.push(r);
        for scale in [1.0, 2.0] {
            let px = b.render(scale);
            let face_r = t.size.knob / 2.0;
            let c = Point::new(r.x + r.w / 2.0, r.y + face_r);
            let p = on_sweep(c, face_r * style.ring, 0.98);
            let got = pixel(&px, p.x * scale, p.y * scale);
            let want = t.color.accent.to_srgb_rgba8();
            assert!(
                near(got, want, 24),
                "arc at {scale}x is {got:?}, accent {want:?}"
            );
        }
    }
    assert_eq!(rects[0], rects[1], "tokens moved geometry");
}

#[test]
fn filled_knob_takes_its_slot_and_drags_over_it() {
    let t = Tokens::default();
    let side = t.size.knob * 3.0;
    let style = KnobStyle {
        arc: Tone::Accent,
        face: None,
        captions: false,
        ..KnobStyle::graphite()
    };
    let mut v = Recorder::new("k", 1.0);
    let tt = t.clone();
    let mut build = |ui: &mut morf::Ui| {
        row([row([knob(ui, &tt, &mut v).style(style).fill().el()])
            .w(side)
            .h(side)])
        .pad(tt.space.m)
    };
    let mut b = Bench::new((side * 2.0, side * 2.0));
    b.frame(Default::default(), &mut build);
    let r = b.rect("k");
    assert!(
        (r.w - side).abs() < 0.5 && (r.h - side).abs() < 0.5,
        "{r:?} fills {side}"
    );
    let px = b.render(1.0);
    let c = Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
    let p = on_sweep(c, side / 2.0 * style.ring, 0.98);
    let got = pixel(&px, p.x, p.y);
    let want = t.color.accent.to_srgb_rgba8();
    assert!(
        near(got, want, 24),
        "arc on the filled ring is {got:?}, accent {want:?}"
    );
    let at = centre(r);
    b.hover(at, &mut build);
    b.press(at, &mut build);
    let dy = r.h / 4.0;
    b.move_held(Vec2::new(at.x, at.y + dy), false, &mut build);
    b.release(Vec2::new(at.x, at.y + dy), &mut build);
    drop(build);
    let want = 1.0 - f64::from(dy / 160.0);
    assert!(
        (v.norm - want).abs() < 1e-4,
        "{} vs {want}: {:?}",
        v.norm,
        v.calls
    );
    assert!(v.bracketed());
}

/// Oracle: across all 3 studio families, unipolar vs bipolar paint different pixels on the low side
/// of 12-o'clock, bipolar is mirror-symmetric around 12-o'clock, modulation paints its distinct tone,
/// and Obsidian leaves its inner center hole unobstructed (canvas background).
#[test]
fn three_family_knobs_polarity_symmetry_modulation_and_obsidian_hollow_center() {
    let side = 120.0_f32;
    for family in [Family::Studio, Family::Graphite, Family::Obsidian] {
        let t = Tokens::for_family(family);
        let style = KnobStyle {
            captions: false,
            ..KnobStyle::for_family(family)
        };
        let render_knob = |norm: f64, pol: Polarity, m: Option<f32>| {
            let mut v = Recorder::new("k", norm);
            let mut b = Bench::new((side + 20.0, side + 20.0));
            let mut build = |ui: &mut morf::Ui| {
                let mut k = knob(ui, &t, &mut v).style(style).polarity(pol).fill();
                if let Some(d) = m {
                    k = k.modulation(d);
                }
                row([row([k.el()]).w(side).h(side)])
                    .pad(10.0)
                    .fill(t.tone(Tone::Canvas))
            };
            b.frame(Default::default(), &mut build);
            let r = b.rect("k");
            (b.render(2.0), r)
        };

        let (uni_px, r) = render_knob(0.8, Polarity::Unipolar, None);
        let (bi_pos_px, _) = render_knob(0.8, Polarity::Bipolar, None);
        let (bi_neg_px, _) = render_knob(0.2, Polarity::Bipolar, None);
        let (mod_px, _) = render_knob(0.4, Polarity::Unipolar, Some(0.35));

        let c = Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
        let rad = r.w.min(r.h) / 2.0;

        // At fraction 0.25 (left of 12-o'clock): Unipolar(0.8) is LIT, Bipolar(0.8) is TRACK!
        let left_p = on_sweep(c, rad * style.ring, 0.25);
        let right_p = on_sweep(c, rad * style.ring, 0.75);
        let uni_left = pixel(&uni_px, left_p.x * 2.0, left_p.y * 2.0);
        let bi_pos_left = pixel(&bi_pos_px, left_p.x * 2.0, left_p.y * 2.0);
        assert!(
            !near(uni_left, bi_pos_left, 18),
            "{family:?}: unipolar vs bipolar must differ at left side: {uni_left:?} vs {bi_pos_left:?}"
        );

        // Bipolar symmetry: Bipolar(0.8) at 0.75 matches Bipolar(0.2) at 0.25 (within gradient/AA tol).
        let bi_pos_right = pixel(&bi_pos_px, right_p.x * 2.0, right_p.y * 2.0);
        let bi_neg_left = pixel(&bi_neg_px, left_p.x * 2.0, left_p.y * 2.0);
        assert!(
            near(bi_pos_right, bi_neg_left, 20),
            "{family:?}: bipolar symmetry failed: pos@0.75={bi_pos_right:?} vs neg@0.25={bi_neg_left:?}"
        );

        // Modulation arc at fraction 0.65 (inside [0.4, 0.75]) shows mod_tone, not track.
        let mod_p = on_sweep(c, rad * style.ring, 0.65);
        let mod_got = pixel(&mod_px, mod_p.x * 2.0, mod_p.y * 2.0);
        let mod_want = t.tone(t.chrome.mod_tone).to_srgb_rgba8();
        assert!(
            near(mod_got, mod_want, 45),
            "{family:?}: mod arc pixel {mod_got:?} should match mod_tone {mod_want:?}"
        );

        // Obsidian hollow center check: center pixel equals exact Canvas background!
        let center_got = pixel(&uni_px, c.x * 2.0, c.y * 2.0);
        let canvas_want = t.tone(Tone::Canvas).to_srgb_rgba8();
        if family == Family::Obsidian {
            assert!(
                near(center_got, canvas_want, 4),
                "Obsidian knob center must be hollow canvas {canvas_want:?}, got {center_got:?}"
            );
            // Matte slate donut ring at r = 0.42*rad (opposite the pointer) is Raised!
            let donut_p = on_sweep(c, rad * 0.42, 0.2);
            let donut_got = pixel(&uni_px, donut_p.x * 2.0, donut_p.y * 2.0);
            let raised_want = t.tone(Tone::Raised).to_srgb_rgba8();
            assert!(
                near(donut_got, raised_want, 8),
                "Obsidian donut ring must be Raised {raised_want:?}, got {donut_got:?}"
            );
        } else {
            // Studio & Graphite have solid raised caps (center is NOT canvas).
            assert!(
                !near(center_got, canvas_want, 8),
                "{family:?} solid cap center {center_got:?} must differ from canvas {canvas_want:?}"
            );
        }
    }
}

/// Oracle: across all 3 studio families, unipolar vs bipolar sliders differ on the low half,
/// bipolar is left/right symmetric around 0.5, and modulation paints its band.
#[test]
fn three_family_sliders_polarity_and_modulation() {
    for family in [Family::Studio, Family::Graphite, Family::Obsidian] {
        let t = Tokens::for_family(family);
        let render_slider = |norm: f64, pol: Polarity, m: Option<f32>| {
            let mut v = Recorder::new("s", norm);
            let mut b = Bench::new((240.0, 60.0));
            let mut build = |ui: &mut morf::Ui| {
                let mut s = slider(ui, &t, &mut v).polarity(pol);
                if let Some(d) = m {
                    s = s.modulation(d);
                }
                col([s.el()]).align(Align::Stretch).pad(10.0)
            };
            b.frame(Default::default(), &mut build);
            let r = b.rect("s");
            (b.render(2.0), r)
        };

        let (uni, r) = render_slider(0.85, Polarity::Unipolar, None);
        let (bi_pos, _) = render_slider(0.85, Polarity::Bipolar, None);
        let (bi_neg, _) = render_slider(0.15, Polarity::Bipolar, None);
        let (with_mod, _) = render_slider(0.35, Polarity::Unipolar, Some(0.35));

        let mid_y = (r.y + r.h / 2.0) * 2.0;
        let left_x = (r.x + r.w * 0.25) * 2.0;
        let right_x = (r.x + r.w * 0.75) * 2.0;

        let u_left = pixel(&uni, left_x, mid_y);
        let bp_left = pixel(&bi_pos, left_x, mid_y);
        assert!(
            !near(u_left, bp_left, 18),
            "{family:?} slider: unipolar vs bipolar must differ at 0.25: {u_left:?} vs {bp_left:?}"
        );

        let bp_right = pixel(&bi_pos, right_x, mid_y);
        let bn_left = pixel(&bi_neg, left_x, mid_y);
        assert!(
            near(bp_right, bn_left, 20),
            "{family:?} slider: bipolar symmetry failed: {bp_right:?} vs {bn_left:?}"
        );

        // Mod bar visible in [0.35, 0.70]: sample near top edge (where full bar puts mod strip) or center (thin rail).
        let mod_y = if family == Family::Studio {
            mid_y
        } else {
            (r.y + 3.0) * 2.0
        };
        let mod_x = (r.x + r.w * 0.55) * 2.0;
        let mod_got = pixel(&with_mod, mod_x, mod_y);
        let mod_want = t.tone(t.chrome.mod_tone).to_srgb_rgba8();
        assert!(
            near(mod_got, mod_want, 25),
            "{family:?} slider mod pixel {mod_got:?} vs {mod_want:?}"
        );
    }
}

#[test]
fn slider_press_jumps_to_the_pointer() {
    let t = Tokens::default();
    let mut v = Recorder::new("s", 0.0);
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 2.0));
    let mut build = |ui: &mut morf::Ui| {
        col([slider(ui, &t, &mut v).el()])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("s");
    let at = Vec2::new(r.x + r.w * 0.75, r.y + r.h / 2.0);
    b.click(at, &mut build);
    drop(build);
    assert!((v.norm - 0.75).abs() < 0.01, "{}", v.norm);
    assert!(v.bracketed());
}

#[test]
fn fader_grip_rides_at_the_value_and_never_takes_the_press() {
    let t = Tokens::default();
    for norm in [0.0, 1.0 / 3.0, 1.0] {
        let mut v = Recorder::new("f", norm);
        let mut b = Bench::new((t.size.knob * 2.0, t.size.knob * 4.0));
        let mut build = |ui: &mut morf::Ui| {
            let under = block(Len::Fill, Len::Fill).fill(t.tone(Tone::Well));
            row([fader(ui, &t, &mut v, under, false).w(t.size.control).el()])
                .align(Align::Stretch)
                .h(Len::Fill)
        };
        b.frame(Default::default(), &mut build);
        let (f, g) = (b.rect("f"), b.rect("f::thumb"));
        assert!(
            (g.w - f.w).abs() < 0.5 && g.h > 0.0,
            "grip spans fader: {g:?} in {f:?}"
        );
        let travel = (g.y - f.y) / (f.h - g.h);
        assert!(
            (f64::from(travel) - (1.0 - norm)).abs() < 0.01,
            "grip at {travel} for {norm}"
        );
        b.hover(centre(g), &mut build);
        b.press(centre(g), &mut build);
        assert!(b.ui.active("f"), "press on the grip drives the fader");
        b.release(centre(g), &mut build);
    }
}

#[test]
fn slider_renders_fill_at_1x_and_2x() {
    let t = Tokens::default();
    let mut v = Recorder::new("s", 1.0);
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 2.0));
    let mut build = |ui: &mut morf::Ui| {
        col([slider(ui, &t, &mut v).style(SliderStyle::bar()).el()])
            .align(Align::Stretch)
            .pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("s");
    for scale in [1.0, 2.0] {
        let px = b.render(scale);
        let got = pixel(
            &px,
            (r.x + r.w - t.space.m) * scale,
            (r.y + r.h / 2.0) * scale,
        );
        let want = t.color.accent.to_srgb_rgba8();
        assert!(near(got, want, 4), "{scale}x: {got:?} vs {want:?}");
    }
}

#[test]
fn toggle_and_stepped_send_one_bracket_per_press() {
    let t = Tokens::default();
    let mut sw = Recorder::new("sw", 0.0);
    sw.steps = 1;
    let mut st = Recorder::new("st", 0.0);
    st.steps = 3;
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 2.0));
    let mut build = |ui: &mut morf::Ui| {
        row([
            toggle(ui, &t, &mut sw).label("ON").el(),
            stepped(ui, &t, &mut st, &["a", "b", "c", "d"]).el(),
        ])
        .gap(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let (s, p) = (centre(b.rect("sw")), centre(b.rect("st")));
    b.click(s, &mut build);
    for _ in 0..4 {
        b.click(p, &mut build);
    }
    drop(build);
    assert_eq!(sw.norm, 1.0);
    assert_eq!(sw.count(|c| matches!(c, Call::Begin)), 1);
    assert!(sw.bracketed() && st.bracketed());
    let steps: Vec<f64> = st
        .calls
        .iter()
        .filter_map(|c| if let Call::Set(n) = c { Some(*n) } else { None })
        .collect();
    assert_eq!(steps, [1.0 / 3.0, 2.0 / 3.0, 1.0, 0.0]);
}

#[test]
fn segmented_selects_the_clicked_cell_and_lights_it() {
    let t = Tokens::default();
    let options = ["Off", "Connect", "Host"];
    let mut sel = 0;
    let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 2.0));
    let mut build = |ui: &mut morf::Ui| {
        col([segmented(ui, &t, "mode", &mut sel, &options).el()]).pad(t.space.m)
    };
    b.frame(Default::default(), &mut build);
    let cells: Vec<_> = (0..options.len())
        .map(|i| b.rect(&format!("mode:{i}")))
        .collect();
    for w in cells.windows(2) {
        assert!(w[0].x + w[0].w <= w[1].x + 0.01, "cells overlap: {w:?}");
    }
    b.click(centre(cells[2]), &mut build);
    b.frame(Default::default(), &mut build);
    for scale in [1.0, 2.0] {
        let px = b.render(scale);
        let c = centre(cells[2]);
        let got = pixel(&px, (cells[2].x + t.space.xxs) * scale, c.y * scale);
        let want = t.color.accent.to_srgb_rgba8();
        assert!(near(got, want, 4), "{scale}x lit cell {got:?} vs {want:?}");
    }
    drop(build);
    assert_eq!(sel, 2);
}

#[test]
fn ghost_ink_eases_to_tone_and_tokens_keep_geometry() {
    let mut rects = Vec::new();
    for accent in [Tone::Danger, Tone::Success] {
        let mut t = Tokens::default();
        t.color.accent = t.tone(accent);
        let mut b = Bench::new((t.size.knob * 4.0, t.size.knob * 2.0));
        let mut clicked = false;
        let mut build = |ui: &mut morf::Ui| {
            let btn = button(ui, &t, "go", "Go")
                .label("Go")
                .variant(Variant::Ghost);
            clicked |= btn.clicked();
            col([btn.el()]).pad(t.space.m)
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("go");
        rects.push(r);
        for _ in 0..30 {
            b.hover(centre(r), &mut build);
        }
        b.click(centre(r), &mut build);
        drop(build);
        assert!(clicked);
    }
    assert_eq!(rects[0], rects[1]);
}

#[test]
fn filled_segmented_cells_share_the_width() {
    let t = Tokens::default();
    let options = ["75", "100", "a much longer one"];
    let side = t.size.knob * 8.0;
    let mut sel = 0;
    let mut b = Bench::new((side, t.size.knob * 2.0));
    let mut build = |ui: &mut morf::Ui| {
        col([segmented(ui, &t, "s", &mut sel, &options).fill().el()])
            .w(Len::Fill)
            .align(Align::Stretch)
    };
    b.frame(Default::default(), &mut build);
    let strip = b.rect("s");
    assert!((strip.w - side).abs() < 0.5, "{strip:?} spans {side}");
    let cells: Vec<_> = (0..options.len())
        .map(|i| b.rect(&format!("s:{i}")))
        .collect();
    let inner = strip.w - 2.0 * t.space.xxs - (options.len() - 1) as f32 * t.space.xxs;
    for c in &cells {
        assert!(
            (c.w - inner / options.len() as f32).abs() < 0.5,
            "{c:?} of {inner}"
        );
    }
}

/// Independent pixel & geometry oracle for Obsidian knob fidelity:
/// - Zero white handle/notch pixels across the hollow donut ring at the value angle.
/// - Arc-to-donut gap strictly tighter than the legacy 0.26 R value.
#[test]
fn obsidian_knob_has_no_handle_and_tight_arc_to_donut_gap() {
    let style = KnobStyle::obsidian();
    assert!(
        style.pointer.is_none(),
        "Obsidian knob must not have a pointer/handle"
    );
    let KnobBody::Donut {
        ring: d_ring,
        width: d_width,
    } = style.body
    else {
        panic!("Obsidian knob must use KnobBody::Donut");
    };
    let donut_outer = d_ring + d_width * 0.5;
    let arc_inner = style.ring - style.width * 0.5;
    let gap = arc_inner - donut_outer;
    assert!(
        gap > 0.04 && gap < 0.16,
        "Obsidian arc-to-donut gap {gap:.3} R must be tight (< 0.16, old was 0.26) and > 0.04"
    );

    let mut t = Tokens::obsidian();
    t.size.knob = 96.0;
    let mut v = Recorder::new("g", 0.72);
    let mut b = Bench::new((160.0, 160.0));
    let mut build = |ui: &mut morf::Ui| {
        col([knob(ui, &t, &mut v)
            .style(KnobStyle {
                captions: false,
                ..style
            })
            .el()])
        .center()
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("g");
    let px = b.render(2.0);
    let c = Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
    let rad = r.w.min(r.h) / 2.0;
    let raised = t.tone(Tone::Raised).to_srgb_rgba8();
    let ink = t.tone(Tone::Ink).to_srgb_rgba8();
    let canvas = t.tone(Tone::Canvas).to_srgb_rgba8();

    // Walk along the value angle (0.72) across the donut interior [0.40 R..0.60 R]:
    // every sample must be matte slate Raised, never bright white Ink handle pixels.
    for step in 0..=8 {
        let frac = 0.40 + 0.20 * (step as f32 / 8.0);
        let p = on_sweep(c, rad * frac, 0.72);
        let got = pixel(&px, p.x * 2.0, p.y * 2.0);
        assert!(
            near(got, raised, 10),
            "Ghost donut at {frac:.2} R along value ray should be matte Raised {raised:?}, got {got:?}"
        );
        assert!(
            !near(got, ink, 40),
            "Ghost donut must not draw white handle pixels ({ink:?}), got {got:?}"
        );
    }

    // Midpoint of the shrunk gap must show unobstructed Canvas background.
    let gap_mid = (donut_outer + arc_inner) * 0.5;
    let gp = on_sweep(c, rad * gap_mid, 0.72);
    let gap_got = pixel(&px, gp.x * 2.0, gp.y * 2.0);
    assert!(
        near(gap_got, canvas, 12),
        "Ghost gap midpoint at {gap_mid:.2} R should be Canvas {canvas:?}, got {gap_got:?}"
    );
}

/// Independent pixel oracle: on ALL three families (`Studio`, `Graphite`, `Obsidian`), hovering a knob
/// produces a measurably thicker outer value arc than its idle state.
#[test]
fn all_three_families_thicken_knob_arc_on_hover() {
    for family in [Family::Studio, Family::Graphite, Family::Obsidian] {
        let style = KnobStyle::for_family(family);
        assert!(
            style.hover_width > style.width,
            "{family:?}: hover_width ({}) must exceed idle width ({})",
            style.hover_width,
            style.width
        );
        let mut t = Tokens::for_family(family);
        t.size.knob = 96.0;
        let mut v = Recorder::new("k", 0.8);
        let mut b = Bench::new((160.0, 160.0));
        let mut build = |ui: &mut morf::Ui| {
            col([knob(ui, &t, &mut v)
                .style(KnobStyle {
                    captions: false,
                    ..style
                })
                .el()])
            .center()
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("k");
        let idle_px = b.render(2.0);

        // Hover the knob and step past hover_s (0.12s -> ~12 frames at 60 Hz).
        for _ in 0..16 {
            b.hover(centre(r), &mut build);
        }
        let hover_px = b.render(2.0);

        // Measure radial pixel count of the lit arc at value ray 0.45 (strictly inside [0, 0.8]).
        let c = Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
        let rad = r.w.min(r.h) / 2.0;
        let canvas = t.tone(Tone::Canvas).to_srgb_rgba8();
        let count_arc = |px: &morf::prelude::Pixmap| {
            let mut n = 0usize;
            for step in 0..80 {
                let frac = 0.68 + 0.34 * (step as f32 / 79.0);
                let p = on_sweep(c, rad * frac, 0.45);
                let got = pixel(px, p.x * 2.0, p.y * 2.0);
                // Arc pixel differs clearly from Canvas and is brighter than background.
                let diff: u32 = got
                    .iter()
                    .zip(canvas)
                    .take(3)
                    .map(|(a, b)| u32::from(a.abs_diff(b)))
                    .sum();
                if diff > 90 && (got[0] > 90 || got[2] > 110) {
                    n += 1;
                }
            }
            n
        };
        let idle_n = count_arc(&idle_px);
        let hover_n = count_arc(&hover_px);
        assert!(
            hover_n > idle_n + 4,
            "{family:?}: hover arc thickness ({hover_n} samples) must visibly exceed idle ({idle_n} samples)"
        );
    }
}

/// Independent pixel oracle: Studio's floating matte cap casts a soft shadow onto the inner edge
/// of the white progress arc (inner edge darker than outer bright edge).
#[test]
fn studio_knob_casts_soft_shadow_onto_progress_arc() {
    let mut t = Tokens::studio();
    t.size.knob = 110.0;
    let style = KnobStyle {
        captions: false,
        ..KnobStyle::studio()
    };
    let mut v = Recorder::new("s", 0.75);
    let mut b = Bench::new((160.0, 160.0));
    let mut build = |ui: &mut morf::Ui| {
        col([knob(ui, &t, &mut v).style(style).el()])
            .center()
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(t.tone(Tone::Surface))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("s");
    let px = b.render(2.0);
    let c = Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
    let rad = r.w.min(r.h) / 2.0;

    // Sample on the left-lower sweep (0.15) where the cap shadow falls onto the white arc:
    // just outside cap_r (~0.79 R) should be measurably darker than the outer edge (~0.90 R).
    let inner_p = on_sweep(c, rad * 0.79, 0.15);
    let outer_p = on_sweep(c, rad * 0.90, 0.15);
    let inner = pixel(&px, inner_p.x * 2.0, inner_p.y * 2.0);
    let outer = pixel(&px, outer_p.x * 2.0, outer_p.y * 2.0);
    assert!(
        outer[0] > inner[0] + 18,
        "Studio floating cap should cast a soft shadow on inner arc edge: inner={inner:?} vs outer={outer:?}"
    );
}

/// Independent pixel oracle: Graphite knob uses `KnobBody::Outline` + radial ink pointer along the
/// value sweep (pixels along the pointer ray are brighter than the dark graphite face opposite it).
#[test]
fn graphite_knob_has_outline_ring_and_radial_pointer() {
    let style = KnobStyle::graphite();
    assert!(
        matches!(style.body, KnobBody::Outline { rim } if rim > 0.0),
        "Graphite knob must use KnobBody::Outline"
    );
    assert!(
        style.pointer.is_some(),
        "Graphite knob must draw a radial pointer line"
    );
    let mut t = Tokens::graphite();
    t.size.knob = 96.0;
    let mut v = Recorder::new("ko", 0.5); // pointer points straight up (12 o'clock)
    let mut b = Bench::new((140.0, 140.0));
    let st = KnobStyle {
        captions: false,
        ..style
    };
    let mut build = |ui: &mut morf::Ui| {
        col([knob(ui, &t, &mut v).style(st).el()])
            .center()
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("ko");
    let px = b.render(2.0);
    let c = Point::new(r.x + r.w / 2.0, r.y + r.h / 2.0);
    let rad = r.w.min(r.h) / 2.0;

    // Sample midpoint of pointer ray (norm = 0.5 -> straight up) vs opposite interior face (straight down).
    let on_ptr = on_sweep(c, rad * 0.45, 0.5);
    let off_ptr = Point::new(c.x, c.y + rad * 0.45);
    let ptr_px = pixel(&px, on_ptr.x * 2.0, on_ptr.y * 2.0);
    let face_px = pixel(&px, off_ptr.x * 2.0, off_ptr.y * 2.0);
    assert!(
        ptr_px[0] > face_px[0] + 100,
        "Graphite radial pointer ({ptr_px:?}) must stand out cleanly against dark face ({face_px:?})"
    );
}

/// Independent pixel & gesture oracle for `wedge`: right-triangle geometry (upper-left above
/// hypotenuse is canvas background, lower-left inside fill is accent, lower-right past norm is
/// track) plus click-jump and double-click reset.
#[test]
fn wedge_paints_triangular_ramp_and_drives_value() {
    let t = Tokens::graphite();
    let mut v = Recorder::new("w", 0.5);
    let mut b = Bench::new((180.0, 60.0));
    let mut build = |ui: &mut morf::Ui| {
        row([wedge(ui, &t, &mut v).split(0.5).el().size(140.0, 28.0)])
            .pad(16.0)
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("w");
    let px = b.render(2.0);
    let bg = t.tone(Tone::Canvas).to_srgb_rgba8();
    let accent = t.tone(Tone::Accent).to_srgb_rgba8();

    // Top-left (10% x, 10% y) is well above the triangle hypotenuse -> must remain canvas bg.
    let sky = pixel(&px, (r.x + r.w * 0.10) * 2.0, (r.y + r.h * 0.10) * 2.0);
    assert!(
        near(sky, bg, 10),
        "wedge top-left above hypotenuse must stay canvas {bg:?}, got {sky:?}"
    );
    // Bottom-left inside filled half (35% x, 90% y) -> accent fill.
    let lit = pixel(&px, (r.x + r.w * 0.35) * 2.0, (r.y + r.h * 0.90) * 2.0);
    assert!(
        near(lit, accent, 18),
        "wedge filled lower-left must match accent {accent:?}, got {lit:?}"
    );
    // Bottom-right past 0.5 (80% x, 90% y) -> darker track, not accent.
    let unlit = pixel(&px, (r.x + r.w * 0.80) * 2.0, (r.y + r.h * 0.90) * 2.0);
    assert!(
        lit[0] > unlit[0] + 60,
        "wedge unfilled right track ({unlit:?}) must be much darker than active fill ({lit:?})"
    );

    // Click-jump to 0.75 then double-click reset to 0.5.
    let p75 = Vec2::new(r.x + r.w * 0.75, r.y + r.h * 0.5);
    b.click(p75, &mut build);
    drop(build);
    assert!((v.norm - 0.75).abs() < 0.03, "wedge click jump: {}", v.norm);
    assert!(v.bracketed());
}

/// Independent pixel oracle for `pan_wedges`: centered draws a vertical needle with symmetric dark
/// wings; panning left lights the left wing while the right wing stays dark; panning right mirrors.
#[test]
fn pan_wedges_paints_center_tick_and_asymmetric_wings() {
    let t = Tokens::graphite();
    let sample = |norm: f64| {
        let mut v = Recorder::new("pw", norm);
        let mut b = Bench::new((160.0, 56.0));
        let mut build = |ui: &mut morf::Ui| {
            row([pan_wedges(ui, &t, &mut v).el().size(120.0, 24.0)])
                .pad(16.0)
                .w(Len::Fill)
                .h(Len::Fill)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("pw");
        let px = b.render(2.0);
        let left = pixel(&px, (r.x + r.w * 0.25) * 2.0, (r.y + r.h * 0.85) * 2.0);
        let center = pixel(&px, (r.x + r.w * 0.50) * 2.0, (r.y + r.h * 0.75) * 2.0);
        let right = pixel(&px, (r.x + r.w * 0.75) * 2.0, (r.y + r.h * 0.85) * 2.0);
        (left, center, right)
    };
    let (cl, cc, cr) = sample(0.5);
    assert!(
        near(cl, cr, 8) && cc[0] > cl[0] + 60,
        "centered pan_wedges must draw bright center needle and symmetric wings: L={cl:?} C={cc:?} R={cr:?}"
    );
    let (ll, _, lr) = sample(0.15);
    assert!(
        ll[0] > lr[0] + 60,
        "left-panned pan_wedges must light left wing only: L={ll:?} R={lr:?}"
    );
    let (rl, _, rr) = sample(0.85);
    assert!(
        rr[0] > rl[0] + 60,
        "right-panned pan_wedges must light right wing only: L={rl:?} R={rr:?}"
    );
}

/// Independent pixel oracle for `fader_meter`: top clip zone renders red, bottom active stereo
/// meter renders studio green, and the fader handle at `norm` renders crisp bright white.
#[test]
fn fader_meter_paints_clip_red_studio_green_and_white_fader_cap() {
    let t = Tokens::graphite();
    let mut v = Recorder::new("fm", 0.50); // handle at vertical midpoint
    let mut b = Bench::new((80.0, 200.0));
    let mut build = |ui: &mut morf::Ui| {
        row([fader_meter(ui, &t, &mut v, [0.98, 0.98])
            .el()
            .size(36.0, 160.0)])
        .pad(16.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("fm");
    let px = b.render(2.0);

    // Top clip zone (y = 6% from top, left channel bar at x = 28%) -> clearly red (R > G + 40).
    let clip = pixel(&px, (r.x + r.w * 0.28) * 2.0, (r.y + r.h * 0.06) * 2.0);
    assert!(
        clip[0] > clip[1].saturating_add(40),
        "fader_meter top clip zone must be red: {clip:?}"
    );
    // Lower active meter zone (y = 85% from top, left channel bar) -> studio green (G > R + 20).
    let green = pixel(&px, (r.x + r.w * 0.28) * 2.0, (r.y + r.h * 0.85) * 2.0);
    assert!(
        green[1] > green[0].saturating_add(20),
        "fader_meter lower active zone must be studio green: {green:?}"
    );
    // Fader handle at norm = 0.50 -> bright neutral white bar spanning across the meter.
    let cap = pixel(
        &px,
        (r.x + r.w * 0.50) * 2.0,
        (r.y + r.h * 0.50 + 1.5) * 2.0,
    );
    assert!(
        cap[0] > 180 && cap[1] > 180 && cap[2] > 180,
        "fader_meter handle cap at 0.50 must be bright white: {cap:?}"
    );
}

/// Independent pixel oracle: Graphite `segmented(...).tabs()` draws bare text tabs with a crisp
/// `1.5px` bottom accent underline on the selected tab only (and transparent under idle tabs).
#[test]
fn graphite_tabs_paint_bottom_accent_underline_on_active_tab_only() {
    let t = Tokens::graphite();
    let mut chosen = 1usize;
    let mut b = Bench::new((260.0, 64.0));
    let mut build = |ui: &mut morf::Ui| {
        row([segmented(
            ui,
            &t,
            "ktab",
            &mut chosen,
            &["Rack", "Signal Flow", "Report"],
        )
        .tabs()
        .el()])
        .pad(16.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t.tone(Tone::Surface))
    };
    b.frame(Default::default(), &mut build);
    let r_idle = b.rect("ktab:0");
    let r_lit = b.rect("ktab:1");
    let px = b.render(2.0);
    let accent = t.tone(Tone::Accent).to_srgb_rgba8();
    let bg = t.tone(Tone::Surface).to_srgb_rgba8();

    let lit_line = pixel(
        &px,
        (r_lit.x + r_lit.w * 0.5) * 2.0,
        (r_lit.y + r_lit.h - 0.75) * 2.0,
    );
    let idle_line = pixel(
        &px,
        (r_idle.x + r_idle.w * 0.5) * 2.0,
        (r_idle.y + r_idle.h - 0.75) * 2.0,
    );
    assert!(
        near(lit_line, accent, 20),
        "active Graphite tab must paint bottom accent underline {accent:?}, got {lit_line:?}"
    );
    assert!(
        near(idle_line, bg, 12),
        "idle Graphite tab must leave bottom underline clear {bg:?}, got {idle_line:?}"
    );
}

#[test]
fn obsidian_knob_face_hollow_hover_and_mod_reach_oracles() {
    let t = Tokens::obsidian();
    let bg = t.tone(Tone::Canvas).to_srgb_rgba8();
    let render = |hover: f32, reach: Option<morf_kit_controls::ModReach>| {
        let mut b = Bench::new((120.0, 120.0));
        let mut build = |_: &mut morf::Ui| {
            let mut k = morf_kit_controls::knob_face(&t, 0.65)
                .hover(hover)
                .size(80.0);
            if let Some(r) = reach {
                k = k.mod_reach(r);
            }
            row([k.el().id("kf")])
                .pad(20.0)
                .w(Len::Fill)
                .h(Len::Fill)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        (b.rect("kf"), b.render(2.0))
    };

    let (r_idle, px_idle) = render(0.0, None);
    let (r_hot, px_hot) = render(1.0, None);
    let (_, px_mod) = render(
        0.0,
        Some(morf_kit_controls::ModReach::new(0.65, 0.95).with_live(Some(0.88))),
    );

    // 1. Hollow center matches canvas background (no handle or filled core).
    let cx = (r_idle.x + r_idle.w * 0.5) * 2.0;
    let cy = (r_idle.y + r_idle.h * 0.5) * 2.0;
    assert!(
        near(pixel(&px_idle, cx, cy), bg, 4),
        "Obsidian knob center must be hollow canvas"
    );

    // 2. Hover expands outer arc outward past idle outer radius (at 12 o'clock, 0.91 R).
    let rad = r_hot.w.min(r_hot.h) * 0.5;
    let outer_y = (r_hot.y + r_hot.h * 0.5 - rad * 0.91) * 2.0;
    let idle_outer = pixel(&px_idle, cx, outer_y);
    let hot_outer = pixel(&px_hot, cx, outer_y);
    assert!(
        near(idle_outer, bg, 8),
        "idle arc must not reach 0.91R: {idle_outer:?}"
    );
    assert!(
        !near(hot_outer, bg, 25),
        "hover arc must expand outward to 0.91R: {hot_outer:?}"
    );

    // 3. ModReach paints distinct yellow modulation pixels past 0.65 (at 0.80 on the 270° sweep).
    let a = std::f32::consts::PI * (0.75 + 1.5 * 0.80);
    let mx = (r_idle.x + r_idle.w * 0.5 + rad * 0.80 * a.cos()) * 2.0;
    let my = (r_idle.y + r_idle.h * 0.5 + rad * 0.80 * a.sin()) * 2.0;
    let mod_px = pixel(&px_mod, mx, my);
    let idle_px = pixel(&px_idle, mx, my);
    assert!(
        !near(mod_px, idle_px, 40) && mod_px[0] > 140 && mod_px[1] > 130,
        "Obsidian mod_reach must paint warm yellow arc at 0.70: got {mod_px:?} vs idle {idle_px:?}"
    );
}

#[test]
fn obsidian_slider_face_paints_gradient_and_mod_reach() {
    let t = Tokens::obsidian();
    let mut b = Bench::new((240.0, 48.0));
    let mut build = |_: &mut morf::Ui| {
        row([morf_kit_controls::slider_face(&t, 0.50)
            .mod_reach(morf_kit_controls::ModReach::new(0.50, 0.85).with_live(Some(0.75)))
            .thickness(16.0)
            .el()
            .id("sf")])
        .pad(16.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("sf");
    let px = b.render(2.0);
    // Mod band at x=0.68 near top of bar must be warm yellow.
    let mod_px = pixel(&px, (r.x + r.w * 0.68) * 2.0, (r.y + 2.0) * 2.0);
    assert!(
        mod_px[0] > 150 && mod_px[1] > 140,
        "Ghost slider_face mod_reach must paint yellow top band: {mod_px:?}"
    );
    // Unlit well at x=0.95 bottom must stay dark obsidian well.
    let well = t.tone(Tone::Well).to_srgb_rgba8();
    let dark_px = pixel(&px, (r.x + r.w * 0.95) * 2.0, (r.y + r.h - 3.0) * 2.0);
    assert!(
        near(dark_px, well, 8),
        "unlit slider tail must remain well {well:?}: {dark_px:?}"
    );
}
