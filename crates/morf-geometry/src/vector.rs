#![forbid(unsafe_code)]

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use crate::{Point, Polygon, Rect, Vec2};

const KAPPA: f32 = 0.552_284_8;
const MAX_FLATTEN_DEPTH: u8 = 16;

#[inline]
fn pt(x: f32, y: f32) -> Point {
    Point { x, y }
}
#[inline]
fn sub(a: Point, b: Point) -> Vec2 {
    Vec2 {
        x: a.x - b.x,
        y: a.y - b.y,
    }
}
#[inline]
fn add(p: Point, v: Vec2) -> Point {
    Point {
        x: p.x + v.x,
        y: p.y + v.y,
    }
}
#[inline]
fn scale(v: Vec2, s: f32) -> Vec2 {
    Vec2 {
        x: v.x * s,
        y: v.y * s,
    }
}
#[inline]
fn mid(a: Point, b: Point) -> Point {
    Point {
        x: 0.5 * (a.x + b.x),
        y: 0.5 * (a.y + b.y),
    }
}
#[inline]
fn lerp_pt(a: Point, b: Point, t: f32) -> Point {
    Point {
        x: a.x + (b.x - a.x) * t,
        y: a.y + (b.y - a.y) * t,
    }
}
#[inline]
fn dist_sq(a: Point, b: Point) -> f32 {
    let (dx, dy) = (a.x - b.x, a.y - b.y);
    dx * dx + dy * dy
}
#[inline]
fn push_unique(out: &mut Vec<Point>, p: Point) {
    if out.last().is_none_or(|&q| dist_sq(p, q) > 1e-12) {
        out.push(p);
    }
}

fn poly_area(pts: &[Point]) -> f32 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut area = 0.0;
    for i in 0..pts.len() {
        let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
        area += a.x * b.y - b.x * a.y;
    }
    0.5 * area
}

fn arc_steps(sweep: f32, radius: f32, tol: f32) -> usize {
    if radius <= tol {
        return 1;
    }
    let max_angle = (2.0 * (1.0 - tol / radius).clamp(-1.0, 1.0).acos()).max(0.05);
    (sweep.abs() / max_angle).ceil().max(1.0) as usize
}

/// Atomic vector path commands.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathCmd {
    MoveTo(Point),
    LineTo(Point),
    QuadTo(Point, Point),
    CubicTo(Point, Point, Point),
    Close,
}

/// Analytical 2D vector path builder.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Path {
    pub cmds: Vec<PathCmd>,
}

impl Path {
    pub fn new() -> Self {
        Self { cmds: Vec::new() }
    }
    pub fn polyline(pts: &[Point]) -> Self {
        let mut p = Self::new();
        if let Some((&first, rest)) = pts.split_first() {
            p.move_to(first);
            for &q in rest {
                p.line_to(q);
            }
        }
        p
    }
    pub fn move_to(&mut self, p: Point) -> &mut Self {
        self.cmds.push(PathCmd::MoveTo(p));
        self
    }
    pub fn line_to(&mut self, p: Point) -> &mut Self {
        self.cmds.push(PathCmd::LineTo(p));
        self
    }
    pub fn quad_to(&mut self, ctrl: Point, to: Point) -> &mut Self {
        self.cmds.push(PathCmd::QuadTo(ctrl, to));
        self
    }
    pub fn cubic_to(&mut self, c1: Point, c2: Point, to: Point) -> &mut Self {
        self.cmds.push(PathCmd::CubicTo(c1, c2, to));
        self
    }
    pub fn close(&mut self) -> &mut Self {
        self.cmds.push(PathCmd::Close);
        self
    }
    pub fn is_empty(&self) -> bool {
        self.cmds.is_empty()
    }

    pub fn map_points(&self, mut f: impl FnMut(Point) -> Point) -> Self {
        Self {
            cmds: self
                .cmds
                .iter()
                .map(|&cmd| match cmd {
                    PathCmd::MoveTo(p) => PathCmd::MoveTo(f(p)),
                    PathCmd::LineTo(p) => PathCmd::LineTo(f(p)),
                    PathCmd::QuadTo(c, p) => PathCmd::QuadTo(f(c), f(p)),
                    PathCmd::CubicTo(c1, c2, p) => PathCmd::CubicTo(f(c1), f(c2), f(p)),
                    PathCmd::Close => PathCmd::Close,
                })
                .collect(),
        }
    }

    /// Affine scale + translate transform `(x * sx + tx, y * sy + ty)` for exact HiDPI scaling.
    pub fn transform(&self, sx: f32, sy: f32, tx: f32, ty: f32) -> Self {
        if !sx.is_finite() || !sy.is_finite() || !tx.is_finite() || !ty.is_finite() {
            return self.clone();
        }
        self.map_points(|p| pt(p.x * sx + tx, p.y * sy + ty))
    }

    /// Rotates every point clockwise by `radians` around `(cx, cy)`.
    pub fn rotate_around(&self, cx: f32, cy: f32, radians: f32) -> Self {
        if !cx.is_finite() || !cy.is_finite() || !radians.is_finite() || radians == 0.0 {
            return self.clone();
        }
        let (sin, cos) = radians.sin_cos();
        self.map_points(|p| {
            let (dx, dy) = (p.x - cx, p.y - cy);
            pt(cx + dx * cos - dy * sin, cy + dx * sin + dy * cos)
        })
    }

