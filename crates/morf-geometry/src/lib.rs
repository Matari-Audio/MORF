#![forbid(unsafe_code)]

//! Exact 2D geometry primitives, SVG path parsing, vector stroke expansion, and image utilities.

pub mod image;
pub mod svg;
pub mod vector;
pub use image::{
    Fit, Image, ImageFilter, ImageFormat, ImageStyle, RAW_DB_MIN, RAW_DB_SPAN, Texels, ValueToneMap,
};
pub use svg::{SvgDocument, SvgError, SvgShape, parse_svg_color, parse_svg_path_data};
pub use vector::{
    Border, BorderAlign, CanvasCache, Cap, ColorStop, ColorStops, Draw, DrawFont, DrawFontMetrics,
    DrawText, DrawTextAlign, FillRule, Gradient, Join, Paint, Path, PathCmd, SpreadMode,
    StrokeStyle, dash_polyline, expand_stroke,
};

use std::ops::{Add, Mul, Neg, Sub};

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
