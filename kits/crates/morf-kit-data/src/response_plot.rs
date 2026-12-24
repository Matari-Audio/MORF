//! Antialiased vector response-plot canvas: gradient backdrop, softened multi-layer glow &
//! filled reduction region, frequency/level grid lines, and round-capped response curves.

use morf::geometry::{ColorStop, Point, Rect};
use morf::prelude::{Align, Color, El, Len, block, row};
use morf::raw::{CanvasKey, Cap, Draw, Gradient, Paint, Path, canvas_keyed};
use morf_kit::paint::{solid, stroke as stroke_style};
use morf_kit::{Tokens, Tone};

/// Parameters for [`response_plot_canvas`].
#[derive(Clone, Debug)]
pub struct ResponsePlotCanvas {
    pub reduction: Vec<Vec<(f64, f64)>>,
    pub curve: Vec<(f64, f64)>,
    pub own: Option<(Vec<(f64, f64)>, Color)>,
    /// Inks of `curve` above and below `zero`; see [`Self::diverging`].
    pub diverging: Option<(Color, Color)>,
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

impl Default for ResponsePlotCanvas {
    fn default() -> Self {
        Self {
            reduction: Vec::new(),
            curve: Vec::new(),
            own: None,
            diverging: None,
            levels: Vec::new(),
            verticals: Vec::new(),
            zero: 0.0,
            grid_top_frac: 0.0,
            graph_top: Color::from_rgba8(20, 22, 26, 255),
            graph_bottom: Color::from_rgba8(14, 16, 20, 255),
            fill_top: Color::from_rgba8(90, 180, 255, 72),
            fill_bottom: Color::from_rgba8(90, 180, 255, 0),
            plot_ink: Color::from_rgba8(230, 236, 244, 255),
            grid_color: Color::from_rgba8(255, 255, 255, 22),
            zero_color: Color::from_rgba8(255, 255, 255, 56),
            edge_color: Color::from_rgba8(90, 180, 255, 220),
            glow_color: Color::from_rgba8(90, 180, 255, 20),
            hair_w: 1.0,
            rule_w: 1.0,
            curve_w: 1.75,
            selected_w: 2.25,
            glow_soften: 2,
            glow_layers: 3,
            glow_step_px: 3.0,
            trace_soften: 1,
        }
    }
}

impl ResponsePlotCanvas {
    /// Creates a [`ResponsePlotCanvas`] with neutral default styling.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a [`ResponsePlotCanvas`] themed from `t`.
    #[must_use]
    pub fn from_tokens(t: &Tokens) -> Self {
        let accent = t.tone(Tone::Accent);
        Self {
            graph_top: t.tone(Tone::Well),
            graph_bottom: t.tone(Tone::Canvas),
            fill_top: accent.with_alpha(0.28),
            fill_bottom: accent.with_alpha(0.0),
            plot_ink: t.tone(Tone::Ink),
            grid_color: t.tone(Tone::Hairline).with_alpha(0.45),
            zero_color: t.tone(Tone::Dim).with_alpha(0.6),
            edge_color: accent,
            glow_color: accent.with_alpha(0.08),
            hair_w: t.stroke.hairline,
            rule_w: t.stroke.regular,
            ..Self::default()
        }
    }

    /// Sets the reduction trace series.
    #[must_use]
    pub fn reduction(mut self, reduction: Vec<Vec<(f64, f64)>>) -> Self {
        self.reduction = reduction;
        self
    }

    /// Sets the primary response curve polyline.
    #[must_use]
    pub fn curve(mut self, curve: Vec<(f64, f64)>) -> Self {
        self.curve = curve;
        self
    }

    /// Sets the highlighted secondary curve and its ink color.
    #[must_use]
    pub fn own(mut self, pts: Vec<(f64, f64)>, color: Color) -> Self {
        self.own = Some((pts, color));
        self
    }

    /// Sets horizontal level grid fractions and vertical frequency grid fractions.
    #[must_use]
    pub fn grid(mut self, levels: Vec<f64>, verticals: Vec<f64>) -> Self {
        self.levels = levels;
        self.verticals = verticals;
        self
    }

    /// Sets the normalized vertical position of the zero line (`0.0` at top).
    #[must_use]
    pub fn zero(mut self, zero: f32) -> Self {
        self.zero = zero;
        self
    }

    /// Sets the normalized top offset where grid lines begin.
    #[must_use]
    pub fn grid_top_frac(mut self, frac: f32) -> Self {
        self.grid_top_frac = frac;
        self
    }

    /// Sets the top and bottom vertical gradient colors for the backdrop.
    #[must_use]
    pub fn backdrop(mut self, top: Color, bottom: Color) -> Self {
        self.graph_top = top;
        self.graph_bottom = bottom;
        self
    }

    /// Sets the top and bottom vertical gradient colors for the reduction fill area.
    #[must_use]
    pub fn fill(mut self, top: Color, bottom: Color) -> Self {
        self.fill_top = top;
        self.fill_bottom = bottom;
        self
    }

    /// Sets the primary curve color.
    #[must_use]
    pub fn plot_ink(mut self, color: Color) -> Self {
        self.plot_ink = color;
        self
    }

    /// Sets grid and zero-reference line colors.
    #[must_use]
    pub fn grid_colors(mut self, grid: Color, zero: Color) -> Self {
        self.grid_color = grid;
        self.zero_color = zero;
        self
    }

