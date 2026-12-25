//! Monotonic 2-knot Fritsch–Carlson PCHIP transfer curve (`[0, 1] -> [0, 1]`) with dB-range
//! mapping, pointer hit-testing, and cached MORF canvas rendering.

use morf::geometry::Point;
use morf::geometry::vector::{ColorStop, Gradient, Paint};
use morf::prelude::{Color, El, Rect};
use morf::raw::{CanvasKey, Cap, Draw, Path, StrokeStyle, canvas_keyed};

/// Four interior knot coordinates `(x1, y1, x2, y2)` in `[0, 1]^4`.
pub type PchipKnots = (f64, f64, f64, f64);

/// Named curve presets (`(label, (x1, y1, x2, y2))`).
pub const PCHIP_PRESETS: [(&str, PchipKnots); 5] = [
    ("Linear", (0.333, 0.333, 0.667, 0.667)),
    ("Soft", (0.28, 0.48, 0.62, 0.80)),
    ("Hard", (0.38, 0.18, 0.72, 0.48)),
    ("S", (0.30, 0.18, 0.70, 0.82)),
    ("Flat", (0.15, 0.96, 0.55, 0.99)),
];

/// Default deepest dynamic range mapped to the bottom of the plot, in dB.
pub const PCHIP_DEEPEST_DB: f64 = 72.0;

/// Pure inputs for evaluating, hit-testing, and drawing a 2-knot PCHIP dB transfer plot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PchipPlot {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
    pub dynamics_db: f64,
    pub last_in: Option<f32>,
    pub hovered_knot: Option<u8>,
    pub active_knot: Option<u8>,
    pub compact: bool,
}

impl Default for PchipPlot {
    fn default() -> Self {
        Self {
            x1: 0.333,
            y1: 0.333,
            x2: 0.667,
            y2: 0.667,
            dynamics_db: 40.0,
            last_in: None,
            hovered_knot: None,
            active_knot: None,
            compact: false,
        }
    }
}

/// Colour tokens used by [`draw_pchip_plot`] and [`pchip_plot_canvas`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PchipPlotPalette {
    pub recess: Color,
    pub accent: Color,
    pub grid: Color,
    pub ink: Color,
    pub grid_alpha: f32,
    pub fill_top_alpha: f32,
    pub fill_bottom_alpha: f32,
}

/// Evaluate the strictly monotonic Fritsch–Carlson PCHIP curve through
/// `(0, 0) -> (x1, y1) -> (x2, y2) -> (1, 1)`.
#[must_use]
pub fn eval_pchip(u_in: f64, x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    if !u_in.is_finite() {
        return 0.0;
    }
    let u = u_in.clamp(0.0, 1.0);
    if u <= 0.0 {
        return 0.0;
    }
    if u >= 1.0 {
        return 1.0;
    }
    let x1 = x1.clamp(0.08, 0.45);
    let x2 = x2.clamp((x1 + 0.05).max(0.55), 0.92);
    let y1 = y1.clamp(0.0, 1.0);
    let y2 = y2.clamp(y1, 1.0);
    let xs = [0.0, x1, x2, 1.0];
    let ys = [0.0, y1, y2, 1.0];
    let h = [xs[1] - xs[0], xs[2] - xs[1], xs[3] - xs[2]];
    let d = [
        (ys[1] - ys[0]) / h[0],
        (ys[2] - ys[1]) / h[1],
        (ys[3] - ys[2]) / h[2],
    ];
    let mut m = [0.0_f64; 4];
    for i in 1..=2 {
        if d[i - 1] > 1.0e-12 && d[i] > 1.0e-12 {
            let w1 = 2.0 * h[i] + h[i - 1];
            let w2 = h[i] + 2.0 * h[i - 1];
            m[i] = (w1 + w2) / (w1 / d[i - 1] + w2 / d[i]);
        }
    }
    m[0] = (((2.0 * h[0] + h[1]) * d[0] - h[0] * d[1]) / (h[0] + h[1])).clamp(0.0, 3.0 * d[0]);
    m[3] = (((2.0 * h[2] + h[1]) * d[2] - h[2] * d[1]) / (h[1] + h[2])).clamp(0.0, 3.0 * d[2]);

    let seg = if u < x1 {
        0
    } else if u < x2 {
        1
    } else {
        2
    };
    let t = ((u - xs[seg]) / h[seg]).clamp(0.0, 1.0);
    let t2 = t * t;
    let t3 = t2 * t;
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = t3 - t2;
    (h00 * ys[seg] + h10 * h[seg] * m[seg] + h01 * ys[seg + 1] + h11 * h[seg] * m[seg + 1])
        .clamp(0.0, 1.0)
}

