#![forbid(unsafe_code)]
//! Path tiles for `PrimitiveKind::Path`, and the stroke geometry the CPU reference shares with it.
//!
//! One filled polygon, stroked sub-path or polyline becomes 32 px tiles that do not overlap, so each pixel of it
//! is shaded once (no double blend where its pieces meet). A tile lists the records its pixels need, stored as
//! [`GpuStyle`]s (`v0`, `v1`, `v2` = fill, border, specular) after the frame's styles:
//! - fill edge (`v2.x = 0`): `v0 = [ax, ay, bx, by]`. A pixel's coverage is the signed area of its square right
//!   of each edge, summed and clamped to `[0, 1]` (exact area coverage, as font rasterizers accumulate it).
//! - fill run (`v2.x = 1`): `v0 = [y0, y1, w, 0]`, the summed edges wholly left of the tile over `y0..y1`.
//! - stroke capsule (`v2.x = 2`): `v0 = [ax, ay, bx, by]`, `v1 = [ra, rb, cut_a]`, `v2 = [2, weight, cut_b]`.
//! - stroke join (`v2.x = 3`): convex quad `v0 = [p0, p1]`, `v1 = [p2, p3]`, `v2.y` = weight.
//!
//! A stroke pixel takes its largest record coverage, `clamp(0.5 - sd, 0, 1) * weight`. Strokes thinner than
//! 1 px are drawn 1 px wide with `weight` = their width, which keeps their area.

use crate::GpuStyle;
use morf_geometry::vector::{Cap, FillRule, Join, Path, StrokeStyle, dash_polyline};
use morf_geometry::{Point, Vec2};

/// Tile edge in device px.
pub const PATH_TILE: i32 = 32;
const FLATTEN_TOLERANCE: f32 = 0.25;

/// A tile: `rect` in device px and its records `first..first + count` of [`PathTiles::records`].
/// `count == 0` means the tile is wholly inside the fill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathTile {
    pub rect: [f32; 4],
    pub first: u32,
    pub count: u32,
}

/// One stroke shape: a capsule whose radius goes from `ra` to `rb`, or a convex join quad. `weight` scales the
/// coverage of strokes thinner than 1 px. `cut[i]` is the outward unit normal of a plane cutting end `i` (zero: a
/// round end) at `r |n x t|` from it: the end itself for a butt cap (`n = ±t`), the chord for a bevel join. Every
/// cut is a true edge of the stroke, never a seam inside it, since abutting pieces would each read half coverage.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StrokePiece {
    Capsule {
        a: [f32; 2],
        b: [f32; 2],
        ra: f32,
        rb: f32,
        cut: [[f32; 2]; 2],
        weight: f32,
    },
    Quad {
        q: [[f32; 2]; 4],
        weight: f32,
    },
}

impl StrokePiece {
    /// Coverage of the pixel centred at `p` (the shader's formula).
    #[must_use]
    pub fn coverage(&self, p: [f32; 2]) -> f32 {
        match *self {
            Self::Capsule {
                a,
                b,
                ra,
                rb,
                cut,
                weight,
            } => {
                let (ra, rb) = (ra.max(0.5), rb.max(0.5));
                let mut sd = sd_capsule(p, a, b, ra, rb);
                for (e, r, c) in [(a, ra, cut[0]), (b, rb, cut[1])] {
                    let len = c[0].hypot(c[1]);
                    if len > 0.0 {
                        let (nx, ny) = (c[0] / len, c[1] / len);
                        sd = sd.max((p[0] - e[0]) * nx + (p[1] - e[1]) * ny - (len - r - 1.0));
                    }
                }
                (0.5 - sd).clamp(0.0, 1.0) * weight
            }
            Self::Quad { q, weight } => (0.5 - sd_quad(p, q)).clamp(0.0, 1.0) * weight,
        }
    }

