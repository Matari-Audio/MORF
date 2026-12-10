#![forbid(unsafe_code)]
//! Exact-area analytic scanline rasterizer for CPU path fills (`NonZero` and `EvenOdd`),
//! analytic arcs/wedges, and bipolar trapezoidal graph fills, matching `quad.frag`.

use morf_geometry::vector::{FillRule, Paint, Path};
use morf_geometry::{Point, Rect};
use crate::compositor::{ClipMask, eval_clip_masks, premultiply, src_over};

const FLATTEN_TOLERANCE: f32 = 0.25;

/// Signed area of pixel square `[lx, lx + 1] x [ly, ly + 1]` right of edge `e = [ax, ay, bx, by]`,
/// weighted by its direction in `y` (identical to `quad.frag::edge_area`).
#[inline]
#[must_use]
pub fn edge_area(e: [f32; 4], lx: f32, ly: f32) -> f32 {
    let (y0, y1) = (e[1].clamp(ly, ly + 1.0), e[3].clamp(ly, ly + 1.0));
    let dy = y1 - y0;
    if dy == 0.0 { return 0.0; }
    let k = (e[2] - e[0]) / (e[3] - e[1]);
    let (u0, u1) = (lx + 1.0 - (e[0] + (y0 - e[1]) * k), lx + 1.0 - (e[0] + (y1 - e[1]) * k));
    let g = |u: f32| if u < 0.0 { 0.0 } else if u < 1.0 { 0.5 * u * u } else { u - 0.5 };
    let f = if (u1 - u0).abs() < 1e-5 { (0.5 * (u0 + u1)).clamp(0.0, 1.0) } else { (g(u1) - g(u0)) / (u1 - u0) };
    dy * f
}

/// Folds signed pixel-square winding `a` into `[0, 1]` coverage under `rule` (identical to `quad.frag` kind 7).
#[inline]
#[must_use]
pub fn fill_coverage(a: f32, rule: FillRule) -> f32 {
    match rule {
        FillRule::NonZero => a.abs().min(1.0),
        FillRule::EvenOdd => 1.0 - (a.abs().rem_euclid(2.0) - 1.0).abs(),
    }
}

pub(crate) fn push_ring(out: &mut Vec<[f32; 4]>, r: &[Point]) {
    for i in 0..r.len() {
        let (a, b) = (r[i], r[(i + 1) % r.len()]);
        if a.y != b.y && a.x.is_finite() && a.y.is_finite() && b.x.is_finite() && b.y.is_finite() {
            out.push([a.x, a.y, b.x, b.y]);
        }
    }
}

/// Flattens `path` into non-horizontal exact-area edges `[ax, ay, bx, by]` (device px).
#[must_use]
pub fn path_edges(path: &Path) -> Vec<[f32; 4]> {
    let mut edges = Vec::new();
    for (pts, _) in path.flatten(FLATTEN_TOLERANCE) {
        if pts.len() >= 3 { push_ring(&mut edges, &pts); }
    }
    edges
}

/// Tight bounding rect `[x, y, w, h]` of `edges`, or `None` if empty or non-finite.
#[must_use]
pub fn edges_bounds(edges: &[[f32; 4]]) -> Option<[f32; 4]> {
    if edges.is_empty() { return None; }
    let b = edges.iter().fold([f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY], |b, e| {
        [b[0].min(e[0]).min(e[2]), b[1].min(e[1]).min(e[3]), b[2].max(e[0]).max(e[2]), b[3].max(e[1]).max(e[3])]
    });
    (b.iter().all(|v| v.is_finite()) && b[2] > b[0] && b[3] > b[1]).then_some([b[0], b[1], b[2] - b[0], b[3] - b[1]])
}

