//! Pure cable Bézier geometry, and ring arc math.

use std::f32::consts::{FRAC_PI_2, TAU};

use morf::geometry::{Point, Rect};
use morf::raw::Path;
use morf::{Id, Ui};

use crate::model::ModPolarity;

/// Minimum horizontal tangent length for short or vertical cables.
const MIN_TANGENT_PX: f32 = 24.0;
/// Maximum horizontal tangent length so long cables remain taut rather than ballooning.
const MAX_TANGENT_PX: f32 = 180.0;
/// Fraction of horizontal span used as tangent length.
const TANGENT_SPAN_RATIO: f32 = 0.45;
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

/// Anchor point on a port element's layout rectangle used by [`cable_endpoints_anchored`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PortAnchor {
    /// Geometric centre of the port rect.
    #[default]
    Center,
    /// Horizontal centre of the top edge.
    Top,
    /// Horizontal centre of the bottom edge.
    Bottom,
    /// Vertical centre of the left edge.
    Left,
    /// Vertical centre of the right edge.
    Right,
}

impl PortAnchor {
    /// Resolves this anchor to a window-space [`Point`] on `rect`.
    #[must_use]
    pub fn point_on(self, rect: morf::Rect) -> Point {
        match self {
            Self::Center => Point::new(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5),
            Self::Top => Point::new(rect.x + rect.w * 0.5, rect.y),
            Self::Bottom => Point::new(rect.x + rect.w * 0.5, rect.y + rect.h),
            Self::Left => Point::new(rect.x, rect.y + rect.h * 0.5),
            Self::Right => Point::new(rect.x + rect.w, rect.y + rect.h * 0.5),
        }
    }
}

/// Computes container-relative cable endpoints `(from, to)` from `ui.rect(...)` using explicit
/// [`PortAnchor`] edges on the source and target elements.
///
/// Returns `None` if any of `container_id`, `from_id`, or `to_id` has not been laid out yet or
/// resolves to non-finite coordinates.
#[must_use]
pub fn cable_endpoints_anchored(
    ui: &Ui,
    container_id: impl Into<Id>,
    from_id: impl Into<Id>,
    from_anchor: PortAnchor,
    to_id: impl Into<Id>,
    to_anchor: PortAnchor,
) -> Option<(Point, Point)> {
    let container = ui.rect(container_id)?;
    let from = ui.rect(from_id)?;
    let to = ui.rect(to_id)?;
    let p0_abs = from_anchor.point_on(from);
    let p1_abs = to_anchor.point_on(to);
    let p0 = Point::new(p0_abs.x - container.x, p0_abs.y - container.y);
    let p1 = Point::new(p1_abs.x - container.x, p1_abs.y - container.y);
    (is_finite_point(p0) && is_finite_point(p1)).then_some((p0, p1))
}

/// Computes container-relative centre-to-centre cable endpoints `(from, to)` from `ui.rect(...)`.
///
/// Returns `None` if any of `container_id`, `from_id`, or `to_id` has not been laid out yet or
/// resolves to non-finite coordinates.
#[must_use]
pub fn cable_endpoints_in(
    ui: &Ui,
    container_id: impl Into<Id>,
    from_id: impl Into<Id>,
    to_id: impl Into<Id>,
) -> Option<(Point, Point)> {
    cable_endpoints_anchored(
        ui,
        container_id,
        from_id,
        PortAnchor::Center,
        to_id,
        PortAnchor::Center,
    )
}