    /// Device bounds `[x0, y0, x1, y1]` of what the piece can cover.
    #[must_use]
    pub fn bounds(&self) -> [f32; 4] {
        match *self {
            Self::Capsule { a, b, ra, rb, .. } => {
                let r = ra.max(rb).max(0.5) + 1.0;
                [
                    a[0].min(b[0]) - r,
                    a[1].min(b[1]) - r,
                    a[0].max(b[0]) + r,
                    a[1].max(b[1]) + r,
                ]
            }
            Self::Quad { q, .. } => q.iter().fold(
                [
                    f32::INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::NEG_INFINITY,
                ],
                |b, v| {
                    [
                        b[0].min(v[0] - 1.0),
                        b[1].min(v[1] - 1.0),
                        b[2].max(v[0] + 1.0),
                        b[3].max(v[1] + 1.0),
                    ]
                },
            ),
        }
    }

    fn record(&self) -> GpuStyle {
        match *self {
            Self::Capsule {
                a,
                b,
                ra,
                rb,
                cut,
                weight,
            } => GpuStyle {
                fill_linear: [a[0], a[1], b[0], b[1]],
                border_linear: [ra, rb, cut[0][0], cut[0][1]],
                specular_linear: [2.0, weight, cut[1][0], cut[1][1]],
            },
            Self::Quad { q, weight } => GpuStyle {
                fill_linear: [q[0][0], q[0][1], q[1][0], q[1][1]],
                border_linear: [q[2][0], q[2][1], q[3][0], q[3][1]],
                specular_linear: [3.0, weight, 0.0, 0.0],
            },
        }
    }
}

/// Exact distance to a capsule whose radius goes linearly from `ra` at `a` to `rb` at `b` (negative inside).
#[must_use]
pub fn sd_capsule(p: [f32; 2], a: [f32; 2], b: [f32; 2], ra: f32, rb: f32) -> f32 {
    let (px, py, bx, by) = (p[0] - a[0], p[1] - a[1], b[0] - a[0], b[1] - a[1]);
    let (h, d) = (bx * bx + by * by, ra - rb);
    // One end circle holds the other (or a point): the larger circle is the shape.
    if h <= d * d + 1e-9 {
        return (px.hypot(py) - ra).min((px - bx).hypot(py - by) - rb);
    }
    let (qx, qy) = (((px * by - py * bx) / h).abs(), (px * bx + py * by) / h);
    let (cx, cy) = ((h - d * d).sqrt(), d);
    let (k, m, n) = (cx * qy - cy * qx, cx * qx + cy * qy, qx * qx + qy * qy);
    if k < 0.0 {
        (h * n).sqrt() - ra
    } else if k > cx {
        (h * (n + 1.0 - 2.0 * qy)).sqrt() - rb
    } else {
        m - ra
    }
}

/// Exact distance to the convex (or degenerate) quad `q` (negative inside).
#[must_use]
pub fn sd_quad(p: [f32; 2], q: [[f32; 2]; 4]) -> f32 {
    let (mut d, mut s) = (f32::INFINITY, 1.0f32);
    for i in 0..4 {
        let (vi, vj) = (q[i], q[(i + 3) % 4]);
        let (ex, ey, wx, wy) = (vj[0] - vi[0], vj[1] - vi[1], p[0] - vi[0], p[1] - vi[1]);
        let t = ((wx * ex + wy * ey) / (ex * ex + ey * ey).max(1e-12)).clamp(0.0, 1.0);
        d = d.min((wx - ex * t).powi(2) + (wy - ey * t).powi(2));
        let c = [p[1] >= vi[1], p[1] < vj[1], ex * wy > ey * wx];
        if c.iter().all(|&v| v) || c.iter().all(|&v| !v) {
            s = -s;
        }
    }
    s * d.sqrt()
}

/// Encodes a cut plane `(p - e) · n <= offset` into a 2D vector: zero = no cut, else `n * (offset + r.max(0.5) + 1.0)`.
#[inline]
fn encode_cut(n: Vec2, offset: f32, r: f32) -> [f32; 2] {
    let mag = (offset + r.max(0.5) + 1.0).max(1e-3);
    [n.x * mag, n.y * mag]
}

