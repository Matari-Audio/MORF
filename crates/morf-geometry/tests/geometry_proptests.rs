#![forbid(unsafe_code)]
//! Property-based geometry invariants for Bézier stroke expansion and 2D CSG booleans.

use morf_geometry::vector::{Cap, Join, Path, StrokeStyle, expand_stroke};
use morf_geometry::{BooleanOp, Point, Rect, boolean_op};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn prop_cubic_bezier_flatten_and_stroke_never_produce_nan(
        x1 in -200.0_f32..200.0,
        y1 in -200.0_f32..200.0,
        x2 in -200.0_f32..200.0,
        y2 in -200.0_f32..200.0,
        x3 in 1.0_f32..200.0,
        y3 in -200.0_f32..200.0,
        width in 0.5_f32..16.0,
    ) {
        let mut path = Path::new();
        path.move_to(Point::new(0.0, 0.0))
            .cubic_to(Point::new(x1, y1), Point::new(x2, y2), Point::new(x3, y3));
        let style = StrokeStyle {
            width,
            cap: Cap::Round,
            join: Join::Miter,
            ..StrokeStyle::default()
        };
        let polys = expand_stroke(&path, &style, 0.5);
        for poly in &polys {
            for p in &poly.outer {
                prop_assert!(p.x.is_finite() && p.y.is_finite());
            }
        }
    }

    #[test]
    fn prop_csg_xor_rects_produce_finite_non_negative_area(
        ax in 0.0_f32..50.0,
        ay in 0.0_f32..50.0,
        aw in 5.0_f32..100.0,
        ah in 5.0_f32..100.0,
        bx in 0.0_f32..50.0,
        by in 0.0_f32..50.0,
        bw in 5.0_f32..100.0,
        bh in 5.0_f32..100.0,
    ) {
        let a = Rect::new(ax, ay, aw, ah).to_polygon();
        let b = Rect::new(bx, by, bw, bh).to_polygon();
        let res = boolean_op(&a, &b, BooleanOp::Xor);
        for poly in &res {
            let area = poly.area();
            prop_assert!(area.is_finite() && area >= 0.0);
        }
    }
}
