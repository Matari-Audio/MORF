#![forbid(unsafe_code)]

//! Exact 2D geometry primitives, polygon CSG booleans (`Union`, `Difference`,
//! `Intersection`, `Xor`), adaptive convex/concave corner filleting, parallel
//! shell offsetting, squircle path generation, and GPU SDF fast-path classification.

pub mod image;
pub mod morph;
pub mod svg;
pub mod vector;
pub use image::{
    Fit, Image, ImageFilter, ImageFormat, ImageStyle, RAW_DB_MIN, RAW_DB_SPAN, Texels, ValueToneMap,
};
pub use morph::{AnimatedSvg, SvgKeyframe, align_contour_phase, morph_paths, resample_contour};
pub use svg::{SvgDocument, SvgError, SvgShape, parse_svg_color, parse_svg_path_data};
pub use vector::{
    Border, BorderAlign, CanvasCache, Cap, ColorStop, ColorStops, Draw, DrawFont, DrawFontMetrics,
    DrawText, DrawTextAlign, FillRule, Gradient, Join, Paint, Path, PathCmd, SpreadMode,
    StrokeStyle, dash_polyline, expand_stroke,
};

use std::f32::consts::{PI, TAU};
use std::ops::{Add, Mul, Neg, Sub};

const EPS: f32 = 1e-5;
const DEFAULT_MITER_LIMIT: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
    #[inline]
    pub fn dist_sq(self, other: Self) -> f32 {
        (self - other).length_sq()
    }
    #[inline]
    pub fn dist(self, other: Self) -> f32 {
        self.dist_sq(other).sqrt()
    }
    #[inline]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self::new(
            self.x + (other.x - self.x) * t,
            self.y + (other.y - self.y) * t,
        )
    }
    #[inline]
    pub fn approx_eq(self, other: Self, tol: f32) -> bool {
        (self.x - other.x).abs() <= tol && (self.y - other.y).abs() <= tol
    }
}

impl Sub for Point {
    type Output = Vec2;
    #[inline]
    fn sub(self, rhs: Self) -> Vec2 {
        Vec2::new(self.x - rhs.x, self.y - rhs.y)
    }
}
impl Add<Vec2> for Point {
    type Output = Point;
    #[inline]
    fn add(self, rhs: Vec2) -> Point {
        Point::new(self.x + rhs.x, self.y + rhs.y)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };
    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
    #[inline]
    pub fn dot(self, other: Self) -> f32 {
        self.x * other.x + self.y * other.y
    }
    #[inline]
    pub fn cross(self, other: Self) -> f32 {
        self.x * other.y - self.y * other.x
    }
    #[inline]
    pub fn length_sq(self) -> f32 {
        self.dot(self)
    }
    #[inline]
    pub fn length(self) -> f32 {
        self.length_sq().sqrt()
    }
    #[inline]
    pub fn normalize(self) -> Self {
        let len = self.length();
        if len <= 1e-12 {
            Self::ZERO
        } else {
            Self::new(self.x / len, self.y / len)
        }
    }
    #[inline]
    pub const fn perp(self) -> Self {
        Self::new(-self.y, self.x)
    }
}