/// Pieces of a round-joined polyline with per-point width (`Draw::Polyline`).
pub fn polyline_pieces(points: &[(Point, f32)], cap: Cap, out: &mut Vec<StrokePiece>) {
    let mut pts: Vec<(Point, f32)> = Vec::with_capacity(points.len());
    for &(p, w) in points {
        if p.x.is_finite() && p.y.is_finite() && pts.last().is_none_or(|l| l.0 != p) {
            pts.push((p, w.max(0.0)));
        }
    }
    if pts.len() < 2 {
        return;
    }
    let last = pts.len() - 2;
    let first = out.len();
    for (i, s) in pts.windows(2).enumerate() {
        let ((a, wa), (b, wb)) = (s[0], s[1]);
        let (a, ca) = cap_end(a, b, wa * 0.5, cap, i == 0);
        let (b, cb) = cap_end(b, a, wb * 0.5, cap, i == last);
        out.push(StrokePiece::Capsule {
            a: [a.x, a.y],
            b: [b.x, b.y],
            ra: wa * 0.5,
            rb: wb * 0.5,
            cut: [ca, cb],
            weight: (wa * 0.5 + wb * 0.5).min(1.0),
        });
    }
    if cap != Cap::Round && last > 0 {
        let (p0, w0) = pts[0];
        let t_s = (p0 - pts[1].0).normalize();
        let p_s = if cap == Cap::Square {
            Point::new(p0.x + t_s.x * w0 * 0.5, p0.y + t_s.y * w0 * 0.5)
        } else {
            p0
        };
        let (pn, wn) = pts[pts.len() - 1];
        let t_e = (pn - pts[pts.len() - 2].0).normalize();
        let p_e = if cap == Cap::Square {
            Point::new(pn.x + t_e.x * wn * 0.5, pn.y + t_e.y * wn * 0.5)
        } else {
            pn
        };
        clip_interior_caps(&mut out[first..], p0, p_s, t_s, pn, p_e, t_e);
    }
}

/// Moves a path end `p` (whose segment runs toward `toward`) out by `h` for a square cap; returns the end and its
/// encoded cut (the outward direction at offset 0 for butt and square caps, zero when round or not a path end).
fn cap_end(p: Point, toward: Point, h: f32, cap: Cap, is_end: bool) -> (Point, [f32; 2]) {
    if !is_end || cap == Cap::Round {
        return (p, [0.0; 2]);
    }
    let t = (p - toward).normalize();
    let p = if cap == Cap::Square {
        Point::new(p.x + t.x * h, p.y + t.y * h)
    } else {
        p
    };
    (p, encode_cut(t, 0.0, h))
}

/// Clips interior segments whose round ends would otherwise protrude past an open polyline's butt or square cap plane.
fn clip_interior_caps(
    segs: &mut [StrokePiece],
    p0: Point,
    p_s: Point,
    t_s: Vec2,
    pn: Point,
    p_e: Point,
    t_e: Vec2,
) {
    let n = segs.len();
    for (i, piece) in segs.iter_mut().enumerate() {
        let StrokePiece::Capsule {
            a, b, ra, rb, cut, ..
        } = piece
        else {
            continue;
        };
        let (ab_x, ab_y) = (b[0] - a[0], b[1] - a[1]);
        let seg_len = ab_x.hypot(ab_y);
        if seg_len <= 1e-6 {
            continue;
        }
        let (ra_eff, rb_eff) = (ra.max(0.5), rb.max(0.5));
        if i > 0
            && (ab_x * t_s.x + ab_y * t_s.y) < -1e-4 * seg_len
            && (a[0] - p0.x).hypot(a[1] - p0.y) < ra_eff * 2.0
        {
            let d = (p_s.x - a[0]) * t_s.x + (p_s.y - a[1]) * t_s.y;
            if d >= -ra_eff && d < ra_eff {
                cut[0] = encode_cut(t_s, d, *ra);
            }
        }
        if i + 1 < n
            && (ab_x * t_e.x + ab_y * t_e.y) > 1e-4 * seg_len
            && (b[0] - pn.x).hypot(b[1] - pn.y) < rb_eff * 2.0
        {
            let d = (p_e.x - b[0]) * t_e.x + (p_e.y - b[1]) * t_e.y;
            if d >= -rb_eff && d < rb_eff {
                cut[1] = encode_cut(t_e, d, *rb);
            }
        }
    }
}

