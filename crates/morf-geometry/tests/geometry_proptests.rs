#![forbid(unsafe_code)]
//! Property-based geometry invariants for Bézier flattening and polyline dashing.

use morf_geometry::Point;
use morf_geometry::vector::{Path, dash_polyline};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn prop_cubic_bezier_flatten_and_dash_never_produce_nan(
        x1 in -200.0_f32..200.0,
        y1 in -200.0_f32..200.0,
        x2 in -200.0_f32..200.0,
        y2 in -200.0_f32..200.0,
        x3 in 1.0_f32..200.0,
        y3 in -200.0_f32..200.0,
        dash_on in 0.5_f32..16.0,
        dash_off in 0.5_f32..16.0,
    ) {
        let mut path = Path::new();
        path.move_to(Point::new(0.0, 0.0))
            .cubic_to(Point::new(x1, y1), Point::new(x2, y2), Point::new(x3, y3));
        for (pts, closed) in path.flatten(0.5) {
            for p in &pts {
                prop_assert!(p.x.is_finite() && p.y.is_finite());
            }
            for seg in dash_polyline(&pts, closed, &[dash_on, dash_off], 0.0) {
                for p in &seg {
                    prop_assert!(p.x.is_finite() && p.y.is_finite());
                }
            }
        }
    }
}
