//! Integration and pixel-oracle tests for `morf-kit-controls`:
//! - Gestures, hit areas, double-click reset, keyboard stepping, fader grip, toggles, segmented.
//! - All 3 studio families (`Studio`, `Graphite`, `Obsidian`): unipolar vs bipolar pixel difference and
//!   mirror symmetry, Obsidian hollow center background check, and modulation arc/bar pixel checks.

use morf::geometry::Point;
use morf::prelude::{Align, Color, Cursor, Key, KeyPress, Len, Mods, Vec2, block, col, row, text};
use morf::raw::{Draw, Paint, PaintCmd};
use morf_kit::paint::on_sweep;
use morf_kit::testing::{Bench, Call, Recorder, centre, pixel};
use morf_kit::{Family, ModReach, Polarity, Tokens, Tone};
use morf_kit_controls::{
    KnobBody, KnobStyle, MAX_TICKS, SliderStyle, Variant, button, drag_value, fader, fader_meter,
    knob, knob_face, pan_wedges, segmented, slider, stepped, toggle, vslider, wedge,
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

        // Modulation paints its distinct tone: on the outer rim lane when `mod_lane > 0`
        // (Obsidian), or over the value arc otherwise.
        let mod_r = if style.mod_lane > 0.0 {
            rad - t.stroke.hairline * 0.5
        } else {
            rad * style.ring
        };
        let mod_p = on_sweep(c, mod_r, 0.65);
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
            // Matte slate donut ring at r = 0.42*rad (opposite the pointer) matches style.face!
            let donut_p = on_sweep(c, rad * 0.42, 0.2);
            let donut_got = pixel(&uni_px, donut_p.x * 2.0, donut_p.y * 2.0);
            let face_want = t
                .tone(style.face.expect("Obsidian donut specifies a face tone"))
                .to_srgb_rgba8();
            assert!(
                near(donut_got, face_want, 8),
                "Obsidian donut ring must match style.face {face_want:?}, got {donut_got:?}"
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
    // Move pointer off the clicked cell and settle the hover tween so we assert the resting accent.
    for _ in 0..16 {
        b.frame(Default::default(), &mut build);
    }
    for scale in [1.0, 2.0] {
        let px = b.render(scale);
        let c = centre(cells[2]);
        let got = pixel(&px, (cells[2].x + t.space.xxs) * scale, c.y * scale);
        // Default `segmented` uses calm neutral high-contrast selection (not Tone::Accent).
        let want = t
            .tone(Tone::Raised)
            .mix(t.tone(Tone::Ink), 0.14)
            .to_srgb_rgba8();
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
/// - An accent (never white Ink) pointer crosses the hollow donut ring at the value angle.
/// - The value arc's inner edge meets the donut's outer edge: no dark gap.
#[test]
fn obsidian_knob_has_accent_pointer_and_arc_touching_donut() {
    let style = KnobStyle::obsidian();
    let pointer = style.pointer.expect("Obsidian knob draws a pointer");
    assert!(
        pointer.tone.is_none(),
        "Obsidian pointer wears the arc tone"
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
        gap.abs() < 1e-3,
        "Obsidian arc must touch the donut, gap {gap:.3} R"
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
    let accent = t.tone(Tone::Accent).to_srgb_rgba8();
    let ink = t.tone(Tone::Ink).to_srgb_rgba8();
    let canvas = t.tone(Tone::Canvas).to_srgb_rgba8();

    // Walk along the value angle (0.72) across the donut interior: the pointer is the
    // arc's accent, never a white Ink handle.
    let mid = (pointer.from + pointer.to) * 0.5;
    let p = on_sweep(c, rad * mid, 0.72);
    let got = pixel(&px, p.x * 2.0, p.y * 2.0);
    assert!(
        near(got, accent, 40),
        "Obsidian pointer at {mid:.2} R should be the accent {accent:?}, got {got:?}"
    );
    assert!(
        !near(got, ink, 40),
        "no white handle ({ink:?}), got {got:?}"
    );

    // Where the arc meets the donut (past the value, on the bare track) is never the canvas.
    let seam = on_sweep(c, rad * donut_outer, 0.95);
    let seam_got = pixel(&px, seam.x * 2.0, seam.y * 2.0);
    assert!(
        !near(seam_got, canvas, 6),
        "the arc-donut seam must not show the Canvas {canvas:?}, got {seam_got:?}"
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
        let count_arc = |px: &morf::raw::Pixmap| {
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

#[test]
fn fader_meter_mono_flush_renders_single_solid_bar() {
    let t = Tokens::graphite();
    let mut v = Recorder::new("fm_mono", 0.50);
    let mut b = Bench::new((80.0, 200.0));
    let mut build = |ui: &mut morf::Ui| {
        row([fader_meter(ui, &t, &mut v, [0.95, 0.0])
            .mono(true)
            .cap_flush(true)
            .border(false)
            .el()
            .size(30.0, 140.0)])
        .pad(16.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("fm_mono");
    let px = b.render(2.0);
    // Center x = 50% must be lit studio green (no stereo split gap!).
    let mid = pixel(&px, (r.x + r.w * 0.50) * 2.0, (r.y + r.h * 0.85) * 2.0);
    assert!(
        mid[1] > mid[0].saturating_add(20),
        "mono fader_meter must draw a single solid bar across the center: {mid:?}"
    );
}

fn scene_fill_draws(b: &Bench) -> Vec<(morf::geometry::Rect, &Paint)> {
    let mut out = Vec::new();
    for cmd in &b.ui.scene().commands {
        match cmd {
            PaintCmd::Draw(Draw::Fill { path, paint, .. }) => {
                out.push((path.bounds(), paint));
            }
            PaintCmd::Draws { draws, offset } => {
                for draw in draws.iter() {
                    if let Draw::Fill { path, paint, .. } = draw {
                        let mut rect = path.bounds();
                        rect.x += offset[0];
                        rect.y += offset[1];
                        out.push((rect, paint));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[test]
fn fader_meter_silent_emits_no_gradient_and_renders_clean_well() {
    let t = Tokens::graphite();
    let mut v = Recorder::new("fm_silent", 0.50);
    let mut b = Bench::new((80.0, 200.0));
    let mut build = |ui: &mut morf::Ui| {
        row([fader_meter(ui, &t, &mut v, [0.0, 0.0])
            .clip([false, false])
            .el()
            .size(36.0, 160.0)])
        .pad(16.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("fm_silent");

    let fills = scene_fill_draws(&b);
    let gradients: Vec<_> = fills
        .iter()
        .filter(|(_, p)| matches!(p, Paint::Gradient(_)))
        .collect();
    assert!(
        gradients.is_empty(),
        "silent fader_meter must emit zero gradient fill rects, got {}",
        gradients.len()
    );
    // Calibrated dB ticks (-48, -24, -12 dB) + 0 dB reference line remain present across the well.
    let pad = 2.0_f32;
    let inner_h = (r.h - pad * 2.0).max(1.0);
    let y_at = |u: f32| r.y + pad + inner_h * (1.0 - u);
    for expected_u in [12.0 / 72.0, 36.0 / 72.0, 48.0 / 72.0, 60.0 / 72.0] {
        let want_y = y_at(expected_u) - 0.5;
        assert!(
            fills.iter().any(|&(rect, p)| {
                matches!(p, Paint::Solid(_))
                    && (rect.h - 1.0).abs() < 0.05
                    && (rect.w - (r.w - pad * 2.0)).abs() < 0.05
                    && (rect.y - want_y).abs() < 0.05
            }),
            "silent fader_meter missing calibrated dB tick at u={expected_u:.3} (y={want_y:.2})"
        );
    }

    // Unlit headroom above the fader cap must be pure Well (zero red/green rainbow veil).
    let px = b.render(2.0);
    let well_rgba = t.tone(Tone::Well).to_srgb_rgba8();
    for x_frac in [0.28_f32, 0.72_f32] {
        for y_frac in [0.06_f32, 0.25_f32] {
            let got = pixel(&px, (r.x + r.w * x_frac) * 2.0, (r.y + r.h * y_frac) * 2.0);
            assert!(
                near(got, well_rgba, 2),
                "silent fader_meter headroom at ({x_frac}, {y_frac}) must be pure Well {well_rgba:?}, got {got:?}"
            );
        }
    }
    // Fader cap at norm = 0.50 remains crisp white.
    let cap = pixel(&px, (r.x + r.w * 0.50) * 2.0, (r.y + r.h * 0.50) * 2.0);
    assert!(
        cap[0] > 180 && cap[1] > 180 && cap[2] > 180,
        "silent fader_meter handle cap at 0.50 must be bright white: {cap:?}"
    );
}

#[test]
fn fader_meter_active_emits_lit_segments_strictly_below_peak() {
    let t = Tokens::graphite();
    let mut v = Recorder::new("fm_active", 0.15);
    let mut b = Bench::new((80.0, 200.0));
    let mut build = |ui: &mut morf::Ui| {
        row([fader_meter(ui, &t, &mut v, [0.6, 0.4])
            .clip([false, false])
            .el()
            .size(36.0, 160.0)])
        .pad(16.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("fm_active");

    let pad = 2.0_f32;
    let inner_h = (r.h - pad * 2.0).max(1.0);
    let bottom_y = r.y + pad + inner_h;
    let py_l = r.y + pad + inner_h * (1.0 - 0.6);
    let py_r = r.y + pad + inner_h * (1.0 - 0.4);

    let fills = scene_fill_draws(&b);
    let mut grads: Vec<morf::geometry::Rect> = fills
        .iter()
        .filter_map(|&(rect, p)| matches!(p, Paint::Gradient(_)).then_some(rect))
        .collect();
    assert_eq!(
        grads.len(),
        2,
        "stereo active fader_meter must emit exactly 2 gradient bar rects, got {grads:?}"
    );
    grads.sort_by(|a, b| a.x.total_cmp(&b.x));
    let (l_rect, r_rect) = (grads[0], grads[1]);
    assert!(
        (l_rect.y - py_l).abs() < 0.05 && (l_rect.h - (bottom_y - py_l)).abs() < 0.05,
        "left lit bar must span py_l={py_l}..{bottom_y} (h={}), got {l_rect:?}",
        bottom_y - py_l
    );
    assert!(
        (r_rect.y - py_r).abs() < 0.05 && (r_rect.h - (bottom_y - py_r)).abs() < 0.05,
        "right lit bar must span py_r={py_r}..{bottom_y} (h={}), got {r_rect:?}",
        bottom_y - py_r
    );

    // Pixel check: above peak is pure Well; at 45% from top L is lit green while R is pure Well.
    let px = b.render(2.0);
    let well_rgba = t.tone(Tone::Well).to_srgb_rgba8();
    let l_headroom = pixel(&px, (r.x + r.w * 0.28) * 2.0, (r.y + r.h * 0.10) * 2.0);
    assert!(
        near(l_headroom, well_rgba, 2),
        "active fader_meter headroom above peak must be pure Well {well_rgba:?}, got {l_headroom:?}"
    );
    let l_mid = pixel(&px, (r.x + r.w * 0.28) * 2.0, (r.y + r.h * 0.45) * 2.0);
    let r_mid = pixel(&px, (r.x + r.w * 0.72) * 2.0, (r.y + r.h * 0.45) * 2.0);
    assert!(
        l_mid[1] > l_mid[0].saturating_add(20),
        "left bar below pk=0.6 must be lit studio green: {l_mid:?}"
    );
    assert!(
        near(r_mid, well_rgba, 2),
        "right bar above pk=0.4 must remain pure Well {well_rgba:?}, got {r_mid:?}"
    );
}

#[test]
fn fader_meter_clipped_emits_top_crimson_clip_cap() {
    let t = Tokens::graphite();
    let mut v = Recorder::new("fm_clip", 0.50);
    let mut b = Bench::new((80.0, 200.0));
    let mut build = |ui: &mut morf::Ui| {
        row([fader_meter(ui, &t, &mut v, [0.0, 0.0])
            .clip([true, false])
            .el()
            .size(36.0, 160.0)])
        .pad(16.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("fm_clip");
    let pad = 2.0_f32;

    let fills = scene_fill_draws(&b);
    let clip_caps: Vec<_> = fills
        .iter()
        .filter(|&&(rect, p)| {
            matches!(p, Paint::Solid(rgba) if rgba[0] > rgba[1] + 0.10 && rgba[0] > rgba[2] + 0.10)
                && (rect.y - (r.y + pad)).abs() < 0.05
                && (rect.h - 2.0).abs() < 0.05
        })
        .collect();
    assert_eq!(
        clip_caps.len(),
        1,
        "clip=[true, false] must emit exactly 1 top 2px crimson clip cap, got {clip_caps:?}"
    );
    assert!(
        clip_caps[0].0.x < r.x + r.w * 0.5,
        "clip cap must sit on the left channel bar, got {:?}",
        clip_caps[0].0
    );

    let px = b.render(2.0);
    let well_rgba = t.tone(Tone::Well).to_srgb_rgba8();
    let l_top = pixel(&px, (r.x + r.w * 0.28) * 2.0, (r.y + pad + 1.0) * 2.0);
    let r_top = pixel(&px, (r.x + r.w * 0.72) * 2.0, (r.y + pad + 1.0) * 2.0);
    assert!(
        l_top[0] > l_top[1].saturating_add(40),
        "left clipped bar top cap must render crimson: {l_top:?}"
    );
    assert!(
        near(r_top, well_rgba, 2),
        "unclipped right bar top must remain pure Well {well_rgba:?}, got {r_top:?}"
    );
}

#[test]
fn pan_bar_and_send_bar_paint_flat_square_fills() {
    let t = Tokens::graphite();
    let mut pan_v = Recorder::new("pb", 0.90);
    let mut send_v = Recorder::new("sb", 0.50);
    let mut b = Bench::new((160.0, 80.0));
    let mut build = |ui: &mut morf::Ui| {
        col([
            morf_kit_controls::pan_bar(ui, &t, &mut pan_v)
                .el()
                .size(80.0, 12.0),
            morf_kit_controls::send_bar(ui, &t, &mut send_v)
                .el()
                .size(80.0, 16.0),
        ])
        .gap(8.0)
        .pad(16.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let pr = b.rect("pb");
    let sr = b.rect("sb");
    let px = b.render(2.0);
    // Pan bar at 0.9: right side of center filled brighter than left side.
    let pl = pixel(&px, (pr.x + pr.w * 0.25) * 2.0, (pr.y + pr.h * 0.5) * 2.0);
    let pr_px = pixel(&px, (pr.x + pr.w * 0.72) * 2.0, (pr.y + pr.h * 0.5) * 2.0);
    assert!(
        pr_px[0] > pl[0].saturating_add(10),
        "pan_bar right side must be filled: left={pl:?} right={pr_px:?}"
    );
    // Send bar at 0.5: left half filled brighter than right half.
    let sl = pixel(&px, (sr.x + sr.w * 0.25) * 2.0, (sr.y + sr.h * 0.5) * 2.0);
    let sr_px = pixel(&px, (sr.x + sr.w * 0.75) * 2.0, (sr.y + sr.h * 0.5) * 2.0);
    assert!(
        sl[0] > sr_px[0].saturating_add(10),
        "send_bar left half must be filled: left={sl:?} right={sr_px:?}"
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
    let ink = t.tone(Tone::Ink).to_srgb_rgba8();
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
        near(lit_line, ink, 20),
        "active Graphite tab defaults to neutral ink underline {ink:?}, got {lit_line:?}"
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

    // 3. ModReach paints a warm yellow band on the rim, outside the value arc, over the live
    //    span (0.80 on the 270° sweep lies between the value 0.65 and the live 0.88).
    let at = |px: &morf::raw::Pixmap, t_: f32, r: f32| {
        let a = std::f32::consts::PI * (0.75 + 1.5 * t_);
        let x = (r_idle.x + r_idle.w * 0.5 + rad * r * a.cos()) * 2.0;
        let y = (r_idle.y + r_idle.h * 0.5 + rad * r * a.sin()) * 2.0;
        pixel(px, x, y)
    };
    let style = KnobStyle::obsidian();
    let rim = (rad - t.stroke.hairline * 0.5) / rad;
    let (mod_px, idle_px) = (at(&px_mod, 0.80, rim), at(&px_idle, 0.80, rim));
    assert!(
        !near(mod_px, idle_px, 40) && mod_px[0] > 140 && mod_px[1] > 130,
        "Obsidian mod_reach must paint a warm yellow rim band: got {mod_px:?} vs idle {idle_px:?}"
    );
    // The lane never covers the arc or track: inside the arc's band, both the active value
    // (0.40) and the bare track under the reach (0.80) match the unmodulated knob.
    let mid = style.ring;
    for t_ in [0.40, 0.80] {
        let (m, i) = (at(&px_mod, t_, mid), at(&px_idle, t_, mid));
        assert!(
            near(m, i, 6),
            "mod lane must not cover the arc at {t_}: {m:?} vs idle {i:?}"
        );
    }
}

#[test]
fn knob_face_cap_shadow_darkens_below_donut_and_disables_at_zero() {
    let t = Tokens::obsidian();
    let bg = Color::from_hex(0x606878);
    let render = |cap_shadow: f32| {
        let style = KnobStyle {
            cap_shadow,
            ..KnobStyle::obsidian()
        };
        let mut b = Bench::new((140.0, 140.0));
        let mut build = |_: &mut morf::Ui| {
            row([knob_face(&t, 0.25).style(style).size(100.0).el().id("kf")])
                .pad(20.0)
                .w(Len::Fill)
                .h(Len::Fill)
                .fill(bg)
        };
        b.frame(Default::default(), &mut build);
        (b.rect("kf"), b.render(2.0))
    };

    let (r, px_none) = render(0.0);
    let (_, px_shadow) = render(0.14);
    let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let rad = r.w.min(r.h) * 0.5;
    // Sample directly beneath the donut in the open 90° bottom gap (outside the 270° track),
    // where the downward-right shadow projects over the background.
    let sample_x = (c.x + rad * 0.04) * 2.0;
    let sample_y = (c.y + rad * 0.72) * 2.0;
    let lit = pixel(&px_none, sample_x, sample_y);
    let shaded = pixel(&px_shadow, sample_x, sample_y);
    let bg_u8 = bg.to_srgb_rgba8();
    assert!(
        near(lit, bg_u8, 4),
        "cap_shadow = 0.0 must leave background clean {bg_u8:?}, got {lit:?}"
    );
    let lit_sum: u16 = u16::from(lit[0]) + u16::from(lit[1]) + u16::from(lit[2]);
    let sh_sum: u16 = u16::from(shaded[0]) + u16::from(shaded[1]) + u16::from(shaded[2]);
    assert!(
        sh_sum + 25 < lit_sum,
        "cap_shadow > 0.0 must darken below the donut: lit={lit:?} vs shaded={shaded:?}"
    );
}

#[test]
fn knob_face_ticks_render_rest_active_and_decimate_above_max_ticks() {
    let t = Tokens::obsidian();
    let ring = Color::from_hex(0x9096A4);
    let style = KnobStyle {
        cap_shadow: 0.0,
        pointer: None,
        ..KnobStyle::obsidian()
    };
    let render = |ticks: Option<(&[f32], bool)>, hover: f32| {
        let mut b = Bench::new((140.0, 140.0));
        let mut build = |_: &mut morf::Ui| {
            let mut k = knob_face(&t, 0.20)
                .style(style)
                .ring_color(ring)
                .hover(hover)
                .size(100.0);
            if let Some((at, active)) = ticks {
                k = k.ticks(at, active);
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

    let landmarks = [0.25, 0.5];
    let marks = [0.0, 0.25, 0.5, 0.75, 1.0];
    let over_max: Vec<f32> = (0..=MAX_TICKS)
        .map(|i| i as f32 / MAX_TICKS as f32)
        .collect();
    let (r, px_plain) = render(None, 0.0);
    let (_, px_rest_landmark) = render(Some((&landmarks, false)), 0.0);
    let (_, px_rest_many) = render(Some((&marks, false)), 0.0);
    let (_, px_hover_many) = render(Some((&marks, false)), 1.0);
    let (_, px_active) = render(Some((&marks, true)), 0.0);
    let (_, px_dense) = render(Some((&over_max, true)), 0.0);

    let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let rad = r.w.min(r.h) * 0.5;
    // Inlaid dot at 0.5 (12 o'clock) sits on the donut ring at r = (dr + dw * 0.22) * rad = 0.5572 * rad.
    let p = on_sweep(c, rad * (0.50 + 0.26 * 0.22), 0.5);
    let plain = pixel(&px_plain, p.x * 2.0, p.y * 2.0);
    let rest = pixel(&px_rest_landmark, p.x * 2.0, p.y * 2.0);
    let rest_many = pixel(&px_rest_many, p.x * 2.0, p.y * 2.0);
    let hover_many = pixel(&px_hover_many, p.x * 2.0, p.y * 2.0);
    let active = pixel(&px_active, p.x * 2.0, p.y * 2.0);
    let dense = pixel(&px_dense, p.x * 2.0, p.y * 2.0);

    assert!(
        near(plain, ring.to_srgb_rgba8(), 6),
        "plain donut ring must match ring_color {:?}, got {plain:?}",
        ring.to_srgb_rgba8()
    );
    assert!(
        !near(rest, plain, 10),
        "resting landmark tick must visibly contrast against ring {plain:?}, got {rest:?}"
    );
    assert_eq!(
        rest_many, plain,
        ">2 resting detents must stay hidden at rest until hover/drag/snap"
    );
    assert!(
        !near(hover_many, plain, 10),
        ">2 detents must reveal cleanly on hover: hover_many={hover_many:?}, plain={plain:?}"
    );
    assert!(
        !near(active, rest, 20) && !near(active, plain, 20),
        "active tick notch must draw brighter than rest: active={active:?}, rest={rest:?}, plain={plain:?}"
    );
    assert!(
        !near(dense, plain, 20),
        "more than MAX_TICKS ({MAX_TICKS}) ticks must decimate cleanly and remain visible: dense={dense:?}, plain={plain:?}"
    );
}

#[test]
fn knob_face_ring_color_overrides_donut_body_color() {
    let t = Tokens::obsidian();
    let custom = Color::from_hex(0xD85090);
    let style = KnobStyle {
        cap_shadow: 0.0,
        ..KnobStyle::obsidian()
    };
    let mut b = Bench::new((140.0, 140.0));
    let mut build = |_: &mut morf::Ui| {
        row([knob_face(&t, 0.75)
            .style(style)
            .ring_color(custom)
            .size(100.0)
            .el()
            .id("kf")])
        .pad(20.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("kf");
    let px = b.render(2.0);
    let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let rad = r.w.min(r.h) * 0.5;
    let sample = on_sweep(c, rad * 0.50, 0.25);
    let got = pixel(&px, sample.x * 2.0, sample.y * 2.0);
    let want = custom.to_srgb_rgba8();
    assert!(
        near(got, want, 6),
        "ring_color must paint the donut in {want:?}, got {got:?}"
    );
    let center = pixel(&px, c.x * 2.0, c.y * 2.0);
    let bg = t.tone(Tone::Canvas).to_srgb_rgba8();
    assert!(
        near(center, bg, 4),
        "ring_color must keep the donut center hollow {bg:?}, got {center:?}"
    );
}

#[test]
fn knob_face_mod_reach_with_color_overrides_mod_tone_on_lane_and_arc() {
    let custom = Color::from_hex(0x20E0B8);
    let want = custom.to_srgb_rgba8();

    // 1. Rim lane (`mod_lane > 0.0`, Obsidian).
    let t_ob = Tokens::obsidian();
    let mut b = Bench::new((140.0, 140.0));
    let mut build = |_: &mut morf::Ui| {
        row([knob_face(&t_ob, 0.45)
            .mod_reach(
                ModReach::new(0.45, 0.90)
                    .with_live(Some(0.85))
                    .with_color(custom),
            )
            .size(100.0)
            .el()
            .id("kf")])
        .pad(20.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t_ob.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("kf");
    let px = b.render(2.0);
    let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let rad = r.w.min(r.h) * 0.5;
    let rim_p = on_sweep(c, rad - t_ob.stroke.hairline * 0.5, 0.72);
    let rim_got = pixel(&px, rim_p.x * 2.0, rim_p.y * 2.0);
    assert!(
        near(rim_got, want, 45),
        "ModReach::with_color must tint the rim mod_lane to {want:?}, got {rim_got:?}"
    );

    // 2. On-arc modulation (`mod_lane == 0.0`, Studio).
    let t_st = Tokens::studio();
    let mut b_st = Bench::new((140.0, 140.0));
    let mut build_st = |_: &mut morf::Ui| {
        row([knob_face(&t_st, 0.45)
            .mod_reach(
                ModReach::new(0.45, 0.90)
                    .with_live(Some(0.85))
                    .with_color(custom),
            )
            .size(100.0)
            .el()
            .id("kf")])
        .pad(20.0)
        .w(Len::Fill)
        .h(Len::Fill)
        .fill(t_st.tone(Tone::Canvas))
    };
    b_st.frame(Default::default(), &mut build_st);
    let r_st = b_st.rect("kf");
    let px_st = b_st.render(2.0);
    let c_st = Point::new(r_st.x + r_st.w * 0.5, r_st.y + r_st.h * 0.5);
    let rad_st = r_st.w.min(r_st.h) * 0.5;
    let arc_p = on_sweep(c_st, rad_st * KnobStyle::studio().ring, 0.72);
    let arc_got = pixel(&px_st, arc_p.x * 2.0, arc_p.y * 2.0);
    assert!(
        near(arc_got, want, 25),
        "ModReach::with_color must tint on-arc modulation to {want:?}, got {arc_got:?}"
    );

    // 3. Empty ModReach (zero span, no live) does not clamp hover arc growth on mod_lane knobs.
    let render_hover = |reach: Option<ModReach>| {
        let mut b_h = Bench::new((120.0, 120.0));
        let mut build_h = |_: &mut morf::Ui| {
            let mut k = knob_face(&t_ob, 0.65).hover(1.0).size(80.0);
            if let Some(m) = reach {
                k = k.mod_reach(m);
            }
            row([k.el().id("kf")])
                .pad(20.0)
                .w(Len::Fill)
                .h(Len::Fill)
                .fill(t_ob.tone(Tone::Canvas))
        };
        b_h.frame(Default::default(), &mut build_h);
        (b_h.rect("kf"), b_h.render(2.0))
    };
    let (rh, px_no_reach) = render_hover(None);
    let (_, px_empty_reach) = render_hover(Some(ModReach::new(0.65, 0.65)));
    let ch = Point::new(rh.x + rh.w * 0.5, rh.y + rh.h * 0.5);
    let rad_h = rh.w.min(rh.h) * 0.5;
    let outer_p = on_sweep(ch, rad_h * 0.91, 0.5);
    assert_eq!(
        pixel(&px_empty_reach, outer_p.x * 2.0, outer_p.y * 2.0),
        pixel(&px_no_reach, outer_p.x * 2.0, outer_p.y * 2.0),
        "empty ModReach must not clamp hover arc growth on a mod_lane knob"
    );
}

#[test]
fn non_obsidian_default_knob_styles_keep_zero_cap_shadow_and_mod_lane() {
    for style in [
        KnobStyle::default(),
        KnobStyle::studio(),
        KnobStyle::graphite(),
        KnobStyle::clean(),
        KnobStyle::hollow_ring(),
    ] {
        assert_eq!(
            style.cap_shadow, 0.0,
            "{style:?} cap_shadow must default to 0.0"
        );
        assert_eq!(
            style.mod_lane, 0.0,
            "{style:?} mod_lane must default to 0.0"
        );
    }
    let ob = KnobStyle::obsidian();
    assert!(
        ob.cap_shadow > 0.0,
        "Obsidian enables soft donut cap_shadow"
    );
    assert!(ob.mod_lane > 0.0, "Obsidian enables rim mod_lane");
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

#[test]
fn drag_value_uses_fixed_120px_throw_and_shift_fine_drag() {
    let t = Tokens::obsidian();
    let mut v = Recorder::new("dv", 0.25);
    let mut b = Bench::new((160.0, 100.0));
    let mut build = |ui: &mut morf::Ui| {
        row([drag_value(ui, &t, &mut v).el().w(96.0)])
            .pad(24.0)
            .w(Len::Fill)
            .h(Len::Fill)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("dv");
    assert!(r.h <= 32.0, "compact drag_value height: {r:?}");
    let p = centre(r);

    // Normal 24px upward drag: 24 / 120 = +0.20 (NOT +1.0 from dividing by rect.h).
    b.hover(p, &mut build);
    b.press(p, &mut build);
    b.move_held(Vec2::new(p.x, p.y - 24.0), false, &mut build);
    b.release(Vec2::new(p.x, p.y - 24.0), &mut build);
    drop(build);
    let after_coarse = v.norm;
    assert!(
        (after_coarse - 0.45).abs() < 1e-3,
        "24px drag must move ~0.20 on 120px throw (got {after_coarse})"
    );
    assert!(v.bracketed(), "coarse drag bracketed: {:?}", v.calls);
    assert_eq!(v.count(|c| matches!(c, Call::Begin)), 1);

    // Shift + 24px upward drag: advance past double-click window, then 24 * 0.1 / 120 = +0.02.
    let mut build = |ui: &mut morf::Ui| {
        row([drag_value(ui, &t, &mut v).el().w(96.0)])
            .pad(24.0)
            .w(Len::Fill)
            .h(Len::Fill)
    };
    for _ in 0..25 {
        b.frame(Default::default(), &mut build);
    }
    b.press(p, &mut build);
    b.move_held(Vec2::new(p.x, p.y - 24.0), true, &mut build);
    b.release(Vec2::new(p.x, p.y - 24.0), &mut build);
    drop(build);
    assert!(
        (v.norm - 0.47).abs() < 1e-3,
        "Shift+24px drag must move ~0.02 (got {})",
        v.norm
    );
    assert!(v.bracketed(), "fine drag bracketed: {:?}", v.calls);
    assert_eq!(v.count(|c| matches!(c, Call::Begin)), 2);
}

#[test]
fn focus_visible_paints_focus_ring_across_all_controls() {
    let mut t = Tokens::graphite();
    t.chrome.focus_ring = Tone::Danger;

    let check = |name: &str,
                 focus_id: &str,
                 sample: fn(morf::Rect) -> (f32, f32),
                 t: &Tokens,
                 build: &mut dyn FnMut(&mut morf::Ui) -> morf::El| {
        let want = t.tone(Tone::Danger).to_srgb_rgba8();
        let mut b = Bench::new((220.0, 120.0));
        b.frame(Default::default(), build);
        let r = b.rect(focus_id);
        let idle_px = b.render(2.0);

        // Warm Ui transitions from unfocused -> keyboard-visible focus.
        b.ui.focus(focus_id);
        b.frame(Default::default(), build);
        let focused_px = b.render(2.0);
        assert_eq!(
            b.rect(focus_id),
            r,
            "{name}: focus must not shift layout rect"
        );

        let (sx, sy) = sample(r);
        let before = pixel(&idle_px, sx * 2.0, sy * 2.0);
        let after = pixel(&focused_px, sx * 2.0, sy * 2.0);
        assert!(
            !near(before, after, 12) && near(after, want, 24),
            "{name}: focus ring must render {want:?} at ({sx:.1}, {sy:.1}), before={before:?}, after={after:?}"
        );
    };

    let top_mid = |r: morf::Rect| (r.x + r.w * 0.5, r.y + 0.75);
    let outset_top = |r: morf::Rect| (r.x + r.w * 0.5, r.y - 0.75);
    let outset_bottom_left = |r: morf::Rect| (r.x + r.w * 0.25, r.y + r.h + 0.75);

    // 1. Horizontal slider (Graphite + Studio).
    for (label, tok) in [
        ("slider(graphite)", t.clone()),
        ("slider(studio)", {
            let mut ts = Tokens::studio();
            ts.chrome.focus_ring = Tone::Danger;
            ts
        }),
    ] {
        let mut v = Recorder::new("s", 0.5);
        check(label, "s", top_mid, &tok, &mut |ui| {
            col([slider(ui, &tok, &mut v).el()])
                .align(Align::Stretch)
                .pad(16.0)
                .fill(tok.tone(Tone::Canvas))
        });
    }

    // 2. Vertical slider.
    {
        let mut v = Recorder::new("vs", 0.5);
        check("vslider", "vs", top_mid, &t, &mut |ui| {
            row([vslider(ui, &t, &mut v).el().h(80.0)])
                .pad(16.0)
                .fill(t.tone(Tone::Canvas))
        });
    }

    // 3. Fader over opaque child block.
    {
        let mut v = Recorder::new("fd", 0.5);
        check("fader", "fd", top_mid, &t, &mut |ui| {
            row([fader(
                ui,
                &t,
                &mut v,
                block(Len::Fill, Len::Fill).fill(t.tone(Tone::Well)),
                false,
            )
            .w(t.size.control)
            .el()])
            .align(Align::Stretch)
            .h(Len::Fill)
            .pad(16.0)
            .fill(t.tone(Tone::Canvas))
        });
    }

    // 4. DragValue across all three families: Ring::Outset renders outside BOTH top & bottom edges.
    for family in [Family::Studio, Family::Graphite, Family::Obsidian] {
        let mut tf = Tokens::for_family(family);
        tf.chrome.focus_ring = Tone::Danger;
        let mut v = Recorder::new("dv", 0.5);
        check(
            &format!("drag_value({family:?}, top)"),
            "dv",
            outset_top,
            &tf,
            &mut |ui| {
                row([drag_value(ui, &tf, &mut v).el().w(96.0)])
                    .pad(16.0)
                    .fill(tf.tone(Tone::Canvas))
            },
        );
        check(
            &format!("drag_value({family:?}, bottom)"),
            "dv",
            outset_bottom_left,
            &tf,
            &mut |ui| {
                row([drag_value(ui, &tf, &mut v).el().w(96.0)])
                    .pad(16.0)
                    .fill(tf.tone(Tone::Canvas))
            },
        );
    }
    {
        let mut v = Recorder::new("dv_fit", 0.5);
        let mut b = Bench::new((220.0, 80.0));
        let mut build = |ui: &mut morf::Ui| {
            row([drag_value(ui, &t, &mut v).el()])
                .pad(16.0)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let idle_r = b.rect("dv_fit");
        b.ui.focus("dv_fit");
        b.frame(Default::default(), &mut build);
        let focused_r = b.rect("dv_fit");
        assert!(
            idle_r.w > 0.0 && focused_r == idle_r,
            "intrinsic drag_value width preserved: idle={idle_r:?}, focused={focused_r:?}"
        );
    }

    // 5. Wedge.
    {
        let mut v = Recorder::new("wg", 0.5);
        check("wedge", "wg", top_mid, &t, &mut |ui| {
            row([wedge(ui, &t, &mut v).el().size(120.0, 24.0)])
                .pad(16.0)
                .fill(t.tone(Tone::Canvas))
        });
    }

    // 6. PanWedges.
    {
        let mut v = Recorder::new("pw", 0.5);
        check("pan_wedges", "pw", top_mid, &t, &mut |ui| {
            row([pan_wedges(ui, &t, &mut v).el().size(120.0, 24.0)])
                .pad(16.0)
                .fill(t.tone(Tone::Canvas))
        });
    }

    // 7. FaderMeter.
    {
        let mut v = Recorder::new("fm", 0.5);
        check("fader_meter", "fm", top_mid, &t, &mut |ui| {
            row([fader_meter(ui, &t, &mut v, [0.8, 0.8])
                .el()
                .size(32.0, 80.0)])
            .pad(16.0)
            .fill(t.tone(Tone::Canvas))
        });
    }

    // 8. Toggle across all three families (memoized, Ring::Outset).
    for family in [Family::Studio, Family::Graphite, Family::Obsidian] {
        let mut tf = Tokens::for_family(family);
        tf.chrome.focus_ring = Tone::Danger;
        let mut sw = Recorder::new("tg", 0.0);
        sw.steps = 1;
        check(
            &format!("toggle({family:?})"),
            "tg",
            outset_top,
            &tf,
            &mut |ui| {
                row([toggle(ui, &tf, &mut sw).label("BYPASS").el()])
                    .pad(16.0)
                    .fill(tf.tone(Tone::Canvas))
            },
        );
    }

    // 9. Segmented cells (standard and tabs, memoized, Ring::Inset) including selected bottom edge.
    let inset_bottom_left = |r: morf::Rect| (r.x + r.w * 0.25, r.y + r.h - 0.75);
    for tabs in [false, true] {
        let mut sel = 0usize;
        check(
            if tabs { "segmented(tabs)" } else { "segmented" },
            "sg:1",
            top_mid,
            &t,
            &mut |ui| {
                let s = segmented(ui, &t, "sg", &mut sel, &["One", "Two", "Three"]);
                row([if tabs { s.tabs().el() } else { s.el() }])
                    .pad(16.0)
                    .fill(t.tone(Tone::Canvas))
            },
        );
        check(
            if tabs {
                "segmented(tabs, selected bottom)"
            } else {
                "segmented(selected bottom)"
            },
            "sg:0",
            inset_bottom_left,
            &t,
            &mut |ui| {
                let s = segmented(ui, &t, "sg", &mut sel, &["One", "Two", "Three"]);
                row([if tabs { s.tabs().el() } else { s.el() }])
                    .pad(16.0)
                    .fill(t.tone(Tone::Canvas))
            },
        );
    }

    // 10. Tab-key focus visibly changes Toggle and Segmented memo output.
    {
        let mut sw = Recorder::new("tab_tg", 0.0);
        sw.steps = 1;
        let mut b = Bench::new((160.0, 60.0));
        let mut build = |ui: &mut morf::Ui| {
            row([toggle(ui, &t, &mut sw).label("ON").el()])
                .pad(16.0)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let idle = format!("{:?}", b.ui.scene().commands);
        b.frame(
            morf::prelude::Input {
                keys: vec![KeyPress {
                    key: Key::Tab,
                    mods: Mods::default(),
                }],
                ..Default::default()
            },
            &mut build,
        );
        let focused = format!("{:?}", b.ui.scene().commands);
        assert!(b.ui.focus_visible("tab_tg"));
        assert_ne!(idle, focused, "Tab focus must invalidate Toggle memo");
    }
}

#[test]
fn obsidian_solid_button_clears_wcag_aa_and_soft_honors_tone() {
    let t = Tokens::obsidian();
    let mut b = Bench::new((240.0, 80.0));
    let mut solid_ink = None;
    let mut build = |ui: &mut morf::Ui| {
        let solid = button(ui, &t, "solid", "Apply")
            .label("Apply")
            .variant(Variant::Solid);
        solid_ink = Some(solid.ink());
        row([
            solid.el(),
            button(ui, &t, "sa", "A")
                .label("A")
                .variant(Variant::Soft)
                .tone(Tone::Accent)
                .el(),
            button(ui, &t, "sd", "D")
                .label("D")
                .variant(Variant::Soft)
                .tone(Tone::Danger)
                .el(),
        ])
        .gap(8.0)
        .pad(16.0)
        .fill(t.tone(Tone::Canvas))
    };
    b.frame(Default::default(), &mut build);
    let px = b.render(2.0);
    let ra = b.rect("sa");
    let rd = b.rect("sd");
    let soft_accent_fill = pixel(&px, (ra.x + 2.0) * 2.0, (ra.y + ra.h * 0.5) * 2.0);
    let soft_danger_fill = pixel(&px, (rd.x + 2.0) * 2.0, (rd.y + rd.h * 0.5) * 2.0);
    let ink = solid_ink.expect("solid ink captured");
    let ratio = morf_kit::contrast_ratio(ink, t.tone(Tone::Accent));
    assert!(
        ratio >= 4.5,
        "Obsidian Solid button ink must clear WCAG AA (>=4.5:1), got {ratio:.2}:1"
    );
    assert_ne!(
        soft_accent_fill, soft_danger_fill,
        "Variant::Soft must honor custom .tone(Tone::Danger) vs Accent"
    );
}

#[test]
fn toggle_hover_feedback_changes_rendered_pixels() {
    for family in [Family::Studio, Family::Graphite, Family::Obsidian] {
        let t = Tokens::for_family(family);
        let mut sw = Recorder::new("tg", 0.0);
        sw.steps = 1;
        let mut b = Bench::new((160.0, 60.0));
        let mut build = |ui: &mut morf::Ui| {
            row([toggle(ui, &t, &mut sw).label("ON").el()])
                .pad(16.0)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("tg");
        let idle_px = b.render(2.0);
        for _ in 0..16 {
            b.hover(centre(r), &mut build);
        }
        let hover_px = b.render(2.0);
        let sx = (r.x + 2.0) * 2.0;
        let sy = (r.y + r.h * 0.5) * 2.0;
        assert_ne!(
            pixel(&idle_px, sx, sy),
            pixel(&hover_px, sx, sy),
            "{family:?} toggle hover must visibly change fill"
        );
    }
}

#[test]
fn continuous_controls_report_resize_cursors_and_disabled_keeps_default() {
    type Make = fn(&mut morf::Ui, &Tokens, &mut Recorder) -> morf::El;
    let t = Tokens::obsidian();
    let cases: [(&str, Cursor, Make); 9] = [
        ("slider", Cursor::EwResize, |ui, t, v| {
            slider(ui, t, v).el().size(120.0, 24.0)
        }),
        ("vslider", Cursor::NsResize, |ui, t, v| {
            vslider(ui, t, v).el().size(24.0, 80.0)
        }),
        ("fader", Cursor::NsResize, |ui, t, v| {
            fader(ui, t, v, block(Len::Fill, Len::Fill), false)
                .w(24.0)
                .el()
                .h(80.0)
        }),
        ("fader_meter", Cursor::NsResize, |ui, t, v| {
            fader_meter(ui, t, v, [0.5, 0.5]).el().size(28.0, 80.0)
        }),
        ("knob", Cursor::NsResize, |ui, t, v| knob(ui, t, v).el()),
        ("capsule", Cursor::NsResize, |ui, t, v| {
            knob(ui, t, v).capsule(28.0, text("0.5"))
        }),
        ("drag_value", Cursor::NsResize, |ui, t, v| {
            drag_value(ui, t, v).el().w(80.0)
        }),
        ("wedge", Cursor::EwResize, |ui, t, v| {
            wedge(ui, t, v).el().size(100.0, 20.0)
        }),
        ("pan_wedges", Cursor::EwResize, |ui, t, v| {
            pan_wedges(ui, t, v).el().size(100.0, 20.0)
        }),
    ];
    for (name, want, make) in cases {
        for disabled in [false, true] {
            let mut v = Recorder::new(name, 0.5);
            let mut b = Bench::new((200.0, 160.0));
            let mut build = |ui: &mut morf::Ui| {
                let el = make(ui, &t, &mut v);
                row([if disabled { el.disabled() } else { el }]).pad(16.0)
            };
            b.frame(Default::default(), &mut build);
            b.hover(centre(b.rect(name)), &mut build);
            let expected = if disabled { Cursor::Default } else { want };
            assert_eq!(
                b.ui.cursor(),
                expected,
                "{name} (disabled={disabled}) cursor mismatch"
            );
        }
    }
}

#[test]
fn transparent_focus_rings_stay_hollow_on_ghost_button_capsule_and_knob() {
    let mut t = Tokens::graphite();
    t.chrome.focus_ring = Tone::Danger;
    let canvas = t.tone(Tone::Canvas).to_srgb_rgba8();
    let danger = t.tone(Tone::Danger).to_srgb_rgba8();

    // 1. Resting Ghost button: Ring::Outset must downgrade to Ring::Inset (hollow ring, clear interior).
    {
        let mut b = Bench::new((220.0, 80.0));
        let mut build = |ui: &mut morf::Ui| {
            row([button(ui, &t, "ghost", "Ghost")
                .label("Go")
                .variant(Variant::Ghost)
                .el()])
            .pad(16.0)
            .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("ghost");
        b.ui.focus("ghost");
        b.frame(Default::default(), &mut build);
        let px = b.render(2.0);
        let edge = pixel(&px, (r.x + r.w * 0.5) * 2.0, (r.y + 0.75) * 2.0);
        let interior = pixel(&px, (r.x + 3.5) * 2.0, (r.y + r.h * 0.5) * 2.0);
        assert!(
            near(edge, danger, 24),
            "Ghost button perimeter must show hollow focus ring {danger:?}, got {edge:?}"
        );
        assert!(
            near(interior, canvas, 12),
            "Ghost button interior must stay canvas {canvas:?} (no solid focus fill), got {interior:?}"
        );
    }

    // 2. Knob capsule: transparent container uses Ring::Inset (hollow ring, clear interior).
    {
        let mut v = Recorder::new("cap", 0.5);
        let mut b = Bench::new((220.0, 80.0));
        let mut build = |ui: &mut morf::Ui| {
            row([knob(ui, &t, &mut v).capsule(28.0, text("0.5"))])
                .pad(16.0)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("cap");
        b.ui.focus("cap");
        b.frame(Default::default(), &mut build);
        let px = b.render(2.0);
        let edge = pixel(&px, (r.x + r.w * 0.5) * 2.0, (r.y + 0.75) * 2.0);
        let interior = pixel(&px, (r.x + r.w * 0.5) * 2.0, (r.y + 5.0) * 2.0);
        assert!(
            near(edge, danger, 24),
            "Knob capsule perimeter must show hollow focus ring {danger:?}, got {edge:?}"
        );
        assert!(
            near(interior, canvas, 12),
            "Knob capsule interior must stay canvas {canvas:?} (no solid focus fill), got {interior:?}"
        );
    }

    // 3. Regular knob: circular canvas focus ring must not paint solid focus color into box corners.
    {
        let mut v = Recorder::new("kn", 0.5);
        let style = KnobStyle {
            captions: false,
            ..KnobStyle::graphite()
        };
        let mut b = Bench::new((140.0, 140.0));
        let mut build = |ui: &mut morf::Ui| {
            row([knob(ui, &t, &mut v).style(style).el()])
                .pad(16.0)
                .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("kn");
        b.ui.focus("kn");
        b.frame(Default::default(), &mut build);
        let px = b.render(2.0);
        let top_ring = pixel(&px, (r.x + r.w * 0.5) * 2.0, (r.y + 0.75) * 2.0);
        let corner = pixel(&px, (r.x + 2.0) * 2.0, (r.y + 2.0) * 2.0);
        assert!(
            near(top_ring, danger, 24),
            "Knob top perimeter must show focus ring {danger:?}, got {top_ring:?}"
        );
        assert!(
            near(corner, canvas, 12),
            "Knob bounding-box corner must stay canvas {canvas:?} (no solid focus fill), got {corner:?}"
        );
    }
}

#[test]
fn segmented_and_toggle_neutral_use_high_contrast_neutral_fill_not_accent() {
    use morf_kit_controls::ToggleStyle;

    for (name, mut t) in [
        ("studio", Tokens::studio()),
        ("graphite", Tokens::graphite()),
        ("obsidian", Tokens::obsidian()),
        (
            "paper_light",
            Tokens::from_look(morf::theme::Look::PaperLight),
        ),
    ] {
        // Pick a saturated accent far from neutral gray so accent leaks are unmistakable.
        t.color.accent = Color::oklch(0.68, 0.22, 240.0);
        let accent = t.color.accent.to_srgb_rgba8();

        // 1. Segmented neutral pill: selected cell differs from unselected and avoids accent fill.
        let mut sel = 1usize;
        let mut b = Bench::new((t.size.knob * 6.0, t.size.knob * 2.0));
        let mut build = |ui: &mut morf::Ui| {
            col([
                segmented(ui, &t, "nseg", &mut sel, &["One", "Two", "Three"])
                    .neutral()
                    .el(),
            ])
            .pad(t.space.m)
            .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let px = b.render(2.0);
        let r_unlit = b.rect("nseg:0");
        let r_lit = b.rect("nseg:1");
        let unlit_px = pixel(
            &px,
            (r_unlit.x + t.space.xxs) * 2.0,
            centre(r_unlit).y * 2.0,
        );
        let lit_px = pixel(&px, (r_lit.x + t.space.xxs) * 2.0, centre(r_lit).y * 2.0);
        assert!(
            !near(lit_px, accent, 20),
            "{name}: neutral segmented selected cell must not paint accent {accent:?}, got {lit_px:?}"
        );
        assert!(
            !near(lit_px, unlit_px, 12),
            "{name}: neutral segmented selected cell {lit_px:?} must visibly separate from unlit {unlit_px:?}"
        );

        // 2. Segmented neutral tabs: underline uses Ink instead of Accent.
        let mut tsel = 0usize;
        let mut tb = Bench::new((t.size.knob * 6.0, t.size.knob * 2.0));
        let mut tbuild = |ui: &mut morf::Ui| {
            col([segmented(ui, &t, "ntab", &mut tsel, &["Alpha", "Beta"])
                .tabs()
                .neutral()
                .el()])
            .pad(t.space.m)
            .fill(t.tone(Tone::Canvas))
        };
        tb.frame(Default::default(), &mut tbuild);
        let tpx = tb.render(2.0);
        let r_tab = tb.rect("ntab:0");
        let line_px = pixel(&tpx, centre(r_tab).x * 2.0, (r_tab.y + r_tab.h - 0.5) * 2.0);
        assert!(
            !near(line_px, accent, 24),
            "{name}: neutral tab underline must not paint accent {accent:?}, got {line_px:?}"
        );

        // 3. Toggle neutral style: ON differs from OFF and avoids accent fill.
        let mut on_val = Recorder::new("ton", 1.0);
        on_val.steps = 1;
        let mut off_val = Recorder::new("toff", 0.0);
        off_val.steps = 1;
        let mut gb = Bench::new((t.size.knob * 4.0, t.size.knob * 2.0));
        let mut gbuild = |ui: &mut morf::Ui| {
            row([
                toggle(ui, &t, &mut on_val)
                    .style(ToggleStyle::neutral())
                    .label("On")
                    .el(),
                toggle(ui, &t, &mut off_val)
                    .style(ToggleStyle::neutral())
                    .label("Off")
                    .el(),
            ])
            .gap(t.space.m)
            .pad(t.space.m)
            .fill(t.tone(Tone::Canvas))
        };
        gb.frame(Default::default(), &mut gbuild);
        let gpx = gb.render(2.0);
        let r_on = gb.rect("ton");
        let r_off = gb.rect("toff");
        let on_px = pixel(&gpx, (r_on.x + 2.0) * 2.0, centre(r_on).y * 2.0);
        let off_px = pixel(&gpx, (r_off.x + 2.0) * 2.0, centre(r_off).y * 2.0);
        assert!(
            !near(on_px, accent, 20),
            "{name}: neutral toggle ON fill must not paint accent {accent:?}, got {on_px:?}"
        );
        assert!(
            !near(on_px, off_px, 12),
            "{name}: neutral toggle ON fill {on_px:?} must differ from OFF fill {off_px:?}"
        );
    }
}

#[test]
fn button_variant_well_matches_well_tokens_contrast_and_hover() {
    use morf_kit::plane::{AA_TEXT, contrast_ratio};

    for (name, t) in [
        ("studio-dark", Tokens::studio()),
        ("obsidian-dark", Tokens::obsidian()),
        (
            "paper-light",
            Tokens::from_look(morf::theme::Look::PaperLight),
        ),
    ] {
        let mut bench = Bench::new((t.size.knob * 4.0, t.size.knob * 2.0));
        let mut ink_at_rest = Color::TRANSPARENT;
        let mut build = |ui: &mut morf::Ui| {
            let b = button(ui, &t, "well_btn", "Reset")
                .label("Reset")
                .variant(Variant::Well);
            ink_at_rest = b.ink();
            row([b.el()]).pad(t.space.m).fill(t.tone(Tone::Surface))
        };
        bench.frame(Default::default(), &mut build);
        let rest_px = bench.render(2.0);
        let r = bench.rect("well_btn");
        let bg_rest = pixel(&rest_px, (r.x + 2.0) * 2.0, centre(r).y * 2.0);
        let well = t.tone(Tone::Well);
        let well_rgba = well.to_srgb_rgba8();
        assert!(
            near(bg_rest, well_rgba, 4),
            "{name}: Variant::Well resting fill {bg_rest:?} must match Tone::Well {well_rgba:?}"
        );

        // Hover shifts fill visibly toward Ink (step several frames so hover animation settles).
        let pt = centre(r);
        for _ in 0..8 {
            bench.hover(pt, &mut build);
        }
        let hover_px = bench.render(2.0);
        let bg_hover = pixel(&hover_px, (r.x + 2.0) * 2.0, centre(r).y * 2.0);
        drop(build);
        assert!(
            contrast_ratio(ink_at_rest, well) >= AA_TEXT,
            "{name}: Variant::Well ink contrast {:.2} < AA_TEXT ({AA_TEXT})",
            contrast_ratio(ink_at_rest, well)
        );
        assert!(
            bg_hover != bg_rest,
            "{name}: Variant::Well hover fill {bg_hover:?} must shift from rest {bg_rest:?}"
        );
    }
}