/// Pieces of one flattened sub-path stroked with `style` (constant width): round-ended capsules (round joins come
/// from their ends), plus a quad on the outer side of each mitered turn, or the bevel chord cutting both ends at it.
pub fn stroke_pieces(raw: &[Point], closed: bool, style: &StrokeStyle, out: &mut Vec<StrokePiece>) {
    let mut pts: Vec<Point> = Vec::with_capacity(raw.len());
    for &p in raw {
        if pts.last().is_none_or(|&l| (l - p).length_sq() > 1e-12) {
            pts.push(p);
        }
    }
    if closed && pts.len() > 1 && (pts[0] - pts[pts.len() - 1]).length_sq() <= 1e-12 {
        pts.pop();
    }
    if pts.len() < 2 || (closed && pts.len() < 3) {
        return;
    }
    let (h, n) = (style.width * 0.5, pts.len());
    let segs = if closed { n } else { n - 1 };
    let weight = style.width.min(1.0);
    let first = out.len();
    for i in 0..segs {
        let (a, b) = (pts[i], pts[(i + 1) % n]);
        let (a, ca) = if closed {
            (a, [0.0; 2])
        } else {
            cap_end(a, b, h, style.cap, i == 0)
        };
        let (b, cb) = if closed {
            (b, [0.0; 2])
        } else {
            cap_end(b, a, h, style.cap, i == segs - 1)
        };
        out.push(StrokePiece::Capsule {
            a: [a.x, a.y],
            b: [b.x, b.y],
            ra: h,
            rb: h,
            cut: [ca, cb],
            weight,
        });
    }
    if style.join != Join::Round {
        let r_eff = h.max(0.5);
        for j in if closed { 0..n } else { 1..n - 1 } {
            let (p, t0, t1) = (
                pts[j],
                (pts[j] - pts[(j + n - 1) % n]).normalize(),
                (pts[(j + 1) % n] - pts[j]).normalize(),
            );
            let (n0, n1) = (t0.perp(), t1.perp());
            // The outer side is the one whose first normal points against the new direction.
            let (m0, m1) = if n0.dot(t1) < -1e-6 {
                (n0, n1)
            } else if n0.dot(t1) > 1e-6 {
                (Vec2::new(-n0.x, -n0.y), Vec2::new(-n1.x, -n1.y))
            } else {
                continue;
            };
            let denom = 1.0 + m0.dot(m1);
            if style.join == Join::Miter
                && denom > 1e-6
                && (2.0 / denom).sqrt() <= style.miter_limit
            {
                let (a, b) = (
                    p + Vec2::new(m0.x * h, m0.y * h),
                    p + Vec2::new(m1.x * h, m1.y * h),
                );
                let t = p + Vec2::new((m0.x + m1.x) * h / denom, (m0.y + m1.y) * h / denom);
                out.push(StrokePiece::Quad {
                    q: [[p.x, p.y], [a.x, a.y], [t.x, t.y], [b.x, b.y]],
                    weight,
                });
                continue;
            }
            // Bevel: the chord's outward normal bisects the outer normals (a hairpin's chord is the butt end itself).
            let bis = Vec2::new(m0.x + m1.x, m0.y + m1.y);
            let c = if bis.length_sq() > 1e-12 {
                bis.normalize()
            } else {
                t0
            };
            let (before, after) = (first + (j + segs - 1) % segs, first + j % segs);
            if let StrokePiece::Capsule { cut, .. } = &mut out[before] {
                cut[1] = encode_cut(c, r_eff * (c.x * t0.y - c.y * t0.x).abs(), h);
            }
            if let StrokePiece::Capsule { cut, .. } = &mut out[after] {
                cut[0] = encode_cut(c, r_eff * (c.x * t1.y - c.y * t1.x).abs(), h);
            }
        }
    }
    if !closed && style.cap != Cap::Round && segs > 1 {
        let t_s = (pts[0] - pts[1]).normalize();
        let p_s = if style.cap == Cap::Square {
            Point::new(pts[0].x + t_s.x * h, pts[0].y + t_s.y * h)
        } else {
            pts[0]
        };
        let t_e = (pts[n - 1] - pts[n - 2]).normalize();
        let p_e = if style.cap == Cap::Square {
            Point::new(pts[n - 1].x + t_e.x * h, pts[n - 1].y + t_e.y * h)
        } else {
            pts[n - 1]
        };
        clip_interior_caps(
            &mut out[first..first + segs],
            pts[0],
            p_s,
            t_s,
            pts[n - 1],
            p_e,
            t_e,
        );
    }
}

