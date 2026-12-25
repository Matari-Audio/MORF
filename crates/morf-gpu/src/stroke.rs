#![forbid(unsafe_code)]
//! Vertex-extruded GPU stroke encoding (Task 1).
//!
//! Flattens paths and variable-width polylines into compact `vec4` polyline
//! records inside `styles` (`GpuStyle`), emits one [`GpuPrimitive::stroke`] per
//! contiguous run, and determines whether overlapping segments require a
//! two-pass coverage union (`union = true`) or can draw directly.

use crate::{GpuPrimitive, GpuStyle};
use morf_geometry::vector::{Cap, Join, Path, StrokeStyle, dash_polyline};
use morf_geometry::{Point, Vec2};

const FLATTEN_TOLERANCE: f32 = 0.25;

/// One encoded stroke run stored in a record buffer (e.g. a cached local-origin geometry entry).
#[derive(Debug, Clone, Copy)]
pub struct StrokeRun {
    /// Device-px bounding box `[x0, y0, x1, y1]` in the run's coordinate origin.
    pub bounds: [f32; 4],
    /// Index of the run header `vec4` inside its record buffer (`GpuStyle` * 3).
    pub first_vec4: u32,
    pub segs: u32,
    pub closed: bool,
    pub union: bool,
    pub cap: u8,
    pub join: u8,
}

/// Clips a local-origin [`StrokeRun`] shifted by `shift` against `area`, returning `[x, y, w, h]`.
#[must_use]
pub fn clipped_stroke_rect(bounds: [f32; 4], shift: [f32; 2], area: [f32; 4]) -> Option<[f32; 4]> {
    clipped_rect(
        [
            bounds[0] + shift[0],
            bounds[1] + shift[1],
            bounds[2] + shift[0],
            bounds[3] + shift[1],
        ],
        area,
    )
}

/// Reusable scratch buffers for vertex-extruded GPU stroke encoding (zero steady-state allocs).
#[derive(Debug, Default)]
pub struct StrokeScratch {
    raw: Vec<Point>,
    clean: Vec<Point>,
    var: Vec<(Point, f32)>,
    dash_pat: Vec<f32>,
    bbs: Vec<[f32; 4]>,
}

const fn cap_code(cap: Cap) -> u8 {
    match cap {
        Cap::Butt => 0,
        Cap::Round => 1,
        Cap::Square => 2,
    }
}
const fn join_code(join: Join) -> u8 {
    match join {
        Join::Miter => 0,
        Join::Round => 1,
        Join::Bevel => 2,
    }
}

fn pack_vec4s(styles: &mut Vec<GpuStyle>, mut it: impl Iterator<Item = [f32; 4]>) -> u32 {
    let first = (styles.len() * 3) as u32;
    while let Some(a) = it.next() {
        let (b, c) = (it.next().unwrap_or([0.0; 4]), it.next().unwrap_or([0.0; 4]));
        styles.push(GpuStyle {
            fill_linear: a,
            border_linear: b,
            specular_linear: c,
        });
    }
    first
}

fn non_overlapping(bbs: &[[f32; 4]], closed: bool) -> bool {
    let n = bbs.len();
    if n <= 2 || (closed && n == 3) {
        return true;
    }
    if !closed {
        let mut prefix_max_x = bbs[0][2];
        if (2..n).all(|i| {
            let ok = bbs[i][0] >= prefix_max_x;
            prefix_max_x = prefix_max_x.max(bbs[i - 1][2]);
            ok
        }) {
            return true;
        }
    }
    if n > 128 {
        return false;
    }
    for i in 0..n {
        let a = bbs[i];
        for (j, &b) in bbs.iter().enumerate().take(n).skip(i + 2) {
            if closed && i == 0 && j + 1 == n {
                continue;
            }
            if a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3] {
                return false;
            }
        }
    }
    true
}