    /// Returns `Some(bounds)` if `rects` (ignoring empty/non-finite rects) union to a single axis-aligned
    /// rectangle with no holes or step corners; otherwise returns `None`.
    pub fn rects_cover_single_rect(rects: &[Rect]) -> Option<Rect> {
        let valid: Vec<Rect> = rects
            .iter()
            .copied()
            .filter(|r| {
                r.x.is_finite()
                    && r.y.is_finite()
                    && r.w.is_finite()
                    && r.h.is_finite()
                    && r.w > 1e-4
                    && r.h > 1e-4
            })
            .collect();
        if valid.is_empty() {
            return None;
        }
        if valid.len() == 1 {
            return Some(valid[0]);
        }
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        );
        for r in &valid {
            min_x = min_x.min(r.x);
            min_y = min_y.min(r.y);
            max_x = max_x.max(r.x + r.w);
            max_y = max_y.max(r.y + r.h);
        }
        let (xs, ys, occ) = rect_union_grid(&valid);
        if xs.len() < 2 || ys.len() < 2 {
            return None;
        }
        if occ.iter().all(|&v| v) {
            Some(Rect {
                x: min_x,
                y: min_y,
                w: max_x - min_x,
                h: max_y - min_y,
            })
        } else {
            None
        }
    }

    /// Computes the exact rectilinear union of axis-aligned `rects` and fillets every outer (90°) corner
    /// by `convex` and every inner/reflex (270°) corner by `concave` using circular quarter-arcs.
    pub fn union_rects_filleted(rects: &[Rect], convex: f32, concave: f32) -> Self {
        let valid: Vec<Rect> = rects
            .iter()
            .copied()
            .filter(|r| {
                r.x.is_finite()
                    && r.y.is_finite()
                    && r.w.is_finite()
                    && r.h.is_finite()
                    && r.w > 1e-4
                    && r.h > 1e-4
            })
            .collect();
        let mut path = Self::new();
        if valid.is_empty() {
            return path;
        }
        let convex = if convex.is_finite() {
            convex.max(0.0)
        } else {
            0.0
        };
        let concave = if concave.is_finite() {
            concave.max(0.0)
        } else {
            0.0
        };
        let (xs, ys, occ) = rect_union_grid(&valid);
        let (nx, ny) = (xs.len().saturating_sub(1), ys.len().saturating_sub(1));
        if nx == 0 || ny == 0 {
            return path;
        }
        let is_occ = |ix: isize, iy: isize| -> bool {
            ix >= 0
                && iy >= 0
                && (ix as usize) < nx
                && (iy as usize) < ny
                && occ[(iy as usize) * nx + (ix as usize)]
        };
        type GridPt = (usize, usize);
        let mut outgoing: std::collections::BTreeMap<GridPt, Vec<(GridPt, u8)>> =
            std::collections::BTreeMap::new();
        for iy in 0..ny {
            for ix in 0..nx {
                if !occ[iy * nx + ix] {
                    continue;
                }
                let (ixi, iyi) = (ix as isize, iy as isize);
                if !is_occ(ixi, iyi - 1) {
                    outgoing
                        .entry((ix, iy))
                        .or_default()
                        .push(((ix + 1, iy), 0));
                }
                if !is_occ(ixi + 1, iyi) {
                    outgoing
                        .entry((ix + 1, iy))
                        .or_default()
                        .push(((ix + 1, iy + 1), 1));
                }
                if !is_occ(ixi, iyi + 1) {
                    outgoing
                        .entry((ix + 1, iy + 1))
                        .or_default()
                        .push(((ix, iy + 1), 2));
                }
                if !is_occ(ixi - 1, iyi) {
                    outgoing
                        .entry((ix, iy + 1))
                        .or_default()
                        .push(((ix, iy), 3));
                }
            }
        }
        let mut loops: Vec<Vec<Point>> = Vec::new();
        while let Some(&start) = outgoing
            .iter()
            .find_map(|(k, v)| (!v.is_empty()).then_some(k))
        {
            let Some((mut cur, mut dir)) = outgoing.get_mut(&start).and_then(Vec::pop) else {
                break;
            };
            let mut verts = vec![pt(xs[start.0], ys[start.1])];
            let mut prev_dir = dir;
            let mut guard = 0usize;
            while cur != start && guard < 100_000 {
                guard += 1;
                let Some(edges) = outgoing.get_mut(&cur) else {
                    break;
                };
                if edges.is_empty() {
                    break;
                }
                let pick = edges
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, (_, nd))| match (*nd + 4 - dir) % 4 {
                        1 => 0u8,
                        0 => 1u8,
                        3 => 2u8,
                        _ => 3u8,
                    })
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                let (next_pt, next_dir) = edges.swap_remove(pick);
                if next_dir != prev_dir {
                    verts.push(pt(xs[cur.0], ys[cur.1]));
                    prev_dir = next_dir;
                }
                cur = next_pt;
                dir = next_dir;
            }
            if verts.len() >= 3 {
                let n = verts.len();
                let (d_in, d_out) = (sub(verts[0], verts[n - 1]), sub(verts[1], verts[0]));
                if (d_in.x * d_out.y - d_in.y * d_out.x).abs() <= 1e-4 {
                    verts.remove(0);
                }
            }
            if verts.len() >= 3 {
                loops.push(verts);
            }
        }
        for verts in loops {
            let n = verts.len();
            if n < 3 {
                continue;
            }
            let (mut edge_len, mut edge_dir) = (vec![0.0f32; n], vec![pt(0.0, 0.0); n]);
            for i in 0..n {
                let (a, b) = (verts[i], verts[(i + 1) % n]);
                let (dx, dy) = (b.x - a.x, b.y - a.y);
                let l = dx.hypot(dy);
                edge_len[i] = l;
                if l > 1e-6 {
                    edge_dir[i] = pt(dx / l, dy / l);
                }
            }
            let mut radii = vec![0.0f32; n];
            for i in 0..n {
                let prev = (i + n - 1) % n;
                let (din, dout) = (edge_dir[prev], edge_dir[i]);
                let cross = din.x * dout.y - din.y * dout.x;
                let r = if cross > 1e-3 {
                    convex
                } else if cross < -1e-3 {
                    concave
                } else {
                    0.0
                };
                radii[i] = r.min(edge_len[prev]).min(edge_len[i]);
            }
            for i in 0..n {
                let next = (i + 1) % n;
                let sum = radii[i] + radii[next];
                if sum > edge_len[i] && sum > 1e-6 {
                    let s = edge_len[i] / sum;
                    radii[i] *= s;
                    radii[next] *= s;
                }
            }
            for i in 0..n {
                let prev = (i + n - 1) % n;
                let (v, r, din, dout) = (verts[i], radii[i], edge_dir[prev], edge_dir[i]);
                if r <= 1e-4 {
                    if i == 0 {
                        path.move_to(v);
                    } else {
                        path.line_to(v);
                    }
                } else {
                    let p_in = pt(v.x - din.x * r, v.y - din.y * r);
                    let p_out = pt(v.x + dout.x * r, v.y + dout.y * r);
                    let c1 = pt(p_in.x + din.x * (r * KAPPA), p_in.y + din.y * (r * KAPPA));
                    let c2 = pt(
                        p_out.x - dout.x * (r * KAPPA),
                        p_out.y - dout.y * (r * KAPPA),
                    );
                    if i == 0 {
                        path.move_to(p_in);
                    } else {
                        path.line_to(p_in);
                    }
                    path.cubic_to(c1, c2, p_out);
                }
            }
            path.close();
        }
        path
    }

    pub fn rect(&mut self, r: Rect) -> &mut Self {
        self.move_to(pt(r.x, r.y))
            .line_to(pt(r.x + r.w, r.y))
            .line_to(pt(r.x + r.w, r.y + r.h))
            .line_to(pt(r.x, r.y + r.h))
            .close()
    }

    pub fn rounded_rect(&mut self, r: Rect, radius: f32) -> &mut Self {
        self.push_rounded_rect_radii(r, [radius; 4])
    }

    /// Builds a rounded rectangle path with independent `[tl, tr, br, bl]` corner radii.
    pub fn rounded_rect_radii(rect: Rect, radii: [f32; 4]) -> Self {
        let mut p = Self::new();
        if rect.x.is_finite()
            && rect.y.is_finite()
            && rect.w.is_finite()
            && rect.h.is_finite()
            && rect.w > 0.0
            && rect.h > 0.0
        {
            p.push_rounded_rect_radii(rect, radii);
        }
        p
    }

    fn push_rounded_rect_radii(&mut self, rect: Rect, radii: [f32; 4]) -> &mut Self {
        let max_r = (rect.w.min(rect.h) * 0.5).max(0.0);
        let [tl, tr, br, bl] = radii.map(|v| {
            if v.is_finite() {
                v.clamp(0.0, max_r)
            } else {
                0.0
            }
        });
        if tl <= 1e-6 && tr <= 1e-6 && br <= 1e-6 && bl <= 1e-6 {
            return self.rect(rect);
        }
        let (x0, y0, x1, y1) = (rect.x, rect.y, rect.x + rect.w, rect.y + rect.h);
        self.move_to(pt(x0 + tl, y0)).line_to(pt(x1 - tr, y0));
        if tr > 1e-6 {
            let k = tr * KAPPA;
            self.cubic_to(pt(x1 - tr + k, y0), pt(x1, y0 + tr - k), pt(x1, y0 + tr));
        }
        self.line_to(pt(x1, y1 - br));
        if br > 1e-6 {
            let k = br * KAPPA;
            self.cubic_to(pt(x1, y1 - br + k), pt(x1 - br + k, y1), pt(x1 - br, y1));
        }
        self.line_to(pt(x0 + bl, y1));
        if bl > 1e-6 {
            let k = bl * KAPPA;
            self.cubic_to(pt(x0 + bl - k, y1), pt(x0, y1 - bl + k), pt(x0, y1 - bl));
        }
        self.line_to(pt(x0, y0 + tl));
        if tl > 1e-6 {
            let k = tl * KAPPA;
            self.cubic_to(pt(x0, y0 + tl - k), pt(x0 + tl - k, y0), pt(x0 + tl, y0));
        }
        self.close()
    }

    /// Builds a superellipse-cornered (squircle) rectangle path (`n` clamped to `2.0..=8.0`, default `4.0`).
    pub fn squircle_rect(rect: Rect, radius: f32, n: f32) -> Self {
        let mut p = Self::new();
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.w.is_finite()
            || !rect.h.is_finite()
            || rect.w <= 0.0
            || rect.h <= 0.0
        {
            return p;
        }
        let r = if radius.is_finite() {
            radius.clamp(0.0, (rect.w.min(rect.h) * 0.5).max(0.0))
        } else {
            0.0
        };
        if r <= 1e-6 {
            p.rect(rect);
            return p;
        }
        let (exp, x0, y0, x1, y1) = (
            2.0 / if n.is_finite() {
                n.clamp(2.0, 8.0)
            } else {
                4.0
            },
            rect.x,
            rect.y,
            rect.x + rect.w,
            rect.y + rect.h,
        );
        const STEPS: usize = 12;
        let corner = |p: &mut Self, f: fn(f32, f32, f32, f32, f32) -> Point, cx: f32, cy: f32| {
            for i in 1..=STEPS {
                let u = FRAC_PI_2 * (i as f32 / STEPS as f32);
                p.line_to(f(
                    cx,
                    cy,
                    r,
                    u.cos().abs().powf(exp) * r,
                    u.sin().abs().powf(exp) * r,
                ));
            }
        };
        p.move_to(pt(x0 + r, y0)).line_to(pt(x1 - r, y0));
        corner(&mut p, |x, y, _, a, b| pt(x + b, y - a), x1 - r, y0 + r);
        p.line_to(pt(x1, y1 - r));
        corner(&mut p, |x, y, _, a, b| pt(x + a, y + b), x1 - r, y1 - r);
        p.line_to(pt(x0 + r, y1));
        corner(&mut p, |x, y, _, a, b| pt(x - b, y + a), x0 + r, y1 - r);
        p.line_to(pt(x0, y0 + r));
        corner(&mut p, |x, y, _, a, b| pt(x - a, y - b), x0 + r, y0 + r);
        p.close();
        p
    }

    pub fn circle(&mut self, center: Point, radius: f32) -> &mut Self {
        let (cx, cy, r, k) = (center.x, center.y, radius.max(0.0), radius.max(0.0) * KAPPA);
        self.move_to(pt(cx + r, cy))
            .cubic_to(pt(cx + r, cy + k), pt(cx + k, cy + r), pt(cx, cy + r))
            .cubic_to(pt(cx - k, cy + r), pt(cx - r, cy + k), pt(cx - r, cy))
            .cubic_to(pt(cx - r, cy - k), pt(cx - k, cy - r), pt(cx, cy - r))
            .cubic_to(pt(cx + k, cy - r), pt(cx + r, cy - k), pt(cx + r, cy))
            .close()
    }

    pub fn arc(&mut self, center: Point, radius: f32, start_angle: f32, sweep: f32) -> &mut Self {
        let (r, segs) = (
            radius.max(0.0),
            (sweep.abs() / FRAC_PI_2).ceil().max(1.0) as usize,
        );
        let (step, alpha) = (
            sweep / segs as f32,
            (4.0 / 3.0) * (sweep / segs as f32 * 0.25).tan(),
        );
        let start = pt(
            center.x + r * start_angle.cos(),
            center.y + r * start_angle.sin(),
        );
        if matches!(self.cmds.last(), None | Some(PathCmd::Close)) {
            self.move_to(start);
        } else {
            self.line_to(start);
        }
        for i in 0..segs {
            let a0 = start_angle + step * i as f32;
            let ((s0, c0), (s1, c1)) = (a0.sin_cos(), (a0 + step).sin_cos());
            let (p0, p1) = (
                pt(center.x + r * c0, center.y + r * s0),
                pt(center.x + r * c1, center.y + r * s1),
            );
            self.cubic_to(
                pt(p0.x - alpha * r * s0, p0.y + alpha * r * c0),
                pt(p1.x + alpha * r * s1, p1.y - alpha * r * c1),
                p1,
            );
        }
        self
    }

    /// Appends a closed circular pie wedge centered at `center` with `radius`, `start_angle`, and `sweep` (radians).
    pub fn wedge(&mut self, center: Point, radius: f32, start_angle: f32, sweep: f32) -> &mut Self {
        self.move_to(center)
            .arc(center, radius, start_angle, sweep)
            .close()
    }
    /// derivative). No allocation; a path with no drawn segment is a zero rect at the origin.
    pub fn bounds(&self) -> Rect {
        let (mut lo, mut hi, mut pen) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2], pt(0.0, 0.0));
        let mut add = |p: Point| {
            (lo, hi) = (
                [lo[0].min(p.x), lo[1].min(p.y)],
                [hi[0].max(p.x), hi[1].max(p.y)],
            );
        };
        for &cmd in &self.cmds {
            // Control points as Bernstein coefficients: [p0, c1, c2, p3] (a quadratic is degree-elevated).
            let (to, ctl) = match cmd {
                PathCmd::MoveTo(p) => {
                    pen = p;
                    continue;
                }
                PathCmd::Close => continue,
                PathCmd::LineTo(p) => (p, None),
                PathCmd::QuadTo(c, p) => (
                    p,
                    Some([pen, lerp_pt(pen, c, 2.0 / 3.0), lerp_pt(p, c, 2.0 / 3.0), p]),
                ),
                PathCmd::CubicTo(c1, c2, p) => (p, Some([pen, c1, c2, p])),
            };
            add(pen);
            add(to);
            if let Some(k) = ctl {
                for ax in [|q: Point| q.x, |q: Point| q.y] {
                    let [p0, p1, p2, p3] = k.map(ax);
                    // B'(t)/3 = a t^2 + b t + c.
                    let (a, b, c) = (
                        -p0 + 3.0 * p1 - 3.0 * p2 + p3,
                        2.0 * (p0 - 2.0 * p1 + p2),
                        p1 - p0,
                    );
                    let d = (b * b - 4.0 * a * c).sqrt();
                    let roots = if a.abs() <= 1e-9 * (b.abs() + c.abs()).max(1e-30) {
                        [-c / b, f32::NAN]
                    } else {
                        [(-b - d) / (2.0 * a), (-b + d) / (2.0 * a)]
                    };
                    for t in roots.into_iter().filter(|t| *t > 0.0 && *t < 1.0) {
                        add(cubic_at(k, t));
                    }
                }
            }
            pen = to;
        }
        if lo[0].is_finite() {
            Rect {
                x: lo[0],
                y: lo[1],
                w: hi[0] - lo[0],
                h: hi[1] - lo[1],
            }
        } else {
            Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            }
        }
    }

    /// Fast conservative control-point bounding box (convex hull of all curve points; no cubic root solving).
    pub fn control_bounds(&self) -> Option<Rect> {
        let (mut lo, mut hi, mut pen, mut any) = (
            [f32::INFINITY; 2],
            [f32::NEG_INFINITY; 2],
            pt(0.0, 0.0),
            false,
        );
        let mut add = |p: Point| {
            any = true;
            (lo, hi) = (
                [lo[0].min(p.x), lo[1].min(p.y)],
                [hi[0].max(p.x), hi[1].max(p.y)],
            );
        };
        for &cmd in &self.cmds {
            match cmd {
                PathCmd::MoveTo(p) => pen = p,
                PathCmd::Close => {}
                PathCmd::LineTo(p) => {
                    add(pen);
                    add(p);
                    pen = p;
                }
                PathCmd::QuadTo(c, p) => {
                    add(pen);
                    add(c);
                    add(p);
                    pen = p;
                }
                PathCmd::CubicTo(c1, c2, p) => {
                    add(pen);
                    add(c1);
                    add(c2);
                    add(p);
                    pen = p;
                }
            }
        }
        (any && lo[0].is_finite() && lo[1].is_finite() && hi[0].is_finite() && hi[1].is_finite())
            .then(|| Rect {
                x: lo[0],
                y: lo[1],
                w: hi[0] - lo[0],
                h: hi[1] - lo[1],
            })
    }

    pub fn flatten(&self, tolerance: f32) -> Vec<(Vec<Point>, bool)> {
        let (mut out, mut cur) = (Vec::new(), Vec::new());
        self.flatten_scaled_each(1.0, [0.0, 0.0], tolerance, &mut cur, |pts, closed| {
            out.push((pts.to_vec(), closed))
        });
        out
    }

    /// Streams each flattened subpath transformed by `p * scale + offset` into `f`, reusing `cur`.
    pub fn flatten_scaled_each(
        &self,
        scale: f32,
        offset: [f32; 2],
        tolerance: f32,
        cur: &mut Vec<Point>,
        mut f: impl FnMut(&[Point], bool),
    ) {
        let tol_sq_16 = 16.0 * tolerance.max(1e-4).powi(2);
        let sc = |p: Point| pt(p.x * scale + offset[0], p.y * scale + offset[1]);
        let (mut start, mut pen) = (pt(0.0, 0.0), pt(0.0, 0.0));
        cur.clear();
        for &cmd in &self.cmds {
            match cmd {
                PathCmd::MoveTo(p) => {
                    let p = sc(p);
                    if !cur.is_empty() {
                        f(cur, false);
                        cur.clear();
                    }
                    cur.push(p);
                    start = p;
                    pen = p;
                }
                PathCmd::LineTo(p) => {
                    let p = sc(p);
                    if cur.is_empty() {
                        cur.push(pen);
                    }
                    push_unique(cur, p);
                    pen = p;
                }
                PathCmd::QuadTo(c, to) => {
                    let (c, to) = (sc(c), sc(to));
                    if cur.is_empty() {
                        cur.push(pen);
                    }
                    flatten_quad(pen, c, to, tol_sq_16, 0, cur);
                    pen = to;
                }
                PathCmd::CubicTo(c1, c2, to) => {
                    let (c1, c2, to) = (sc(c1), sc(c2), sc(to));
                    if cur.is_empty() {
                        cur.push(pen);
                    }
                    flatten_cubic(pen, c1, c2, to, tol_sq_16, 0, cur);
                    pen = to;
                }
                PathCmd::Close => {
                    if !cur.is_empty() {
                        if cur.len() > 1
                            && cur
                                .last()
                                .is_some_and(|&last| dist_sq(last, start) <= 1e-12)
                        {
                            cur.pop();
                        }
                        f(cur, true);
                        cur.clear();
                        pen = start;
                    }
                }
            }
        }
        if !cur.is_empty() {
            f(cur, false);
            cur.clear();
        }
    }

    /// Whether `p` lies inside the filled interior of `self` under `rule` (`NonZero` or `EvenOdd`),
    /// using the same `0.25`-tolerance flattening as the exact-area rasterizer.
    #[must_use]
    pub fn contains_point(&self, p: Point, rule: FillRule) -> bool {
        if !p.x.is_finite() || !p.y.is_finite() {
            return false;
        }
        let mut winding = 0i32;
        for (pts, _) in self.flatten(0.25) {
            let n = pts.len();
            if n < 3 {
                continue;
            }
            for i in 0..n {
                let (a, b) = (pts[i], pts[(i + 1) % n]);
                if a.y <= p.y {
                    if b.y > p.y && ((b.x - a.x) * (p.y - a.y) - (p.x - a.x) * (b.y - a.y)) > 0.0 {
                        winding += 1;
                    }
                } else if b.y <= p.y
                    && ((b.x - a.x) * (p.y - a.y) - (p.x - a.x) * (b.y - a.y)) < 0.0
                {
                    winding -= 1;
                }
            }
        }
        match rule {
            FillRule::NonZero => winding != 0,
            FillRule::EvenOdd => (winding & 1) != 0,
        }
    }
}