/// Calls `f` with the pieces of each shape of `path` stroked with `style` (device px): one per subpath, or one
/// per dash when dashed. Shapes are separate so overlapping dashes add, as on the CPU.
pub fn stroke_groups(
    path: &Path,
    style: &StrokeStyle,
    pieces: &mut Vec<StrokePiece>,
    mut f: impl FnMut(&[StrokePiece]),
) {
    if !style.width.is_finite() || style.width <= 0.0 {
        return;
    }
    let dashed = style.dash.iter().any(|&d| d > 1e-6);
    for (pts, closed) in path.flatten(FLATTEN_TOLERANCE) {
        if dashed {
            for dash in dash_polyline(&pts, closed, &style.dash, style.dash_offset) {
                pieces.clear();
                stroke_pieces(&dash, false, style, pieces);
                f(pieces);
            }
        } else {
            pieces.clear();
            stroke_pieces(&pts, closed, style, pieces);
            f(pieces);
        }
    }
}

/// Reusable tile builder: append a frame's paths, then copy [`Self::records`] after the frame's styles.
#[derive(Debug, Default)]
pub struct PathTiles {
    pub records: Vec<GpuStyle>,
    pub tiles: Vec<PathTile>,
    edges: Vec<[f32; 4]>,
    cut: Vec<(f32, f32, [f32; 4])>,
    events: Vec<(f32, f32)>,
    pieces: Vec<StrokePiece>,
    bins: Vec<Vec<u32>>,
}

impl PathTiles {
    pub fn clear(&mut self) {
        self.records.clear();
        self.tiles.clear();
    }

    /// Tiles `path` (device px) filled under `rule` inside `area` `[x, y, w, h]`.
    pub fn fill(&mut self, path: &Path, rule: FillRule, area: [f32; 4]) {
        self.edges.clear();
        for (pts, _) in path.flatten(FLATTEN_TOLERANCE) {
            if pts.len() >= 3 {
                crate::fill::push_ring(&mut self.edges, &pts);
            }
        }
        if !self.edges.is_empty() {
            self.fill_edges(rule, area);
        }
    }

    /// Tiles `path` (device px) stroked with `style`; each dash is its own shape, as on the CPU.
    pub fn stroke(&mut self, path: &Path, style: &StrokeStyle, area: [f32; 4]) {
        let mut pieces = core::mem::take(&mut self.pieces);
        stroke_groups(path, style, &mut pieces, |p| self.bin_pieces(p, area));
        self.pieces = pieces;
    }

    /// Tiles a variable-width polyline (device px).
    pub fn polyline(&mut self, points: &[(Point, f32)], cap: Cap, area: [f32; 4]) {
        let mut pieces = core::mem::take(&mut self.pieces);
        pieces.clear();
        polyline_pieces(points, cap, &mut pieces);
        self.bin_pieces(&pieces, area);
        self.pieces = pieces;
    }