    /// Sets the reduction trace edge stroke color.
    #[must_use]
    pub fn edge_color(mut self, color: Color) -> Self {
        self.edge_color = color;
        self
    }

    /// Sets the soft glow fill color behind reduction traces.
    #[must_use]
    pub fn glow_color(mut self, color: Color) -> Self {
        self.glow_color = color;
        self
    }

    /// Sets stroke widths for grid hairlines, reduction edges, primary curve, and selected curve.
    #[must_use]
    pub fn strokes(mut self, hair_w: f32, rule_w: f32, curve_w: f32, selected_w: f32) -> Self {
        self.hair_w = hair_w;
        self.rule_w = rule_w;
        self.curve_w = curve_w;
        self.selected_w = selected_w;
        self
    }

    /// Sets glow smoothing radius, layer count, vertical step (px), and trace smoothing radius.
    #[must_use]
    pub fn glow(mut self, soften: usize, layers: usize, step_px: f32, trace_soften: usize) -> Self {
        self.glow_soften = soften;
        self.glow_layers = layers;
        self.glow_step_px = step_px;
        self.trace_soften = trace_soften;
        self
    }

    /// Inks the curve `above` over the zero line and `below` under it, blending through the plot
    /// ink at zero, and fills between the two: correlation, gain change, any signed quantity.
    #[must_use]
    pub fn diverging(mut self, above: Color, below: Color) -> Self {
        self.diverging = Some((above, below));
        self
    }

    /// Consumes this spec and builds the canvas element via [`response_plot_canvas`].
    #[must_use]
    pub fn el(self) -> El {
        response_plot_canvas(self)
    }
}

/// Marks the ranges `lo..hi` (`0..=1` of the width) along the edge of a plot: a square bar each, as
/// high as this strip, in `tone`. They must be sorted and apart. It takes no input.
#[must_use]
pub fn marked_ranges(t: &Tokens, ranges: impl IntoIterator<Item = (f32, f32)>, tone: Tone) -> El {
    let share = |part: f32| block(0.0, Len::Fill).basis(0.0).grow(part.max(0.0));
    let (mut parts, mut at) = (Vec::new(), 0.0);
    for (lo, hi) in ranges {
        parts.extend([share(lo - at), share(hi - lo).fill(t.tone(tone))]);
        at = hi;
    }
    parts.push(share(1.0 - at));
    row(parts)
        .align(Align::Stretch)
        .w(Len::Fill)
        .h(t.stroke.bold)
        .pass_through()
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

/// The area between `pts` and the horizontal line at `zero` (a fraction of the height).
fn area_to_zero(pts: &[(f64, f64)], r: Rect, zero: f32) -> Path {
    let mut p = Path::new();
    let (Some(first), Some(last)) = (pts.first(), pts.last()) else {
        return p;
    };
    let zy = r.y + zero * r.h;
    p.move_to(Point::new(r.x + first.0 as f32 * r.w, zy));
    for &(x, y) in pts {
        p.line_to(Point::new(r.x + x as f32 * r.w, r.y + y as f32 * r.h));
    }
    p.line_to(Point::new(r.x + last.0 as f32 * r.w, zy));
    p.close();
    p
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
    if let Some((above, below)) = v.diverging {
        k = k.u64(2).color(above).color(below);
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

        let mut curve = spline_draw(&spec.curve, r, spec.plot_ink, spec.curve_w);
        if let Some((above, below)) = spec.diverging {
            let ramp = |stops| {
                Paint::Gradient(Gradient::linear(
                    Point::new(r.x, r.y),
                    Point::new(r.x, r.y + r.h),
                    stops,
                ))
            };
            draws.push(Draw::fill(
                area_to_zero(&spec.curve, r, spec.zero),
                ramp(vec![
                    stop(0.0, above.with_alpha(0.42)),
                    stop(spec.zero, above.with_alpha(0.08)),
                    stop(spec.zero, below.with_alpha(0.08)),
                    stop(1.0, below.with_alpha(0.42)),
                ]),
            ));
            if let Some(Draw::Polyline { paint, .. }) = &mut curve {
                *paint = ramp(vec![
                    stop(0.0, above),
                    stop(spec.zero, spec.plot_ink),
                    stop(1.0, below),
                ]);
            }
        }
        draws.extend(curve);
        if let Some((own_pts, tint)) = &spec.own
            && let Some(d) = spline_draw(own_pts, r, *tint, spec.selected_w)
        {
            draws.push(d);
        }
        draws
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_builder_produce_distinct_keys() {
        let empty = ResponsePlotCanvas::default();
        assert_eq!(empty.zero, 0.0);
        assert!(empty.curve.is_empty());
        assert!(empty.reduction.is_empty());
        let empty_key = canvas_key(&empty);

        let populated = ResponsePlotCanvas::from_tokens(&Tokens::studio())
            .curve(vec![(0.0, 0.5), (1.0, 0.2)])
            .grid(vec![0.25, 0.5], vec![0.5])
            .zero(0.25);
        assert_ne!(empty_key, canvas_key(&populated));
        assert_eq!(populated.levels, vec![0.25, 0.5]);
        assert_eq!(populated.verticals, vec![0.5]);
        let _el = populated.el();
    }
}