fn flatten_quad(p0: Point, p1: Point, p2: Point, tol_sq_16: f32, depth: u8, out: &mut Vec<Point>) {
    let (dx, dy) = (p0.x - 2.0 * p1.x + p2.x, p0.y - 2.0 * p1.y + p2.y);
    if dx * dx + dy * dy <= tol_sq_16 || depth >= MAX_FLATTEN_DEPTH {
        push_unique(out, p2);
        return;
    }
    let (p01, p12) = (mid(p0, p1), mid(p1, p2));
    let p012 = mid(p01, p12);
    flatten_quad(p0, p01, p012, tol_sq_16, depth + 1, out);
    flatten_quad(p012, p12, p2, tol_sq_16, depth + 1, out);
}

fn flatten_cubic(
    p0: Point,
    p1: Point,
    p2: Point,
    p3: Point,
    tol_sq_16: f32,
    depth: u8,
    out: &mut Vec<Point>,
) {
    let (ux, uy) = (
        3.0 * p1.x - 2.0 * p0.x - p3.x,
        3.0 * p1.y - 2.0 * p0.y - p3.y,
    );
    let (vx, vy) = (
        3.0 * p2.x - 2.0 * p3.x - p0.x,
        3.0 * p2.y - 2.0 * p3.y - p0.y,
    );
    if (ux * ux + uy * uy).max(vx * vx + vy * vy) <= tol_sq_16 || depth >= MAX_FLATTEN_DEPTH {
        push_unique(out, p3);
        return;
    }
    let (p01, p12, p23) = (mid(p0, p1), mid(p1, p2), mid(p2, p3));
    let (p012, p123) = (mid(p01, p12), mid(p12, p23));
    let p0123 = mid(p012, p123);
    flatten_cubic(p0, p01, p012, p0123, tol_sq_16, depth + 1, out);
    flatten_cubic(p0123, p123, p23, p3, tol_sq_16, depth + 1, out);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cap {
    Butt,
    Round,
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Join {
    Miter,
    Round,
    Bevel,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StrokeStyle {
    pub width: f32,
    pub cap: Cap,
    pub join: Join,
    pub miter_limit: f32,
    pub dash: Vec<f32>,
    pub dash_offset: f32,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            width: 1.0,
            cap: Cap::Butt,
            join: Join::Miter,
            miter_limit: 4.0,
            dash: Vec::new(),
            dash_offset: 0.0,
        }
    }
}

pub fn dash_polyline(pts: &[Point], closed: bool, dash: &[f32], offset: f32) -> Vec<Vec<Point>> {
    if pts.len() < 2 {
        return Vec::new();
    }
    let mut pattern: Vec<f32> = dash.iter().copied().map(|d| d.max(0.0)).collect();
    if pattern.is_empty() || pattern.iter().all(|&d| d <= 1e-6) {
        let mut single = pts.to_vec();
        if closed {
            single.push(pts[0]);
        }
        return vec![single];
    }
    if pattern.len() % 2 == 1 {
        let copy = pattern.clone();
        pattern.extend(copy);
    }
    let (mut phase, mut idx) = (offset.rem_euclid(pattern.iter().sum::<f32>()), 0);
    while phase >= pattern[idx] && pattern[idx] > 0.0 {
        phase -= pattern[idx];
        idx = (idx + 1) % pattern.len();
    }
    let (mut rem, mut out, mut cur) = (pattern[idx] - phase, Vec::new(), Vec::new());
    let seg_count = if closed { pts.len() } else { pts.len() - 1 };

    for i in 0..seg_count {
        let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
        let seg_len = sub(b, a).length();
        if seg_len <= 1e-6 {
            continue;
        }
        let mut pos = 0.0;
        while pos < seg_len - 1e-6 {
            let step = (seg_len - pos).min(rem);
            let (p0, p1) = (
                lerp_pt(a, b, pos / seg_len),
                lerp_pt(a, b, (pos + step) / seg_len),
            );
            if idx % 2 == 0 {
                if cur.is_empty() {
                    cur.push(p0);
                }
                push_unique(&mut cur, p1);
            }
            pos += step;
            rem -= step;
            if rem <= 1e-6 {
                if idx % 2 == 0 && cur.len() >= 2 {
                    out.push(std::mem::take(&mut cur));
                }
                idx = (idx + 1) % pattern.len();
                rem = pattern[idx];
            }
        }
    }
    if cur.len() >= 2 {
        out.push(cur);
    }
    out
}

pub fn expand_stroke(path: &Path, style: &StrokeStyle, tolerance: f32) -> Vec<Polygon> {
    if !style.width.is_finite() || style.width <= 0.0 {
        return Vec::new();
    }
    let (tol, has_dash, mut polys) = (
        tolerance.max(1e-4),
        style.dash.iter().any(|&d| d > 1e-6),
        Vec::new(),
    );
    for (pts, closed) in path.flatten(tol) {
        if has_dash {
            for dash_pts in dash_polyline(&pts, closed, &style.dash, style.dash_offset) {
                if let Some(poly) = expand_polyline(&dash_pts, false, style, tol) {
                    polys.push(poly);
                }
            }
        } else if let Some(poly) = expand_polyline(&pts, closed, style, tol) {
            polys.push(poly);
        }
    }
    polys
}

fn expand_polyline(raw: &[Point], closed: bool, style: &StrokeStyle, tol: f32) -> Option<Polygon> {
    let mut pts = Vec::with_capacity(raw.len());
    for &p in raw {
        push_unique(&mut pts, p);
    }
    if closed
        && pts.len() > 1
        && pts
            .last()
            .is_some_and(|&last| dist_sq(pts[0], last) <= 1e-12)
    {
        pts.pop();
    }
    if pts.len() < 2 || (closed && pts.len() < 3) {
        return None;
    }

    let (half, seg_count) = (
        style.width * 0.5,
        if closed { pts.len() } else { pts.len() - 1 },
    );
    let segs: Vec<(Vec2, Vec2)> = (0..seg_count)
        .map(|i| {
            let t = sub(pts[(i + 1) % pts.len()], pts[i]).normalize();
            (t, t.perp())
        })
        .collect();

    if closed {
        let (mut left, mut right) = (
            Vec::with_capacity(seg_count * 2),
            Vec::with_capacity(seg_count * 2),
        );
        for i in 0..seg_count {
            let ((_, n0), (t1, n1)) = (segs[(i + seg_count - 1) % seg_count], segs[i]);
            push_join(&mut left, pts[i], t1, (n0, n1), half, style, tol);
            push_join(
                &mut right,
                pts[i],
                t1,
                (scale(n0, -1.0), scale(n1, -1.0)),
                half,
                style,
                tol,
            );
        }
        right.reverse();
        let (outer, inner) = if poly_area(&left).abs() >= poly_area(&right).abs() {
            (left, right)
        } else {
            (right, left)
        };
        return Some(Polygon {
            outer,
            holes: if inner.len() >= 3 {
                vec![inner]
            } else {
                Vec::new()
            },
        });
    }

    let mut outer = Vec::with_capacity(pts.len() * 4);
    for i in 1..pts.len() - 1 {
        push_join(
            &mut outer,
            pts[i],
            segs[i].0,
            (segs[i - 1].1, segs[i].1),
            half,
            style,
            tol,
        );
    }
    let (t_end, n_end) = segs[seg_count - 1];
    push_cap(
        &mut outer,
        pts[pts.len() - 1],
        t_end,
        n_end,
        half,
        style.cap,
        tol,
    );
    for i in (1..pts.len() - 1).rev() {
        let ((t_prev, n_prev), (_, n_cur)) = (segs[i - 1], segs[i]);
        push_join(
            &mut outer,
            pts[i],
            scale(t_prev, -1.0),
            (scale(n_cur, -1.0), scale(n_prev, -1.0)),
            half,
            style,
            tol,
        );
    }
    let (t_start, n_start) = segs[0];
    push_cap(
        &mut outer,
        pts[0],
        scale(t_start, -1.0),
        scale(n_start, -1.0),
        half,
        style.cap,
        tol,
    );
    if outer.len() > 1
        && outer
            .last()
            .is_some_and(|&last| dist_sq(outer[0], last) <= 1e-12)
    {
        outer.pop();
    }
    Some(Polygon {
        outer,
        holes: Vec::new(),
    })
}

fn push_join(
    out: &mut Vec<Point>,
    p: Point,
    t1: Vec2,
    (n0, n1): (Vec2, Vec2),
    half: f32,
    style: &StrokeStyle,
    tol: f32,
) {
    let (a, b) = (add(p, scale(n0, half)), add(p, scale(n1, half)));
    if n0.dot(t1) >= -1e-6 {
        push_unique(out, a);
        push_unique(out, b);
        return;
    }
    match style.join {
        Join::Bevel => {
            push_unique(out, a);
            push_unique(out, b);
        }
        Join::Miter => {
            let denom = 1.0 + n0.dot(n1);
            if denom > 1e-6 && (2.0 / denom).sqrt() <= style.miter_limit {
                push_unique(
                    out,
                    add(
                        p,
                        scale(
                            Vec2 {
                                x: n0.x + n1.x,
                                y: n0.y + n1.y,
                            },
                            half / denom,
                        ),
                    ),
                );
            } else {
                push_unique(out, a);
                push_unique(out, b);
            }
        }
        Join::Round => {
            let a0 = n0.y.atan2(n0.x);
            let mut da = (n1.y.atan2(n1.x) - a0).rem_euclid(TAU);
            if da > PI {
                da -= TAU;
            }
            let steps = arc_steps(da, half, tol);
            for i in 0..=steps {
                let ang = a0 + da * (i as f32 / steps as f32);
                push_unique(out, pt(p.x + half * ang.cos(), p.y + half * ang.sin()));
            }
        }
    }
}

fn push_cap(
    out: &mut Vec<Point>,
    p: Point,
    dir: Vec2,
    n_from: Vec2,
    half: f32,
    cap: Cap,
    tol: f32,
) {
    let (p_from, p_to) = (add(p, scale(n_from, half)), add(p, scale(n_from, -half)));
    match cap {
        Cap::Butt => {
            push_unique(out, p_from);
            push_unique(out, p_to);
        }
        Cap::Square => {
            let ext = scale(dir, half);
            push_unique(out, add(p_from, ext));
            push_unique(out, add(p_to, ext));
        }
        Cap::Round => {
            let steps = arc_steps(PI, half, tol).max(2);
            for i in 0..=steps {
                let (s, c) = (PI * (i as f32 / steps as f32)).sin_cos();
                push_unique(
                    out,
                    add(
                        p,
                        scale(
                            Vec2 {
                                x: n_from.x * c + dir.x * s,
                                y: n_from.y * c + dir.y * s,
                            },
                            half,
                        ),
                    ),
                );
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ColorStop {
    pub offset: f32,
    pub rgba: [f32; 4],
}

/// How a gradient maps coordinates outside `[0, 1]` before sampling stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SpreadMode {
    /// Clamp `t` to `[0, 1]`, extending the first and last stops outward.
    #[default]
    Clamp,
    /// Tile the gradient periodically (`t.rem_euclid(1.0)`).
    Repeat,
    /// Mirror the gradient across every integer boundary (`0 -> 1 -> 0`).
    Reflect,
}

impl SpreadMode {
    /// Maps an unclamped gradient coordinate `t` into `[0, 1]`.
    #[inline]
    pub fn apply(self, t: f32) -> f32 {
        if !t.is_finite() {
            return 0.0;
        }
        match self {
            Self::Clamp => t.clamp(0.0, 1.0),
            Self::Repeat => t.rem_euclid(1.0),
            Self::Reflect => {
                let m = t.rem_euclid(2.0);
                if m > 1.0 { 2.0 - m } else { m }
            }
        }
    }

    #[inline]
    pub const fn code(self) -> u32 {
        match self {
            Self::Clamp => 0,
            Self::Repeat => 1,
            Self::Reflect => 2,
        }
    }
}

/// Gradient stops stored inline for up to 2 stops (zero heap allocation on build and transform while keeping
/// `PaintCmd` compact), spilling to `Vec` for 3+.
#[derive(Debug, Clone, Default)]
pub enum ColorStops {
    #[default]
    Empty,
    One(ColorStop),
    Two([ColorStop; 2]),
    Many(Vec<ColorStop>),
}

impl PartialEq for ColorStops {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl ColorStops {
    #[inline]
    pub fn as_slice(&self) -> &[ColorStop] {
        match self {
            Self::Empty => &[],
            Self::One(a) => core::slice::from_ref(a),
            Self::Two(ab) => ab,
            Self::Many(v) => v,
        }
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline]
    pub fn iter(&self) -> core::slice::Iter<'_, ColorStop> {
        self.as_slice().iter()
    }
    #[inline]
    pub fn is_inline(&self) -> bool {
        !matches!(self, Self::Many(_))
    }
    #[inline]
    pub fn from_slice(stops: &[ColorStop]) -> Self {
        match stops {
            [] => Self::Empty,
            [a] => Self::One(*a),
            [a, b] => Self::Two([*a, *b]),
            _ => Self::Many(stops.to_vec()),
        }
    }
}

impl core::ops::Deref for ColorStops {
    type Target = [ColorStop];
    #[inline]
    fn deref(&self) -> &[ColorStop] {
        self.as_slice()
    }
}

impl<'a> IntoIterator for &'a ColorStops {
    type Item = &'a ColorStop;
    type IntoIter = core::slice::Iter<'a, ColorStop>;
    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl From<&[ColorStop]> for ColorStops {
    #[inline]
    fn from(s: &[ColorStop]) -> Self {
        Self::from_slice(s)
    }
}

impl<const N: usize> From<[ColorStop; N]> for ColorStops {
    #[inline]
    fn from(s: [ColorStop; N]) -> Self {
        Self::from_slice(&s)
    }
}

impl From<Vec<ColorStop>> for ColorStops {
    #[inline]
    fn from(v: Vec<ColorStop>) -> Self {
        if v.len() <= 2 {
            Self::from_slice(&v)
        } else {
            Self::Many(v)
        }
    }
}

impl FromIterator<ColorStop> for ColorStops {
    fn from_iter<T: IntoIterator<Item = ColorStop>>(iter: T) -> Self {
        let mut it = iter.into_iter();
        let Some(a) = it.next() else {
            return Self::Empty;
        };
        let Some(b) = it.next() else {
            return Self::One(a);
        };
        let Some(c) = it.next() else {
            return Self::Two([a, b]);
        };
        let mut v = Vec::with_capacity(3 + it.size_hint().0);
        v.extend_from_slice(&[a, b, c]);
        v.extend(it);
        Self::Many(v)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Gradient {
    Linear {
        start: Point,
        end: Point,
        stops: ColorStops,
    },
    Radial {
        center: Point,
        radius: f32,
        stops: ColorStops,
    },
    Conic {
        center: Point,
        start_angle: f32,
        stops: ColorStops,
    },
    /// Linear gradient with explicit [`SpreadMode`] (`Clamp`, `Repeat`, `Reflect`).
    LinearEx {
        start: Point,
        end: Point,
        spread: SpreadMode,
        stops: ColorStops,
    },
    /// Two-circle / off-center focal radial gradient (`(focal, focal_radius)` -> `(center, radius)`)
    /// with explicit [`SpreadMode`]. Points outside the circle cone sample transparent.
    FocalRadial {
        center: Point,
        radius: f32,
        focal: Point,
        focal_radius: f32,
        spread: SpreadMode,
        stops: ColorStops,
    },
    /// Conic gradient over an arbitrary angular `sweep_angle` (radians) with explicit [`SpreadMode`].
    ConicEx {
        center: Point,
        start_angle: f32,
        sweep_angle: f32,
        spread: SpreadMode,
        stops: ColorStops,
    },
    /// Object-bounding-box linear gradient (CSS angle in degrees: 180 = top to bottom, 90 = left to right),
    /// resolved against target bounds via [`Self::resolve_in_rect`].
    BoxLinear { angle_deg: f32, stops: ColorStops },
    /// Object-bounding-box radial gradient (`center` in unit `0..1` box coordinates, `radius` relative to
    /// `max(w, h)`), resolved against target bounds via [`Self::resolve_in_rect`].
    BoxRadial {
        center: Point,
        radius: f32,
        stops: ColorStops,
    },
}

impl Gradient {
    #[inline]
    pub fn linear(start: Point, end: Point, stops: impl Into<ColorStops>) -> Self {
        Self::Linear {
            start,
            end,
            stops: stops.into(),
        }
    }
    #[inline]
    pub fn radial(center: Point, radius: f32, stops: impl Into<ColorStops>) -> Self {
        Self::Radial {
            center,
            radius,
            stops: stops.into(),
        }
    }
    #[inline]
    pub fn conic(center: Point, start_angle: f32, stops: impl Into<ColorStops>) -> Self {
        Self::Conic {
            center,
            start_angle,
            stops: stops.into(),
        }
    }
    #[inline]
    pub fn focal_radial(
        center: Point,
        radius: f32,
        focal: Point,
        focal_radius: f32,
        stops: impl Into<ColorStops>,
    ) -> Self {
        Self::FocalRadial {
            center,
            radius,
            focal,
            focal_radius,
            spread: SpreadMode::Clamp,
            stops: stops.into(),
        }
    }
    #[inline]
    pub fn box_linear(angle_deg: f32, stops: impl Into<ColorStops>) -> Self {
        Self::BoxLinear {
            angle_deg,
            stops: stops.into(),
        }
    }
    #[inline]
    pub fn box_radial(center: Point, radius: f32, stops: impl Into<ColorStops>) -> Self {
        Self::BoxRadial {
            center,
            radius,
            stops: stops.into(),
        }
    }

    /// Sets the gradient's [`SpreadMode`] (`Clamp`, `Repeat`, or `Reflect`).
    #[must_use]
    pub fn with_spread(self, spread: SpreadMode) -> Self {
        match self {
            Self::Linear { start, end, stops }
            | Self::LinearEx {
                start, end, stops, ..
            } => {
                if spread == SpreadMode::Clamp {
                    Self::Linear { start, end, stops }
                } else {
                    Self::LinearEx {
                        start,
                        end,
                        spread,
                        stops,
                    }
                }
            }
            Self::Radial {
                center,
                radius,
                stops,
            } => {
                if spread == SpreadMode::Clamp {
                    Self::Radial {
                        center,
                        radius,
                        stops,
                    }
                } else {
                    Self::FocalRadial {
                        center,
                        radius,
                        focal: center,
                        focal_radius: 0.0,
                        spread,
                        stops,
                    }
                }
            }
            Self::FocalRadial {
                center,
                radius,
                focal,
                focal_radius,
                stops,
                ..
            } => Self::FocalRadial {
                center,
                radius,
                focal,
                focal_radius,
                spread,
                stops,
            },
            Self::Conic {
                center,
                start_angle,
                stops,
            } => Self::ConicEx {
                center,
                start_angle,
                sweep_angle: TAU,
                spread,
                stops,
            },
            Self::ConicEx {
                center,
                start_angle,
                sweep_angle,
                stops,
                ..
            } => Self::ConicEx {
                center,
                start_angle,
                sweep_angle,
                spread,
                stops,
            },
            Self::BoxLinear { .. } | Self::BoxRadial { .. } => self,
        }
    }

    /// Resolves object-bounding-box gradients (`BoxLinear`, `BoxRadial`) into concrete pixel-space
    /// gradients for `(x, y, w, h)`; pixel-space gradients are translated by `(x, y)`.
    #[must_use]
    pub fn resolve_in_rect(&self, x: f32, y: f32, w: f32, h: f32) -> Self {
        match self {
            Self::BoxLinear { angle_deg, stops } => {
                let norm = angle_deg.rem_euclid(360.0);
                let (s, c) = if (norm - 0.0).abs() < 1e-4 || (norm - 360.0).abs() < 1e-4 {
                    (0.0, -1.0)
                } else if (norm - 90.0).abs() < 1e-4 {
                    (1.0, 0.0)
                } else if (norm - 180.0).abs() < 1e-4 {
                    (0.0, 1.0)
                } else if (norm - 270.0).abs() < 1e-4 {
                    (-1.0, 0.0)
                } else {
                    let a = norm.to_radians();
                    (a.sin(), -a.cos())
                };
                let len = (w * s).abs() + (h * c).abs();
                let (mx, my) = (x + w * 0.5, y + h * 0.5);
                let (hx, hy) = (s * len * 0.5, c * len * 0.5);
                Self::Linear {
                    start: pt(mx - hx, my - hy),
                    end: pt(mx + hx, my + hy),
                    stops: stops.clone(),
                }
            }
            Self::BoxRadial {
                center,
                radius,
                stops,
            } => Self::Radial {
                center: pt(x + center.x * w, y + center.y * h),
                radius: (*radius * w.max(h)).max(1e-4),
                stops: stops.clone(),
            },
            _ => self.transform(1.0, 1.0, x, y),
        }
    }

    /// Multiplies every gradient stop's alpha by `alpha` (clamped to `0..=1`).
    #[must_use]
    pub fn with_alpha(&self, alpha: f32) -> Self {
        let a = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let scale = |stops: &ColorStops| -> ColorStops {
            stops
                .iter()
                .map(|s| ColorStop {
                    offset: s.offset,
                    rgba: [
                        s.rgba[0],
                        s.rgba[1],
                        s.rgba[2],
                        (s.rgba[3] * a).clamp(0.0, 1.0),
                    ],
                })
                .collect()
        };
        match self {
            Self::Linear { start, end, stops } => Self::Linear {
                start: *start,
                end: *end,
                stops: scale(stops),
            },
            Self::LinearEx {
                start,
                end,
                spread,
                stops,
            } => Self::LinearEx {
                start: *start,
                end: *end,
                spread: *spread,
                stops: scale(stops),
            },
            Self::Radial {
                center,
                radius,
                stops,
            } => Self::Radial {
                center: *center,
                radius: *radius,
                stops: scale(stops),
            },
            Self::FocalRadial {
                center,
                radius,
                focal,
                focal_radius,
                spread,
                stops,
            } => Self::FocalRadial {
                center: *center,
                radius: *radius,
                focal: *focal,
                focal_radius: *focal_radius,
                spread: *spread,
                stops: scale(stops),
            },
            Self::Conic {
                center,
                start_angle,
                stops,
            } => Self::Conic {
                center: *center,
                start_angle: *start_angle,
                stops: scale(stops),
            },
            Self::ConicEx {
                center,
                start_angle,
                sweep_angle,
                spread,
                stops,
            } => Self::ConicEx {
                center: *center,
                start_angle: *start_angle,
                sweep_angle: *sweep_angle,
                spread: *spread,
                stops: scale(stops),
            },
            Self::BoxLinear { angle_deg, stops } => Self::BoxLinear {
                angle_deg: *angle_deg,
                stops: scale(stops),
            },
            Self::BoxRadial {
                center,
                radius,
                stops,
            } => Self::BoxRadial {
                center: *center,
                radius: *radius,
                stops: scale(stops),
            },
        }
    }

    /// Rotates gradient control points clockwise by `radians` around `(cx, cy)`.
    #[must_use]
    pub fn rotate_around(&self, cx: f32, cy: f32, radians: f32) -> Self {
        if !cx.is_finite() || !cy.is_finite() || !radians.is_finite() || radians == 0.0 {
            return self.clone();
        }
        let (sin, cos) = radians.sin_cos();
        let rp = |p: Point| {
            let (dx, dy) = (p.x - cx, p.y - cy);
            pt(cx + dx * cos - dy * sin, cy + dx * sin + dy * cos)
        };
        match self {
            Self::Linear { start, end, stops } => Self::Linear {
                start: rp(*start),
                end: rp(*end),
                stops: stops.clone(),
            },
            Self::LinearEx {
                start,
                end,
                spread,
                stops,
            } => Self::LinearEx {
                start: rp(*start),
                end: rp(*end),
                spread: *spread,
                stops: stops.clone(),
            },
            Self::Radial {
                center,
                radius,
                stops,
            } => Self::Radial {
                center: rp(*center),
                radius: *radius,
                stops: stops.clone(),
            },
            Self::FocalRadial {
                center,
                radius,
                focal,
                focal_radius,
                spread,
                stops,
            } => Self::FocalRadial {
                center: rp(*center),
                radius: *radius,
                focal: rp(*focal),
                focal_radius: *focal_radius,
                spread: *spread,
                stops: stops.clone(),
            },
            Self::Conic {
                center,
                start_angle,
                stops,
            } => Self::Conic {
                center: rp(*center),
                start_angle: *start_angle + radians,
                stops: stops.clone(),
            },
            Self::ConicEx {
                center,
                start_angle,
                sweep_angle,
                spread,
                stops,
            } => Self::ConicEx {
                center: rp(*center),
                start_angle: *start_angle + radians,
                sweep_angle: *sweep_angle,
                spread: *spread,
                stops: stops.clone(),
            },
            Self::BoxLinear { angle_deg, stops } => Self::BoxLinear {
                angle_deg: *angle_deg + radians.to_degrees(),
                stops: stops.clone(),
            },
            Self::BoxRadial {
                center,
                radius,
                stops,
            } => Self::BoxRadial {
                center: *center,
                radius: *radius,
                stops: stops.clone(),
            },
        }
    }

    /// Sets the angular span (radians) of a conic gradient (default `TAU`), preserving its spread mode.
    #[must_use]
    pub fn with_sweep(self, sweep_angle: f32) -> Self {
        match self {
            Self::Conic {
                center,
                start_angle,
                stops,
            } => Self::ConicEx {
                center,
                start_angle,
                sweep_angle,
                spread: SpreadMode::Clamp,
                stops,
            },
            Self::ConicEx {
                center,
                start_angle,
                spread,
                stops,
                ..
            } => Self::ConicEx {
                center,
                start_angle,
                sweep_angle,
                spread,
                stops,
            },
            other => other,
        }
    }

    /// Affine scale + translate transform `(x * sx + tx, y * sy + ty)` for exact HiDPI scaling.
    pub fn transform(&self, sx: f32, sy: f32, tx: f32, ty: f32) -> Self {
        if !sx.is_finite() || !sy.is_finite() || !tx.is_finite() || !ty.is_finite() {
            return self.clone();
        }
        let (tp, s) = (
            |p: Point| pt(p.x * sx + tx, p.y * sy + ty),
            sx.abs().max(sy.abs()),
        );
        let xform_angle = |a: f32| {
            if sx < 0.0 && sy < 0.0 {
                a + PI
            } else if (sx < 0.0) ^ (sy < 0.0) {
                -a
            } else {
                a
            }
        };
        match self {
            Self::Linear { start, end, stops } => Self::Linear {
                start: tp(*start),
                end: tp(*end),
                stops: stops.clone(),
            },
            Self::LinearEx {
                start,
                end,
                spread,
                stops,
            } => Self::LinearEx {
                start: tp(*start),
                end: tp(*end),
                spread: *spread,
                stops: stops.clone(),
            },
            Self::Radial {
                center,
                radius,
                stops,
            } => Self::Radial {
                center: tp(*center),
                radius: *radius * s,
                stops: stops.clone(),
            },
            Self::FocalRadial {
                center,
                radius,
                focal,
                focal_radius,
                spread,
                stops,
            } => Self::FocalRadial {
                center: tp(*center),
                radius: *radius * s,
                focal: tp(*focal),
                focal_radius: *focal_radius * s,
                spread: *spread,
                stops: stops.clone(),
            },
            Self::Conic {
                center,
                start_angle,
                stops,
            } => Self::Conic {
                center: tp(*center),
                start_angle: xform_angle(*start_angle),
                stops: stops.clone(),
            },
            Self::ConicEx {
                center,
                start_angle,
                sweep_angle,
                spread,
                stops,
            } => {
                let sw = if (sx < 0.0) ^ (sy < 0.0) {
                    -*sweep_angle
                } else {
                    *sweep_angle
                };
                Self::ConicEx {
                    center: tp(*center),
                    start_angle: xform_angle(*start_angle),
                    sweep_angle: sw,
                    spread: *spread,
                    stops: stops.clone(),
                }
            }
            Self::BoxLinear { .. } | Self::BoxRadial { .. } => self.clone(),
        }
    }

    /// Interpolates gradient stops perceptually in OKLab (`L, a, b, alpha`) and returns linear sRGB RGBA.
    pub fn sample_stops(stops: &[ColorStop], t: f32) -> [f32; 4] {
        if stops.is_empty() {
            return [0.0; 4];
        }
        if stops.len() == 1 || t <= stops[0].offset {
            return stops[0].rgba;
        }
        for w in stops.windows(2) {
            if t <= w[1].offset {
                let span = w[1].offset - w[0].offset;
                let f = if span.abs() <= 1e-12 {
                    1.0
                } else {
                    ((t - w[0].offset) / span).clamp(0.0, 1.0)
                };
                let (c0, c1) = (w[0].rgba, w[1].rgba);
                let ([l0, a0, b0], [l1, a1, b1]) = (
                    linear_srgb_to_oklab(c0[0], c0[1], c0[2]),
                    linear_srgb_to_oklab(c1[0], c1[1], c1[2]),
                );
                let [r, g, b] = oklab_to_linear_srgb(
                    l0 + (l1 - l0) * f,
                    a0 + (a1 - a0) * f,
                    b0 + (b1 - b0) * f,
                );
                return [r, g, b, c0[3] + (c1[3] - c0[3]) * f];
            }
        }
        stops[stops.len() - 1].rgba
    }

    pub fn sample(&self, p: Point) -> [f32; 4] {
        match self {
            Self::Linear { start, end, stops }
            | Self::LinearEx {
                start, end, stops, ..
            } => {
                let spread = match self {
                    Self::LinearEx { spread, .. } => *spread,
                    _ => SpreadMode::Clamp,
                };
                let d = sub(*end, *start);
                let len_sq = d.dot(d);
                Self::sample_stops(
                    stops,
                    if len_sq <= 1e-12 {
                        0.0
                    } else {
                        spread.apply(sub(p, *start).dot(d) / len_sq)
                    },
                )
            }
            Self::Radial {
                center,
                radius,
                stops,
            } => Self::sample_stops(
                stops,
                if *radius <= 1e-12 {
                    1.0
                } else {
                    (sub(p, *center).length() / *radius).clamp(0.0, 1.0)
                },
            ),
            Self::FocalRadial {
                center,
                radius,
                focal,
                focal_radius,
                spread,
                stops,
            } => {
                let (dp, dc) = (sub(p, *focal), sub(*center, *focal));
                let (r0, dr) = (
                    focal_radius.max(0.0),
                    radius.max(0.0) - focal_radius.max(0.0),
                );
                let (a, b, c) = (
                    dc.dot(dc) - dr * dr,
                    dp.dot(dc) + r0 * dr,
                    dp.dot(dp) - r0 * r0,
                );
                let t = if a.abs() <= 1e-6 {
                    if b.abs() <= 1e-12 {
                        if dr == 0.0 && dc.dot(dc) <= 1e-12 {
                            1.0
                        } else {
                            return [0.0; 4];
                        }
                    } else {
                        let t = c / (2.0 * b);
                        if r0 + t * dr < 0.0 {
                            return [0.0; 4];
                        }
                        t
                    }
                } else {
                    let disc = b * b - a * c;
                    if disc < 0.0 {
                        return [0.0; 4];
                    }
                    let s = disc.sqrt();
                    let (t1, t2) = ((b + s) / a, (b - s) / a);
                    let (t_hi, t_lo) = (t1.max(t2), t1.min(t2));
                    if r0 + t_hi * dr >= 0.0 {
                        t_hi
                    } else if r0 + t_lo * dr >= 0.0 {
                        t_lo
                    } else {
                        return [0.0; 4];
                    }
                };
                Self::sample_stops(stops, spread.apply(t))
            }
            Self::Conic {
                center,
                start_angle,
                stops,
            }
            | Self::ConicEx {
                center,
                start_angle,
                stops,
                ..
            } => {
                let d = sub(p, *center);
                let a = (d.y.atan2(d.x) - *start_angle).rem_euclid(TAU);
                let t = match self {
                    Self::ConicEx {
                        sweep_angle,
                        spread,
                        ..
                    } => {
                        let raw = if sweep_angle.abs() <= 1e-6 {
                            0.0
                        } else if *sweep_angle > 0.0 {
                            a / *sweep_angle
                        } else {
                            (TAU - a) / (-*sweep_angle)
                        };
                        spread.apply(raw)
                    }
                    _ => a / TAU,
                };
                Self::sample_stops(stops, t)
            }
            Self::BoxLinear { .. } | Self::BoxRadial { .. } => {
                self.resolve_in_rect(0.0, 0.0, 1.0, 1.0).sample(p)
            }
        }
    }
}

#[inline]
fn linear_srgb_to_oklab(r: f32, g: f32, b: f32) -> [f32; 3] {
    let l_ = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m_ = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s_ = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l_ + 0.793_617_8 * m_ - 0.004_072_047 * s_,
        1.977_998_5 * l_ - 2.428_592_2 * m_ + 0.450_593_7 * s_,
        0.025_904_037 * l_ + 0.782_771_77 * m_ - 0.808_675_77 * s_,
    ]
}

#[inline]
fn oklab_to_linear_srgb(l: f32, a: f32, b: f32) -> [f32; 3] {
    let (l_, m_, s_) = (
        l + 0.396_337_78 * a + 0.215_803_76 * b,
        l - 0.105_561_346 * a - 0.063_854_17 * b,
        l - 0.089_484_18 * a - 1.291_485_5 * b,
    );
    let (l3, m3, s3) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
    [
        (4.076_741_7 * l3 - 3.307_711_6 * m3 + 0.230_969_94 * s3).clamp(0.0, 1.0),
        (-1.268_438 * l3 + 2.609_757_4 * m3 - 0.341_319_4 * s3).clamp(0.0, 1.0),
        (-0.004_196_086_3 * l3 - 0.703_418_6 * m3 + 1.707_614_7 * s3).clamp(0.0, 1.0),
    ]
}

#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Solid([f32; 4]),
    Gradient(Gradient),
}

fn rect_union_grid(rects: &[Rect]) -> (Vec<f32>, Vec<f32>, Vec<bool>) {
    const EPS: f32 = 1e-3;
    let (mut xs, mut ys) = (
        Vec::with_capacity(rects.len() * 2),
        Vec::with_capacity(rects.len() * 2),
    );
    for r in rects {
        xs.push(r.x);
        xs.push(r.x + r.w);
        ys.push(r.y);
        ys.push(r.y + r.h);
    }
    xs.sort_by(|a, b| a.total_cmp(b));
    ys.sort_by(|a, b| a.total_cmp(b));
    let dedup = |v: &mut Vec<f32>| {
        let mut out: Vec<f32> = Vec::with_capacity(v.len());
        for x in v.iter().copied() {
            if out.last().is_none_or(|&prev| (x - prev).abs() > EPS) {
                out.push(x);
            }
        }
        *v = out;
    };
    dedup(&mut xs);
    dedup(&mut ys);
    let (nx, ny) = (xs.len().saturating_sub(1), ys.len().saturating_sub(1));
    let mut occ = vec![false; nx * ny];
    for iy in 0..ny {
        let cy = (ys[iy] + ys[iy + 1]) * 0.5;
        for ix in 0..nx {
            let cx = (xs[ix] + xs[ix + 1]) * 0.5;
            if rects.iter().any(|r| {
                cx >= r.x - EPS && cx <= r.x + r.w + EPS && cy >= r.y - EPS && cy <= r.y + r.h + EPS
            }) {
                occ[iy * nx + ix] = true;
            }
        }
    }
    (xs, ys, occ)
}

impl Paint {
    /// Affine scale + translate transform `(x * sx + tx, y * sy + ty)` for exact HiDPI scaling.
    pub fn transform(&self, sx: f32, sy: f32, tx: f32, ty: f32) -> Self {
        match self {
            Self::Solid(rgba) => Self::Solid(*rgba),
            Self::Gradient(g) => Self::Gradient(g.transform(sx, sy, tx, ty)),
        }
    }
    /// Resolves object-bounding-box gradients against `(x, y, w, h)` and translates pixel-space gradients by `(x, y)`.
    #[must_use]
    pub fn resolve_in_rect(&self, x: f32, y: f32, w: f32, h: f32) -> Self {
        match self {
            Self::Solid(rgba) => Self::Solid(*rgba),
            Self::Gradient(g) => Self::Gradient(g.resolve_in_rect(x, y, w, h)),
        }
    }
    /// Multiplies solid or gradient stop alphas by `alpha` (clamped to `0..=1`).
    #[must_use]
    pub fn with_alpha(&self, alpha: f32) -> Self {
        let a = if alpha.is_finite() {
            alpha.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match self {
            Self::Solid(rgba) => {
                Self::Solid([rgba[0], rgba[1], rgba[2], (rgba[3] * a).clamp(0.0, 1.0)])
            }
            Self::Gradient(g) => Self::Gradient(g.with_alpha(a)),
        }
    }
    /// Rotates gradient paints clockwise by `radians` around `(cx, cy)`.
    #[must_use]
    pub fn rotate_around(&self, cx: f32, cy: f32, radians: f32) -> Self {
        match self {
            Self::Solid(rgba) => Self::Solid(*rgba),
            Self::Gradient(g) => Self::Gradient(g.rotate_around(cx, cy, radians)),
        }
    }
}

/// Fill rule determining interior coverage for overlapping or self-intersecting paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// Which side of the authored outline a border occupies (matches MORF 1 `BorderAlign`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BorderAlign {
    #[default]
    Inside,
    Center,
    Outside,
}

impl BorderAlign {
    /// Fraction of the border width lying inside the authored outline (`1.0`, `0.5`, `0.0`).
    #[inline]
    #[must_use]
    pub const fn inward(self) -> f32 {
        match self {
            Self::Inside => 1.0,
            Self::Center => 0.5,
            Self::Outside => 0.0,
        }
    }
    /// `(inset, outset)` extents for a border of `width`.
    #[inline]
    #[must_use]
    pub fn extents(self, width: f32) -> (f32, f32) {
        let w = if width.is_finite() {
            width.max(0.0)
        } else {
            0.0
        };
        let inset = w * self.inward();
        (inset, w - inset)
    }
}

/// Border of a quad or welded shape: paint (solid or gradient), width, and alignment.
#[derive(Debug, Clone, PartialEq)]
pub struct Border {
    pub paint: Paint,
    pub width: f32,
    pub align: BorderAlign,
}

impl Border {
    #[inline]
    #[must_use]
    pub fn new(paint: Paint, width: f32) -> Self {
        Self {
            paint,
            width,
            align: BorderAlign::Inside,
        }
    }
    #[inline]
    #[must_use]
    pub fn solid(rgba: [f32; 4], width: f32) -> Self {
        Self {
            paint: Paint::Solid(rgba),
            width,
            align: BorderAlign::Inside,
        }
    }
    #[inline]
    #[must_use]
    pub fn align(mut self, align: BorderAlign) -> Self {
        self.align = align;
        self
    }
    /// Affine scale + translate transform `(x * sx + tx, y * sy + ty)` for exact HiDPI scaling.
    #[must_use]
    pub fn transform(&self, sx: f32, sy: f32, tx: f32, ty: f32) -> Self {
        let s = sx.abs().max(sy.abs());
        Self {
            paint: self.paint.transform(sx, sy, tx, ty),
            width: self.width * s,
            align: self.align,
        }
    }
}

/// Horizontal alignment for [`Draw::Text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DrawTextAlign {
    #[default]
    Start,
    Center,
    End,
}

/// Font metrics snapshot carried by [`DrawFont`] so [`Draw::bounds`] computes exact ink extents
/// without coupling `morf-geometry` to `morf-font`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrawFontMetrics {
    pub units_per_em: u16,
    pub ascent: i16,
    pub ink_ascent: i16,
    pub descent: i16,
    pub ink_descent: i16,
    pub x_min: i16,
    pub x_max: i16,
    pub line_gap: i16,
}

type DrawFontMeasureFn =
    fn(&(dyn std::any::Any + Send + Sync), &str, f32, &[([u8; 4], f32)], u16) -> f32;

/// Opaque handle to a parsed font face (e.g. `morf_font::FontFace`) carried inside [`DrawText`].
#[derive(Clone)]
pub struct DrawFont {
    content_hash: u64,
    metrics: DrawFontMetrics,
    measure_fn: DrawFontMeasureFn,
    face: std::sync::Arc<dyn std::any::Any + Send + Sync>,
}

impl std::fmt::Debug for DrawFont {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DrawFont")
            .field("content_hash", &self.content_hash)
            .field("metrics", &self.metrics)
            .finish()
    }
}

impl PartialEq for DrawFont {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.face, &other.face) || self.content_hash == other.content_hash
    }
}

