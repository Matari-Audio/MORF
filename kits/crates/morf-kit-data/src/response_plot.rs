//! Antialiased vector response-plot canvas: gradient backdrop, softened multi-layer glow &
//! filled reduction region, frequency/level grid lines, and round-capped response curves.

use morf::geometry::{ColorStop, Point, Rect};
use morf::prelude::{CanvasKey, Cap, Color, Draw, El, Gradient, Paint, Path, canvas_keyed};
use morf_kit::paint::{solid, stroke as stroke_style};

/// Parameters for [`response_plot_canvas`].
#[derive(Clone, Debug)]
pub struct ResponsePlotCanvas {
    pub reduction: Vec<Vec<(f64, f64)>>,
    pub curve: Vec<(f64, f64)>,
    pub own: Option<(Vec<(f64, f64)>, Color)>,
    pub levels: Vec<f64>,
    pub verticals: Vec<f64>,
    pub zero: f32,
    pub grid_top_frac: f32,
    pub graph_top: Color,
    pub graph_bottom: Color,
    pub fill_top: Color,
    pub fill_bottom: Color,
    pub plot_ink: Color,
    pub grid_color: Color,
    pub zero_color: Color,
    pub edge_color: Color,
    pub glow_color: Color,
    pub hair_w: f32,
    pub rule_w: f32,
    pub curve_w: f32,
    pub selected_w: f32,
    pub glow_soften: usize,
    pub glow_layers: usize,
    pub glow_step_px: f32,
    pub trace_soften: usize,
}

fn stop(offset: f32, color: Color) -> ColorStop {
    ColorStop {
        offset,
        rgba: color.to_linear_rgba().to_array(),
    }
}

fn smooth_y(pts: &[(f64, f64)], radius_bins: usize) -> Vec<(f32, f32)> {
    let n = pts.len();
    (0..n)
        .map(|i| {
            let lo = i.saturating_sub(radius_bins);
            let hi = (i + radius_bins).min(n - 1);
            let avg = pts[lo..=hi].iter().map(|p| p.1).sum::<f64>() / (hi - lo + 1) as f64;
            (pts[i].0 as f32, avg as f32)
        })
        .collect()
}

fn closed_area(pts: &[(f32, f32)], r: Rect, lift_px: f32, grid_top_y: f32) -> Path {
    let mut p = Path::new();
    let Some(&(fx, fy)) = pts.first() else {
        return p;
    };
    p.move_to(Point::new(
        r.x + fx * r.w,
        (r.y + fy * r.h - lift_px).max(grid_top_y),
    ));
    for &(x, y) in pts.iter().skip(1) {
        p.line_to(Point::new(
            r.x + x * r.w,
            (r.y + y * r.h - lift_px).max(grid_top_y),
        ));
    }
    let last_x = pts.last().map_or(1.0, |q| q.0);
    p.line_to(Point::new(r.x + last_x * r.w, r.y + r.h));
    p.line_to(Point::new(r.x + fx * r.w, r.y + r.h));
    p.close();
    p
}

fn open_polyline(pts: &[(f32, f32)], r: Rect) -> Path {
    let mapped: Vec<Point> = pts
        .iter()
        .map(|&(x, y)| Point::new(r.x + x * r.w, r.y + y * r.h))
        .collect();
    Path::polyline(&mapped)
}

fn spline_draw(pts: &[(f64, f64)], r: Rect, ink: Color, width: f32) -> Option<Draw> {
    if pts.len() < 2 {
        return None;
    }
    let points: Vec<(Point, f32)> = pts
        .iter()
        .map(|&(x, y)| {
            (
                Point::new(r.x + x as f32 * r.w, r.y + y as f32 * r.h),
                width,
            )
        })
        .collect();
    Some(Draw::Polyline {
        points,
        paint: solid(ink),
        cap: Cap::Round,
    })
}

fn canvas_key(v: &ResponsePlotCanvas) -> u64 {
    let mut k = CanvasKey::new(0x534D_504C)
        .color(v.graph_top)
        .color(v.graph_bottom)
        .color(v.fill_top)
        .color(v.fill_bottom)
        .color(v.plot_ink)
        .f32(v.zero)
        .u64(v.levels.len() as u64)
        .u64(v.verticals.len() as u64)
        .u64(v.reduction.len() as u64)
        .u64(v.curve.len() as u64);
    for &y in &v.levels {
        k = k.f32(y as f32);
    }
    for &x in &v.verticals {
        k = k.f32(x as f32);
    }
    for ch in &v.reduction {
        k = k.u64(ch.len() as u64);
        for &(x, y) in ch.iter().step_by(2) {
            k = k.f32(x as f32).f32(y as f32);
        }
    }
    for &(x, y) in v.curve.iter().step_by(2) {
        k = k.f32(x as f32).f32(y as f32);
    }
    if let Some((own, tint)) = &v.own {
        k = k.u64(1).color(*tint).u64(own.len() as u64);
        for &(x, y) in own.iter().step_by(2) {
            k = k.f32(x as f32).f32(y as f32);
        }
    } else {
        k = k.u64(0);
    }
    k.finish()
}

