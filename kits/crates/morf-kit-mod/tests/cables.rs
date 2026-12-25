use morf::geometry::Point;
use morf_kit_mod::cable_curve;

fn pt(x: f32, y: f32) -> Point {
    Point::new(x, y)
}

#[test]
fn bezier_cable_geometry_finite_bounds() {
    let cases = [
        (pt(0.0, 0.0), pt(240.0, 120.0)),
        (pt(240.0, 120.0), pt(0.0, 0.0)),
        (pt(50.0, 50.0), pt(50.0, 50.0)),
        (pt(50.0, 0.0), pt(50.0, 300.0)),
        (pt(-10_000.0, 5_000.0), pt(10_000.0, -5_000.0)),
        (pt(f32::NAN, 10.0), pt(20.0, f32::INFINITY)),
    ];

    for (from, to) in cases {
        let curve = cable_curve(from, to);
        assert!(curve.is_finite(), "curve not finite for {from:?} -> {to:?}");
        let bounds = curve.bounds();
        assert!(
            bounds.x.is_finite()
                && bounds.y.is_finite()
                && bounds.w.is_finite()
                && bounds.h.is_finite()
                && bounds.w >= 0.0
                && bounds.h >= 0.0,
            "invalid bounds {bounds:?} for {from:?} -> {to:?}"
        );
        // Every sampled point must lie inside the convex-hull bounding box.
        for i in 0..=32 {
            let t = i as f32 / 32.0;
            let p = curve.eval(t);
            assert!(p.x.is_finite() && p.y.is_finite());
            assert!(
                p.x >= bounds.x - 1e-3
                    && p.x <= bounds.x + bounds.w + 1e-3
                    && p.y >= bounds.y - 1e-3
                    && p.y <= bounds.y + bounds.h + 1e-3,
                "sample {p:?} escaped bounds {bounds:?}"
            );
        }
        assert!((curve.eval(0.0).x - curve.p0.x).abs() < 1e-4);
        assert!((curve.eval(1.0).y - curve.p3.y).abs() < 1e-4);
    }
}