impl DrawFont {
    /// Creates an opaque font handle wrapping `face` with its `content_hash`, `metrics`, and width measurer.
    #[must_use]
    pub fn new<T: Send + Sync + 'static>(
        face: std::sync::Arc<T>,
        content_hash: u64,
        metrics: DrawFontMetrics,
        measure_fn: DrawFontMeasureFn,
    ) -> Self {
        Self {
            content_hash,
            metrics,
            measure_fn,
            face,
        }
    }

    #[inline]
    #[must_use]
    pub const fn content_hash(&self) -> u64 {
        self.content_hash
    }
    #[inline]
    #[must_use]
    pub const fn metrics(&self) -> DrawFontMetrics {
        self.metrics
    }
    #[inline]
    #[must_use]
    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        self.face.downcast_ref::<T>()
    }
    #[inline]
    #[must_use]
    pub fn measure_width(
        &self,
        text: &str,
        size_px: f32,
        axes: &[([u8; 4], f32)],
        weight: u16,
    ) -> f32 {
        (self.measure_fn)(&*self.face, text, size_px, axes, weight)
    }
}

/// Shaped-text draw specification for [`Draw::Text`] inside vector canvases (e.g. plot axes and readouts).
///
/// When `rect.w <= 0.0`, `align` anchors around the point `rect.x` (`Start`: left at `x`, `Center`: centered at `x`,
/// `End`: right at `x`). When `rect.w > 0.0`, `align` aligns inside `[rect.x, rect.x + rect.w]` matching `PaintCmd::Text`.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawText {
    pub rect: Rect,
    pub text: String,
    pub size_px: f32,
    pub color: [f32; 4],
    pub font: Option<DrawFont>,
    pub weight: u16,
    pub axes: Vec<([u8; 4], f32)>,
    pub align: DrawTextAlign,
    pub clip: Option<Rect>,
}