impl Add for Vec2 {
    type Output = Self;
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y)
    }
}
impl Sub for Vec2 {
    type Output = Self;
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y)
    }
}
impl Mul<f32> for Vec2 {
    type Output = Self;
    #[inline]
    fn mul(self, rhs: f32) -> Self {
        Self::new(self.x * rhs, self.y * rhs)
    }
}
impl Neg for Vec2 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    #[inline]
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            x,
            y,
            w: w.max(0.0),
            h: h.max(0.0),
        }
    }
    #[inline]
    pub fn from_min_max(min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> Self {
        Self::new(
            min_x,
            min_y,
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
        )
    }
    #[inline]
    pub fn max_x(self) -> f32 {
        self.x + self.w
    }
    #[inline]
    pub fn max_y(self) -> f32 {
        self.y + self.h
    }
    #[inline]
    pub fn center(self) -> Point {
        Point::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
    #[inline]
    pub fn area(self) -> f32 {
        self.w * self.h
    }
    #[inline]
    pub fn inflate(self, delta: f32) -> Self {
        Self::new(
            self.x - delta,
            self.y - delta,
            (self.w + 2.0 * delta).max(0.0),
            (self.h + 2.0 * delta).max(0.0),
        )
    }
    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        self.x <= other.max_x()
            && self.max_x() >= other.x
            && self.y <= other.max_y()
            && self.max_y() >= other.y
    }
    pub fn to_polygon(self) -> Polygon {
        Polygon::new(vec![
            Point::new(self.x, self.y),
            Point::new(self.max_x(), self.y),
            Point::new(self.max_x(), self.max_y()),
            Point::new(self.x, self.max_y()),
        ])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RoundedRect {
    pub rect: Rect,
    pub radii: [f32; 4],
}

impl RoundedRect {
    #[inline]
    pub fn uniform(rect: Rect, radius: f32) -> Self {
        Self {
            rect,
            radii: [radius; 4],
        }
    }
    #[inline]
    pub fn clamped_radii(self) -> [f32; 4] {
        let lim = 0.5 * self.rect.w.min(self.rect.h);
        self.radii.map(|r| r.clamp(0.0, lim))
    }

    #[inline]
    pub fn sdf(self, p: Point) -> f32 {
        let (hx, hy) = (self.rect.w * 0.5, self.rect.h * 0.5);
        let (qx, qy) = (p.x - (self.rect.x + hx), p.y - (self.rect.y + hy));
        // Standard Y-down [TL, TR, BR, BL] corner radius quadrant mapping.
        let raw_r = match (qx > 0.0, qy > 0.0) {
            (false, false) => self.radii[0],
            (true, false) => self.radii[1],
            (true, true) => self.radii[2],
            (false, true) => self.radii[3],
        };
        let r = raw_r.clamp(0.0, hx.min(hy));
        let (bx, by) = (qx.abs() - hx + r, qy.abs() - hy + r);
        let (ox, oy) = (bx.max(0.0), by.max(0.0));
        bx.max(by).min(0.0) + (ox * ox + oy * oy).sqrt() - r
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Polygon {
    pub outer: Vec<Point>,
    pub holes: Vec<Vec<Point>>,
}

impl Polygon {
    pub fn new(outer: Vec<Point>) -> Self {
        let mut poly = Self {
            outer,
            holes: Vec::new(),
        };
        poly.normalize_winding();
        poly
    }
    pub fn with_holes(outer: Vec<Point>, holes: Vec<Vec<Point>>) -> Self {
        let mut poly = Self { outer, holes };
        poly.normalize_winding();
        poly
    }
    pub fn normalize_winding(&mut self) {
        if signed_area(&self.outer) < 0.0 {
            self.outer.reverse();
        }
        for hole in &mut self.holes {
            if signed_area(hole) > 0.0 {
                hole.reverse();
            }
        }
    }
    pub fn area(&self) -> f32 {
        (signed_area(&self.outer).abs()
            - self.holes.iter().map(|h| signed_area(h).abs()).sum::<f32>())
        .max(0.0)
    }
    #[inline]
    pub fn contains_point(&self, p: Point) -> bool {
        ring_contains_point(&self.outer, p) && !self.holes.iter().any(|h| ring_contains_point(h, p))
    }
}

#[inline]
pub fn signed_area(ring: &[Point]) -> f32 {
    if ring.len() < 3 {
        return 0.0;
    }
    let (mut sum, n) = (0.0_f64, ring.len());
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + 1) % n]);
        sum += (a.x as f64) * (b.y as f64) - (b.x as f64) * (a.y as f64);
    }
    (0.5 * sum) as f32
}

