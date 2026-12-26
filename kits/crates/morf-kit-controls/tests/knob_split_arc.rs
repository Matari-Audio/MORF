//! Unit and rendering tests for [`KnobArc::Split`] and [`split_spans`].

use morf::geometry::Point;
use morf::prelude::{Color, Len, row};
use morf::raw::{Draw, Paint, PaintCmd};
use morf_kit::paint::on_sweep;
use morf_kit::testing::{Bench, Recorder, pixel};
use morf_kit::{Polarity, Tokens, Tone};
use morf_kit_controls::{ControlFace, KnobArc, KnobStyle, knob, knob_face, split_spans, value};

fn luma(px: [u8; 4]) -> f32 {
    0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2])
}

fn near(a: [u8; 4], b: [u8; 4], tol: u8) -> bool {
    a[0].abs_diff(b[0]) <= tol
        && a[1].abs_diff(b[1]) <= tol
        && a[2].abs_diff(b[2]) <= tol
        && a[3].abs_diff(b[3]) <= tol
}

fn approx_span(got: Option<(f32, f32)>, want: Option<(f32, f32)>, eps: f32) -> bool {
    match (got, want) {
        (None, None) => true,
        (Some((a0, a1)), Some((b0, b1))) => (a0 - b0).abs() <= eps && (a1 - b1).abs() <= eps,
        _ => false,
    }
}

fn rgba_eq(a: [f32; 4], c: Color) -> bool {
    let b = c.to_linear_rgba().to_array();
    (0..4).all(|i| (a[i] - b[i]).abs() < 1e-4)
}