impl DrawText {
    /// Creates a point-anchored text spec at `pos` (`rect.w = 0, rect.h = 0`).
    #[must_use]
    pub fn new(pos: Point, text: impl Into<String>, size_px: f32, color: [f32; 4]) -> Self {
        Self {
            rect: Rect {
                x: pos.x,
                y: pos.y,
                w: 0.0,
                h: 0.0,
            },
            text: text.into(),
            size_px,
            color,
            font: None,
            weight: 400,
            axes: Vec::new(),
            align: DrawTextAlign::Start,
            clip: None,
        }
    }

    /// Creates a box-anchored text spec inside `rect` (matching `PaintCmd::Text` placement).
    #[must_use]
    pub fn in_rect(rect: Rect, text: impl Into<String>, size_px: f32, color: [f32; 4]) -> Self {
        Self {
            rect,
            ..Self::new(Point::new(rect.x, rect.y), text, size_px, color)
        }
    }

    #[must_use]
    pub fn font(mut self, face: DrawFont) -> Self {
        self.font = Some(face);
        self
    }
    #[must_use]
    pub fn font_opt(mut self, face: Option<DrawFont>) -> Self {
        self.font = face;
        self
    }
    #[must_use]
    pub fn weight(mut self, weight: u16) -> Self {
        self.weight = weight;
        self
    }
    #[must_use]
    pub fn axes(mut self, axes: Vec<([u8; 4], f32)>) -> Self {
        self.axes = axes;
        self
    }
    #[must_use]
    pub fn align(mut self, align: DrawTextAlign) -> Self {
        self.align = align;
        self
    }
    #[must_use]
    pub fn clip(mut self, clip: Rect) -> Self {
        self.clip = Some(clip);
        self
    }