pub(crate) fn clipped_span(b: [f32; 4], width: u32, height: u32, clip: Option<Rect>) -> Option<[usize; 4]> {
    if !b.iter().all(|v| v.is_finite()) || width == 0 || height == 0 { return None; }
    let clamp_u = |v: f32, lim: u32| v.max(0.0).min(lim as f32) as usize;
    let mut s = [clamp_u(b[0].floor(), width), clamp_u(b[1].floor(), height), clamp_u(b[2].ceil(), width), clamp_u(b[3].ceil(), height)];
    if let Some(c) = clip {
        s = [
            s[0].max(clamp_u((c.x - 0.5).ceil(), width)), s[1].max(clamp_u((c.y - 0.5).ceil(), height)),
            s[2].min(clamp_u((c.x + c.w - 0.5).ceil(), width)), s[3].min(clamp_u((c.y + c.h - 0.5).ceil(), height)),
        ];
    }
    (s[2] > s[0] && s[3] > s[1]).then_some(s)
}

pub(crate) fn clipped_centre_ranges(rect: Rect, width: u32, height: u32, clip: Option<Rect>) -> Option<(core::ops::Range<usize>, core::ops::Range<usize>)> {
    let centres = |a: f32, b: f32, lim: u32| ((a - 0.5).ceil().max(0.0) as usize).min(lim as usize)..((b - 0.5).ceil().max(0.0) as usize).min(lim as usize);
    let (mut xs, mut ys) = (centres(rect.x, rect.x + rect.w, width), centres(rect.y, rect.y + rect.h, height));
    if let Some(c) = clip {
        let (cx, cy) = (centres(c.x, c.x + c.w, width), centres(c.y, c.y + c.h, height));
        xs = xs.start.max(cx.start)..xs.end.min(cx.end);
        ys = ys.start.max(cy.start)..ys.end.min(cy.end);
    }
    (!xs.is_empty() && !ys.is_empty()).then_some((xs, ys))
}

#[inline]
fn blend_cov_over(dst: &mut [f32; 4], paint: &Paint, solid_pm: Option<[f32; 4]>, px_c: f32, py_c: f32, cov: f32) {
    let pm = solid_pm.unwrap_or_else(|| premultiply(match paint { Paint::Solid(s) => *s, Paint::Gradient(g) => g.sample(Point { x: px_c, y: py_c }) }));
    *dst = src_over([pm[0] * cov, pm[1] * cov, pm[2] * cov, pm[3] * cov], *dst);
}

/// Exact-area CPU rasterizer for `path` with optional non-rectangular `clip_masks`.
#[allow(clippy::too_many_arguments)]
pub fn composite_path_fill_masked(pixels: &mut [[f32; 4]], width: u32, height: u32, path: &Path, paint: &Paint, rule: FillRule, clip: Option<Rect>, clip_masks: &[ClipMask]) {
    let edges = path_edges(path);
    let Some([bx, by, bw, bh]) = edges_bounds(&edges) else { return; };
    let Some([x0, y0, x1, y1]) = clipped_span([bx, by, bx + bw, by + bh], width, height, clip) else { return; };
    let (span_w, row_count) = (x1 - x0, y1 - y0);
    let (y0_f, y1_f, x0_f, x1_f) = (y0 as f32, y1 as f32, x0 as f32, x1 as f32);
    let mut buckets: Vec<Vec<[f32; 4]>> = vec![Vec::new(); row_count];
    for &e in &edges {
        let (ey_min, ey_max) = (e[1].min(e[3]), e[1].max(e[3]));
        if ey_max <= y0_f || ey_min >= y1_f { continue; }
        let row = ((ey_min.floor() as i64 - y0 as i64).max(0) as usize).min(row_count - 1);
        buckets[row].push(e);
    }
    let solid_pm = match paint { Paint::Solid(c) => Some(premultiply(*c)), Paint::Gradient(_) => None };
    let (mut active, mut area, mut delta, w) = (Vec::<[f32; 4]>::new(), vec![0.0f32; span_w], vec![0.0f32; span_w], width as usize);
    for (row_idx, bucket) in buckets.iter().enumerate() {
        let (py, py_f) = (y0 + row_idx, (y0 + row_idx) as f32);
        if !bucket.is_empty() { active.extend_from_slice(bucket); }
        active.retain(|e| e[1].max(e[3]) > py_f);
        if active.is_empty() { continue; }
        area.fill(0.0);
        delta.fill(0.0);
        let mut winding_left = 0.0f32;
        for &e in &active {
            let (cy0, cy1) = (e[1].clamp(py_f, py_f + 1.0), e[3].clamp(py_f, py_f + 1.0));
            let dy = cy1 - cy0;
            if dy == 0.0 { continue; }
            let k = (e[2] - e[0]) / (e[3] - e[1]);
            let (ex0, ex1) = (e[0] + (cy0 - e[1]) * k, e[0] + (cy1 - e[1]) * k);
            let (ex_lo, ex_hi) = (ex0.min(ex1), ex0.max(ex1));
            if ex_hi <= x0_f {
                winding_left += dy;
            } else if ex_lo < x1_f {
                let px_s = (ex_lo.floor() as i64).clamp(x0 as i64, x1 as i64) as usize;
                let px_e = (ex_hi.ceil() as i64).clamp(x0 as i64, x1 as i64) as usize;
                for px in px_s..px_e { area[px - x0] += edge_area(e, px as f32, py_f); }
                if px_e < x1 { delta[px_e - x0] += dy; }
            }
        }
        let mut winding = winding_left;
        let row = &mut pixels[py * w..py * w + w];
        for dx in 0..span_w {
            winding += delta[dx];
            let cov = fill_coverage(winding + area[dx], rule);
            if cov <= 0.0 { continue; }
            let px = x0 + dx;
            let cov = cov * eval_clip_masks(clip_masks, px, py);
            if cov > 0.0 { blend_cov_over(&mut row[px], paint, solid_pm, px as f32 + 0.5, py_f + 0.5, cov); }
        }
    }
}