#[inline]
pub fn ring_contains_point(ring: &[Point], p: Point) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let (mut inside, mut j) = (false, n - 1);
    for i in 0..n {
        let (a, b) = (ring[i], ring[j]);
        if (a.y > p.y) != (b.y > p.y) && p.x < a.x + (p.y - a.y) * (b.x - a.x) / (b.y - a.y) {
            inside = !inside;
        }
        j = i;
    }
    inside
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BooleanOp {
    Union,
    Difference,
    Intersection,
    Xor,
}

impl BooleanOp {
    #[inline]
    fn eval(self, in_a: bool, in_b: bool) -> bool {
        match self {
            Self::Union => in_a || in_b,
            Self::Difference => in_a && !in_b,
            Self::Intersection => in_a && in_b,
            Self::Xor => in_a ^ in_b,
        }
    }
}

/// Exact 2D polygon CSG boolean via planar subdivision overlay (handles `Xor` & holes).
pub fn boolean_op(subject: &Polygon, clip: &Polygon, op: BooleanOp) -> Vec<Polygon> {
    let mut raw_segs = Vec::new();
    collect_poly_segments(subject, &mut raw_segs);
    collect_poly_segments(clip, &mut raw_segs);
    if raw_segs.is_empty() {
        return Vec::new();
    }

    let seg_count = raw_segs.len();
    let mut splits = vec![vec![0.0, 1.0]; seg_count];
    for i in 0..seg_count {
        let (a0, a1) = raw_segs[i];
        for (j, &(b0, b1)) in raw_segs.iter().enumerate().skip(i + 1) {
            let (left, right) = splits.split_at_mut(j);
            intersect_segments_into(a0, a1, b0, b1, &mut left[i], &mut right[0]);
        }
    }

    let (mut verts, mut atomic_edges) = (Vec::new(), Vec::new());
    for (seg_idx, (p0, p1)) in raw_segs.iter().enumerate() {
        let ts = &mut splits[seg_idx];
        ts.sort_by(|a, b| a.total_cmp(b));
        ts.dedup_by(|a, b| (*a - *b).abs() <= EPS);
        for w in ts.windows(2) {
            let (u_pt, v_pt) = (p0.lerp(*p1, w[0]), p0.lerp(*p1, w[1]));
            if u_pt.dist(v_pt) <= EPS {
                continue;
            }
            let (u, v) = (
                intern_vertex(&mut verts, u_pt),
                intern_vertex(&mut verts, v_pt),
            );
            if u == v {
                continue;
            }
            let key = if u < v { (u, v) } else { (v, u) };
            if !atomic_edges.contains(&key) {
                atomic_edges.push(key);
            }
        }
    }

    let mut directed = Vec::new();
    for &(u, v) in &atomic_edges {
        let (pu, pv) = (verts[u], verts[v]);
        let (mid, left_n) = (pu.lerp(pv, 0.5), (pv - pu).normalize().perp());
        let mut min_dist = pu.dist(pv) * 0.25;
        for &(eu, ev) in &atomic_edges {
            if eu == u || eu == v || ev == u || ev == v {
                continue;
            }
            let d = point_segment_dist(mid, verts[eu], verts[ev]);
            if d > EPS && d < min_dist {
                min_dist = d;
            }
        }
        let probe = (min_dist * 0.25).clamp(1e-5, 1e-3);
        let (p_left, p_right) = (mid + left_n * probe, mid + (-left_n) * probe);
        let keep_left = op.eval(subject.contains_point(p_left), clip.contains_point(p_left));
        let keep_right = op.eval(
            subject.contains_point(p_right),
            clip.contains_point(p_right),
        );
        if keep_left && !keep_right {
            directed.push((u, v));
        } else if !keep_left && keep_right {
            directed.push((v, u));
        }
    }

    let (mut outers, mut holes) = (Vec::new(), Vec::new());
    for ring in trace_directed_rings(&verts, &directed) {
        let cleaned = simplify_collinear(&ring);
        if cleaned.len() < 3 {
            continue;
        }
        let a = signed_area(&cleaned);
        if a > EPS {
            outers.push((cleaned, a));
        } else if a < -EPS {
            holes.push(cleaned);
        }
    }

    let mut result: Vec<Polygon> = outers
        .iter()
        .map(|(outer, _)| Polygon {
            outer: outer.clone(),
            holes: Vec::new(),
        })
        .collect();
    for hole in holes {
        let (sample, mut best_idx, mut best_area) =
            (interior_sample_point(&hole), None, f32::INFINITY);
        for (i, (outer, area)) in outers.iter().enumerate() {
            if *area < best_area && ring_contains_point(outer, sample) {
                best_area = *area;
                best_idx = Some(i);
            }
        }
        if let Some(idx) = best_idx {
            result[idx].holes.push(hole);
        }
    }
    result
}