fn clipped_rect(b: [f32; 4], area: [f32; 4]) -> Option<[f32; 4]> {
    let lim = |v: f32| v.clamp(-1e7, 1e7);
    let (x0, y0) = (
        lim(b[0].max(area[0])).floor(),
        lim(b[1].max(area[1])).floor(),
    );
    let (x1, y1) = (
        lim(b[2].min(area[0] + area[2])).ceil(),
        lim(b[3].min(area[1] + area[3])).ceil(),
    );
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

#[inline]
fn extend_sq_cap(
    a: &mut Point,
    b: &mut Point,
    first: bool,
    last: bool,
    cap: Cap,
    ra: f32,
    rb: f32,
) {
    if cap != Cap::Square {
        return;
    }
    if first {
        let t = (*a - *b).normalize();
        *a = Point::new(a.x + t.x * ra, a.y + t.y * ra);
    }
    if last {
        let t = (*b - *a).normalize();
        *b = Point::new(b.x + t.x * rb, b.y + t.y * rb);
    }
}

fn miter_tip(
    p_prev: Point,
    p_cur: Point,
    p_next: Point,
    h: f32,
    miter_limit: f32,
) -> Option<Point> {
    let (t0, t1) = ((p_cur - p_prev).normalize(), (p_next - p_cur).normalize());
    let (n0, n1) = (t0.perp(), t1.perp());
    let d = n0.dot(t1);
    let (m0, m1) = if d < -1e-6 {
        (n0, n1)
    } else if d > 1e-6 {
        (Vec2::new(-n0.x, -n0.y), Vec2::new(-n1.x, -n1.y))
    } else {
        return None;
    };
    let denom = 1.0 + m0.dot(m1);
    (denom > 1e-6 && (2.0 / denom).sqrt() <= miter_limit)
        .then(|| p_cur + Vec2::new((m0.x + m1.x) * h / denom, (m0.y + m1.y) * h / denom))
}

impl StrokeScratch {
    /// Encodes a stroked `path` at `offset` without clipping, pushing each run into `runs`.
    pub fn encode_path_local(
        &mut self,
        path: &Path,
        style: &StrokeStyle,
        scale: f32,
        offset: [f32; 2],
        records: &mut Vec<GpuStyle>,
        runs: &mut Vec<StrokeRun>,
    ) {
        let width = style.width * scale;
        if !width.is_finite() || width <= 0.0 {
            return;
        }
        let dashed = style.dash.iter().any(|&d| d > 1e-6);
        let mut raw = core::mem::take(&mut self.raw);
        let dash_pat = if dashed {
            self.dash_pat.clear();
            self.dash_pat.extend(style.dash.iter().map(|&d| d * scale));
            Some(core::mem::take(&mut self.dash_pat))
        } else {
            None
        };
        let dash_offset = style.dash_offset * scale;
        path.flatten_scaled_each(scale, offset, FLATTEN_TOLERANCE, &mut raw, |pts, closed| {
            if let Some(pat) = dash_pat.as_deref() {
                for dash in dash_polyline(pts, closed, pat, dash_offset) {
                    if let Some(run) = self.pack_const_run(
                        &dash,
                        false,
                        width,
                        style.cap,
                        style.join,
                        style.miter_limit,
                        None,
                        records,
                    ) {
                        runs.push(run);
                    }
                }
            } else if let Some(run) = self.pack_const_run(
                pts,
                closed,
                width,
                style.cap,
                style.join,
                style.miter_limit,
                None,
                records,
            ) {
                runs.push(run);
            }
        });
        if let Some(p) = dash_pat {
            self.dash_pat = p;
        }
        self.raw = raw;
    }

    /// Encodes a variable-width polyline at `offset` without clipping, pushing its run into `runs`.
    pub fn encode_polyline_local(
        &mut self,
        points: &[(Point, f32)],
        cap: Cap,
        scale: f32,
        offset: [f32; 2],
        records: &mut Vec<GpuStyle>,
        runs: &mut Vec<StrokeRun>,
    ) {
        self.var.clear();
        for &(p, w) in points {
            let sp = Point::new(p.x * scale + offset[0], p.y * scale + offset[1]);
            if sp.x.is_finite() && sp.y.is_finite() && self.var.last().is_none_or(|l| l.0 != sp) {
                self.var.push((sp, (w * scale).max(0.0)));
            }
        }
        crate::fill::decimate_polyline_columns(&mut self.var);
        let n = self.var.len();
        if n < 2 {
            return;
        }
        let segs = n - 1;
        self.bbs.clear();
        let mut whole = [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        for i in 0..segs {
            let ((mut a, wa), (mut b, wb)) = (self.var[i], self.var[i + 1]);
            let (ra, rb) = (wa * 0.5, wb * 0.5);
            extend_sq_cap(&mut a, &mut b, i == 0, i + 1 == segs, cap, ra, rb);
            let r = ra.max(rb).max(0.5) + 1.0;
            let bb = [
                a.x.min(b.x) - r,
                a.y.min(b.y) - r,
                a.x.max(b.x) + r,
                a.y.max(b.y) + r,
            ];
            whole = [
                whole[0].min(bb[0]),
                whole[1].min(bb[1]),
                whole[2].max(bb[2]),
                whole[3].max(bb[3]),
            ];
            self.bbs.push(bb);
        }
        let union = !non_overlapping(&self.bbs, false);
        let hd = [4.0, -1.0, n as f32, segs as f32];
        let first_vec4 = pack_vec4s(
            records,
            core::iter::once(hd).chain(self.var.iter().map(|&(p, w)| [p.x, p.y, w * 0.5, 0.0])),
        );
        runs.push(StrokeRun {
            bounds: whole,
            first_vec4,
            segs: segs as u32,
            closed: false,
            union,
            cap: cap_code(cap),
            join: 1,
        });
    }

    /// Encodes a constant-width open polyline already in device pixels (used by `Draw::Line`).
    #[allow(clippy::too_many_arguments)]
    pub fn encode_points_px(
        &mut self,
        points_px: &[[f32; 2]],
        width_px: f32,
        cap: Cap,
        area: [f32; 4],
        sid: u32,
        clip_id: u32,
        styles: &mut Vec<GpuStyle>,
        prims: &mut Vec<GpuPrimitive>,
    ) {
        if !width_px.is_finite() || width_px <= 0.0 {
            return;
        }
        let mut raw = core::mem::take(&mut self.raw);
        raw.clear();
        raw.extend(
            points_px
                .iter()
                .filter(|p| p[0].is_finite() && p[1].is_finite())
                .map(|p| Point::new(p[0], p[1])),
        );
        if let Some(run) = self.pack_const_run(
            &raw,
            false,
            width_px,
            cap,
            Join::Round,
            4.0,
            Some(area),
            styles,
        ) && let Some(rect_px) = clipped_rect(run.bounds, area)
        {
            prims.push(GpuPrimitive::stroke(
                rect_px,
                run.first_vec4,
                run.segs,
                run.closed,
                run.union,
                run.cap,
                run.join,
                sid,
                clip_id,
            ));
        }
        self.raw = raw;
    }

    #[allow(clippy::too_many_arguments)]
    fn pack_const_run(
        &mut self,
        raw: &[Point],
        closed: bool,
        width: f32,
        cap: Cap,
        join: Join,
        miter_limit: f32,
        area: Option<[f32; 4]>,
        records: &mut Vec<GpuStyle>,
    ) -> Option<StrokeRun> {
        self.clean.clear();
        for &p in raw {
            if p.x.is_finite()
                && p.y.is_finite()
                && self
                    .clean
                    .last()
                    .is_none_or(|&l| (l - p).length_sq() > 1e-12)
            {
                self.clean.push(p);
            }
        }
        if closed
            && self.clean.len() > 1
            && (self.clean[0] - self.clean[self.clean.len() - 1]).length_sq() <= 1e-12
        {
            self.clean.pop();
        }
        let n = self.clean.len();
        if n < 2 || (closed && n < 3) {
            return None;
        }
        let (segs, h) = (if closed { n } else { n - 1 }, width * 0.5);
        let r_pad = h.max(0.5) + 1.0;
        self.bbs.clear();
        let mut whole = [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ];
        for i in 0..segs {
            let i1 = if i + 1 < n { i + 1 } else { 0 };
            let (mut a, mut b) = (self.clean[i], self.clean[i1]);
            if !closed {
                extend_sq_cap(&mut a, &mut b, i == 0, i + 1 == segs, cap, h, h);
            }
            let mut bb = [
                a.x.min(b.x) - r_pad,
                a.y.min(b.y) - r_pad,
                a.x.max(b.x) + r_pad,
                a.y.max(b.y) + r_pad,
            ];
            if join == Join::Miter && (closed || i > 0) {
                let ip = if i > 0 { i - 1 } else { n - 1 };
                if let Some(qt) = miter_tip(
                    self.clean[ip],
                    self.clean[i],
                    self.clean[i1],
                    h,
                    miter_limit,
                ) {
                    bb = [
                        bb[0].min(qt.x - 1.0),
                        bb[1].min(qt.y - 1.0),
                        bb[2].max(qt.x + 1.0),
                        bb[3].max(qt.y + 1.0),
                    ];
                }
            }
            whole = [
                whole[0].min(bb[0]),
                whole[1].min(bb[1]),
                whole[2].max(bb[2]),
                whole[3].max(bb[3]),
            ];
            self.bbs.push(bb);
        }
        if let Some(area) = area
            && clipped_rect(whole, area).is_none()
        {
            return None;
        }
        let union = !non_overlapping(&self.bbs, closed);
        let hd = [miter_limit, width, n as f32, segs as f32];
        let pairs = self.clean.chunks(2).map(|c| {
            let (p0, p1) = (c[0], c.get(1).copied().unwrap_or(Point::new(0.0, 0.0)));
            [p0.x, p0.y, p1.x, p1.y]
        });
        let first_vec4 = pack_vec4s(records, core::iter::once(hd).chain(pairs));
        Some(StrokeRun {
            bounds: whole,
            first_vec4,
            segs: segs as u32,
            closed,
            union,
            cap: cap_code(cap),
            join: join_code(join),
        })
    }
}