/// Signed distance to a circular arc of radius `ra`, half-width `rb`, matching `quad.frag::sd_arc`.
#[inline]
#[must_use]
pub fn sd_arc(px: f32, py: f32, start: f32, sweep: f32, ra: f32, rb: f32, round_caps: bool) -> f32 {
    let (s, c) = (start + sweep * 0.5).sin_cos();
    let (qx, qy) = ((px * s - py * c).abs(), px * c + py * s);
    let (sx, cy) = (sweep.abs() * 0.5).clamp(1e-4, core::f32::consts::PI).sin_cos();
    if cy * qx > sx * qy {
        let (dx, dy) = (qx - sx * ra, qy - cy * ra);
        if round_caps { return dx.hypot(dy) - rb; }
        return ((dx * sx + dy * cy).abs() - rb).max(0.0).hypot((dx * cy - dy * sx).max(0.0));
    }
    (qx.hypot(qy) - ra).abs() - rb
}

/// Signed distance to a circular pie wedge of radius `r`, matching `quad.frag::sd_wedge`.
#[inline]
#[must_use]
pub fn sd_wedge(px: f32, py: f32, start: f32, sweep: f32, r: f32) -> f32 {
    let ap = (sweep.abs() * 0.5).clamp(1e-4, core::f32::consts::PI);
    if ap >= core::f32::consts::PI - 1e-4 { return px.hypot(py) - r; }
    let (s, c) = (start + sweep * 0.5).sin_cos();
    let (qx, qy) = ((px * s - py * c).abs(), px * c + py * s);
    let (sx, cy) = ap.sin_cos();
    let l = qx.hypot(qy) - r;
    let proj = (qx * sx + qy * cy).clamp(0.0, r);
    let m = (qx - sx * proj).hypot(qy - cy * proj);
    let side = cy * qx - sx * qy;
    l.max(m * if side > 0.0 { 1.0 } else if side < 0.0 { -1.0 } else { 0.0 })
}

#[allow(clippy::too_many_arguments)]
fn composite_masked_cov(pixels: &mut [[f32; 4]], width: u32, height: u32, bounds: [f32; 4], paint: &Paint, clip: Option<Rect>, clip_masks: &[ClipMask], cov_at: impl Fn(f32, f32) -> f32) {
    let Some([x0, y0, x1, y1]) = clipped_span(bounds, width, height, clip) else { return; };
    let (solid_pm, w) = (match paint { Paint::Solid(c) => Some(premultiply(*c)), Paint::Gradient(_) => None }, width as usize);
    for py in y0..y1 {
        let py_c = py as f32 + 0.5;
        let row = &mut pixels[py * w..py * w + w];
        for (px, dst) in row.iter_mut().enumerate().take(x1).skip(x0) {
            let px_c = px as f32 + 0.5;
            let cov = cov_at(px_c, py_c) * eval_clip_masks(clip_masks, px, py);
            if cov > 0.0 { blend_cov_over(dst, paint, solid_pm, px_c, py_c, cov); }
        }
    }
}