/// Adaptive convex/concave corner filleting with half-edge clamping.
pub fn fillet_polygon(pts: &[Point], convex_r: f32, concave_r: f32, segments: usize) -> Vec<Point> {
    let n = pts.len();
    if n < 3 {
        return pts.to_vec();
    }
    let (winding, steps) = (
        if signed_area(pts) >= 0.0 { 1.0 } else { -1.0 },
        segments.max(1),
    );
    let mut out = Vec::with_capacity(n * (steps + 1));

    for i in 0..n {
        let (prev, curr, next) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
        let (v_in, v_out) = (curr - prev, next - curr);
        let (len_in, len_out) = (v_in.length(), v_out.length());
        if len_in <= EPS || len_out <= EPS {
            continue;
        }

        let turn = v_in.cross(v_out) * winding;
        let r_target = if turn > EPS {
            convex_r.max(0.0)
        } else if turn < -EPS {
            concave_r.max(0.0)
        } else {
            0.0
        };
        if r_target <= EPS {
            out.push(curr);
            continue;
        }

        let (u_in, u_out) = ((prev - curr).normalize(), (next - curr).normalize());
        let half = 0.5 * u_in.dot(u_out).clamp(-1.0, 1.0).acos();
        let (tan_half, sin_half) = (half.tan(), half.sin());
        if tan_half <= EPS || sin_half <= EPS {
            out.push(curr);
            continue;
        }

        let trim = (r_target / tan_half).min(0.5 * len_in.min(len_out));
        let r_eff = trim * tan_half;
        let (t1, t2) = (curr + u_in * trim, curr + u_out * trim);
        let center = curr + (u_in + u_out).normalize() * (r_eff / sin_half);
        let a1 = (t1.y - center.y).atan2(t1.x - center.x);
        let mut da = (t2.y - center.y).atan2(t2.x - center.x) - a1;
        if da > PI {
            da -= TAU;
        } else if da < -PI {
            da += TAU;
        }

        for k in 0..=steps {
            let (s, c) = (a1 + da * (k as f32 / steps as f32)).sin_cos();
            out.push(Point::new(center.x + r_eff * c, center.y + r_eff * s));
        }
    }
    dedup_ring(&out)
}

/// Parallel shell inset (`delta < 0`) or outset (`delta > 0`) with miter-limit clamping.
pub fn offset_polygon(pts: &[Point], delta: f32) -> Vec<Point> {
    let n = pts.len();
    if n < 3 || delta.abs() <= EPS {
        return pts.to_vec();
    }
    let (w, mut out) = (
        if signed_area(pts) >= 0.0 { 1.0 } else { -1.0 },
        Vec::with_capacity(n * 2),
    );

    for i in 0..n {
        let (prev, curr, next) = (pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]);
        let (e0, e1) = (curr - prev, next - curr);
        if e0.length() <= EPS || e1.length() <= EPS {
            continue;
        }
        let (n0, n1) = (
            Vec2::new(e0.y * w, -e0.x * w).normalize(),
            Vec2::new(e1.y * w, -e1.x * w).normalize(),
        );
        let (denom, bis) = (1.0 + n0.dot(n1), n0 + n1);
        let miter_len = if denom > 1e-6 {
            (delta / denom) * bis.length()
        } else {
            f32::INFINITY
        };
        if denom > 1e-6 && miter_len.abs() <= DEFAULT_MITER_LIMIT * delta.abs() {
            out.push(curr + bis * (delta / denom));
        } else {
            out.push(curr + n0 * delta);
            out.push(curr + n1 * delta);
        }
    }
    dedup_ring(&out)
}

