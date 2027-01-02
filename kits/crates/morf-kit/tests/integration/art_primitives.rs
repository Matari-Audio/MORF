//! Integration tests for extended `morf_kit::art` primitives: token-driven linear gradients,
//! dashed stroke styles, and composable 2D affine transforms.

use std::f32::consts::FRAC_PI_2;

use morf::prelude::{col, row};
use morf_kit::testing::{Bench, pixel};
use morf_kit::{
    ArtCap, ArtGradient, ArtJoin, ArtPaint, ArtStop, ArtStroke, Shape, Tokens, Tone, Transform2D,
    art,
};

fn near(a: [u8; 4], b: [u8; 4], tol: u8) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= tol)
}

#[test]
fn transform2d_algebra_composition_and_edge_cases() {
    assert!(Transform2D::IDENTITY.is_identity());
    assert!(Transform2D::IDENTITY.is_finite());
    assert!((Transform2D::IDENTITY.scale_factor() - 1.0).abs() < 1e-6);
    assert_eq!(Transform2D::IDENTITY.apply((3.5, -2.0)), (3.5, -2.0));

    // Screen Y-down clockwise quarter-turn around (10, 20): (15, 20) -> (10, 25).
    let rot = Transform2D::rotate_around(10.0, 20.0, FRAC_PI_2);
    let fixed = rot.apply((10.0, 20.0));
    assert!((fixed.0 - 10.0).abs() < 1e-5 && (fixed.1 - 20.0).abs() < 1e-5);
    let turned = rot.apply((15.0, 20.0));
    assert!(
        (turned.0 - 10.0).abs() < 1e-4 && (turned.1 - 25.0).abs() < 1e-4,
        "expected (10, 25), got {turned:?}"
    );
    assert!((rot.scale_factor() - 1.0).abs() < 1e-5);

    // Composition order: `a.then(b)` applies `a` first, then `b`; `b.concat(a)` is identical.
    let a = Transform2D::translate(4.0, -2.0);
    let b = Transform2D::scale(2.0, 3.0);
    let c = Transform2D::shear(0.5, -0.25);
    let p = (1.5, 2.5);
    let via_then = a.then(b).then(c).apply(p);
    let via_concat = c.concat(b.concat(a)).apply(p);
    let step_by_step = c.apply(b.apply(a.apply(p)));
    assert!((via_then.0 - step_by_step.0).abs() < 1e-4);
    assert!((via_then.1 - step_by_step.1).abs() < 1e-4);
    assert!((via_concat.0 - step_by_step.0).abs() < 1e-4);
    assert!((via_concat.1 - step_by_step.1).abs() < 1e-4);

    assert!((Transform2D::uniform_scale(3.0).scale_factor() - 3.0).abs() < 1e-5);
    let bad = Transform2D::new(f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0);
    assert!(!bad.is_finite());
    assert_eq!(bad.scale_factor(), 0.0);
}