/// Exact analytic CPU rasterizer for a circular arc with optional non-rectangular `clip_masks`.
#[allow(clippy::too_many_arguments)]
pub fn composite_arc_into_masked(pixels: &mut [[f32; 4]], width: u32, height: u32, center: Point, radius: f32, start_rad: f32, sweep_rad: f32, thickness_px: f32, round_caps: bool, paint: &Paint, clip: Option<Rect>, clip_masks: &[ClipMask]) {
    if !radius.is_finite() || radius < 0.0 || !thickness_px.is_finite() || thickness_px <= 0.0 || !sweep_rad.is_finite() || sweep_rad.abs() <= 1e-5 { return; }
    let ((rb, weight), (ra, outer)) = ((thickness_px.max(1.0) * 0.5, thickness_px.min(1.0)), (radius.max(0.5), radius + thickness_px.max(1.0) * 0.5));
    let b = [center.x - outer - 1.0, center.y - outer - 1.0, center.x + outer + 1.0, center.y + outer + 1.0];
    composite_masked_cov(pixels, width, height, b, paint, clip, clip_masks, |px_c, py_c| {
        (0.5 - sd_arc(px_c - center.x, py_c - center.y, start_rad, sweep_rad, ra, rb, round_caps)).clamp(0.0, 1.0) * weight
    });
}

/// Exact analytic CPU rasterizer for a filled circular pie wedge with optional non-rectangular `clip_masks`.
#[allow(clippy::too_many_arguments)]
pub fn composite_wedge_into_masked(pixels: &mut [[f32; 4]], width: u32, height: u32, center: Point, radius: f32, start_rad: f32, sweep_rad: f32, paint: &Paint, clip: Option<Rect>, clip_masks: &[ClipMask]) {
    if !radius.is_finite() || radius <= 0.0 || !sweep_rad.is_finite() || sweep_rad.abs() <= 1e-5 { return; }
    let b = [center.x - radius - 1.0, center.y - radius - 1.0, center.x + radius + 1.0, center.y + radius + 1.0];
    composite_masked_cov(pixels, width, height, b, paint, clip, clip_masks, |px_c, py_c| {
        (0.5 - sd_wedge(px_c - center.x, py_c - center.y, start_rad, sweep_rad, radius)).clamp(0.0, 1.0)
    });
}

/// M4 column LOD decimation for dense monotonic x-ordered polylines (`n > 4 * ceil(|dx|)`).
pub fn decimate_polyline_columns(pts: &mut Vec<(Point, f32)>) -> bool {
    let n = pts.len();
    if n <= 8 { return false; }
    let (x0, x_last) = (pts[0].0.x, pts[n - 1].0.x);
    let span = (x_last - x0).abs();
    if span <= 0.0 || (n as f32) <= 4.0 * span.ceil().max(1.0) { return false; }
    let inc = x_last >= x0;
    if !pts.windows(2).all(|w| if inc { w[1].0.x >= w[0].0.x } else { w[1].0.x <= w[0].0.x }) { return false; }
    let mut out = Vec::with_capacity((span.ceil() as usize + 2) * 4);
    let mut open: Option<(i64, [usize; 4])> = None;
    let flush = |out: &mut Vec<(Point, f32)>, src: &[(Point, f32)], open: &mut Option<(i64, [usize; 4])>| {
        if let Some((_, mut picked)) = open.take() {
            picked.sort_unstable();
            let mut last = usize::MAX;
            for idx in picked {
                if idx != last {
                    let p = src[idx];
                    if out.last().is_none_or(|l| l.0 != p.0) { out.push(p); }
                    last = idx;
                }
            }
        }
    };
    for (idx, &(p, _)) in pts.iter().enumerate() {
        let col = p.x.floor() as i64;
        match &mut open {
            Some((held, picked)) if *held == col => {
                if p.y < pts[picked[1]].0.y { picked[1] = idx; }
                if p.y > pts[picked[2]].0.y { picked[2] = idx; }
                picked[3] = idx;
            }
            _ => { flush(&mut out, pts, &mut open); open = Some((col, [idx; 4])); }
        }
    }
    flush(&mut out, pts, &mut open);
    if out.len() >= 2 && out.len() < n { *pts = out; true } else { false }
}

