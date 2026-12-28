//! Shared projected micro-chord hit testing for continuous 2D curves.

use morf::geometry::Point;

/// Closest projected point on a sampled curve segment in screen space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurveHit {
    pub segment: usize,
    pub x: f32,
    pub y: f32,
    pub closest: Point,
    pub distance: f32,
}

/// Projects `target` onto one curve segment `[x_a, x_b]` (parameterized over `[w_a, w_b]` in
/// warped/normalized X space) using `steps` endpoint-clustered micro-chords, returning the
/// closest hit within `radius` screen pixels.
///
/// Using endpoint-clustered micro-chords (`w(s) = 0.15 s + 0.85 (3 s² - 2 s³)`) and projecting
/// onto each chord eliminates dead hit gaps on wide (`>= 3072 px`) spans, steep exponential
/// decays, and vertical steps.
#[expect(
    clippy::too_many_arguments,
    reason = "shared zero-alloc curve projection kernel across kit-curve and kit-data"
)]
#[must_use]
pub fn closest_on_segment(
    segment: usize,
    x_a: f32,
    x_b: f32,
    w_a: f32,
    w_b: f32,
    steps: usize,
    unwarp: impl Fn(f32) -> f32,
    eval_y: impl Fn(f32) -> f32,
    to_px: impl Fn(f32, f32) -> Point,
    target: Point,
    radius: f32,
) -> Option<CurveHit> {
    if steps == 0
        || !radius.is_finite()
        || radius <= 0.0
        || !x_a.is_finite()
        || !x_b.is_finite()
        || !w_a.is_finite()
        || !w_b.is_finite()
        || !target.x.is_finite()
        || !target.y.is_finite()
        || x_b < x_a
    {
        return None;
    }
    let mut best_d2 = radius * radius;
    let mut best: Option<(f32, f32, Point)> = None;
    let mut prev_x = x_a;
    let mut prev_y = eval_y(x_a);
    let mut prev_p = to_px(prev_x, prev_y);
    let mut prev_ok = prev_y.is_finite() && prev_p.x.is_finite() && prev_p.y.is_finite();

    for k in 1..=steps {
        let s = k as f32 / steps as f32;
        // Smooth endpoint-clustered bijection w'(s) > 0 resolves extreme exponential bends near knots.
        let w = 0.15 * s + 0.85 * s * s * (3.0 - 2.0 * s);
        let cur_x = if k == steps {
            x_b
        } else {
            let raw_x = unwarp(w_a + (w_b - w_a) * w);
            if !raw_x.is_finite() {
                prev_ok = false;
                continue;
            }
            raw_x.clamp(x_a, x_b)
        };
        let cur_y = eval_y(cur_x);
        let cur_p = to_px(cur_x, cur_y);
        let cur_ok = cur_y.is_finite() && cur_p.x.is_finite() && cur_p.y.is_finite();

        if prev_ok && cur_ok {
            let dx = cur_p.x - prev_p.x;
            let dy = cur_p.y - prev_p.y;
            let len2 = dx * dx + dy * dy;
            let frac = if len2 > 1e-10 {
                (((target.x - prev_p.x) * dx + (target.y - prev_p.y) * dy) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let q = Point::new(prev_p.x + frac * dx, prev_p.y + frac * dy);
            let d2 = (target.x - q.x).powi(2) + (target.y - q.y).powi(2);
            if d2 <= best_d2 {
                best_d2 = d2;
                let hit_x = prev_x + frac * (cur_x - prev_x);
                let hit_y = prev_y + frac * (cur_y - prev_y);
                best = Some((hit_x, hit_y, q));
            }
        }
        prev_x = cur_x;
        prev_y = cur_y;
        prev_p = cur_p;
        prev_ok = cur_ok;
    }

    best.map(|(x, y, closest)| CurveHit {
        segment,
        x,
        y,
        closest,
        distance: best_d2.sqrt(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_3072px_horizontal_and_steep_curves_have_zero_dead_gaps() {
        let width = 3072.0_f32;
        let height = 400.0_f32;
        let to_px = |x: f32, y: f32| Point::new(x * width, (1.0 - y) * height);

        // Probe every 11 px across a 3072 px horizontal span.
        for px in (0..=3072).step_by(11) {
            let hit = closest_on_segment(
                0,
                0.0,
                1.0,
                0.0,
                1.0,
                48,
                |w| w,
                |_| 0.5,
                to_px,
                Point::new(px as f32, height * 0.5 + 4.0),
                11.5,
            )
            .unwrap_or_else(|| panic!("dead gap at x={px}px on 3072px curve"));
            assert!(
                (hit.distance - 4.0).abs() < 0.25,
                "expected ~4px distance at x={px}, got {}",
                hit.distance
            );
        }

        // Steep cliff: y jumps from 0.0 to 1.0 between x=0.0 and x=0.002.
        let eval_steep = |x: f32| (x / 0.002).clamp(0.0, 1.0);
        let mid_hit = closest_on_segment(
            0,
            0.0,
            1.0,
            0.0,
            1.0,
            48,
            |w| w,
            eval_steep,
            to_px,
            Point::new(0.001 * width + 3.0, height * 0.5),
            11.5,
        )
        .expect("steep vertical cliff must remain hittable at midpoint");
        assert!(mid_hit.distance <= 4.0, "got {}", mid_hit.distance);
    }

    #[test]
    fn non_finite_bounds_and_targets_return_none_without_panicking() {
        let to_px = |x: f32, y: f32| Point::new(x * 200.0, (1.0 - y) * 100.0);
        for (xa, xb, target, radius) in [
            (f32::NAN, 1.0, Point::new(50.0, 50.0), 10.0),
            (0.0, f32::NAN, Point::new(50.0, 50.0), 10.0),
            (0.0, 1.0, Point::new(f32::NAN, 50.0), 10.0),
            (0.0, 1.0, Point::new(50.0, 50.0), f32::NAN),
            (0.0, 1.0, Point::new(50.0, 50.0), f32::INFINITY),
        ] {
            assert!(
                closest_on_segment(
                    0,
                    xa,
                    xb,
                    0.0,
                    1.0,
                    16,
                    |w| w,
                    |_| 0.5,
                    to_px,
                    target,
                    radius
                )
                .is_none()
            );
        }
        assert!(
            closest_on_segment(
                0,
                0.0,
                1.0,
                0.0,
                1.0,
                16,
                |_| f32::NAN,
                |_| f32::NAN,
                to_px,
                Point::new(50.0, 50.0),
                10.0,
            )
            .is_none()
        );
    }
}
