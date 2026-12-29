//! Antialiased vector response-plot canvas: static cached backdrop & frequency/level grid layer,
//! dynamic cached softened multi-layer glow, filled reduction/curve regions, and round-capped
//! response curves.

use morf::geometry::{ColorStop, Point, Rect};
use morf::prelude::{Align, Color, El, IntoEl, Len, block, row, stack};
use morf::raw::{CanvasKey, Cap, Draw, Gradient, Paint, Path, canvas_keyed, canvas_sized};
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
    /// Single-pass vertical gradient `(top, bottom)` filling the area between `curve` and `zero`;
    /// see [`Self::fill_gradient`]. Ignored when [`Self::diverging`] is set.
    pub curve_fill: Option<(Color, Color)>,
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
    /// When `true`, renders the dynamic trace layer via unkeyed `canvas_sized` (transient inline
    /// ring) so 60 Hz live audio curves never pollute MORF's persistent `RecordArena` cache.
    pub dynamic_unkeyed: bool,
}

impl Default for ResponsePlotCanvas {
    fn default() -> Self {
        Self {
            reduction: Vec::new(),
            curve: Vec::new(),
            own: None,
            diverging: None,
            curve_fill: None,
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
            dynamic_unkeyed: false,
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

    /// Fills the area between the primary `curve` and `zero` with a single-pass vertical gradient
    /// from `top` (at the top of the plot) to `bottom` (at the bottom of the plot).
    #[must_use]
    pub fn fill_gradient(mut self, top: Color, bottom: Color) -> Self {
        self.curve_fill = Some((top, bottom));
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

    /// Routes the dynamic trace layer through MORF's unkeyed transient geometry path (`canvas_sized`)
    /// while keeping the static backdrop/grid keyed in `RecordArena`.
    #[must_use]
    pub const fn dynamic_unkeyed(mut self, unkeyed: bool) -> Self {
        self.dynamic_unkeyed = unkeyed;
        self
    }

    /// Cache key for the static backdrop and grid layer. Unchanged across frames when only dynamic
    /// traces (`reduction`, `curve`, `own`) update.
    #[must_use]
    pub fn backdrop_key(&self) -> u64 {
        backdrop_key(self)
    }

    /// Cache key for the dynamic trace layer (`reduction`, `curve`, `own`, fills, and glow).
    #[must_use]
    pub fn dynamic_key(&self) -> u64 {
        dynamic_key(self)
    }

    /// Combined cache key covering every visual field of this response plot.
    #[must_use]
    pub fn cache_key(&self) -> u64 {
        canvas_key(self)
    }

    /// Consumes this spec and builds the canvas element via [`response_plot_canvas`].
    #[must_use]
    pub fn el(self) -> El {
        response_plot_canvas(self)
    }
}

impl IntoEl for ResponsePlotCanvas {
    fn into_el(self) -> El {
        self.el()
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

/// Box-car vertical smoothing into a caller-reused buffer in `O(n)` time and zero extra allocations.
/// Non-finite Y samples are sanitized to `0.0` so a single `NaN`/`Inf` never poisons subsequent bins.
fn smooth_y_into(pts: &[(f64, f64)], radius_bins: usize, out: &mut Vec<(f32, f32)>) {
    out.clear();
    let n = pts.len();
    if n == 0 {
        return;
    }
    let clean_y = |i: usize| {
        let y = pts[i].1;
        if y.is_finite() { y } else { 0.0 }
    };
    out.reserve(n);
    if radius_bins == 0 {
        out.extend((0..n).map(|i| (pts[i].0 as f32, clean_y(i) as f32)));
        return;
    }
    let mut lo = 0usize;
    let mut hi = radius_bins.min(n - 1);
    let mut sum: f64 = (0..=hi).map(clean_y).sum();
    for (i, &(x, _)) in pts.iter().enumerate() {
        let target_lo = i.saturating_sub(radius_bins);
        let target_hi = (i + radius_bins).min(n - 1);
        while lo < target_lo {
            sum -= clean_y(lo);
            lo += 1;
        }
        while hi < target_hi {
            hi += 1;
            sum += clean_y(hi);
        }
        let avg = sum / (hi - lo + 1) as f64;
        out.push((x as f32, avg as f32));
    }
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
    let mut p = Path::new();
    let Some(&(fx, fy)) = pts.first() else {
        return p;
    };
    p.move_to(Point::new(r.x + fx * r.w, r.y + fy * r.h));
    for &(x, y) in pts.iter().skip(1) {
        p.line_to(Point::new(r.x + x * r.w, r.y + y * r.h));
    }
    p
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

fn backdrop_key(v: &ResponsePlotCanvas) -> u64 {
    let mut k = CanvasKey::new(0x534D_5042)
        .color(v.graph_top)
        .color(v.graph_bottom)
        .color(v.grid_color)
        .color(v.zero_color)
        .f32(v.zero)
        .f32(v.grid_top_frac)
        .f32(v.hair_w)
        .u64(v.levels.len() as u64)
        .u64(v.verticals.len() as u64);
    for &y in &v.levels {
        k = k.u64(y.to_bits());
    }
    for &x in &v.verticals {
        k = k.u64(x.to_bits());
    }
    k.finish()
}

fn dynamic_key(v: &ResponsePlotCanvas) -> u64 {
    let mut k = CanvasKey::new(0x534D_5044)
        .color(v.fill_top)
        .color(v.fill_bottom)
        .color(v.plot_ink)
        .color(v.edge_color)
        .color(v.glow_color)
        .f32(v.zero)
        .f32(v.grid_top_frac)
        .f32(v.rule_w)
        .f32(v.curve_w)
        .f32(v.selected_w)
        .u64(v.glow_soften as u64)
        .u64(v.glow_layers as u64)
        .f32(v.glow_step_px)
        .u64(v.trace_soften as u64)
        .u64(v.reduction.len() as u64)
        .u64(v.curve.len() as u64);
    for ch in &v.reduction {
        k = k.u64(ch.len() as u64);
        for &(x, y) in ch {
            k = k.f32(x as f32).f32(y as f32);
        }
    }
    for &(x, y) in &v.curve {
        k = k.f32(x as f32).f32(y as f32);
    }
    if let Some((above, below)) = v.diverging {
        k = k.u64(2).color(above).color(below);
    } else {
        k = k.u64(0);
    }
    if let Some((top, bottom)) = v.curve_fill {
        k = k.u64(1).color(top).color(bottom);
    } else {
        k = k.u64(0);
    }
    if let Some((own, tint)) = &v.own {
        k = k.u64(1).color(*tint).u64(own.len() as u64);
        for &(x, y) in own {
            k = k.f32(x as f32).f32(y as f32);
        }
    } else {
        k = k.u64(0);
    }
    k.finish()
}

fn canvas_key(v: &ResponsePlotCanvas) -> u64 {
    CanvasKey::new(0x534D_504C)
        .u64(backdrop_key(v))
        .u64(dynamic_key(v))
        .finish()
}

struct StaticBackdrop {
    levels: Vec<f64>,
    verticals: Vec<f64>,
    zero: f32,
    grid_top_frac: f32,
    graph_top: Color,
    graph_bottom: Color,
    grid_color: Color,
    zero_color: Color,
    hair_w: f32,
}

impl StaticBackdrop {
    fn draw(&self, r: Rect) -> Vec<Draw> {
        let mut draws = Vec::with_capacity(self.levels.len() + self.verticals.len() + 2);
        if self.graph_top.0.a > 0.0 || self.graph_bottom.0.a > 0.0 {
            let mut bg = Path::new();
            bg.rect(r);
            let paint = if self.graph_top == self.graph_bottom {
                solid(self.graph_top)
            } else {
                Paint::Gradient(Gradient::linear(
                    Point::new(r.x, r.y),
                    Point::new(r.x, r.y + r.h),
                    vec![stop(0.0, self.graph_top), stop(1.0, self.graph_bottom)],
                ))
            };
            draws.push(Draw::fill(bg, paint));
        }

        let grid_top_y = r.y + self.grid_top_frac * r.h;
        for &yf in &self.levels {
            let y = r.y + yf as f32 * r.h;
            draws.push(Draw::stroke(
                Path::polyline(&[Point::new(r.x, y), Point::new(r.x + r.w, y)]),
                solid(self.grid_color),
                stroke_style(self.hair_w, false),
            ));
        }
        for &xf in &self.verticals {
            let x = r.x + xf as f32 * r.w;
            draws.push(Draw::stroke(
                Path::polyline(&[Point::new(x, grid_top_y), Point::new(x, r.y + r.h)]),
                solid(self.grid_color),
                stroke_style(self.hair_w, false),
            ));
        }
        if self.zero_color.0.a > 0.0 && self.hair_w > 0.0 {
            let zy = r.y + self.zero * r.h;
            draws.push(Draw::stroke(
                Path::polyline(&[Point::new(r.x, zy), Point::new(r.x + r.w, zy)]),
                solid(self.zero_color),
                stroke_style(self.hair_w, false),
            ));
        }
        draws
    }
}

struct DynamicTraces {
    reduction: Vec<Vec<(f64, f64)>>,
    curve: Vec<(f64, f64)>,
    own: Option<(Vec<(f64, f64)>, Color)>,
    diverging: Option<(Color, Color)>,
    curve_fill: Option<(Color, Color)>,
    zero: f32,
    grid_top_frac: f32,
    fill_top: Color,
    fill_bottom: Color,
    plot_ink: Color,
    edge_color: Color,
    glow_color: Color,
    rule_w: f32,
    curve_w: f32,
    selected_w: f32,
    glow_soften: usize,
    glow_layers: usize,
    glow_step_px: f32,
    trace_soften: usize,
}

impl DynamicTraces {
    fn is_empty(&self) -> bool {
        let has_red = self.reduction.iter().any(|ch| ch.len() >= 2);
        let has_curve = self.curve.len() >= 2;
        let has_own = self.own.as_ref().is_some_and(|(pts, _)| pts.len() >= 2);
        !(has_red || has_curve || has_own)
    }

    fn draw(&self, r: Rect) -> Vec<Draw> {
        thread_local! {
            static SMOOTH_SCRATCH: std::cell::RefCell<Vec<(f32, f32)>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        SMOOTH_SCRATCH.with(|cell| {
            if let Ok(mut buf) = cell.try_borrow_mut() {
                self.draw_with_scratch(r, &mut buf)
            } else {
                let mut fallback = Vec::new();
                self.draw_with_scratch(r, &mut fallback)
            }
        })
    }

    fn draw_with_scratch(&self, r: Rect, smooth_buf: &mut Vec<(f32, f32)>) -> Vec<Draw> {
        let mut draws = Vec::with_capacity(16);
        let grid_top_y = r.y + self.grid_top_frac * r.h;
        let glow_floor_y = grid_top_y.max(r.y + self.zero * r.h);

        smooth_buf.clear();

        if let Some(ch0) = self.reduction.first()
            && ch0.len() >= 2
        {
            let has_reduction = ch0.iter().any(|&(_, y)| (y as f32) > self.zero + 1e-4);
            if has_reduction && self.glow_layers > 0 {
                smooth_y_into(ch0, self.glow_soften, smooth_buf);
                for layer in (1..=self.glow_layers).rev() {
                    let lift = (layer as f32) * self.glow_step_px;
                    draws.push(Draw::fill(
                        closed_area(smooth_buf, r, lift, glow_floor_y),
                        solid(self.glow_color),
                    ));
                }
            }
            smooth_y_into(ch0, self.trace_soften, smooth_buf);
            draws.push(Draw::fill(
                closed_area(smooth_buf, r, 0.0, r.y),
                Paint::Gradient(Gradient::linear(
                    Point::new(r.x, r.y + self.zero * r.h),
                    Point::new(r.x, r.y + r.h),
                    vec![stop(0.0, self.fill_top), stop(1.0, self.fill_bottom)],
                )),
            ));
            draws.push(Draw::stroke(
                open_polyline(smooth_buf, r),
                solid(self.edge_color),
                stroke_style(self.rule_w, true),
            ));
        }

        if let Some(ch1) = self.reduction.get(1)
            && ch1.len() >= 2
        {
            smooth_y_into(ch1, 0, smooth_buf);
            draws.push(Draw::fill(
                closed_area(smooth_buf, r, 0.0, r.y),
                solid(self.glow_color),
            ));
            draws.push(Draw::stroke(
                open_polyline(smooth_buf, r),
                solid(self.edge_color),
                stroke_style(self.rule_w, true),
            ));
        }

        let mut curve = spline_draw(&self.curve, r, self.plot_ink, self.curve_w);
        if let Some((above, below)) = self.diverging {
            if self.curve.len() >= 2 {
                let ramp = |stops| {
                    Paint::Gradient(Gradient::linear(
                        Point::new(r.x, r.y),
                        Point::new(r.x, r.y + r.h),
                        stops,
                    ))
                };
                draws.push(Draw::fill(
                    area_to_zero(&self.curve, r, self.zero),
                    ramp(vec![
                        stop(0.0, above.with_alpha(0.42)),
                        stop(self.zero, above.with_alpha(0.08)),
                        stop(self.zero, below.with_alpha(0.08)),
                        stop(1.0, below.with_alpha(0.42)),
                    ]),
                ));
                if let Some(Draw::Polyline { paint, .. }) = &mut curve {
                    *paint = ramp(vec![
                        stop(0.0, above),
                        stop(self.zero, self.plot_ink),
                        stop(1.0, below),
                    ]);
                }
            }
        } else if let Some((top, bottom)) = self.curve_fill
            && self.curve.len() >= 2
        {
            draws.push(Draw::fill(
                area_to_zero(&self.curve, r, self.zero),
                Paint::Gradient(Gradient::linear(
                    Point::new(r.x, r.y),
                    Point::new(r.x, r.y + r.h),
                    vec![stop(0.0, top), stop(1.0, bottom)],
                )),
            ));
        }
        draws.extend(curve);
        if let Some((own_pts, tint)) = &self.own
            && let Some(d) = spline_draw(own_pts, r, *tint, self.selected_w)
        {
            draws.push(d);
        }
        draws
    }
}

/// Renders a cached vector response plot canvas element that fills its parent by default.
///
/// Static backdrop and grid hairlines are keyed separately from dynamic curves and reduction
/// traces so 60 Hz signal updates never re-tessellate the static grid.
#[must_use]
pub fn response_plot_canvas(spec: ResponsePlotCanvas) -> El {
    let b_key = backdrop_key(&spec);
    let dynamic_unkeyed = spec.dynamic_unkeyed;
    let d_key = (!dynamic_unkeyed).then(|| dynamic_key(&spec));

    let backdrop = StaticBackdrop {
        levels: spec.levels,
        verticals: spec.verticals,
        zero: spec.zero,
        grid_top_frac: spec.grid_top_frac,
        graph_top: spec.graph_top,
        graph_bottom: spec.graph_bottom,
        grid_color: spec.grid_color,
        zero_color: spec.zero_color,
        hair_w: spec.hair_w,
    };
    let dynamic = DynamicTraces {
        reduction: spec.reduction,
        curve: spec.curve,
        own: spec.own,
        diverging: spec.diverging,
        curve_fill: spec.curve_fill,
        zero: spec.zero,
        grid_top_frac: spec.grid_top_frac,
        fill_top: spec.fill_top,
        fill_bottom: spec.fill_bottom,
        plot_ink: spec.plot_ink,
        edge_color: spec.edge_color,
        glow_color: spec.glow_color,
        rule_w: spec.rule_w,
        curve_w: spec.curve_w,
        selected_w: spec.selected_w,
        glow_soften: spec.glow_soften,
        glow_layers: spec.glow_layers,
        glow_step_px: spec.glow_step_px,
        trace_soften: spec.trace_soften,
    };

    let backdrop_el = canvas_keyed(b_key, move |bounds| {
        backdrop.draw(Rect {
            x: bounds.x,
            y: bounds.y,
            w: bounds.w,
            h: bounds.h,
        })
    });

    if dynamic.is_empty() {
        return backdrop_el.w(Len::Fill).h(Len::Fill);
    }

    let dynamic_el = if let Some(d_key) = d_key {
        canvas_keyed(d_key, move |bounds| {
            dynamic.draw(Rect {
                x: bounds.x,
                y: bounds.y,
                w: bounds.w,
                h: bounds.h,
            })
        })
    } else {
        canvas_sized(move |bounds| {
            dynamic.draw(Rect {
                x: bounds.x,
                y: bounds.y,
                w: bounds.w,
                h: bounds.h,
            })
        })
    };

    stack([
        backdrop_el.full().pass_through(),
        dynamic_el.full().pass_through(),
    ])
    .w(Len::Fill)
    .h(Len::Fill)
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

    #[test]
    fn every_visual_field_invalidates_canvas_key_and_static_layer_stays_cached() {
        let base = ResponsePlotCanvas::from_tokens(&Tokens::studio())
            .curve(vec![(0.0, 0.4), (0.5, 0.6), (1.0, 0.3)])
            .reduction(vec![vec![(0.0, 0.1), (0.5, 0.3), (1.0, 0.2)]])
            .grid(vec![0.25, 0.5, 0.75], vec![0.2, 0.5, 0.8])
            .zero(0.5);
        let base_k = base.cache_key();
        let base_bk = base.backdrop_key();
        let base_dk = base.dynamic_key();

        let alt = Color::from_rgba8(220, 80, 140, 255);
        let mutations: Vec<(&str, ResponsePlotCanvas)> = vec![
            ("grid_color", {
                let mut c = base.clone();
                c.grid_color = alt;
                c
            }),
            ("zero_color", {
                let mut c = base.clone();
                c.zero_color = alt;
                c
            }),
            ("edge_color", {
                let mut c = base.clone();
                c.edge_color = alt;
                c
            }),
            ("glow_color", {
                let mut c = base.clone();
                c.glow_color = alt;
                c
            }),
            ("hair_w", {
                let mut c = base.clone();
                c.hair_w = 2.5;
                c
            }),
            ("rule_w", {
                let mut c = base.clone();
                c.rule_w = 3.0;
                c
            }),
            ("curve_w", {
                let mut c = base.clone();
                c.curve_w = 4.0;
                c
            }),
            ("selected_w", {
                let mut c = base.clone();
                c.selected_w = 5.0;
                c
            }),
            ("glow_soften", {
                let mut c = base.clone();
                c.glow_soften = 5;
                c
            }),
            ("glow_layers", {
                let mut c = base.clone();
                c.glow_layers = 6;
                c
            }),
            ("glow_step_px", {
                let mut c = base.clone();
                c.glow_step_px = 5.5;
                c
            }),
            ("trace_soften", {
                let mut c = base.clone();
                c.trace_soften = 4;
                c
            }),
            ("grid_top_frac", {
                let mut c = base.clone();
                c.grid_top_frac = 0.15;
                c
            }),
            (
                "curve_fill",
                base.clone().fill_gradient(alt, alt.with_alpha(0.0)),
            ),
            ("odd_curve_point", {
                let mut c = base.clone();
                c.curve[1].1 = 0.9;
                c
            }),
        ];
        for (name, mutated) in &mutations {
            assert_ne!(
                base_k,
                mutated.cache_key(),
                "mutating `{name}` must change ResponsePlotCanvas cache_key"
            );
        }

        // Changing dynamic curve must NOT invalidate static backdrop_key!
        let next_frame = base.clone().curve(vec![(0.0, 0.2), (0.5, 0.8), (1.0, 0.1)]);
        assert_eq!(base_bk, next_frame.backdrop_key());
        assert_ne!(base_dk, next_frame.dynamic_key());
    }

    #[test]
    fn smooth_y_into_matches_direct_window_average_and_reuses_buffer() {
        let pts = vec![(0.0, 0.1), (0.25, 0.5), (0.5, 0.9), (0.75, 0.3), (1.0, 0.2)];
        let mut buf = Vec::with_capacity(16);
        let ptr_before = buf.as_ptr();
        for radius in [0usize, 1, 2, 4] {
            smooth_y_into(&pts, radius, &mut buf);
            assert_eq!(buf.len(), pts.len());
            assert_eq!(
                buf.as_ptr(),
                ptr_before,
                "must reuse buffer without realloc"
            );
            for (i, &(x, y)) in buf.iter().enumerate() {
                let lo = i.saturating_sub(radius);
                let hi = (i + radius).min(pts.len() - 1);
                let expected = pts[lo..=hi].iter().map(|p| p.1).sum::<f64>() / (hi - lo + 1) as f64;
                assert!((x - pts[i].0 as f32).abs() < 1e-6);
                assert!((y - expected as f32).abs() < 1e-6);
            }
        }

        // Non-finite samples must not poison subsequent bins in the running sum.
        let poisoned = vec![
            (0.0, 0.2),
            (0.25, f64::NAN),
            (0.5, 0.4),
            (0.75, 0.6),
            (1.0, 0.8),
        ];
        smooth_y_into(&poisoned, 1, &mut buf);
        assert!(
            buf.iter().all(|&(_, y)| y.is_finite()),
            "smooth_y_into must sanitize NaN without poisoning subsequent bins: {buf:?}"
        );
        assert!((buf[3].1 - 0.6).abs() < 1e-6);
    }

    #[test]
    fn static_backdrop_skips_transparent_and_collapses_uniform_fill_to_solid() {
        let rect = Rect::new(0.0, 0.0, 200.0, 100.0);

        let transparent = StaticBackdrop {
            levels: Vec::new(),
            verticals: Vec::new(),
            zero: 0.5,
            grid_top_frac: 0.0,
            graph_top: Color::TRANSPARENT,
            graph_bottom: Color::TRANSPARENT,
            grid_color: Color::TRANSPARENT,
            zero_color: Color::TRANSPARENT,
            hair_w: 1.0,
        };
        assert!(
            transparent.draw(rect).is_empty(),
            "transparent backdrop and zero line must emit 0 draws"
        );

        let flat_color = Color::from_rgba8(24, 28, 36, 255);
        let uniform = StaticBackdrop {
            levels: Vec::new(),
            verticals: Vec::new(),
            zero: 0.5,
            grid_top_frac: 0.0,
            graph_top: flat_color,
            graph_bottom: flat_color,
            grid_color: Color::TRANSPARENT,
            zero_color: Color::from_rgba8(120, 120, 120, 255),
            hair_w: 0.0,
        };
        let uniform_draws = uniform.draw(rect);
        assert_eq!(
            uniform_draws.len(),
            1,
            "uniform backdrop with zero hair_w must emit only the backdrop fill"
        );
        assert!(
            matches!(
                &uniform_draws[0],
                Draw::Fill { paint: Paint::Solid(rgba), .. }
                    if *rgba == flat_color.to_linear_rgba().to_array()
            ),
            "equal graph_top/graph_bottom must emit Paint::Solid, got: {:?}",
            uniform_draws[0]
        );

        let gradient = StaticBackdrop {
            graph_bottom: Color::from_rgba8(12, 14, 18, 255),
            hair_w: 1.0,
            ..uniform
        };
        let grad_draws = gradient.draw(rect);
        assert_eq!(grad_draws.len(), 2, "distinct gradient + visible zero line");
        assert!(matches!(
            &grad_draws[0],
            Draw::Fill {
                paint: Paint::Gradient(_),
                ..
            }
        ));
        assert!(matches!(&grad_draws[1], Draw::Stroke { .. }));
    }

    #[test]
    fn dynamic_unkeyed_keeps_backdrop_keyed_and_builds_transient_trace() {
        let plot = ResponsePlotCanvas::from_tokens(&Tokens::studio())
            .curve(vec![(0.0, 0.4), (0.5, 0.7), (1.0, 0.3)])
            .grid(vec![0.5], vec![0.5])
            .zero(0.5)
            .dynamic_unkeyed(true);
        assert!(plot.dynamic_unkeyed);
        let el = plot.el();
        assert_eq!(el.children.len(), 2);
    }
}