/// Superellipse (squircle) closed CCW path generator for `rect` with exponent `n` (`4.0..=5.0`).
pub fn squircle_path(rect: Rect, n: f32, segments: usize) -> Vec<Point> {
    let (count, exp, c, rx, ry) = (
        segments.max(8),
        2.0 / n.max(0.5),
        rect.center(),
        rect.w * 0.5,
        rect.h * 0.5,
    );
    (0..count)
        .map(|i| {
            let (st, ct) = (TAU * (i as f32) / (count as f32)).sin_cos();
            Point::new(
                c.x + rx * ct.signum() * ct.abs().powf(exp),
                c.y + ry * st.signum() * st.abs().powf(exp),
            )
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq)]
pub enum SdfShape {
    Rect(Rect),
    RoundedRect(RoundedRect),
    Squircle { rect: Rect, n: f32 },
    Polygon(Polygon),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdfFastPath {
    GpuPrimitive,
    GpuBoolean { primitive_count: usize },
    CpuTessellation,
}

impl SdfFastPath {
    #[inline]
    pub const fn is_gpu(self) -> bool {
        !matches!(self, Self::CpuTessellation)
    }
}

#[inline]
pub fn classify_sdf_fast_path(shape: &SdfShape) -> SdfFastPath {
    match shape {
        SdfShape::Rect(_) | SdfShape::RoundedRect(_) => SdfFastPath::GpuPrimitive,
        SdfShape::Squircle { n, .. } if (2.0..=8.0).contains(n) => SdfFastPath::GpuPrimitive,
        SdfShape::Squircle { .. } | SdfShape::Polygon(_) => SdfFastPath::CpuTessellation,
    }
}

#[inline]
pub fn classify_boolean_fast_path(
    op: BooleanOp,
    a: &SdfShape,
    b: &SdfShape,
    max_gpu_primitives: usize,
) -> SdfFastPath {
    if !matches!(op, BooleanOp::Xor)
        && max_gpu_primitives >= 2
        && classify_sdf_fast_path(a).is_gpu()
        && classify_sdf_fast_path(b).is_gpu()
    {
        SdfFastPath::GpuBoolean { primitive_count: 2 }
    } else {
        SdfFastPath::CpuTessellation
    }
}

fn collect_poly_segments(poly: &Polygon, out: &mut Vec<(Point, Point)>) {
    collect_ring_segments(&poly.outer, out);
    for hole in &poly.holes {
        collect_ring_segments(hole, out);
    }
}

fn collect_ring_segments(ring: &[Point], out: &mut Vec<(Point, Point)>) {
    let n = ring.len();
    if n < 3 {
        return;
    }
    for i in 0..n {
        let (a, b) = (ring[i], ring[(i + 1) % n]);
        if a.dist(b) > EPS {
            out.push((a, b));
        }
    }
}

fn intersect_segments_into(
    a0: Point,
    a1: Point,
    b0: Point,
    b1: Point,
    splits_a: &mut Vec<f32>,
    splits_b: &mut Vec<f32>,
) {
    let (r, s, qp) = (a1 - a0, b1 - b0, b0 - a0);
    let denom = r.cross(s);
    if denom.abs() > 1e-8 {
        let (t, u) = (qp.cross(s) / denom, qp.cross(r) / denom);
        if (-EPS..=1.0 + EPS).contains(&t) && (-EPS..=1.0 + EPS).contains(&u) {
            let (tc, uc) = (t.clamp(0.0, 1.0), u.clamp(0.0, 1.0));
            if tc > EPS && tc < 1.0 - EPS {
                splits_a.push(tc);
            }
            if uc > EPS && uc < 1.0 - EPS {
                splits_b.push(uc);
            }
        }
    } else if qp.cross(r).abs() <= EPS * r.length().max(1.0) {
        let (r_len_sq, s_len_sq) = (r.length_sq(), s.length_sq());
        if r_len_sq > 1e-10 {
            for &p in &[b0, b1] {
                let t = (p - a0).dot(r) / r_len_sq;
                if t > EPS && t < 1.0 - EPS {
                    splits_a.push(t);
                }
            }
        }
        if s_len_sq > 1e-10 {
            for &p in &[a0, a1] {
                let u = (p - b0).dot(s) / s_len_sq;
                if u > EPS && u < 1.0 - EPS {
                    splits_b.push(u);
                }
            }
        }
    }
}

fn intern_vertex(verts: &mut Vec<Point>, p: Point) -> usize {
    if let Some(i) = verts.iter().position(|&e| e.approx_eq(p, EPS)) {
        return i;
    }
    verts.push(p);
    verts.len() - 1
}

#[inline]
fn point_segment_dist(p: Point, a: Point, b: Point) -> f32 {
    let ab = b - a;
    let len_sq = ab.length_sq();
    if len_sq <= 1e-12 {
        return p.dist(a);
    }
    p.dist(a.lerp(b, ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0)))
}

fn trace_directed_rings(verts: &[Point], directed: &[(usize, usize)]) -> Vec<Vec<Point>> {
    let (m, mut used, mut adj) = (
        directed.len(),
        vec![false; directed.len()],
        vec![Vec::new(); verts.len()],
    );
    for (ei, &(u, _)) in directed.iter().enumerate() {
        adj[u].push(ei);
    }

    let mut rings = Vec::new();
    for start_ei in 0..m {
        if used[start_ei] {
            continue;
        }
        let (mut ring, mut curr_ei, start_v) = (Vec::new(), start_ei, directed[start_ei].0);
        for _ in 0..=m {
            used[curr_ei] = true;
            let (u, v) = directed[curr_ei];
            ring.push(verts[u]);
            if v == start_v {
                break;
            }
            let in_dir = (verts[v] - verts[u]).normalize();
            let back_ang = (-in_dir.y).atan2(-in_dir.x);
            let (mut best_ei, mut best_turn) = (None, f32::INFINITY);
            for &cand in &adj[v] {
                if used[cand] {
                    continue;
                }
                let out_dir = (verts[directed[cand].1] - verts[v]).normalize();
                let mut turn = out_dir.y.atan2(out_dir.x) - back_ang;
                while turn <= 0.0 {
                    turn += TAU;
                }
                if turn < best_turn {
                    best_turn = turn;
                    best_ei = Some(cand);
                }
            }
            if let Some(next_ei) = best_ei {
                curr_ei = next_ei;
            } else {
                break;
            }
        }
        if ring.len() >= 3 {
            rings.push(ring);
        }
    }
    rings
}

fn dedup_ring(pts: &[Point]) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::with_capacity(pts.len());
    for &p in pts {
        if out.last().is_none_or(|&prev| !prev.approx_eq(p, EPS)) {
            out.push(p);
        }
    }
    while out.len() > 1 && out[0].approx_eq(*out.last().expect("last"), EPS) {
        out.pop();
    }
    out
}

fn simplify_collinear(pts: &[Point]) -> Vec<Point> {
    let ring = dedup_ring(pts);
    let n = ring.len();
    if n < 3 {
        return ring;
    }
    (0..n)
        .filter_map(|i| {
            let (prev, curr, next) = (ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]);
            ((curr - prev)
                .normalize()
                .cross((next - curr).normalize())
                .abs()
                > 1e-4)
                .then_some(curr)
        })
        .collect()
}

fn interior_sample_point(ring: &[Point]) -> Point {
    let n = ring.len();
    for i in 0..n {
        let (a, b, c) = (ring[(i + n - 1) % n], ring[i], ring[(i + 1) % n]);
        let cand = Point::new((a.x + b.x + c.x) / 3.0, (a.y + b.y + c.y) / 3.0);
        if ring_contains_point(ring, cand) {
            return cand;
        }
    }
    ring[0]
}