/// Area fraction of pixel cell `[py - 0.5, py + 0.5]` below linear segment `(y0 -> y1)`.
#[inline]
fn trapezoid_cov(py: f32, y0: f32, y1: f32) -> f32 {
    let (top, bot, lo, hi) = (py - 0.5, py + 0.5, y0.min(y1), y0.max(y1));
    if hi <= top { return 1.0; }
    if lo >= bot { return 0.0; }
    let dy = hi - lo;
    if dy < 1e-4 { return (bot - 0.5 * (y0 + y1)).clamp(0.0, 1.0); }
    let (t0, t1) = (((top - lo) / dy).clamp(0.0, 1.0), ((bot - lo) / dy).clamp(0.0, 1.0));
    (t0 + (t1 - t0) * (bot - (lo + 0.5 * dy * (t0 + t1))).clamp(0.0, 1.0)).clamp(0.0, 1.0)
}

/// Exact bipolar trapezoidal area fill (`Draw::GraphFill`, device px) with optional `clip_masks`.
#[allow(clippy::too_many_arguments)]
pub fn composite_graph_fill_into_masked(pixels: &mut [[f32; 4]], width: u32, height: u32, rect: Rect, values: &[f32], baseline: f32, fill_pos: [f32; 4], fill_neg: [f32; 4], clip: Option<Rect>, clip_masks: &[ClipMask]) {
    if values.is_empty() || !(rect.w > 0.0 && rect.h > 0.0) || !baseline.is_finite() { return; }
    let Some((xs, ys)) = clipped_centre_ranges(rect, width, height, clip) else { return; };
    let (pm_pos, pm_neg, n, w) = (premultiply(fill_pos), premultiply(fill_neg), values.len(), width as usize);
    let sample = |x: f32| -> f32 {
        if n <= 1 { return values[0]; }
        let f = ((x - rect.x) / rect.w.max(1e-4)).clamp(0.0, 1.0) * (n - 1) as f32;
        let (i0, t) = ((f.floor() as usize).min(n - 1), f - f.floor());
        values[i0] + (values[(i0 + 1).min(n - 1)] - values[i0]) * t
    };
    for x in xs {
        let (y0, y1) = (sample(x as f32), sample(x as f32 + 1.0));
        for y in ys.clone() {
            let (py, cb) = (y as f32 + 0.5, (y as f32 + 1.0 - baseline).clamp(0.0, 1.0));
            let (pos_c, neg_c) = if (y0 < baseline && y1 > baseline) || (y0 > baseline && y1 < baseline) {
                let tc = (baseline - y0) / (y1 - y0);
                if y0 < baseline {
                    (tc * (trapezoid_cov(py, y0, baseline) - cb).max(0.0), (1.0 - tc) * (cb - trapezoid_cov(py, baseline, y1)).max(0.0))
                } else {
                    ((1.0 - tc) * (trapezoid_cov(py, baseline, y1) - cb).max(0.0), tc * (cb - trapezoid_cov(py, y0, baseline)).max(0.0))
                }
            } else {
                let ca = trapezoid_cov(py, y0, y1);
                ((ca - cb).max(0.0), (cb - ca).max(0.0))
            };
            if pos_c <= 0.0 && neg_c <= 0.0 { continue; }
            let cm = eval_clip_masks(clip_masks, x, y);
            if cm <= 0.0 { continue; }
            let (pos_c, neg_c) = (pos_c * cm, neg_c * cm);
            let src = core::array::from_fn(|k| pm_pos[k] * pos_c + pm_neg[k] * neg_c);
            let px = &mut pixels[y * w + x];
            *px = src_over(src, *px);
        }
    }
}