#[test]
fn art_linear_gradient_renders_token_stops_and_invalidates_on_theme_change() {
    let rect_contour = vec![vec![(0.0, 0.0), (2.0, 0.0), (2.0, 1.0), (0.0, 1.0)]];
    let gradient = ArtGradient::stops(
        (0.0, 0.5),
        (2.0, 0.5),
        vec![
            ArtStop::new(0.0, Tone::Danger, 1.0),
            ArtStop::new(1.0, Tone::Success, 1.0),
        ],
    );

    let mut t1 = Tokens::studio();
    let mut b = Bench::new((200.0, 100.0));
    let mut build = |_: &mut morf::Ui| {
        col([art(
            &t1,
            vec![Shape::gradient_fill(rect_contour.clone(), gradient.clone())],
            (2.0, 1.0),
            (120.0, 60.0),
            false,
        )
        .id("grad")])
        .pad(8.0)
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("grad");
    for scale in [1.0, 2.0] {
        let px = b.render(scale);
        let left = pixel(&px, (r.x + 2.0) * scale, (r.y + r.h * 0.5) * scale);
        let mid = pixel(&px, (r.x + r.w * 0.5) * scale, (r.y + r.h * 0.5) * scale);
        let right = pixel(&px, (r.x + r.w - 2.0) * scale, (r.y + r.h * 0.5) * scale);
        let danger = t1.tone(Tone::Danger).to_srgb_rgba8();
        let success = t1.tone(Tone::Success).to_srgb_rgba8();
        assert!(
            near(left, danger, 12),
            "{scale}x left {left:?} vs danger {danger:?}"
        );
        assert!(
            near(right, success, 12),
            "{scale}x right {right:?} vs success {success:?}"
        );
        assert!(
            !near(mid, danger, 16) && !near(mid, success, 16),
            "{scale}x mid {mid:?} should blend between danger {danger:?} and success {success:?}"
        );
    }

    // Swapping token colour must invalidate CanvasKey and re-render.
    t1.color.danger = t1.color.accent;
    let mut build2 = |_: &mut morf::Ui| {
        col([art(
            &t1,
            vec![Shape::gradient_fill(rect_contour.clone(), gradient.clone())],
            (2.0, 1.0),
            (120.0, 60.0),
            false,
        )
        .id("grad")])
        .pad(8.0)
    };
    b.frame(Default::default(), &mut build2);
    let px2 = b.render(1.0);
    let left2 = pixel(&px2, r.x + 2.0, r.y + r.h * 0.5);
    let accent = t1.tone(Tone::Accent).to_srgb_rgba8();
    assert!(
        near(left2, accent, 12),
        "token update must invalidate art cache: got {left2:?}, want {accent:?}"
    );
}

#[test]
fn art_dashed_stroke_renders_dashes_gaps_and_phase_offset() {
    let t = Tokens::graphite();
    let bg = t.tone(Tone::Well).to_srgb_rgba8();
    let accent = t.tone(Tone::Accent).to_srgb_rgba8();

    let render_dash = |offset: f32| {
        let mut b = Bench::new((220.0, 80.0));
        let stroke_shape = Shape::Stroke {
            pts: vec![(0.0, 0.5), (1.0, 0.5)],
            closed: false,
            style: ArtStroke::dashed(0.12, vec![0.2, 0.2])
                .cap(ArtCap::Butt)
                .join(ArtJoin::Bevel)
                .dash_offset(offset),
            paint: ArtPaint::from(Tone::Accent),
        };
        let mut build = |_: &mut morf::Ui| {
            col([art(
                &t,
                vec![stroke_shape.clone()],
                (1.0, 1.0),
                (160.0, 40.0),
                false,
            )
            .id("d")])
            .pad(8.0)
            .fill(t.tone(Tone::Well))
        };
        b.frame(Default::default(), &mut build);
        let r = b.rect("d");
        let px = b.render(2.0);
        // Note: `art` scales evenly by min(160/1, 40/1) = 40 -> x in [0..40] covers view [0..1].
        let sample = |vx: f32| pixel(&px, (r.x + vx * 40.0) * 2.0, (r.y + 20.0) * 2.0);
        (sample(0.10), sample(0.30), sample(0.50), sample(0.70))
    };

    let (d0, g0, d1, g1) = render_dash(0.0);
    assert!(near(d0, accent, 16), "dash 0 should be accent: {d0:?}");
    assert!(near(g0, bg, 16), "gap 0 should be background: {g0:?}");
    assert!(near(d1, accent, 16), "dash 1 should be accent: {d1:?}");
    assert!(near(g1, bg, 16), "gap 1 should be background: {g1:?}");

    // Shifting dash_offset by 0.2 swaps dashes and gaps.
    let (s0, s1, _, _) = render_dash(0.2);
    assert!(near(s0, bg, 16), "shifted 0.10 should be gap: {s0:?}");
    assert!(near(s1, accent, 16), "shifted 0.30 should be dash: {s1:?}");
}

#[test]
fn art_affine_transform_maps_nested_shapes_and_gradients() {
    let t = Tokens::studio();
    let bg = t.tone(Tone::Well).to_srgb_rgba8();
    let danger = t.tone(Tone::Danger).to_srgb_rgba8();

    // Small square at [0..0.25, 0..0.25], translated + rotated 90° clockwise around (0.5, 0.5):
    // centre (0.125, 0.125) -> offset (-0.375, -0.375) -> rotated (+0.375, -0.375) -> (0.875, 0.125).
    let square = Shape::Fill {
        contours: vec![vec![(0.0, 0.0), (0.25, 0.0), (0.25, 0.25), (0.0, 0.25)]],
        ink: Tone::Danger.into(),
        alpha: 1.0,
    };
    let nested = Shape::group(
        Transform2D::rotate_around(0.5, 0.5, FRAC_PI_2),
        vec![square.transformed(Transform2D::IDENTITY)],
    );

    let mut b = Bench::new((160.0, 160.0));
    let mut build = |_: &mut morf::Ui| {
        row([art(&t, vec![nested.clone()], (1.0, 1.0), (120.0, 120.0), false).id("xf")])
            .pad(8.0)
            .fill(t.tone(Tone::Well))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("xf");
    let px = b.render(2.0);
    let orig = pixel(&px, (r.x + 0.125 * r.w) * 2.0, (r.y + 0.125 * r.h) * 2.0);
    let dest = pixel(&px, (r.x + 0.875 * r.w) * 2.0, (r.y + 0.125 * r.h) * 2.0);
    assert!(
        near(orig, bg, 12),
        "untransformed origin should be empty background: {orig:?}"
    );
    assert!(
        near(dest, danger, 12),
        "rotated destination should match danger ink: {dest:?} vs {danger:?}"
    );
}

#[test]
fn art_rotated_music_glyph_renders_transformed_outline() {
    let t = super::common::music_tokens();
    let bg = t.tone(Tone::Well).to_srgb_rgba8();
    let accent = t.tone(Tone::Accent).to_srgb_rgba8();

    // Place NOTEHEAD (box x in [0..0.295*em], y in [-0.125*em..0.125*em]) at (1.0, 2.0) with em=2.0
    // (centre ~(1.295, 2.0)) and rotate 90° clockwise around (2.0, 2.0) -> centre ~(2.0, 1.295).
    let glyph = Shape::Glyph {
        ch: super::common::NOTEHEAD,
        at: (1.0, 2.0),
        em: 2.0,
        ink: Tone::Accent.into(),
    }
    .transformed(Transform2D::rotate_around(2.0, 2.0, FRAC_PI_2));

    let mut b = Bench::new((160.0, 160.0));
    let mut build = |_: &mut morf::Ui| {
        row([art(&t, vec![glyph.clone()], (4.0, 4.0), (120.0, 120.0), false).id("rot_g")])
            .pad(8.0)
            .fill(t.tone(Tone::Well))
    };
    b.frame(Default::default(), &mut build);
    let r = b.rect("rot_g");
    let px = b.render(2.0);
    let k = r.w / 4.0;
    let old_center = pixel(&px, (r.x + 1.3 * k) * 2.0, (r.y + 2.0 * k) * 2.0);
    let new_center = pixel(&px, (r.x + 2.0 * k) * 2.0, (r.y + 1.3 * k) * 2.0);
    assert!(
        near(old_center, bg, 12),
        "unrotated glyph origin should be empty: {old_center:?}"
    );
    assert!(
        near(new_center, accent, 20),
        "rotated glyph outline should paint accent at destination: {new_center:?} vs {accent:?}"
    );
}

#[test]
fn art_degenerate_bounds_and_invalid_shapes_never_panic() {
    let t = Tokens::studio();
    let degenerate_shapes = vec![
        Shape::Dot {
            at: (f32::NAN, 0.5),
            r: -1.0,
            ink: Tone::Accent.into(),
            alpha: f32::NAN,
        },
        Shape::dashed_line(
            vec![(0.0, 0.0)],
            2.0,
            vec![-1.0, f32::NAN],
            Tone::Accent,
            1.0,
        ),
        Shape::gradient_fill(
            vec![vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)]],
            ArtGradient::stops((0.5, 0.5), (0.5, 0.5), vec![]),
        ),
        Shape::gradient_fill(
            vec![vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)]],
            ArtGradient::stops(
                (0.5, 0.5),
                (0.5, 0.5),
                vec![ArtStop::new(0.5, Tone::Accent, 1.0)],
            ),
        ),
        Shape::gradient_stroke(
            vec![(0.0, 0.5), (1.0, 0.5)],
            false,
            ArtStroke::solid(0.0),
            ArtGradient::linear(
                (0.0, 0.0),
                (1.0, 1.0),
                (Tone::Accent, 1.0),
                (Tone::Dim, 0.0),
            ),
        ),
        Shape::group(
            Transform2D::new(f32::INFINITY, 0.0, 0.0, 1.0, 0.0, 0.0),
            vec![Shape::Dot {
                at: (0.5, 0.5),
                r: 0.2,
                ink: Tone::Accent.into(),
                alpha: 1.0,
            }],
        ),
    ];

    for (view, size) in [
        ((0.0, 0.0), (40.0, 40.0)),
        ((1.0, 1.0), (0.0, 0.0)),
        ((-2.0, 1.0), (40.0, 40.0)),
        ((f32::NAN, 1.0), (f32::INFINITY, -5.0)),
        ((1.0, 1.0), (40.0, 40.0)),
    ] {
        let mut b = Bench::new((80.0, 80.0));
        let mut build =
            |_: &mut morf::Ui| col([art(&t, degenerate_shapes.clone(), view, size, false)]);
        b.frame(Default::default(), &mut build);
        let _ = b.render(1.0);
    }
}