/// Renders a cached vector response plot canvas element.
#[must_use]
pub fn response_plot_canvas(spec: ResponsePlotCanvas) -> El {
    let key = canvas_key(&spec);
    canvas_keyed(key, move |bounds| {
        let r = Rect {
            x: bounds.x,
            y: bounds.y,
            w: bounds.w,
            h: bounds.h,
        };
        let mut draws = Vec::with_capacity(32);
        let mut bg = Path::new();
        bg.rect(r);
        draws.push(Draw::fill(
            bg,
            Paint::Gradient(Gradient::linear(
                Point::new(r.x, r.y),
                Point::new(r.x, r.y + r.h),
                vec![stop(0.0, spec.graph_top), stop(1.0, spec.graph_bottom)],
            )),
        ));

        let grid_top_y = r.y + spec.grid_top_frac * r.h;
        let glow_floor_y = grid_top_y.max(r.y + spec.zero * r.h);
        if let Some(ch0) = spec.reduction.first()
            && ch0.len() >= 2
        {
            let has_reduction = ch0.iter().any(|&(_, y)| (y as f32) > spec.zero + 1e-4);
            if has_reduction {
                let glow_edge = smooth_y(ch0, spec.glow_soften);
                for layer in (1..=spec.glow_layers).rev() {
                    let lift = (layer as f32) * spec.glow_step_px;
                    draws.push(Draw::fill(
                        closed_area(&glow_edge, r, lift, glow_floor_y),
                        solid(spec.glow_color),
                    ));
                }
            }
            let trace = smooth_y(ch0, spec.trace_soften);
            draws.push(Draw::fill(
                closed_area(&trace, r, 0.0, r.y),
                Paint::Gradient(Gradient::linear(
                    Point::new(r.x, r.y + spec.zero * r.h),
                    Point::new(r.x, r.y + r.h),
                    vec![stop(0.0, spec.fill_top), stop(1.0, spec.fill_bottom)],
                )),
            ));
            draws.push(Draw::stroke(
                open_polyline(&trace, r),
                solid(spec.edge_color),
                stroke_style(spec.rule_w, true),
            ));
        }

        if let Some(ch1) = spec.reduction.get(1)
            && ch1.len() >= 2
        {
            let trace1: Vec<(f32, f32)> = ch1.iter().map(|&(x, y)| (x as f32, y as f32)).collect();
            draws.push(Draw::fill(
                closed_area(&trace1, r, 0.0, r.y),
                solid(spec.glow_color),
            ));
            draws.push(Draw::stroke(
                open_polyline(&trace1, r),
                solid(spec.edge_color),
                stroke_style(spec.rule_w, true),
            ));
        }

        for &yf in &spec.levels {
            let y = r.y + yf as f32 * r.h;
            draws.push(Draw::stroke(
                Path::polyline(&[Point::new(r.x, y), Point::new(r.x + r.w, y)]),
                solid(spec.grid_color),
                stroke_style(spec.hair_w, false),
            ));
        }
        for &xf in &spec.verticals {
            let x = r.x + xf as f32 * r.w;
            draws.push(Draw::stroke(
                Path::polyline(&[Point::new(x, grid_top_y), Point::new(x, r.y + r.h)]),
                solid(spec.grid_color),
                stroke_style(spec.hair_w, false),
            ));
        }
        let zy = r.y + spec.zero * r.h;
        draws.push(Draw::stroke(
            Path::polyline(&[Point::new(r.x, zy), Point::new(r.x + r.w, zy)]),
            solid(spec.zero_color),
            stroke_style(spec.hair_w, false),
        ));

        if let Some(d) = spline_draw(&spec.curve, r, spec.plot_ink, spec.curve_w) {
            draws.push(d);
        }
        if let Some((own_pts, tint)) = &spec.own
            && let Some(d) = spline_draw(own_pts, r, *tint, spec.selected_w)
        {
            draws.push(d);
        }
        draws
    })
}
