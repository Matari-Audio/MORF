//! Pure cable Bézier geometry, port snapping, and radial pie/ring arc math.

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use morf::geometry::{Point, Rect};
use morf::prelude::Path;

use crate::model::{ModPolarity, ModTargetId};

/// Minimum horizontal tangent length for short or vertical cables.
const MIN_TANGENT_PX: f32 = 24.0;
/// Maximum horizontal tangent length so long cables remain taut rather than ballooning.
const MAX_TANGENT_PX: f32 = 180.0;
/// Fraction of horizontal span used as tangent length.
const TANGENT_SPAN_RATIO: f32 = 0.45;
/// Canonical 270° knob sweep start angle (7:30 clock position in screen coordinates).
const KNOB_START_ANGLE: f32 = 0.75 * PI;
/// Canonical 270° knob sweep total angle.
const KNOB_SWEEP_ANGLE: f32 = 1.5 * PI;
/// Threshold below which depth arcs are omitted as empty.
const DEPTH_EPSILON: f32 = 1e-4;

/// Returns `true` if both coordinates of `p` are finite.
#[must_use]
pub const fn is_finite_point(p: Point) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

fn sanitize_point(p: Point) -> Point {
    Point::new(
        if p.x.is_finite() { p.x } else { 0.0 },
        if p.y.is_finite() { p.y } else { 0.0 },
    )
}

/// Anchored target-port centre used for hit-testing and snap-to-port during drag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PortAnchor {
    pub id: ModTargetId,
    pub center: Point,
}

impl PortAnchor {
    /// Creates a new target-port anchor.
    #[must_use]
    pub const fn new(id: ModTargetId, center: Point) -> Self {
        Self { id, center }
    }
}

/// Finds the nearest finite target port inside `snap_radius` of `pointer`.
///
/// Exact distance ties are broken deterministically by the smaller [`ModTargetId`].
#[must_use]
pub fn snap_target_port(
    pointer: Point,
    targets: &[PortAnchor],
    snap_radius: f32,
) -> Option<ModTargetId> {
    if !is_finite_point(pointer) || !snap_radius.is_finite() || snap_radius < 0.0 {
        return None;
    }
    let max_d2 = snap_radius * snap_radius;
    let mut best: Option<(f32, ModTargetId)> = None;
    for target in targets {
        if !is_finite_point(target.center) {
            continue;
        }
        let dx = target.center.x - pointer.x;
        let dy = target.center.y - pointer.y;
        let d2 = dx * dx + dy * dy;
        if !d2.is_finite() || d2 > max_d2 {
            continue;
        }
        let replace = match best {
            None => true,
            Some((best_d2, best_id)) => d2 < best_d2 || (d2 == best_d2 && target.id < best_id),
        };
        if replace {
            best = Some((d2, target.id));
        }
    }
    best.map(|(_, id)| id)
}

/// A cubic Bézier cable connecting two port centres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CableCurve {
    pub p0: Point,
    pub c1: Point,
    pub c2: Point,
    pub p3: Point,
}

/// Constructs a smooth S-curve cubic Bézier cable between `from` and `to`.
///
/// Non-finite endpoints are sanitized to `(0.0, 0.0)` so the resulting curve is always finite.
#[must_use]
pub fn cable_curve(from: Point, to: Point) -> CableCurve {
    let p0 = sanitize_point(from);
    let p3 = sanitize_point(to);
    let dx = p3.x - p0.x;
    let dy = p3.y - p0.y;
    let dist = (dx * dx + dy * dy).sqrt();
    if !dist.is_finite() || dist <= 1e-4 {
        return CableCurve {
            p0,
            c1: p0,
            c2: p3,
            p3,
        };
    }
    let tangent = (dx.abs() * TANGENT_SPAN_RATIO)
        .max(dy.abs() * 0.25)
        .clamp(MIN_TANGENT_PX.min(dist * 0.5), MAX_TANGENT_PX);
    // Keep tangents flowing horizontally when moving left-to-right, and softly bowing outward
    // when routing backward so cables never fold into a sharp cusp.
    let dir = if dx >= 0.0 { 1.0 } else { -1.0 };
    let c1 = Point::new(p0.x + tangent * dir, p0.y);
    let c2 = Point::new(p3.x - tangent * dir, p3.y);
    CableCurve { p0, c1, c2, p3 }
}

impl CableCurve {
    /// Returns `true` if all four control points have finite coordinates.
    #[must_use]
    pub const fn is_finite(&self) -> bool {
        is_finite_point(self.p0)
            && is_finite_point(self.c1)
            && is_finite_point(self.c2)
            && is_finite_point(self.p3)
    }