impl PchipPlot {
    /// Effective output after the curve and the zero-dynamics bypass check.
    #[inline]
    #[must_use]
    pub fn effective_out(&self, v_in: f64) -> f64 {
        if self.dynamics_db.clamp(0.0, PCHIP_DEEPEST_DB) <= 1e-6 {
            return 1.0;
        }
        eval_pchip(v_in, self.x1, self.y1, self.x2, self.y2)
    }

    /// Level in dB below full scale for a curved value in `[0, 1]`.
    #[must_use]
    pub fn level_db(&self, bent: f64) -> f64 {
        -self.dynamics_db.clamp(0.0, PCHIP_DEEPEST_DB) * (1.0 - bent.clamp(0.0, 1.0))
    }

    /// Normalized plot height (`0` bottom, `1` top) for a curved value in `[0, 1]`.
    #[must_use]
    pub fn height_of(&self, bent: f64) -> f64 {
        1.0 + self.level_db(bent) / PCHIP_DEEPEST_DB
    }

    /// Inverse of [`Self::height_of`]: curved value corresponding to a normalized height.
    /// Returns `None` when the dynamic range is effectively flat.
    #[must_use]
    pub fn bent_at(&self, height: f64) -> Option<f64> {
        let depth = self.dynamics_db.clamp(0.0, PCHIP_DEEPEST_DB) / PCHIP_DEEPEST_DB;
        (depth > 0.01).then(|| (1.0 - (1.0 - height) / depth).clamp(0.0, 1.0))
    }

    /// Hit-test knot `0` (`K1`) or `1` (`K2`) in local canvas coordinates (`r = 0..w, 0..h`).
    #[must_use]
    pub fn hit_test_knot(&self, r: Rect, local_pt: Point, hit_r: f32) -> Option<u8> {
        let plot = pchip_plot_rect(r, self.compact);
        let x1 = self.x1.clamp(0.08, 0.45);
        let x2 = self.x2.clamp((x1 + 0.05).max(0.55), 0.92);
        let y1_on = eval_pchip(x1, x1, self.y1, x2, self.y2);
        let y2_on = eval_pchip(x2, x1, self.y1, x2, self.y2);
        let p1 = pchip_plot_point(plot, x1, self.height_of(y1_on));
        let p2 = pchip_plot_point(plot, x2, self.height_of(y2_on));
        let d1 = (local_pt.x - p1.x).hypot(local_pt.y - p1.y);
        let d2 = (local_pt.x - p2.x).hypot(local_pt.y - p2.y);
        if d1 <= hit_r && d1 <= d2 {
            Some(0)
        } else if d2 <= hit_r {
            Some(1)
        } else {
            None
        }
    }
}

/// Shared inner plot rectangle used by both painting and pointer hit-testing.
#[inline]
#[must_use]
pub fn pchip_plot_rect(r: Rect, compact: bool) -> Rect {
    let pad_x = if compact { 6.0 } else { 8.0 };
    let pad_y = if compact { 5.0 } else { 7.0 };
    Rect::new(
        r.x + pad_x,
        r.y + pad_y,
        (r.w - 2.0 * pad_x).max(4.0),
        (r.h - 2.0 * pad_y).max(4.0),
    )
}

/// Map normalized `(x, y)` in `[0, 1]^2` into plot coordinates (`y = 0` bottom, `y = 1` top).
#[inline]
#[must_use]
pub fn pchip_plot_point(plot: Rect, x: f64, y: f64) -> Point {
    Point::new(
        plot.x + plot.w * x.clamp(0.0, 1.0) as f32,
        plot.y + plot.h * (1.0 - y.clamp(0.0, 1.0) as f32),
    )
}