fn scene_stroke_draws(b: &Bench) -> Vec<(morf::geometry::Rect, [f32; 4], f32)> {
    let mut out = Vec::new();
    for cmd in &b.ui.scene().commands {
        match cmd {
            PaintCmd::Draw(Draw::Stroke {
                path,
                paint: Paint::Solid(c),
                style,
            }) => {
                out.push((path.bounds(), *c, style.width));
            }
            PaintCmd::Draws { draws, offset } => {
                for draw in draws.iter() {
                    if let Draw::Stroke {
                        path,
                        paint: Paint::Solid(c),
                        style,
                    } = draw
                    {
                        let mut rect = path.bounds();
                        rect.x += offset[0];
                        rect.y += offset[1];
                        out.push((rect, *c, style.width));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[test]
fn split_spans_exact_points_bounds_symmetry_continuity_and_non_finite() {
    let eps = 1e-6;
    let cases = [
        (0.0_f32, [Some((0.0_f32, 0.25_f32)), Some((0.75, 1.0))]),
        (0.25, [Some((0.0, 0.375)), Some((0.625, 1.0))]),
        (0.5, [Some((0.0, 1.0)), None]),
        (0.75, [Some((0.125, 0.875)), None]),
        (1.0, [Some((0.25, 0.75)), None]),
        // Clamping beyond [0, 1].
        (-0.5, [Some((0.0, 0.25)), Some((0.75, 1.0))]),
        (1.5, [Some((0.25, 0.75)), None]),
        // Non-finite inputs fall back to balanced 0.5.
        (f32::NAN, [Some((0.0, 1.0)), None]),
        (f32::NEG_INFINITY, [Some((0.0, 1.0)), None]),
        (f32::INFINITY, [Some((0.0, 1.0)), None]),
    ];

    for (norm, want) in cases {
        let got = split_spans(norm);
        assert!(
            approx_span(got[0], want[0], eps) && approx_span(got[1], want[1], eps),
            "norm={norm:?}: got={got:?} want={want:?}"
        );
    }

    // Bounds & mirror symmetry across 0.5 over the full [0, 1] range.
    for i in 0..=100 {
        let norm = i as f32 / 100.0;
        let spans = split_spans(norm);
        for (lo, hi) in spans.into_iter().flatten() {
            assert!(
                (0.0..=1.0).contains(&lo) && (0.0..=1.0).contains(&hi) && hi > lo,
                "out-of-bounds span at norm={norm}: ({lo}, {hi})"
            );
        }
        match spans {
            [Some((lo, hi)), None] => {
                assert!(
                    ((1.0 - hi) - lo).abs() <= 1e-5,
                    "single span not symmetric at norm={norm}: ({lo}, {hi})"
                );
            }
            [Some((l0, l1)), Some((r0, r1))] => {
                assert!(
                    (l0 - (1.0 - r1)).abs() <= 1e-5 && (l1 - (1.0 - r0)).abs() <= 1e-5,
                    "split spans not symmetric at norm={norm}: ({l0}, {l1}) vs ({r0}, {r1})"
                );
                assert!(l1 < r0, "split spans overlapped at norm={norm}");
            }
            other => panic!("unexpected span shape at norm={norm}: {other:?}"),
        }
    }

    // Continuity at 0.5: approaching from below fills [0, 0.5 - delta] U [0.5 + delta, 1].
    let below = split_spans(0.5 - 1e-5);
    let [Some((l0, l1)), Some((r0, r1))] = below else {
        panic!("expected two spans below 0.5, got {below:?}");
    };
    assert!(l0 == 0.0 && r1 == 1.0);
    assert!((l1 - 0.5).abs() < 1e-4 && (r0 - 0.5).abs() < 1e-4);
}

#[test]
fn knob_face_split_emits_two_divider_strokes_and_omits_pointer_and_detent() {
    let t = Tokens::studio();
    let st = KnobStyle::flat();
    let track_color = t.tone(st.track);
    let dim_detent = t.tone(Tone::Dim).with_alpha(0.45);

    let render_strokes = |arc: KnobArc, style: KnobStyle, norm: f32| {
        let mut b = Bench::new((140.0, 140.0));
        let mut build = |_: &mut morf::Ui| {
            row([knob_face(&t, norm)
                .style(style)
                .polarity(Polarity::Bipolar)
                .arc(arc)
                .size(100.0)
                .el()
                .id("kf")])
            .pad(20.0)
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        (b.rect("kf"), scene_stroke_draws(&b))
    };

    // Baseline Standard flat knob at 0.5 emits: track + detent + bipolar center tick + pointer.
    let (r_std, strokes_std) = render_strokes(KnobArc::Standard, st, 0.5);
    let cap_r = r_std.w * 0.5 * (st.ring - st.width * 0.5 - st.inset);
    let cx = r_std.x + r_std.w * 0.5;
    let cy = r_std.y + r_std.h * 0.5;
    let contained_in_cap = |rect: morf::geometry::Rect| {
        rect.x > cx - cap_r
            && rect.x + rect.w < cx + cap_r
            && rect.y > cy - cap_r
            && rect.y + rect.h < cy + cap_r
    };
    assert!(
        strokes_std
            .iter()
            .any(|(rect, _, _)| contained_in_cap(*rect)),
        "Standard flat knob should emit a pointer stroke inside the cap"
    );

    // Split flat knob at 0.0, 0.5, 1.0:
    // - emits zero strokes inside the cap (no pointer)
    // - emits zero detent strokes (Tone::Dim @ 0.45)
    // - emits two radial divider strokes at 0.25 and 0.75 in `track_color`
    for norm in [0.0_f32, 0.5, 1.0] {
        let (r, strokes) = render_strokes(KnobArc::Split, st, norm);
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let rad = r.w.min(r.h) * 0.5;
        let active_ring = rad * st.ring;
        let active_w = rad * st.width;
        let expected_slit_w = (active_w * 0.20).max(t.stroke.hairline * 1.4);

        assert!(
            !strokes.iter().any(|(rect, _, _)| contained_in_cap(*rect)),
            "Split flat knob at norm={norm} must emit zero pointer strokes inside cap"
        );
        assert!(
            !strokes.iter().any(|(_, col, _)| rgba_eq(*col, dim_detent)),
            "Split flat knob at norm={norm} must suppress 12-o'clock bipolar detent stroke"
        );

        let dividers: Vec<_> = strokes
            .iter()
            .filter(|(_, col, w)| rgba_eq(*col, track_color) && (*w - expected_slit_w).abs() < 0.05)
            .collect();
        assert_eq!(
            dividers.len(),
            2,
            "Split knob at norm={norm} must emit exactly 2 radial divider strokes, got {dividers:?}"
        );

        // Verify each divider's bounding center matches on_sweep(c, active_ring, 0.25 / 0.75).
        for at in [0.25_f32, 0.75_f32] {
            let expected_mid = on_sweep(c, active_ring, at);
            assert!(
                dividers.iter().any(|(rect, _, _)| {
                    let mx = rect.x + rect.w * 0.5;
                    let my = rect.y + rect.h * 0.5;
                    (mx - expected_mid.x).hypot(my - expected_mid.y) < 1.5
                }),
                "missing divider at t={at} (expected around {expected_mid:?}) in {dividers:?}"
            );
        }
    }

    // Machined body with KnobArc::Split also suppresses its built-in pointer groove.
    let (_, machined_strokes) = render_strokes(KnobArc::Split, KnobStyle::machined(), 0.5);
    assert!(
        !machined_strokes
            .iter()
            .any(|(rect, _, w)| contained_in_cap(*rect) && *w > t.stroke.hairline * 1.2),
        "Split Machined knob must suppress its recessed pointer groove"
    );
}

#[test]
fn knob_face_split_pixel_oracle_and_cache_key() {
    let t = Tokens::studio();
    let st = KnobStyle::flat();
    let mut b = Bench::new((140.0, 140.0));

    let mut render = |arc: KnobArc, norm: f32| {
        let mut build = |_: &mut morf::Ui| {
            row([knob_face(&t, norm)
                .style(st)
                .polarity(Polarity::Bipolar)
                .arc(arc)
                .size(100.0)
                .el()
                .id("ks")])
            .pad(20.0)
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        (b.rect("ks"), b.render(2.0))
    };

    let sample_ring = |px, r: morf::prelude::Rect, t_pos: f32| {
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let rad = r.w.min(r.h) * 0.5;
        let pt = on_sweep(c, rad * st.ring, t_pos);
        pixel(px, pt.x * 2.0, pt.y * 2.0)
    };

    // 1. Standard at 0.5 vs Split at 0.5 in the SAME Bench verifies canvas_keyed cache key includes `arc`.
    let (r, px_std) = render(KnobArc::Standard, 0.5);
    let (_, px_both) = render(KnobArc::Split, 0.5);
    assert!(
        luma(sample_ring(&px_both, r, 0.125)) > luma(sample_ring(&px_std, r, 0.125)) + 30.0,
        "Split at 0.5 must invalidate Standard cache and light outer wings"
    );

    // At 0.5 (Both): wings (0.125, 0.875) and center (0.5) are all lit; dividers (0.25, 0.75) cut dark.
    let wing_l = sample_ring(&px_both, r, 0.125);
    let top = sample_ring(&px_both, r, 0.5);
    let wing_r = sample_ring(&px_both, r, 0.875);
    let div_l = sample_ring(&px_both, r, 0.25);
    let div_r = sample_ring(&px_both, r, 0.75);
    assert!(
        near(wing_l, top, 12) && near(wing_r, top, 12),
        "Both (0.5) should light wings and top equally: L={wing_l:?} top={top:?} R={wing_r:?}"
    );
    assert!(
        luma(top) > luma(div_l) + 30.0 && luma(top) > luma(div_r) + 30.0,
        "Dividers at 0.25 and 0.75 must cut dark through filled arc: top={top:?} divL={div_l:?} divR={div_r:?}"
    );

    // Cap interior along 12 o'clock (where flat()'s pointer would sit at 0.5) matches cap center (no needle).
    let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let rad = r.w.min(r.h) * 0.5;
    let cap_center = pixel(&px_both, c.x * 2.0, c.y * 2.0);
    let pointer_spot = on_sweep(c, rad * 0.45, 0.5);
    let cap_top = pixel(&px_both, pointer_spot.x * 2.0, pointer_spot.y * 2.0);
    assert!(
        near(cap_center, cap_top, 4),
        "Split knob cap must have no pointer line: center={cap_center:?} top={cap_top:?}"
    );

    // 2. Side (0.0): outer wings lit, top center empty dark track.
    let (_, px_side) = render(KnobArc::Split, 0.0);
    assert!(
        luma(sample_ring(&px_side, r, 0.125)) > luma(sample_ring(&px_side, r, 0.5)) + 30.0
            && luma(sample_ring(&px_side, r, 0.875)) > luma(sample_ring(&px_side, r, 0.5)) + 30.0,
        "Side (0.0) must fill outer wings and leave top center dark"
    );

    // 3. Mid (1.0): top center lit, outer wings empty dark track.
    let (_, px_mid) = render(KnobArc::Split, 1.0);
    assert!(
        luma(sample_ring(&px_mid, r, 0.5)) > luma(sample_ring(&px_mid, r, 0.125)) + 30.0
            && luma(sample_ring(&px_mid, r, 0.5)) > luma(sample_ring(&px_mid, r, 0.875)) + 30.0,
        "Mid (1.0) must fill top center and leave outer wings dark"
    );
}

#[test]
fn knob_and_value_control_builders_forward_split_arc() {
    let t = Tokens::studio();
    let st = KnobStyle::flat();

    // Test Knob::arc(KnobArc::Split).
    {
        let mut v = Recorder::new("kb_split", 1.0);
        let mut b = Bench::new((140.0, 160.0));
        let mut build = |ui: &mut morf::Ui| {
            row([knob(ui, &t, &mut v)
                .style(st)
                .bipolar(true)
                .arc(KnobArc::Split)
                .size(100.0)
                .el()])
            .pad(20.0)
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let strokes = scene_stroke_draws(&b);
        let track_color = t.tone(st.track);
        let expected_slit_w = (50.0 * st.width * 0.20).max(t.stroke.hairline * 1.4);
        let dividers = strokes
            .iter()
            .filter(|(_, col, w)| rgba_eq(*col, track_color) && (*w - expected_slit_w).abs() < 0.05)
            .count();
        assert_eq!(dividers, 2, "Knob::arc(Split) must emit 2 divider slits");
    }

    // Test ValueControl::knob_arc(KnobArc::Split).
    {
        let mut v = Recorder::new("vc_split", 0.0);
        let mut b = Bench::new((140.0, 160.0));
        let mut build = |ui: &mut morf::Ui| {
            row([value(&mut v)
                .face(ControlFace::Knob)
                .knob_style(st)
                .knob_arc(KnobArc::Split)
                .bipolar(true)
                .bare()
                .el(ui, &t)])
            .pad(20.0)
            .w(Len::Fill)
            .h(Len::Fill)
            .fill(t.tone(Tone::Canvas))
        };
        b.frame(Default::default(), &mut build);
        let strokes = scene_stroke_draws(&b);
        let track_color = t.tone(st.track);
        let rad = t.size.knob * 0.5;
        let expected_slit_w = (rad * st.width * 0.20).max(t.stroke.hairline * 1.4);
        let dividers = strokes
            .iter()
            .filter(|(_, col, w)| rgba_eq(*col, track_color) && (*w - expected_slit_w).abs() < 0.05)
            .count();
        assert_eq!(
            dividers, 2,
            "ValueControl::knob_arc(Split) must emit 2 divider slits"
        );
    }
}