    fn fill_edges(&mut self, rule: FillRule, area: [f32; 4]) {
        let b = self.edges.iter().fold(
            [
                f32::INFINITY,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
            ],
            |b, e| {
                [
                    b[0].min(e[0]).min(e[2]),
                    b[1].min(e[1]).min(e[3]),
                    b[2].max(e[0]).max(e[2]),
                    b[3].max(e[1]).max(e[3]),
                ]
            },
        );
        // Pad by 0.5 px so local-origin tiles stay exact under any fractional [dx, dy] shift: a pixel centre
        // inside [fx0, fx1) x [fy0, fy1) has its 1x1 pixel square contained in [fx0 - 0.5, fx1 + 0.5] x [fy0 - 0.5, fy1 + 0.5].
        let Some([x0, y0, x1, y1]) = grid([b[0] - 0.5, b[1] - 0.5, b[2] + 0.5, b[3] + 0.5], area)
        else {
            return;
        };
        for ty in (y0..y1).step_by(PATH_TILE as usize) {
            let (fy0, fy1) = (ty as f32, (ty + PATH_TILE).min(y1) as f32);
            let (cy0, cy1) = (fy0 - 0.5, fy1 + 0.5);
            self.cut.clear();
            for e in &self.edges {
                if e[1].max(e[3]) <= cy0 || e[1].min(e[3]) >= cy1 {
                    continue;
                }
                let c = clip_y(*e, cy0, cy1);
                self.cut.push((c[0].min(c[2]), c[0].max(c[2]), c));
            }
            if self.cut.is_empty() {
                continue;
            }
            // The left-of-tile set only grows within one row. Reuse its sorted
            // winding events until the next edge crosses the left boundary.
            let mut next_edge = f32::NEG_INFINITY;
            for tx in (x0..x1).step_by(PATH_TILE as usize) {
                let (fx0, fx1) = (tx as f32, (tx + PATH_TILE).min(x1) as f32);
                let (cx0, cx1) = (fx0 - 0.5, fx1 + 0.5);
                let first = self.records.len();
                let rebuild = cx0 >= next_edge;
                if rebuild {
                    self.events.clear();
                    next_edge = f32::INFINITY;
                }
                for &(lo, hi, c) in &self.cut {
                    if hi <= cx0 {
                        if rebuild {
                            let s = if c[3] > c[1] { 1.0 } else { -1.0 };
                            self.events
                                .extend([(c[1].min(c[3]), s), (c[1].max(c[3]), -s)]);
                        }
                        continue;
                    }
                    if rebuild {
                        next_edge = next_edge.min(hi);
                    }
                    if lo < cx1 {
                        self.records.push(GpuStyle {
                            fill_linear: c,
                            border_linear: [0.0; 4],
                            specular_linear: [0.0; 4],
                        });
                    }
                }
                let edges = self.records.len() - first;
                if rebuild {
                    self.events.sort_by(|a, b| a.0.total_cmp(&b.0));
                }
                let (mut w, mut at) = (0.0f32, cy0);
                for &(y, dw) in &self.events {
                    if y > at {
                        if w.abs() > 0.5 {
                            let after_edges = self.records.len() > first + edges;
                            match self.records.last_mut() {
                                // Extend the previous run when it ends here with the same sum.
                                Some(r)
                                    if after_edges
                                        && r.fill_linear[1] == at
                                        && r.fill_linear[2] == w =>
                                {
                                    r.fill_linear[1] = y
                                }
                                _ => self.records.push(GpuStyle {
                                    fill_linear: [at, y, w, 0.0],
                                    border_linear: [0.0; 4],
                                    specular_linear: [1.0, 0.0, 0.0, 0.0],
                                }),
                            }
                        }
                        at = y;
                    }
                    w += dw;
                }
                let count = self.records.len() - first;
                let rect = [fx0, fy0, fx1 - fx0, fy1 - fy0];
                if count == 0 {
                    continue;
                }
                let r = self.records[first].fill_linear;
                if edges == 0 && count == 1 && r[0] <= cy0 && r[1] >= cy1 {
                    let solid = match rule {
                        FillRule::NonZero => r[2].abs() >= 1.0,
                        FillRule::EvenOdd => (r[2].round() as i32) & 1 != 0,
                    };
                    if solid {
                        // Wholly inside: a solid tile, merged with a solid neighbour on its left.
                        self.records.truncate(first);
                        match self.tiles.last_mut() {
                            Some(t)
                                if t.count == 0
                                    && t.rect[1] == fy0
                                    && t.rect[3] == rect[3]
                                    && t.rect[0] + t.rect[2] == fx0 =>
                            {
                                t.rect[2] += rect[2]
                            }
                            _ => self.tiles.push(PathTile {
                                rect,
                                first: first as u32,
                                count: 0,
                            }),
                        }
                        continue;
                    } else if rule == FillRule::EvenOdd {
                        // Even non-zero winding across the whole tile with no edges inside: wholly empty.
                        self.records.truncate(first);
                        continue;
                    }
                }
                self.tiles.push(PathTile {
                    rect,
                    first: first as u32,
                    count: count as u32,
                });
            }
        }
    }