/// Inverse of [`pchip_plot_point`], returning normalized `(x, y)` in `[0, 1]^2`.
#[inline]
#[must_use]
pub fn pchip_norm_from_point(plot: Rect, p: Point) -> (f64, f64) {
    let x = f64::from(((p.x - plot.x) / plot.w.max(1.0)).clamp(0.0, 1.0));
    let y = f64::from((1.0 - (p.y - plot.y) / plot.h.max(1.0)).clamp(0.0, 1.0));
    (x, y)
}

fn solid(col: Color) -> Paint {
    Paint::Solid(col.to_linear_rgba().to_array())
}

fn round_stroke(width: f32) -> StrokeStyle {
    StrokeStyle {
        width,
        cap: Cap::Round,
        ..StrokeStyle::default()
    }
}

/// Cached MORF canvas element wrapping [`draw_pchip_plot`] with a complete self-contained key.
#[must_use]
pub fn pchip_plot_canvas(st: PchipPlot, pal: PchipPlotPalette) -> El {
    let key = CanvasKey::new(0x7665_6C63)
        .f32(st.x1 as f32)
        .f32(st.y1 as f32)
        .f32(st.x2 as f32)
        .f32(st.y2 as f32)
        .f32(st.dynamics_db as f32)
        .f32(st.last_in.unwrap_or(-1.0))
        .u64(u64::from(st.hovered_knot.unwrap_or(9)))
        .u64(u64::from(st.active_knot.unwrap_or(9)))
        .bool(st.compact)
        .color(pal.recess)
        .color(pal.accent)
        .color(pal.grid)
        .color(pal.ink)
        .f32(pal.grid_alpha)
        .f32(pal.fill_top_alpha)
        .f32(pal.fill_bottom_alpha)
        .finish();
    canvas_keyed(key, move |r| draw_pchip_plot(r, &st, &pal))
}