    /// Conservative ink bounding rectangle in this draw's coordinate space.
    #[must_use]
    pub fn ink_bounds(&self) -> Option<Rect> {
        self.ink_bounds_scaled(1.0)
    }

    /// Conservative ink bounding rectangle scaled uniformly by `s` (zero heap allocations).
    #[must_use]
    pub fn ink_bounds_scaled(&self, s: f32) -> Option<Rect> {
        if self.text.is_empty()
            || !s.is_finite()
            || s <= 0.0
            || !self.size_px.is_finite()
            || self.size_px <= 0.0
            || !self.rect.x.is_finite()
            || !self.rect.y.is_finite()
            || !self.rect.w.is_finite()
            || !self.rect.h.is_finite()
        {
            return None;
        }
        let rect = Rect {
            x: self.rect.x * s,
            y: self.rect.y * s,
            w: self.rect.w * s,
            h: self.rect.h * s,
        };
        let ssz = (self.size_px * s).max(1.0);
        let fb_sz = ssz.max(6.0);
        let mut n_lines = 0usize;
        let mut max_w = 0.0f32;
        for line in self.text.split('\n') {
            n_lines += 1;
            let lw = self.font.as_ref().map_or_else(
                || line.chars().count() as f32 * fb_sz * 0.56,
                |f| f.measure_width(line, ssz, &self.axes, self.weight),
            );
            max_w = max_w.max(lw);
        }
        let n_lines = n_lines.max(1);
        let (asc, ink_asc, desc, ink_desc, line_h, glyph_h, left_oh, right_oh) = if let Some(m) =
            self.font
                .as_ref()
                .map(DrawFont::metrics)
                .filter(|m| m.units_per_em > 0)
        {
            let sc = ssz / f32::from(m.units_per_em);
            let a = f32::from(m.ascent.max(0)) * sc;
            let ia = f32::from(m.ink_ascent.max(0)) * sc;
            let d = f32::from(m.descent.min(0)) * sc;
            let id = f32::from(m.ink_descent.min(0)) * sc;
            let lh = ((f32::from(m.ascent) - f32::from(m.descent) + f32::from(m.line_gap.max(0)))
                * sc)
                .max(ssz * 1.15);
            let lo = (-f32::from(m.x_min.min(0))) * sc;
            let ro = (f32::from(m.x_max) - f32::from(m.units_per_em)).max(0.0) * sc;
            (a, ia, d, id, lh, (a - d).max(0.0), lo, ro)
        } else {
            let lh = fb_sz * 1.25;
            (
                fb_sz * 0.8,
                fb_sz * 0.8,
                -(fb_sz * 0.2),
                -(fb_sz * 0.2),
                lh,
                lh,
                0.0,
                0.0,
            )
        };
        let top_y = if rect.h > 0.0 {
            let block_h = if n_lines <= 1 {
                glyph_h
            } else {
                n_lines as f32 * line_h
            };
            rect.y + (rect.h - block_h) * 0.5
        } else {
            rect.y
        };
        let first_by = if n_lines <= 1 {
            let raw = if rect.h > 0.0 {
                (rect.y + rect.h * 0.5) + (asc + desc) * 0.5
            } else {
                rect.y + asc
            };
            (raw + 1e-3).round()
        } else {
            (top_y + asc + 1e-3).round()
        };
        let last_by = if n_lines <= 1 {
            first_by
        } else {
            (top_y + (n_lines - 1) as f32 * line_h + asc + 1e-3).round()
        };
        let lx = if rect.w <= 0.0 {
            match self.align {
                DrawTextAlign::Start => rect.x,
                DrawTextAlign::Center => rect.x - max_w * 0.5,
                DrawTextAlign::End => rect.x - max_w,
            }
        } else {
            rect.x
                + match self.align {
                    DrawTextAlign::Start => 0.0,
                    DrawTextAlign::Center => ((rect.w - max_w) * 0.5).max(0.0),
                    DrawTextAlign::End => (rect.w - max_w).max(0.0),
                }
        };
        let pad_x = (ssz * 0.25).max(3.0);
        let pad_y = 2.0f32;
        let x0 = lx - pad_x.max(left_oh + 2.0);
        let x1 = (lx + max_w).max(rect.x + rect.w) + pad_x.max(right_oh + 2.0);
        let y0 = (first_by - ink_asc).min(rect.y) - pad_y;
        let y1 = (last_by - ink_desc).max(rect.y + rect.h) + pad_y;
        let r = Rect {
            x: x0,
            y: y0,
            w: (x1 - x0).max(0.0),
            h: (y1 - y0).max(0.0),
        };
        let r = match self.clip {
            Some(c) => intersect_rect(
                r,
                Rect {
                    x: c.x * s,
                    y: c.y * s,
                    w: c.w * s,
                    h: c.h * s,
                },
            ),
            None => r,
        };
        (r.w > 0.0 && r.h > 0.0).then_some(r)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Draw {
    Fill {
        path: Path,
        paint: Paint,
        rule: FillRule,
    },
    Stroke {
        path: Path,
        paint: Paint,
        style: StrokeStyle,
    },
    Clip {
        rect: Rect,
        ops: Vec<Draw>,
    },
    /// Rounded or squircle clip mask over `rect` with per-corner `radii` and superellipse exponent `squircle_n`.
    ClipRounded {
        rect: Rect,
        radii: [f32; 4],
        squircle_n: f32,
        ops: Vec<Draw>,
    },
    /// Arbitrary closed-path clip mask evaluated with exact-area coverage under `rule`.
    ClipPath {
        path: Path,
        rule: FillRule,
        ops: Vec<Draw>,
    },
    Hit {
        path: Path,
        tag: String,
    },
    /// Round-joined polyline whose width varies per point (`(point, width)`): a sinc waveform, a paint ribbon.
    /// `cap` ends it (`Square` extends each end by half its width).
    Polyline {
        points: Vec<(Point, f32)>,
        paint: Paint,
        cap: Cap,
    },
    /// One vertical span per column across `rect`, columns splitting `rect.w` evenly: `spans[i] = [lo, hi,
    /// rms_lo, rms_hi]` in `rect`'s units. `peak` fills `lo..hi`, then `rms` (linear RGBA) fills `rms_lo..rms_hi` over it.
    Columns {
        rect: Rect,
        spans: Vec<[f32; 4]>,
        peak: [f32; 4],
        rms: [f32; 4],
    },
    /// Filled circular pie wedge (analytic SDF on both GPU and CPU).
    Wedge {
        center: Point,
        radius: f32,
        start_angle: f32,
        sweep: f32,
        paint: Paint,
    },
    /// Bipolar trapezoidal area fill across `rect` between `values` (Y in `rect`'s units, evenly spaced across
    /// `rect.w`) and `baseline` (Y in `rect`'s units): fills above `baseline` (`y < baseline`, EQ boost) with
    /// `fill_pos` and below `baseline` (`y > baseline`, EQ cut) with `fill_neg`, using exact trapezoidal pixel area.
    GraphFill {
        rect: Rect,
        values: Vec<f32>,
        baseline: f32,
        fill_pos: [f32; 4],
        fill_neg: [f32; 4],
    },
    /// An [`crate::Image`] drawn inside `rect` with [`crate::ImageStyle`] (MORF 1 `Draw::image` equivalent).
    Image {
        rect: Rect,
        image: crate::Image,
        style: crate::ImageStyle,
    },
    /// Shaped text rendered through the shared glyph-atlas pipeline (CPU and GPU parity with `PaintCmd::Text`).
    Text(Box<DrawText>),
}

impl Draw {
    pub fn fill(path: Path, paint: Paint) -> Self {
        Self::Fill {
            path,
            paint,
            rule: FillRule::NonZero,
        }
    }
    pub fn fill_with_rule(path: Path, paint: Paint, rule: FillRule) -> Self {
        Self::Fill { path, paint, rule }
    }
    pub fn fill_even_odd(path: Path, paint: Paint) -> Self {
        Self::Fill {
            path,
            paint,
            rule: FillRule::EvenOdd,
        }
    }
    pub fn stroke(path: Path, paint: Paint, style: StrokeStyle) -> Self {
        Self::Stroke { path, paint, style }
    }
    pub fn wedge(center: Point, radius: f32, start_angle: f32, sweep: f32, paint: Paint) -> Self {
        Self::Wedge {
            center,
            radius,
            start_angle,
            sweep,
            paint,
        }
    }
    pub fn graph_fill(
        rect: Rect,
        values: Vec<f32>,
        baseline: f32,
        fill_pos: [f32; 4],
        fill_neg: [f32; 4],
    ) -> Self {
        Self::GraphFill {
            rect,
            values,
            baseline,
            fill_pos,
            fill_neg,
        }
    }
    /// Draws `image` stretched across `(x, y, w, h)` (`Fit::Fill`, matching MORF 1 `Draw::image`).
    pub fn image(x: f32, y: f32, w: f32, h: f32, image: crate::Image) -> Self {
        Self::Image {
            rect: Rect { x, y, w, h },
            image,
            style: crate::ImageStyle::default(),
        }
    }
    /// Draws `image` across `rect` with explicit [`crate::ImageStyle`] (filter, tint, fit, radii, 9-slice).
    pub fn image_styled(rect: Rect, image: crate::Image, style: crate::ImageStyle) -> Self {
        Self::Image { rect, image, style }
    }
    /// Draws point-anchored text at `pos` with linear RGBA `color`.
    pub fn text(pos: Point, text: impl Into<String>, size_px: f32, color: [f32; 4]) -> Self {
        Self::Text(Box::new(DrawText::new(pos, text, size_px, color)))
    }
    /// Draws box-anchored text inside `rect` with linear RGBA `color` (matching `PaintCmd::Text`).
    pub fn text_in(rect: Rect, text: impl Into<String>, size_px: f32, color: [f32; 4]) -> Self {
        Self::Text(Box::new(DrawText::in_rect(rect, text, size_px, color)))
    }
    /// Draws styled text specified by [`DrawText`].
    pub fn text_styled(spec: DrawText) -> Self {
        Self::Text(Box::new(spec))
    }
    /// Clips `ops` to a rounded or squircle rectangle (`squircle_n = 2.0` for circular corners).
    pub fn clip_rounded(rect: Rect, radii: [f32; 4], squircle_n: f32, ops: Vec<Draw>) -> Self {
        Self::ClipRounded {
            rect,
            radii,
            squircle_n,
            ops,
        }
    }
    /// Clips `ops` to the filled interior of `path` under `rule`.
    pub fn clip_path(path: Path, rule: FillRule, ops: Vec<Draw>) -> Self {
        Self::ClipPath { path, rule, ops }
    }

    /// Affine scale + translate transform `(x * sx + tx, y * sy + ty)` for exact HiDPI scaling.
    pub fn transform(&self, sx: f32, sy: f32, tx: f32, ty: f32) -> Self {
        if !sx.is_finite() || !sy.is_finite() || !tx.is_finite() || !ty.is_finite() {
            return self.clone();
        }
        let s = sx.abs().max(sy.abs());
        let xr = |r: &Rect| {
            let (x0, x1, y0, y1) = (
                r.x * sx + tx,
                (r.x + r.w) * sx + tx,
                r.y * sy + ty,
                (r.y + r.h) * sy + ty,
            );
            Rect {
                x: x0.min(x1),
                y: y0.min(y1),
                w: (x1 - x0).abs(),
                h: (y1 - y0).abs(),
            }
        };
        let xops = |ops: &[Self]| -> Vec<Self> {
            ops.iter().map(|op| op.transform(sx, sy, tx, ty)).collect()
        };
        match self {
            Self::Fill { path, paint, rule } => Self::Fill {
                path: path.transform(sx, sy, tx, ty),
                paint: paint.transform(sx, sy, tx, ty),
                rule: *rule,
            },
            Self::Stroke { path, paint, style } => {
                let mut scaled = style.clone();
                scaled.width *= s;
                scaled.dash_offset *= s;
                for d in &mut scaled.dash {
                    *d *= s;
                }
                Self::Stroke {
                    path: path.transform(sx, sy, tx, ty),
                    paint: paint.transform(sx, sy, tx, ty),
                    style: scaled,
                }
            }
            Self::Clip { rect, ops } => Self::Clip {
                rect: xr(rect),
                ops: xops(ops),
            },
            Self::ClipRounded {
                rect,
                radii,
                squircle_n,
                ops,
            } => {
                let mut r = radii.map(|v| v * s);
                if sx < 0.0 {
                    r = [r[1], r[0], r[3], r[2]];
                }
                if sy < 0.0 {
                    r = [r[3], r[2], r[1], r[0]];
                }
                Self::ClipRounded {
                    rect: xr(rect),
                    radii: r,
                    squircle_n: *squircle_n,
                    ops: xops(ops),
                }
            }
            Self::ClipPath { path, rule, ops } => Self::ClipPath {
                path: path.transform(sx, sy, tx, ty),
                rule: *rule,
                ops: xops(ops),
            },
            Self::Hit { path, tag } => Self::Hit {
                path: path.transform(sx, sy, tx, ty),
                tag: tag.clone(),
            },
            Self::Polyline { points, paint, cap } => Self::Polyline {
                points: points
                    .iter()
                    .map(|&(p, w)| (pt(p.x * sx + tx, p.y * sy + ty), w * s))
                    .collect(),
                paint: paint.transform(sx, sy, tx, ty),
                cap: *cap,
            },
            Self::Columns {
                rect,
                spans,
                peak,
                rms,
            } => {
                let y = |v: f32| v * sy + ty;
                let mut spans: Vec<[f32; 4]> = spans
                    .iter()
                    .map(|&[lo, hi, rl, rh]| {
                        let ([a, b], [c, d]) = ([y(lo), y(hi)], [y(rl), y(rh)]);
                        [a.min(b), a.max(b), c.min(d), c.max(d)]
                    })
                    .collect();
                if sx < 0.0 {
                    spans.reverse();
                }
                Self::Columns {
                    rect: xr(rect),
                    spans,
                    peak: *peak,
                    rms: *rms,
                }
            }
            Self::Wedge {
                center,
                radius,
                start_angle,
                sweep,
                paint,
            } => {
                let (sa, sw) = if sx < 0.0 && sy < 0.0 {
                    (*start_angle + PI, *sweep)
                } else if sx < 0.0 {
                    (PI - *start_angle, -*sweep)
                } else if sy < 0.0 {
                    (-*start_angle, -*sweep)
                } else {
                    (*start_angle, *sweep)
                };
                Self::Wedge {
                    center: pt(center.x * sx + tx, center.y * sy + ty),
                    radius: *radius * s,
                    start_angle: sa,
                    sweep: sw,
                    paint: paint.transform(sx, sy, tx, ty),
                }
            }
            Self::GraphFill {
                rect,
                values,
                baseline,
                fill_pos,
                fill_neg,
            } => {
                let mut values: Vec<f32> = values.iter().map(|&v| v * sy + ty).collect();
                if sx < 0.0 {
                    values.reverse();
                }
                let (fp, fn_) = if sy < 0.0 {
                    (*fill_neg, *fill_pos)
                } else {
                    (*fill_pos, *fill_neg)
                };
                Self::GraphFill {
                    rect: xr(rect),
                    values,
                    baseline: *baseline * sy + ty,
                    fill_pos: fp,
                    fill_neg: fn_,
                }
            }
            Self::Image { rect, image, style } => Self::Image {
                rect: xr(rect),
                image: image.clone(),
                style: style.scaled(s),
            },
            Self::Text(t) => Self::Text(Box::new(DrawText {
                rect: xr(&t.rect),
                text: t.text.clone(),
                size_px: t.size_px * s,
                color: t.color,
                font: t.font.clone(),
                weight: t.weight,
                axes: t.axes.clone(),
                align: t.align,
                clip: t.clip.map(|c| xr(&c)),
            })),
        }
    }

    /// Rotates vector draw commands clockwise by `radians` around `(cx, cy)`.
    /// (`Draw::Text` orbits its anchor upright and translates any attached clip rect alongside it.)
    #[must_use]
    pub fn rotate_around(&self, cx: f32, cy: f32, radians: f32) -> Self {
        if !cx.is_finite() || !cy.is_finite() || !radians.is_finite() || radians == 0.0 {
            return self.clone();
        }
        let (sin, cos) = radians.sin_cos();
        let rp = |p: Point| {
            let (dx, dy) = (p.x - cx, p.y - cy);
            pt(cx + dx * cos - dy * sin, cy + dx * sin + dy * cos)
        };
        let rops = |ops: &[Self]| -> Vec<Self> {
            ops.iter()
                .map(|op| op.rotate_around(cx, cy, radians))
                .collect()
        };
        match self {
            Self::Fill { path, paint, rule } => Self::Fill {
                path: path.rotate_around(cx, cy, radians),
                paint: paint.rotate_around(cx, cy, radians),
                rule: *rule,
            },
            Self::Stroke { path, paint, style } => Self::Stroke {
                path: path.rotate_around(cx, cy, radians),
                paint: paint.rotate_around(cx, cy, radians),
                style: style.clone(),
            },
            Self::Clip { rect, ops } => {
                let mut p = Path::new();
                p.rect(*rect);
                Self::ClipPath {
                    path: p.rotate_around(cx, cy, radians),
                    rule: FillRule::NonZero,
                    ops: rops(ops),
                }
            }
            Self::ClipRounded {
                rect, radii, ops, ..
            } => Self::ClipPath {
                path: Path::rounded_rect_radii(*rect, *radii).rotate_around(cx, cy, radians),
                rule: FillRule::NonZero,
                ops: rops(ops),
            },
            Self::ClipPath { path, rule, ops } => Self::ClipPath {
                path: path.rotate_around(cx, cy, radians),
                rule: *rule,
                ops: rops(ops),
            },
            Self::Hit { path, tag } => Self::Hit {
                path: path.rotate_around(cx, cy, radians),
                tag: tag.clone(),
            },
            Self::Polyline { points, paint, cap } => Self::Polyline {
                points: points.iter().map(|&(p, w)| (rp(p), w)).collect(),
                paint: paint.rotate_around(cx, cy, radians),
                cap: *cap,
            },
            Self::Wedge {
                center,
                radius,
                start_angle,
                sweep,
                paint,
            } => Self::Wedge {
                center: rp(*center),
                radius: *radius,
                start_angle: *start_angle + radians,
                sweep: *sweep,
                paint: paint.rotate_around(cx, cy, radians),
            },
            Self::Columns { .. } | Self::GraphFill { .. } | Self::Image { .. } => self.clone(),
            Self::Text(t) => {
                let c = t.rect.center();
                let rc = rp(c);
                let (dx, dy) = (rc.x - c.x, rc.y - c.y);
                let mut next = (**t).clone();
                next.rect.x += dx;
                next.rect.y += dy;
                if let Some(clip) = &mut next.clip {
                    clip.x += dx;
                    clip.y += dy;
                }
                Self::Text(Box::new(next))
            }
        }
    }

    fn bounds_inner(&self, fast: bool) -> Option<Rect> {
        let grow = |r: Rect, p: f32| Rect {
            x: r.x - p,
            y: r.y - p,
            w: r.w + 2.0 * p,
            h: r.h + 2.0 * p,
        };
        let pb = |p: &Path| {
            if fast {
                p.control_bounds()
            } else {
                Some(p.bounds())
            }
        };
        match self {
            Self::Fill { path, .. } => pb(path),
            Self::Stroke { path, style, .. } => pb(path).map(|b| {
                grow(
                    b,
                    style.width.max(0.0)
                        * 0.5
                        * if style.join == Join::Miter {
                            style.miter_limit.max(core::f32::consts::SQRT_2)
                        } else {
                            core::f32::consts::SQRT_2
                        },
                )
            }),
            Self::Clip { rect, ops } | Self::ClipRounded { rect, ops, .. } => ops
                .iter()
                .filter_map(|o| o.bounds_inner(fast))
                .reduce(union_rect)
                .map(|b| intersect_rect(b, *rect)),
            Self::ClipPath { path, ops, .. } => pb(path).and_then(|p| {
                ops.iter()
                    .filter_map(|o| o.bounds_inner(fast))
                    .reduce(union_rect)
                    .map(|b| intersect_rect(b, p))
            }),
            Self::Hit { .. } => None,
            Self::Polyline { points, .. } => points
                .iter()
                .map(|&(p, w)| {
                    grow(
                        Rect {
                            x: p.x,
                            y: p.y,
                            w: 0.0,
                            h: 0.0,
                        },
                        w.max(0.0) * 0.5 * core::f32::consts::SQRT_2,
                    )
                })
                .reduce(union_rect),
            Self::Columns { rect, .. }
            | Self::Image { rect, .. }
            | Self::GraphFill { rect, .. } => Some(*rect),
            Self::Wedge { center, radius, .. } => {
                let r = radius.max(0.0);
                Some(Rect {
                    x: center.x - r,
                    y: center.y - r,
                    w: r * 2.0,
                    h: r * 2.0,
                })
            }
            Self::Text(t) => t.ink_bounds(),
        }
    }

    /// Device bounds of what this op can paint (stroke widths, joins and caps included), `None` for `Hit`.
    pub fn bounds(&self) -> Option<Rect> {
        self.bounds_inner(false)
    }

    /// Conservative fast bounds using control-point hulls (avoids cubic root solving during scene emit).
    pub fn fast_bounds(&self) -> Option<Rect> {
        self.bounds_inner(true)
    }
}

/// Detects a pure circular arc or circle path (`Path::arc` / `Path::circle`) with zero heap allocations.
/// Returns `(cx, cy, radius, start_rad, sweep_rad)`.
#[must_use]
pub fn detect_circular_arc(path: &Path) -> Option<(f32, f32, f32, f32, f32)> {
    let (&PathCmd::MoveTo(p0), rest) = path.cmds.split_first()? else {
        return None;
    };
    let (closed, segs) = match rest.last() {
        Some(PathCmd::Close) => (true, &rest[..rest.len() - 1]),
        _ => (false, rest),
    };
    if segs.is_empty() {
        return None;
    }
    let PathCmd::CubicTo(c1, c2, p1) = segs[0] else {
        return None;
    };
    let (t0x, t0y, t1x, t1y) = (c1.x - p0.x, c1.y - p0.y, p1.x - c2.x, p1.y - c2.y);
    let (l0, l1) = (t0x.hypot(t0y), t1x.hypot(t1y));
    if !l0.is_finite() || !l1.is_finite() || l0 <= 1e-4 || l1 <= 1e-4 {
        return None;
    }
    let (n0x, n0y, n1x, n1y) = (-t0y / l0, t0x / l0, -t1y / l1, t1x / l1);
    let det = n0x * n1y - n0y * n1x;
    if !det.is_finite() || det.abs() < 1e-4 {
        return None;
    }
    let k0 = ((p1.x - p0.x) * n1y - (p1.y - p0.y) * n1x) / det;
    let (cx, cy) = (p0.x + k0 * n0x, p0.y + k0 * n0y);
    let radius = (p0.x - cx).hypot(p0.y - cy);
    if !radius.is_finite() || radius < 0.5 {
        return None;
    }
    let tol = radius * 0.025 + 0.05;
    let (mut cur, mut total_sweep, mut expected_sign) = (p0, 0.0f32, 0.0f32);
    for &cmd in segs {
        let PathCmd::CubicTo(ca, cb, next) = cmd else {
            return None;
        };
        if ((next.x - cx).hypot(next.y - cy) - radius).abs() > tol {
            return None;
        }
        let mx = 0.125 * cur.x + 0.375 * ca.x + 0.375 * cb.x + 0.125 * next.x;
        let my = 0.125 * cur.y + 0.375 * ca.y + 0.375 * cb.y + 0.125 * next.y;
        if ((mx - cx).hypot(my - cy) - radius).abs() > tol {
            return None;
        }
        let (a0, a1) = (
            (cur.y - cy).atan2(cur.x - cx),
            (next.y - cy).atan2(next.x - cx),
        );
        let mut da = (a1 - a0).rem_euclid(TAU);
        if da > PI {
            da -= TAU;
        }
        let tan_cross = (cur.x - cx) * (ca.y - cur.y) - (cur.y - cy) * (ca.x - cur.x);
        if tan_cross.abs() <= 1e-6 || da.abs() <= 1e-6 {
            return None;
        }
        let sign = tan_cross.signum();
        if expected_sign == 0.0 {
            expected_sign = sign;
        } else if sign != expected_sign {
            return None;
        }
        if da.signum() != sign {
            da += sign * TAU;
        }
        total_sweep += da;
        cur = next;
    }
    if closed && (total_sweep.abs() - TAU).abs() < 0.05 {
        total_sweep = TAU * expected_sign;
    }
    Some((cx, cy, radius, (p0.y - cy).atan2(p0.x - cx), total_sweep))
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    Rect {
        x: x0,
        y: y0,
        w: (a.x + a.w).max(b.x + b.w) - x0,
        h: (a.y + a.h).max(b.y + b.h) - y0,
    }
}
fn intersect_rect(a: Rect, b: Rect) -> Rect {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    Rect {
        x: x0,
        y: y0,
        w: ((a.x + a.w).min(b.x + b.w) - x0).max(0.0),
        h: ((a.y + a.h).min(b.y + b.h) - y0).max(0.0),
    }
}

#[derive(Debug, Clone)]
pub struct CanvasCache<K: PartialEq> {
    key: Option<K>,
    ops: Vec<Draw>,
}

impl<K: PartialEq> Default for CanvasCache<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: PartialEq> CanvasCache<K> {
    pub fn new() -> Self {
        Self {
            key: None,
            ops: Vec::new(),
        }
    }
    pub fn invalidate(&mut self) {
        self.key = None;
        self.ops.clear();
    }
    pub fn cached_ops(&self) -> &[Draw] {
        &self.ops
    }
    pub fn get_or_build(&mut self, key: K, build: impl FnOnce() -> Vec<Draw>) -> &[Draw] {
        if self.key.as_ref() != Some(&key) {
            self.ops = build();
            self.key = Some(key);
        }
        &self.ops
    }
}

fn cubic_at([p0, p1, p2, p3]: [Point; 4], t: f32) -> Point {
    let u = 1.0 - t;
    let (k0, k1, k2, k3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    pt(
        k0 * p0.x + k1 * p1.x + k2 * p2.x + k3 * p3.x,
        k0 * p0.y + k1 * p1.y + k2 * p2.y + k3 * p3.y,
    )
}