    fn bin_pieces(&mut self, pieces: &[StrokePiece], area: [f32; 4]) {
        let b = pieces.iter().map(StrokePiece::bounds).fold(
            [
                f32::INFINITY,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NEG_INFINITY,
            ],
            |b, p| {
                [
                    b[0].min(p[0]),
                    b[1].min(p[1]),
                    b[2].max(p[2]),
                    b[3].max(p[3]),
                ]
            },
        );
        let Some([x0, y0, x1, y1]) = grid(b, area) else {
            return;
        };
        let (cols, rows) = (
            (x1 - x0 + PATH_TILE - 1) / PATH_TILE,
            (y1 - y0 + PATH_TILE - 1) / PATH_TILE,
        );
        let n = (cols * rows) as usize;
        if self.bins.len() < n {
            self.bins.resize_with(n, Vec::new);
        }
        for bin in &mut self.bins[..n] {
            bin.clear();
        }
        for (i, p) in pieces.iter().enumerate() {
            let pb = p.bounds();
            let span = |lo: f32, hi: f32, o: i32, cnt: i32| {
                (
                    ((lo.floor() as i32 - o) / PATH_TILE).clamp(0, cnt - 1),
                    ((hi.ceil() as i32 - o - 1) / PATH_TILE).clamp(0, cnt - 1),
                )
            };
            if pb[2] <= x0 as f32 || pb[0] >= x1 as f32 || pb[3] <= y0 as f32 || pb[1] >= y1 as f32
            {
                continue;
            }
            let ((c0, c1), (r0, r1)) = (span(pb[0], pb[2], x0, cols), span(pb[1], pb[3], y0, rows));
            for r in r0..=r1 {
                for c in c0..=c1 {
                    self.bins[(r * cols + c) as usize].push(i as u32);
                }
            }
        }
        for (k, bin) in self.bins[..n].iter().enumerate() {
            if bin.is_empty() {
                continue;
            }
            let (c, r) = (k as i32 % cols, k as i32 / cols);
            let (tx, ty) = (x0 + c * PATH_TILE, y0 + r * PATH_TILE);
            let rect = [
                tx as f32,
                ty as f32,
                ((tx + PATH_TILE).min(x1) - tx) as f32,
                ((ty + PATH_TILE).min(y1) - ty) as f32,
            ];
            let first = self.records.len() as u32;
            self.records
                .extend(bin.iter().map(|&i| pieces[i as usize].record()));
            self.tiles.push(PathTile {
                rect,
                first,
                count: bin.len() as u32,
            });
        }
    }
}

/// Whole-pixel `[x0, y0, x1, y1]` of bounds `b` (`[x0, y0, x1, y1]`) inside `area` (`[x, y, w, h]`), if not empty.
fn grid(b: [f32; 4], area: [f32; 4]) -> Option<[i32; 4]> {
    let lim = |v: f32| v.clamp(-1e7, 1e7);
    let (x0, y0) = (
        lim(b[0].max(area[0])).floor() as i32,
        lim(b[1].max(area[1])).floor() as i32,
    );
    let (x1, y1) = (
        lim(b[2].min(area[0] + area[2])).ceil() as i32,
        lim(b[3].min(area[1] + area[3])).ceil() as i32,
    );
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1, y1])
}

/// Edge `[ax, ay, bx, by]` cut to `y0..=y1`, keeping its direction.
fn clip_y([ax, ay, bx, by]: [f32; 4], y0: f32, y1: f32) -> [f32; 4] {
    let at = |y: f32| ax + (bx - ax) * ((y - ay) / (by - ay));
    let (ca, cb) = (ay.clamp(y0, y1), by.clamp(y0, y1));
    [
        if ca == ay { ax } else { at(ca) },
        ca,
        if cb == by { bx } else { at(cb) },
        cb,
    ]
}