    /// Evaluates the cubic Bézier at parameter `t` (clamped to `[0.0, 1.0]`).
    #[must_use]
    pub fn eval(&self, t: f32) -> Point {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let u = 1.0 - t;
        let u2 = u * u;
        let t2 = t * t;
        let b0 = u2 * u;
        let b1 = 3.0 * u2 * t;
        let b2 = 3.0 * u * t2;
        let b3 = t2 * t;
        Point::new(
            b0 * self.p0.x + b1 * self.c1.x + b2 * self.c2.x + b3 * self.p3.x,
            b0 * self.p0.y + b1 * self.c1.y + b2 * self.c2.y + b3 * self.p3.y,
        )
    }

    /// Returns a conservative finite axis-aligned bounding box covering the entire curve.
    ///
    /// Because a cubic Bézier lies strictly within the convex hull of its control points, the
    /// control-polygon bounds always enclose every point `eval(t)` for `t in [0.0, 1.0]`.
    #[must_use]
    pub fn bounds(&self) -> Rect {
        let pts = [self.p0, self.c1, self.c2, self.p3].map(sanitize_point);
        let mut min_x = pts[0].x;
        let mut max_x = pts[0].x;
        let mut min_y = pts[0].y;
        let mut max_y = pts[0].y;
        for p in &pts[1..] {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
            min_y = min_y.min(p.y);
            max_y = max_y.max(p.y);
        }
        let w = (max_x - min_x).max(0.0);
        let h = (max_y - min_y).max(0.0);
        Rect::new(
            min_x,
            min_y,
            if w.is_finite() { w } else { 0.0 },
            if h.is_finite() { h } else { 0.0 },
        )
    }

    /// Minimum Euclidean distance from `point` to this curve across `samples` segments.
    #[must_use]
    pub fn distance_to_point(&self, point: Point, samples: usize) -> f32 {
        if !is_finite_point(point) || !self.is_finite() {
            return f32::INFINITY;
        }
        let n = samples.max(1);
        let mut best_d2 = f32::INFINITY;
        let mut prev = self.p0;
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let curr = self.eval(t);
            let d2 = point_to_segment_dist_sq(point, prev, curr);
            if d2 < best_d2 {
                best_d2 = d2;
            }
            prev = curr;
        }
        best_d2.sqrt()
    }

    /// Converts this curve into a MORF vector [`Path`].
    #[must_use]
    pub fn to_path(&self) -> Path {
        let mut path = Path::new();
        path.move_to(sanitize_point(self.p0));
        path.cubic_to(
            sanitize_point(self.c1),
            sanitize_point(self.c2),
            sanitize_point(self.p3),
        );
        path
    }
}

fn point_to_segment_dist_sq(p: Point, a: Point, b: Point) -> f32 {
    let abx = b.x - a.x;
    let aby = b.y - a.y;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= 1e-8 || !len_sq.is_finite() {
        let dx = p.x - a.x;
        let dy = p.y - a.y;
        return dx * dx + dy * dy;
    }
    let t = (((p.x - a.x) * abx + (p.y - a.y) * aby) / len_sq).clamp(0.0, 1.0);
    let proj_x = a.x + abx * t;
    let proj_y = a.y + aby * t;
    let dx = p.x - proj_x;
    let dy = p.y - proj_y;
    dx * dx + dy * dy
}

/// Computes `(start_angle, sweep_angle)` in radians for a 270° knob modulation arc.
///
/// Returns `None` when the effective depth is zero or non-finite.
#[must_use]
pub fn pie_arc_angles(base_norm: f32, depth: f32, polarity: ModPolarity) -> Option<(f32, f32)> {
    if !base_norm.is_finite() || !depth.is_finite() {
        return None;
    }
    let base = base_norm.clamp(0.0, 1.0);
    let d = polarity.clamp_depth(depth);
    if d.abs() <= DEPTH_EPSILON {
        return None;
    }
    let (lo, hi) = match polarity {
        ModPolarity::Unipolar => {
            let end = (base + d).clamp(0.0, 1.0);
            (base.min(end), base.max(end))
        }
        ModPolarity::Bipolar => {
            let span = d.abs();
            ((base - span).clamp(0.0, 1.0), (base + span).clamp(0.0, 1.0))
        }
    };
    let span = hi - lo;
    if span <= DEPTH_EPSILON {
        return None;
    }
    Some((
        KNOB_START_ANGLE + KNOB_SWEEP_ANGLE * lo,
        KNOB_SWEEP_ANGLE * span,
    ))
}

/// Computes `(start_angle, signed_sweep_angle)` in radians for a compact 360° target badge ring.
///
/// Starts at 12 o'clock (`-FRAC_PI_2`) and sweeps clockwise for positive depth or
/// counter-clockwise for negative bipolar depth. Returns `None` when depth is zero or non-finite.
#[must_use]
pub fn ring_arc_angles(depth: f32, polarity: ModPolarity) -> Option<(f32, f32)> {
    if !depth.is_finite() {
        return None;
    }
    let d = polarity.clamp_depth(depth);
    if d.abs() <= DEPTH_EPSILON {
        return None;
    }
    Some((-FRAC_PI_2, d * TAU))
}