/// Draw the 2-knot PCHIP dB transfer plot into `r`.
#[must_use]
pub fn draw_pchip_plot(r: Rect, st: &PchipPlot, pal: &PchipPlotPalette) -> Vec<Draw> {
    let mut ops = Vec::with_capacity(16);
    let plot = pchip_plot_rect(r, st.compact);
    let bent = |v: f64| eval_pchip(v, st.x1, st.y1, st.x2, st.y2);
    let at = |v: f64| pchip_plot_point(plot, v, st.height_of(bent(v)));
    let mut well = Path::new();
    well.rect(morf::geometry::Rect::new(r.x, r.y, r.w, r.h));
    ops.push(Draw::fill(well, solid(pal.recess)));

    // Quarter-range vertical lines and 12 dB horizontal lines.
    let mut grid = Path::new();
    for q in [0.25, 0.50, 0.75] {
        let x = plot.x + plot.w * q;
        grid.move_to(Point::new(x, r.y))
            .line_to(Point::new(x, r.y + r.h));
    }
    for k in 1..6_u8 {
        let y = plot.y + plot.h * f32::from(k) / 6.0;
        grid.move_to(Point::new(r.x, y))
            .line_to(Point::new(r.x + r.w, y));
    }
    ops.push(Draw::stroke(
        grid,
        solid(pal.grid.with_alpha(pal.grid_alpha)),
        round_stroke(0.75),
    ));

    const SAMPLES: u8 = 64;
    let line: Vec<_> = (0..=SAMPLES)
        .map(|i| (at(f64::from(i) / f64::from(SAMPLES)), 1.6))
        .collect();
    let mut area = Path::new();
    area.move_to(Point::new(plot.x, r.y + r.h));
    for &(p, _) in &line {
        area.line_to(p);
    }
    area.line_to(Point::new(plot.x + plot.w, r.y + r.h));
    area.close();
    let shade = |offset, alpha| ColorStop {
        offset,
        rgba: pal.accent.with_alpha(alpha).to_linear_rgba().to_array(),
    };
    ops.push(Draw::fill(
        area,
        Paint::Gradient(Gradient::linear(
            Point::new(plot.x, plot.y),
            Point::new(plot.x, r.y + r.h),
            vec![
                shade(0.0, pal.fill_top_alpha),
                shade(1.0, pal.fill_bottom_alpha),
            ],
        )),
    ));
    ops.push(Draw::Polyline {
        points: line,
        paint: solid(pal.accent),
        cap: Cap::Round,
    });

    let square = |c: Point, half: f32| {
        let mut p = Path::new();
        p.rect(morf::geometry::Rect::new(
            c.x - half,
            c.y - half,
            2.0 * half,
            2.0 * half,
        ));
        p
    };
    if let Some(v) = st.last_in {
        let p = at(f64::from(v).clamp(0.0, 1.0));
        let mut stem = Path::new();
        stem.move_to(Point::new(p.x, r.y + r.h)).line_to(p);
        ops.push(Draw::stroke(stem, solid(pal.ink), round_stroke(1.5)));
    }

    let x1 = st.x1.clamp(0.08, 0.45);
    let x2 = st.x2.clamp((x1 + 0.05).max(0.55), 0.92);
    for (k, x) in [(0_u8, x1), (1, x2)] {
        let hot = st.active_knot == Some(k) || st.hovered_knot == Some(k);
        let handle = square(at(x), if hot { 4.5 } else { 3.5 });
        ops.push(Draw::fill(
            handle.clone(),
            solid(if hot { pal.accent } else { pal.recess }),
        ));
        ops.push(Draw::stroke(
            handle,
            solid(if hot { pal.accent } else { pal.ink }),
            round_stroke(1.5),
        ));
    }
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_palette() -> PchipPlotPalette {
        PchipPlotPalette {
            recess: Color::oklch(0.16, 0.01, 250.0),
            accent: Color::oklch(0.75, 0.14, 75.0),
            grid: Color::oklch(0.45, 0.01, 250.0),
            ink: Color::oklch(0.92, 0.01, 250.0),
            grid_alpha: 0.25,
            fill_top_alpha: 0.24,
            fill_bottom_alpha: 0.04,
        }
    }

    #[test]
    fn pchip_is_strictly_monotonic_across_all_presets() {
        for (name, (x1, y1, x2, y2)) in PCHIP_PRESETS {
            let mut prev = 0.0;
            for i in 0..=127 {
                let u = i as f64 / 127.0;
                let y = eval_pchip(u, x1, y1, x2, y2);
                assert!(
                    y >= prev - 1e-12 && (0.0..=1.0).contains(&y),
                    "preset {name} non-monotonic at i={i}: prev={prev} y={y}"
                );
                prev = y;
            }
        }
        assert_eq!(eval_pchip(f64::NAN, 0.33, 0.33, 0.67, 0.67), 0.0);
    }

    #[test]
    fn zero_dynamics_yields_flat_max_output() {
        let st = PchipPlot {
            dynamics_db: 0.0,
            ..Default::default()
        };
        for u in [0.0, 0.1, 0.5, 1.0] {
            assert_eq!(st.effective_out(u), 1.0);
        }
        assert_eq!(st.bent_at(0.5), None);
    }

    #[test]
    fn draw_and_hit_test_roundtrip_knots() {
        let r = Rect::new(0.0, 0.0, 188.0, 64.0);
        let st = PchipPlot {
            last_in: Some(0.5),
            ..Default::default()
        };
        let ops = draw_pchip_plot(r, &st, &test_palette());
        assert!(!ops.is_empty());
        let plot = pchip_plot_rect(r, st.compact);
        let p1 = pchip_plot_point(plot, st.x1, st.height_of(st.y1));
        let p2 = pchip_plot_point(plot, st.x2, st.height_of(st.y2));
        let (_, up) = pchip_norm_from_point(plot, p1);
        assert!((st.bent_at(up).unwrap() - st.y1).abs() < 0.01);
        assert_eq!(st.hit_test_knot(r, p1, 10.0), Some(0));
        assert_eq!(st.hit_test_knot(r, p2, 10.0), Some(1));
    }

    #[test]
    fn more_dynamics_softens_low_inputs_and_preserves_full_scale() {
        let at = |dynamics_db, v| {
            let st = PchipPlot {
                dynamics_db,
                ..Default::default()
            };
            st.level_db(st.effective_out(v))
        };
        for (less, more) in [(0.0, 12.0), (12.0, 40.0), (40.0, PCHIP_DEEPEST_DB)] {
            assert!(at(more, 0.3) < at(less, 0.3));
            assert_eq!(at(more, 1.0), at(less, 1.0));
        }
    }
}
